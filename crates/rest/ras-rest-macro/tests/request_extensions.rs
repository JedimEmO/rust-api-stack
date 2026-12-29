//! Request extensions in `rest_service!`:
//!
//! * A provider that only implements `authenticate` works as before, with or without a
//!   layer that sets extensions.
//! * A provider that overrides `authenticate_request` sees what a layer inserted, on
//!   `WITH_PERMISSIONS` and `OPTIONAL_AUTH` endpoints and on the gated docs routes.
//! * A handler declared with `extensions: true` receives the extensions.

use axum::Extension;
use axum::http::Extensions;
use axum_test::TestServer;
use ras_auth_core::{AuthError, AuthFuture, AuthProvider, AuthenticatedUser, Caller};
use ras_rest_core::{RestResponse, RestResult};
use ras_rest_macro::rest_service;
use serde_json::{Value, json};
use std::collections::HashSet;

/// What a transport layer knows about the connection, such as a mutual-TLS peer.
#[derive(Clone)]
struct Peer(&'static str);

fn user(user_id: &str) -> AuthenticatedUser {
    AuthenticatedUser {
        user_id: user_id.to_string(),
        permissions: HashSet::from(["admin".to_string()]),
        tenant: None,
        metadata: None,
    }
}

/// Implements `authenticate` only.
struct TokenOnly;

impl AuthProvider for TokenOnly {
    fn authenticate(&self, token: String) -> AuthFuture<'_> {
        Box::pin(async move {
            if token == "good" {
                Ok(user("token-user"))
            } else {
                Err(AuthError::InvalidToken)
            }
        })
    }
}

/// Accepts the token only on a request that carries a [`Peer`], and names the user after it.
struct PeerBound;

impl AuthProvider for PeerBound {
    fn authenticate(&self, _token: String) -> AuthFuture<'_> {
        Box::pin(async { Err(AuthError::InvalidToken) })
    }

    fn authenticate_request<'a>(
        &'a self,
        token: String,
        extensions: &'a Extensions,
    ) -> AuthFuture<'a> {
        Box::pin(async move {
            match extensions.get::<Peer>() {
                Some(Peer(peer)) if token == "good" => Ok(user(peer)),
                _ => Err(AuthError::InvalidToken),
            }
        })
    }
}

rest_service!({
    service_name: ExtService,
    base_path: "/ext",
    openapi: true,
    serve_docs: true,
    docs_path: "/docs",
    docs_require_auth: true,
    endpoints: [
        GET WITH_PERMISSIONS(["admin"]) whoami() -> Value,
        POST WITH_PERMISSIONS(["admin"]) echo(Value) -> Value,
        GET OPTIONAL_AUTH maybe() -> Value,
        GET UNAUTHORIZED peer() -> Value { extensions: true },
        GET WITH_PERMISSIONS(["admin"]) both/{id: u32}() -> Value { headers: true, extensions: true },
    ]
});

struct ExtImpl;

#[async_trait::async_trait]
impl ExtServiceTrait for ExtImpl {
    async fn get_whoami(&self, user: &AuthenticatedUser) -> RestResult<Value> {
        Ok(RestResponse::ok(json!({ "user": user.user_id })))
    }

    async fn post_echo(&self, user: &AuthenticatedUser, request: Value) -> RestResult<Value> {
        Ok(RestResponse::ok(
            json!({ "user": user.user_id, "body": request }),
        ))
    }

    async fn get_maybe(&self, caller: Caller) -> RestResult<Value> {
        Ok(RestResponse::ok(
            json!({ "user": caller.authenticated().map(|user| user.user_id.clone()) }),
        ))
    }

    async fn get_peer(&self, extensions: Extensions) -> RestResult<Value> {
        Ok(RestResponse::ok(
            json!({ "peer": extensions.get::<Peer>().map(|peer| peer.0) }),
        ))
    }

    async fn get_both_by_id(
        &self,
        user: &AuthenticatedUser,
        headers: axum::http::HeaderMap,
        extensions: Extensions,
        id: u32,
    ) -> RestResult<Value> {
        Ok(RestResponse::ok(json!({
            "user": user.user_id,
            "device": headers.get("x-device-id").and_then(|value| value.to_str().ok()),
            "peer": extensions.get::<Peer>().map(|peer| peer.0),
            "id": id,
        })))
    }
}

fn server<P: AuthProvider>(provider: P, peer: Option<&'static str>) -> TestServer {
    let mut app = ExtServiceBuilder::new(ExtImpl)
        .auth_provider(provider)
        .build();
    if let Some(peer) = peer {
        app = app.layer(Extension(Peer(peer)));
    }
    TestServer::builder().mock_transport().build(app).unwrap()
}

#[tokio::test]
async fn provider_without_the_override_is_unaffected() {
    for peer in [None, Some("gateway")] {
        let server = server(TokenOnly, peer);

        let response = server
            .get("/ext/whoami")
            .add_header("authorization", "Bearer good")
            .await;
        assert_eq!(response.status_code().as_u16(), 200);
        assert_eq!(response.json::<Value>()["user"], "token-user");

        let response = server
            .get("/ext/whoami")
            .add_header("authorization", "Bearer bad")
            .await;
        assert_eq!(response.status_code().as_u16(), 401);

        let response = server
            .get("/ext/maybe")
            .add_header("authorization", "Bearer good")
            .await;
        assert_eq!(response.json::<Value>()["user"], "token-user");
    }
}

#[tokio::test]
async fn provider_sees_extensions_set_by_a_layer() {
    let server = server(PeerBound, Some("gateway"));

    let response = server
        .get("/ext/whoami")
        .add_header("authorization", "Bearer good")
        .await;
    assert_eq!(response.status_code().as_u16(), 200);
    assert_eq!(response.json::<Value>()["user"], "gateway");

    // With a body: the extensions are read before the request is consumed.
    let response = server
        .post("/ext/echo")
        .add_header("authorization", "Bearer good")
        .json(&json!({ "n": 1 }))
        .await;
    assert_eq!(response.status_code().as_u16(), 200);
    assert_eq!(
        response.json::<Value>(),
        json!({ "user": "gateway", "body": { "n": 1 } })
    );

    let response = server
        .get("/ext/maybe")
        .add_header("authorization", "Bearer good")
        .await;
    assert_eq!(response.json::<Value>()["user"], "gateway");

    // The gated docs routes authenticate through the same method.
    let response = server
        .get("/ext/docs/openapi.json")
        .add_header("authorization", "Bearer good")
        .await;
    assert_eq!(response.status_code().as_u16(), 200);
}

#[tokio::test]
async fn provider_rejects_when_no_layer_set_the_extension() {
    let server = server(PeerBound, None);

    let response = server
        .get("/ext/whoami")
        .add_header("authorization", "Bearer good")
        .await;
    assert_eq!(response.status_code().as_u16(), 401);

    let response = server
        .get("/ext/maybe")
        .add_header("authorization", "Bearer good")
        .await;
    assert_eq!(response.status_code().as_u16(), 200);
    assert_eq!(response.json::<Value>()["user"], Value::Null);

    let response = server
        .get("/ext/docs/openapi.json")
        .add_header("authorization", "Bearer good")
        .await;
    assert_eq!(response.status_code().as_u16(), 401);
}

#[tokio::test]
async fn handler_receives_opt_in_extensions() {
    let with_peer = server(PeerBound, Some("gateway"));

    let response = with_peer.get("/ext/peer").await;
    assert_eq!(response.json::<Value>()["peer"], "gateway");

    let response = with_peer
        .get("/ext/both/7")
        .add_header("authorization", "Bearer good")
        .add_header("x-device-id", "chassis-42")
        .await;
    assert_eq!(response.status_code().as_u16(), 200);
    assert_eq!(
        response.json::<Value>(),
        json!({ "user": "gateway", "device": "chassis-42", "peer": "gateway", "id": 7 })
    );

    let response = server(PeerBound, None).get("/ext/peer").await;
    assert_eq!(response.json::<Value>()["peer"], Value::Null);
}
