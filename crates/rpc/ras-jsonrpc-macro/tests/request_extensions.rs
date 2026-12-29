//! Request extensions in `jsonrpc_service!`:
//!
//! * A provider that only implements `authenticate` works as before, with or without a
//!   layer that sets extensions.
//! * A provider that overrides `authenticate_request` sees what a layer inserted, on
//!   `WITH_PERMISSIONS` and `OPTIONAL_AUTH` methods and on the gated explorer routes.

use axum::Extension;
use axum::http::Extensions;
use axum_test::TestServer;
use ras_jsonrpc_core::{AuthError, AuthFuture, AuthProvider, AuthenticatedUser, Caller};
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

ras_jsonrpc_macro::jsonrpc_service!({
    service_name: ExtRpc,
    openrpc: true,
    explorer: true,
    docs_require_auth: true,
    methods: [
        WITH_PERMISSIONS(["admin"]) whoami(()) -> Value,
        OPTIONAL_AUTH maybe(()) -> Value,
    ]
});

struct ExtRpcImpl;

impl ExtRpcTrait for ExtRpcImpl {
    async fn whoami(
        &self,
        user: &AuthenticatedUser,
        _request: (),
    ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        Ok(json!({ "user": user.user_id }))
    }

    async fn maybe(
        &self,
        caller: Caller,
        _request: (),
    ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        Ok(json!({ "user": caller.authenticated().map(|user| user.user_id.clone()) }))
    }
}

fn server<P: AuthProvider>(provider: P, peer: Option<&'static str>) -> TestServer {
    let mut app = ExtRpcBuilder::new(ExtRpcImpl)
        .auth_provider(provider)
        .build()
        .expect("router builds");
    if let Some(peer) = peer {
        app = app.layer(Extension(Peer(peer)));
    }
    TestServer::builder().mock_transport().build(app).unwrap()
}

async fn call(server: &TestServer, method: &str, token: &str) -> (u16, Value) {
    let response = server
        .post("/rpc")
        .add_header("authorization", format!("Bearer {token}"))
        .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": null }))
        .await;
    (response.status_code().as_u16(), response.json())
}

#[tokio::test]
async fn provider_without_the_override_is_unaffected() {
    for peer in [None, Some("shipping")] {
        let server = server(TokenOnly, peer);

        let (status, body) = call(&server, "whoami", "good").await;
        assert_eq!(status, 200);
        assert_eq!(body["result"]["user"], "token-user");

        let (status, body) = call(&server, "whoami", "bad").await;
        assert_eq!(status, 401);
        assert_eq!(body["error"]["code"], -32001);

        let (_, body) = call(&server, "maybe", "good").await;
        assert_eq!(body["result"]["user"], "token-user");
    }
}

#[tokio::test]
async fn provider_sees_extensions_set_by_a_layer() {
    let server = server(PeerBound, Some("shipping"));

    let (status, body) = call(&server, "whoami", "good").await;
    assert_eq!(status, 200);
    assert_eq!(body["result"]["user"], "shipping");

    let (_, body) = call(&server, "maybe", "good").await;
    assert_eq!(body["result"]["user"], "shipping");

    // The gated explorer routes authenticate through the same method.
    let response = server
        .get("/rpc/explorer/openrpc.json")
        .add_header("authorization", "Bearer good")
        .await;
    assert_eq!(response.status_code().as_u16(), 200);
}

#[tokio::test]
async fn provider_rejects_when_no_layer_set_the_extension() {
    let server = server(PeerBound, None);

    let (status, body) = call(&server, "whoami", "good").await;
    assert_eq!(status, 401);
    assert_eq!(body["error"]["code"], -32001);

    let (status, body) = call(&server, "maybe", "good").await;
    assert_eq!(status, 200);
    assert_eq!(body["result"]["user"], Value::Null);

    let response = server
        .get("/rpc/explorer/openrpc.json")
        .add_header("authorization", "Bearer good")
        .await;
    assert_eq!(response.status_code().as_u16(), 401);
}
