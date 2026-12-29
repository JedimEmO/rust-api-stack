//! What a JSON-RPC service logs about the calls that fail, and what the client sees.

use axum::body::Body;
use axum::http::Request;
use ras_jsonrpc_core::{
    AccessError, AuthError, AuthFuture, AuthProvider, AuthenticatedUser, Caller,
};
use ras_jsonrpc_macro::jsonrpc_service;
use serde_json::{Value, json};
use std::error::Error;
use std::io::Write;
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

/// Collects the log of the current thread.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Log {
    /// The log lines since the last call.
    fn take(&self) -> String {
        String::from_utf8(std::mem::take(&mut *self.0.lock().unwrap())).unwrap()
    }
}

macro_rules! capture_log {
    ($log:ident) => {
        let $log = Log::default();
        let writer = $log.clone();
        let _guard = tracing_subscriber::util::SubscriberInitExt::set_default(
            tracing_subscriber::fmt()
                .with_ansi(false)
                .with_writer(move || writer.clone()),
        );
    };
}

/// Knows one token, and can lose its session store.
#[derive(Clone)]
struct Auth;

impl AuthProvider for Auth {
    fn authenticate(&self, token: String) -> AuthFuture<'_> {
        Box::pin(async move {
            match token.as_str() {
                "good" => Ok(AuthenticatedUser::new("alice")),
                "outage" => Err(AuthError::Internal("DETAIL store down".into())),
                _ => Err(AuthError::InvalidToken),
            }
        })
    }
}

/// Refuses to be serialized.
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct Unencodable;

impl serde::Serialize for Unencodable {
    fn serialize<S: serde::Serializer>(&self, _: S) -> Result<S::Ok, S::Error> {
        Err(serde::ser::Error::custom("DETAIL unencodable"))
    }
}

jsonrpc_service!({
    service_name: Logged,
    openrpc: false,
    methods: [
        UNAUTHORIZED broken(()) -> (),
        UNAUTHORIZED undecided(()) -> (),
        UNAUTHORIZED hidden(()) -> (),
        UNAUTHORIZED public(()) -> (),
        UNAUTHORIZED unencodable(()) -> Unencodable,
        WITH_PERMISSIONS([]) mine(()) -> (),
        OPTIONAL_AUTH open(()) -> (),
    ]
});

type Failure = Box<dyn Error + Send + Sync>;

struct Service;

impl LoggedTrait for Service {
    async fn broken(&self, _: ()) -> Result<(), Failure> {
        Err("DETAIL connection\nrefused".into())
    }
    async fn undecided(&self, _: ()) -> Result<(), Failure> {
        Err(AccessError::internal("DETAIL no answer").into())
    }
    async fn hidden(&self, _: ()) -> Result<(), Failure> {
        Err(AccessError::NotFound.into())
    }
    async fn public(&self, _: ()) -> Result<(), Failure> {
        Err(ras_jsonrpc_types::PublicRpcError::new(1, "for the client").into())
    }
    async fn unencodable(&self, _: ()) -> Result<Unencodable, Failure> {
        Ok(Unencodable)
    }
    async fn mine(&self, _: &AuthenticatedUser, _: ()) -> Result<(), Failure> {
        Ok(())
    }
    async fn open(&self, caller: Caller, _: ()) -> Result<(), Failure> {
        assert!(!caller.is_authenticated());
        Ok(())
    }
}

/// The status and body of a call; without an `id` for a notification.
async fn call(method: &str, token: &str, id: Option<u32>) -> (u16, String) {
    let mut request = json!({ "jsonrpc": "2.0", "method": method, "params": null });
    if let Some(id) = id {
        request["id"] = json!(id);
    }
    let request = Request::post("/rpc")
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {token}"))
        .body(Body::from(request.to_string()))
        .unwrap();
    let response = LoggedBuilder::new(Service)
        .base_url("/rpc")
        .auth_provider(Auth)
        .build()
        .unwrap()
        .oneshot(request)
        .await
        .unwrap();
    let status = response.status().as_u16();
    let body = axum::body::to_bytes(response.into_body(), 4096)
        .await
        .unwrap();
    (status, String::from_utf8(body.to_vec()).unwrap())
}

#[tokio::test]
async fn hidden_failures_are_logged() {
    capture_log!(log);
    // The method, the token, the error code, and the detail that only the log has.
    let cases = [
        (
            "broken",
            "",
            Some(-32603),
            Some("DETAIL connection?refused"),
        ),
        ("undecided", "", Some(-32603), Some("DETAIL no answer")),
        ("unencodable", "", Some(-32603), Some("DETAIL unencodable")),
        ("mine", "outage", Some(-32006), Some("DETAIL store down")),
        // A public method still runs, for an anonymous caller.
        ("open", "outage", None, Some("DETAIL store down")),
        ("mine", "good", None, None),
        ("hidden", "", Some(-32005), None),
        ("public", "", Some(1), None),
    ];
    for (method, token, code, detail) in cases {
        let context = format!("{method} with {token:?}");
        let (_, body) = call(method, token, Some(1)).await;
        assert!(!body.contains("DETAIL"), "{context}: {body}");
        let body: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(body["error"]["code"].as_i64(), code, "{context}");

        let log = log.take();
        let errors: Vec<_> = log.lines().filter(|line| line.contains("ERROR")).collect();
        match detail {
            None => assert!(errors.is_empty(), "{context}: {log}"),
            Some(detail) => {
                assert_eq!(errors.len(), 1, "{context}: {log}");
                assert!(errors[0].contains(detail), "{context}: {log}");
            }
        }
    }
}

#[tokio::test]
async fn an_outage_is_not_a_bad_credential() {
    assert_eq!(call("mine", "bad", Some(1)).await.0, 401);
    assert_eq!(call("mine", "outage", Some(1)).await.0, 503);
    // A notification has no body to carry the code.
    assert_eq!(call("mine", "outage", None).await.0, 503);
}
