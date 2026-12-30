//! The socket of a native client, over tokio-tungstenite.

use super::{ClientError, MAX_MESSAGE_SIZE};
use crate::{CloseReason, Frame, SUBPROTOCOL};
use futures_util::{SinkExt, StreamExt};
use std::time::Duration;
use tokio::{
    net::TcpStream,
    time::{Instant, timeout, timeout_at},
};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async_with_config,
    tungstenite::{
        Error, Message,
        client::IntoClientRequest,
        http::{
            HeaderValue,
            header::{AUTHORIZATION, SEC_WEBSOCKET_PROTOCOL},
        },
        protocol::WebSocketConfig,
    },
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long nothing may arrive before the client asks whether the server is there, and then how long
/// the answer may take. A server pings every 30 seconds unless it is configured otherwise.
const SILENCE: Duration = Duration::from_secs(60);
/// How long a closing client waits for the server to answer.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);

pub(super) struct Socket {
    stream: WebSocketStream<MaybeTlsStream<TcpStream>>,
    /// When something arrived last, or when the client asked for an answer.
    heard: Instant,
    /// The client asked, and nothing arrived since.
    asked: bool,
}

impl Socket {
    pub(super) async fn open(url: &str, token: Option<&str>) -> Result<Self, ClientError> {
        let mut request = url
            .into_client_request()
            .map_err(|error| ClientError::InvalidUrl(error.to_string()))?;
        let headers = request.headers_mut();
        headers.insert(
            SEC_WEBSOCKET_PROTOCOL,
            HeaderValue::from_static(SUBPROTOCOL),
        );
        if let Some(token) = token {
            let mut value = HeaderValue::try_from(format!("Bearer {token}"))
                .map_err(|_| ClientError::InvalidToken)?;
            value.set_sensitive(true);
            headers.insert(AUTHORIZATION, value);
        }
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_MESSAGE_SIZE))
            .max_frame_size(Some(MAX_MESSAGE_SIZE));
        let connecting = connect_async_with_config(request, Some(config), false);
        match timeout(CONNECT_TIMEOUT, connecting).await {
            Ok(Ok((stream, _))) => Ok(Self {
                stream,
                heard: Instant::now(),
                asked: false,
            }),
            Ok(Err(Error::Http(response))) => Err(ClientError::Refused {
                status: response.status().as_u16(),
                message: error_message(response.body().as_deref().unwrap_or_default()),
            }),
            Ok(Err(error)) => Err(ClientError::Connection(error.to_string())),
            Err(_) => Err(ClientError::Connection("timed out".to_string())),
        }
    }

    pub(super) async fn send(&mut self, frame: Frame) -> Result<(), ClientError> {
        let message = match frame {
            Frame::Text(text) => Message::Text(text.into()),
            Frame::Binary(bytes) => Message::Binary(bytes),
        };
        // The reason of the server is still to be read, and `recv` gives it.
        self.stream
            .send(message)
            .await
            .map_err(|_| ClientError::Closed(CloseReason::Lost))
    }

    pub(super) async fn next(&mut self) -> Result<Frame, CloseReason> {
        loop {
            let Ok(message) = timeout_at(self.heard + SILENCE, self.stream.next()).await else {
                let ping = self.stream.send(Message::Ping(Default::default()));
                if self.asked || !matches!(timeout(SILENCE, ping).await, Ok(Ok(()))) {
                    return Err(CloseReason::Lost);
                }
                (self.heard, self.asked) = (Instant::now(), true);
                continue;
            };
            (self.heard, self.asked) = (Instant::now(), false);
            match message {
                Some(Ok(Message::Text(text))) => {
                    return Ok(Frame::Text(text.as_str().to_owned()));
                }
                Some(Ok(Message::Binary(bytes))) => return Ok(Frame::Binary(bytes)),
                Some(Ok(Message::Close(frame))) => {
                    return Err(frame.map_or(CloseReason::Finished, |frame| {
                        CloseReason::from_code(frame.code.into())
                    }));
                }
                // Reading a ping queues the answer, and the next read sends it.
                Some(Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_))) => {}
                Some(Err(Error::Capacity(_))) => return Err(CloseReason::Unreadable),
                Some(Err(_)) | None => return Err(CloseReason::Lost),
            }
        }
    }

    pub(super) async fn close(mut self) {
        let _ = timeout(CLOSE_TIMEOUT, async {
            self.stream.close(None).await?;
            while let Some(Ok(_)) = self.stream.next().await {}
            Ok::<_, Error>(())
        })
        .await;
    }
}

/// The message of a `{"error": "..."}` response.
fn error_message(body: &[u8]) -> String {
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|body| Some(body.get("error")?.as_str()?.to_string()))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;
    use tokio_tungstenite::tungstenite::handshake::server::Response;

    /// A server that lost its power sends nothing, and no end of the connection either.
    #[tokio::test]
    // The type of the error is the WebSocket library's.
    #[allow(clippy::result_large_err)]
    async fn a_server_that_vanished_is_noticed_and_a_quiet_one_is_not() {
        for vanished in [true, false] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("ws://{}", listener.local_addr().unwrap());
            let accept = async {
                let (stream, _) = listener.accept().await.unwrap();
                tokio_tungstenite::accept_hdr_async(stream, |_: &_, mut response: Response| {
                    let protocol = HeaderValue::from_static(SUBPROTOCOL);
                    response
                        .headers_mut()
                        .insert(SEC_WEBSOCKET_PROTOCOL, protocol);
                    Ok(response)
                })
                .await
                .unwrap()
            };
            let (client, mut server) = tokio::join!(Socket::open(&url, None), accept);
            let mut client = client.unwrap();
            tokio::time::pause();
            let serve = async {
                if vanished {
                    std::future::pending::<()>().await;
                }
                while let Some(Ok(_)) = server.next().await {}
            };
            let started = Instant::now();
            tokio::select! {
                end = client.next() => {
                    assert!(vanished);
                    assert_eq!(end.unwrap_err(), CloseReason::Lost);
                    assert_eq!(started.elapsed().as_secs(), 120);
                }
                () = serve => panic!("the client left"),
                () = tokio::time::sleep(Duration::from_secs(3600)) => assert!(!vanished),
            }
            tokio::time::resume();
        }
    }
}
