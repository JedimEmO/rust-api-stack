//! What the upgrade knows about the caller: the request extensions reach the auth provider, and
//! one caller cannot take every connection slot.

use axum::{Extension, Router, http::Extensions};
use futures::StreamExt;
use ras_auth_core::{AuthError, AuthFuture, AuthProvider, AuthenticatedUser};
use ras_jsonrpc_bidirectional_server::{
    CallerLimits, DefaultConnectionManager, MessageRouter, WebSocketServiceBuilder,
    service::{BuiltWebSocketService, websocket_handler},
};
use std::{sync::Arc, time::Duration};
use tokio_tungstenite::tungstenite::{Error, client::IntoClientRequest};

/// Set by the server for a connection whose client certificate it verified.
#[derive(Clone)]
struct VerifiedPeer;

/// Takes the token for the user id, and only from a verified peer.
struct VerifiedPeersOnly;

impl AuthProvider for VerifiedPeersOnly {
    fn authenticate(&self, _token: String) -> AuthFuture<'_> {
        Box::pin(async { Err(AuthError::InvalidToken) })
    }

    fn authenticate_request<'a>(
        &'a self,
        token: String,
        extensions: &'a Extensions,
    ) -> AuthFuture<'a> {
        let verified = extensions.get::<VerifiedPeer>().is_some();
        Box::pin(async move {
            if verified {
                Ok(AuthenticatedUser::new(token))
            } else {
                Err(AuthError::InvalidToken)
            }
        })
    }
}

type Service = BuiltWebSocketService<MessageRouter, VerifiedPeersOnly, DefaultConnectionManager>;

async fn spawn(verified: bool, require_auth: bool) -> String {
    let service = WebSocketServiceBuilder::builder()
        .handler(Arc::new(MessageRouter::new()))
        .auth_provider(Arc::new(VerifiedPeersOnly))
        .require_auth(require_auth)
        .auth_revalidation_interval(Duration::from_millis(20))
        .caller_limits(CallerLimits {
            per_user: Some(2),
            anonymous: Some(1),
        })
        .build()
        .build();
    let mut app = Router::new()
        .route("/ws", axum::routing::get(websocket_handler::<Service>))
        .with_state(service);
    if verified {
        app = app.layer(Extension(VerifiedPeer));
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("ws://{addr}/ws")
}

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Connects, and gives the HTTP status when the server refuses.
async fn connect(url: &str, user: Option<&str>) -> Result<Socket, u16> {
    let mut request = url.into_client_request().unwrap();
    if let Some(user) = user {
        let value = format!("Bearer {user}").parse().unwrap();
        request.headers_mut().insert("authorization", value);
    }
    match tokio_tungstenite::connect_async(request).await {
        Ok((socket, _)) => Ok(socket),
        Err(Error::Http(response)) => Err(response.status().as_u16()),
        Err(error) => panic!("unexpected {error}"),
    }
}

#[tokio::test]
async fn the_provider_gets_the_request_extensions_at_the_upgrade_and_later() {
    let refused = connect(&spawn(false, true).await, Some("alice")).await;
    assert_eq!(refused.err(), Some(401));

    let mut socket = connect(&spawn(true, true).await, Some("alice"))
        .await
        .unwrap();
    let _hello = socket.next().await.unwrap().unwrap();
    // Several revalidations pass without a close.
    let next = tokio::time::timeout(Duration::from_millis(200), socket.next()).await;
    assert!(next.is_err(), "the connection ended: {next:?}");
}

#[tokio::test]
async fn one_caller_cannot_take_every_slot() {
    let url = spawn(true, false).await;
    let first = connect(&url, Some("alice")).await.unwrap();
    let _second = connect(&url, Some("alice")).await.unwrap();
    assert_eq!(connect(&url, Some("alice")).await.err(), Some(429));

    let _anonymous = connect(&url, None).await.unwrap();
    assert_eq!(connect(&url, None).await.err(), Some(429));
    let _bob = connect(&url, Some("bob")).await.unwrap();

    // A connection that ended gives its place back.
    drop(first);
    let again = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(socket) = connect(&url, Some("alice")).await {
                break socket;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    });
    again.await.expect("the place is free again");
}
