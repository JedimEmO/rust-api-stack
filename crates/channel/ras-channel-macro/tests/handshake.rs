//! The request that opens a channel, as clients other than the generated one send it.

mod support;

use futures_util::{SinkExt, StreamExt};
use ras_auth_core::AuthCookieConfig;
use ras_channel_core::{ChannelConfig, ClientError, CloseReason};
use std::time::Duration;
use support::*;
use tokio_tungstenite::{
    connect_async,
    tungstenite::{self, Message, client::IntoClientRequest, http::HeaderMap},
};

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Opens the channel of board `one` with these headers, and gives the status if that fails.
async fn open(app: &App, headers: &[(&'static str, String)]) -> Result<(Socket, HeaderMap), u16> {
    open_path(app, "/api/boards/one/live/7", headers).await
}

async fn open_path(
    app: &App,
    path: &str,
    headers: &[(&'static str, String)],
) -> Result<(Socket, HeaderMap), u16> {
    let url = format!("ws://{}{path}", app.address);
    let mut request = url.into_client_request().unwrap();
    for (name, value) in headers {
        request.headers_mut().append(*name, value.parse().unwrap());
    }
    match connect_async(request).await {
        Ok((socket, response)) => Ok((socket, response.headers().clone())),
        Err(tungstenite::Error::Http(response)) => Err(response.status().as_u16()),
        Err(error) => panic!("{error}"),
    }
}

async fn cookie_app() -> App {
    App::start_with(|builder| {
        builder
            .auth_cookie(AuthCookieConfig::new("session"))
            .allow_origin("https://app.example.com")
    })
    .await
}

#[tokio::test]
async fn a_cookie_counts_only_for_a_page_of_this_host_or_an_allowed_origin() {
    let app = cookie_app().await;
    let cookie = || ("cookie", "session=alice".to_string());
    let same = format!("http://{}", app.address);

    for origin in [same.as_str(), "https://app.example.com"] {
        let opened = open(&app, &[cookie(), ("origin", origin.to_string())]).await;
        assert!(opened.is_ok(), "{origin}");
    }
    for origin in [
        "https://evil.example",
        "https://app.example.com.evil.example",
        "http://app.example.com",
        "https://app.example.com:8443",
        "null",
        "",
        &app.address.to_string(),
        &format!("{same}.evil.example"),
        &format!("http://evil@{}", app.address),
    ] {
        let opened = open(&app, &[cookie(), ("origin", origin.to_string())]).await;
        assert_eq!(opened.err(), Some(401), "{origin:?}");
    }
    assert_eq!(open(&app, &[cookie()]).await.err(), Some(401), "no origin");
    let twice = [
        cookie(),
        ("origin", same.clone()),
        ("origin", "https://evil.example".to_string()),
    ];
    assert_eq!(open(&app, &twice).await.err(), Some(401), "two origins");
}

#[tokio::test]
async fn an_optional_channel_ignores_the_cookie_of_another_origin() {
    let app = cookie_app().await;
    app.sign_in("alice", without_tenant(&[]));
    for (origin, name) in [
        ("https://app.example.com", "alice"),
        ("https://evil.example", "anonymous"),
    ] {
        let headers = [
            ("cookie", "session=alice".to_string()),
            ("origin", origin.to_string()),
        ];
        let (mut socket, _) = open_path(&app, "/api/lobby/x", &headers).await.unwrap();
        let first = socket.next().await.unwrap().unwrap().into_text().unwrap();
        assert!(first.contains(name), "{origin}: {first}");
    }
}

#[tokio::test]
async fn a_browser_offers_the_token_as_a_subprotocol_and_does_not_get_it_back() {
    let app = App::start().await;
    let offer = |value: &str| [("sec-websocket-protocol", value.to_string())];
    let (_, headers) = open(&app, &offer("ras-channel, bearer.alice"))
        .await
        .unwrap();
    assert_eq!(headers["sec-websocket-protocol"], "ras-channel");
    assert!(!format!("{headers:?}").contains("alice"));
    assert_eq!(
        open(&app, &offer("ras-channel, bearer.nobody")).await.err(),
        Some(401)
    );
    // The header wins over the subprotocol.
    let both = [
        (
            "sec-websocket-protocol",
            "ras-channel, bearer.alice".to_string(),
        ),
        ("authorization", "Bearer nobody".to_string()),
    ];
    assert_eq!(open(&app, &both).await.err(), Some(401));
}

#[tokio::test]
async fn the_query_string_is_no_place_for_a_token() {
    let app = App::start().await;
    let path = "/api/boards/one/live/7?token=alice&access_token=alice";
    assert_eq!(open_path(&app, path, &[]).await.err(), Some(401));
}

#[tokio::test]
async fn the_caller_is_identified_before_the_path_is_judged() {
    let app = App::start().await;
    let bearer = |token: &str| [("authorization", format!("Bearer {token}"))];
    let bad = "/api/boards/one/live/not-a-number";
    assert_eq!(open_path(&app, bad, &[]).await.err(), Some(401));
    assert_eq!(
        open_path(&app, bad, &bearer("alice")).await.err(),
        Some(400)
    );
}

#[tokio::test]
async fn a_message_over_the_limit_closes_the_channel() {
    let app = App::start().await;
    let mut channel = app.client(None).echo().await.unwrap();
    channel.recv().await.unwrap();
    let fits = "x".repeat(60 * 1024);
    channel.send(LiveEchoIncoming::Say(fits)).await.unwrap();
    channel.recv().await.unwrap();
    let too_long = "x".repeat(65 * 1024);
    channel.send(LiveEchoIncoming::Say(too_long)).await.unwrap();
    match channel.recv().await {
        // The server closes with unread bytes on the socket, which can reset the connection
        // before the close frame arrives.
        Err(ClientError::Closed(CloseReason::Unreadable | CloseReason::Lost)) => {}
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_message_in_fragments_has_the_same_limit() {
    use tungstenite::protocol::frame::{
        Frame,
        coding::{Data, OpCode},
    };
    let app = App::start().await;
    let (mut socket, _) = open_path(&app, "/api/echo", &[]).await.unwrap();
    socket.next().await.unwrap().unwrap();
    // Each fragment fits, and all of them together do not.
    for number in 0..4 {
        let code = if number == 0 {
            Data::Text
        } else {
            Data::Continue
        };
        let fragment = Frame::message(vec![b' '; 32 * 1024], OpCode::Data(code), number == 3);
        if socket.send(Message::Frame(fragment)).await.is_err() {
            break;
        }
    }
    match socket.next().await {
        Some(Ok(Message::Close(Some(frame)))) => {
            assert_eq!(u16::from(frame.code), CloseReason::Unreadable.code());
        }
        None | Some(Err(_)) => {}
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn one_user_cannot_take_every_connection() {
    let app = App::start_with(|builder| {
        let mut config = ChannelConfig::default();
        config.max_connections = 4;
        config.max_connections_per_user = 2;
        config.max_anonymous_connections = 1;
        builder.config(config)
    })
    .await;
    app.sign_in("alice", without_tenant(&[]));
    let mut bob = without_tenant(&[]);
    bob.user_id = "bob".to_string();
    app.sign_in("bob", bob);
    let status = async |token| match app.client(token).lobby("x".into()).await {
        Ok(channel) => Ok(channel),
        Err(ClientError::Refused { status, .. }) => Err(status),
        Err(other) => panic!("{other:?}"),
    };

    let first = status(Some("alice")).await.unwrap();
    let _second = status(Some("alice")).await.unwrap();
    assert_eq!(status(Some("alice")).await.err(), Some(429));
    let _anonymous = status(None).await.unwrap();
    assert_eq!(status(None).await.err(), Some(429));
    let _bob = status(Some("bob")).await.unwrap();
    assert_eq!(status(Some("bob")).await.err(), Some(503));

    first.close().await;
    // The place is free as soon as the handler returned.
    for _ in 0..100 {
        if status(Some("alice")).await.is_ok() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("the place of a closed connection was not freed");
}

#[tokio::test]
async fn the_wire_format_is_the_documented_one() {
    let app = App::start().await;
    let headers = [("authorization", "Bearer alice".to_string())];
    let (mut socket, _) = open(&app, &headers).await.unwrap();
    let mut next = async |message: Option<Message>| {
        if let Some(message) = message {
            socket.send(message).await.unwrap();
        }
        socket.next().await.unwrap().unwrap().into_text().unwrap()
    };
    assert_eq!(
        next(None).await.as_str(),
        r#"{"type":"opened","with":"alice acme one 7"}"#
    );
    for (message, answer) in [
        (r#"{"type":"cursor","data":5}"#, "Cursor(5)"),
        (r#"{"type":"hi"}"#, "Hello"),
    ] {
        let expected = format!(r#"{{"type":"got","message":"{answer}"}}"#);
        assert_eq!(next(Some(Message::text(message))).await.as_str(), expected);
        let binary = Message::binary(message.as_bytes().to_vec());
        assert_eq!(next(Some(binary)).await.as_str(), expected);
    }
    assert_eq!(
        next(Some(Message::text(r#"{"type":"hello"}"#)))
            .await
            .as_str(),
        r#"{"type":"refused","refusal":{"message":null,"reason":"unreadable"}}"#
    );
}

#[tokio::test]
async fn an_ordinary_request_is_checked_first_and_then_refused() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let app = App::start().await;
    for (authorization, status) in [("", "401"), ("authorization: Bearer alice\r\n", "400")] {
        let mut stream = tokio::net::TcpStream::connect(app.address).await.unwrap();
        let request = format!(
            "GET /api/boards/one/live/7 HTTP/1.1\r\nhost: x\r\nconnection: close\r\n{authorization}\r\n"
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).await.unwrap();
        assert!(
            response.starts_with(&format!("HTTP/1.1 {status}")),
            "{response}"
        );
    }
}

#[tokio::test]
async fn the_client_does_not_show_its_token() {
    let app = App::start().await;
    let client = app.client(Some("secret-token"));
    assert!(!format!("{client:?}").contains("secret-token"));
}

/// The library answers every ping, and keeps the answers in memory until the client takes them.
#[tokio::test]
async fn a_client_that_pings_and_never_reads_does_not_fill_the_memory() {
    let unlimited = flood_with_pings(Some(u32::MAX), Duration::from_secs(20)).await;
    assert!(unlimited.is_some(), "the connection was not closed");
    let limited = flood_with_pings(None, Duration::from_secs(1)).await;
    assert_eq!(limited, None, "the server just stops to read");
}

/// Returns how much was sent when the server closed the connection.
async fn flood_with_pings(per_second: Option<u32>, within: Duration) -> Option<usize> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let app = App::start_with(|builder| {
        let mut config = ras_channel_core::ChannelConfig::default();
        config.write_timeout = Duration::from_millis(500);
        if let Some(per_second) = per_second {
            config.messages_per_second = per_second;
        }
        builder.config(config)
    })
    .await;
    let mut socket = tokio::net::TcpStream::connect(app.address).await.unwrap();
    let request = format!(
        "GET /api/echo HTTP/1.1\r\nHost: {}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
         Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
         Sec-WebSocket-Protocol: ras-channel\r\n\r\n",
        app.address
    );
    socket.write_all(request.as_bytes()).await.unwrap();
    let mut answer = [0; 12];
    socket.read_exact(&mut answer).await.unwrap();
    assert_eq!(&answer, b"HTTP/1.1 101");

    let mut pings = Vec::new();
    for _ in 0..500 {
        pings.extend_from_slice(&[0x89, 0x80 | 125, 0, 0, 0, 0]);
        pings.extend_from_slice(&[b'x'; 125]);
    }
    let flood = async {
        // The buffers of the operating system take a few megabytes.
        for sent in (0..100 << 20).step_by(pings.len()) {
            if socket.write_all(&pings).await.is_err() {
                return sent;
            }
        }
        panic!("the server took everything");
    };
    tokio::time::timeout(within, flood).await.ok()
}
