//! An auth provider that fails is not a bad credential.

use axum::body::Body;
use axum::http::Request;
use ras_auth_core::{AuthError, AuthFuture, AuthProvider, AuthenticatedUser, Caller};
use ras_rest_core::{RestResponse, RestResult};
use ras_rest_macro::rest_service;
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

rest_service!({
    service_name: Outage,
    base_path: "/r",
    openapi: false,
    endpoints: [
        GET WITH_PERMISSIONS([]) mine() -> String,
        GET OPTIONAL_AUTH open() -> String,
    ]
});

struct Service;

#[async_trait::async_trait]
impl OutageTrait for Service {
    async fn get_mine(&self, user: &AuthenticatedUser) -> RestResult<String> {
        Ok(RestResponse::ok(user.user_id.clone()))
    }
    async fn get_open(&self, caller: Caller) -> RestResult<String> {
        assert!(!caller.is_authenticated());
        Ok(RestResponse::ok("open".into()))
    }
}

#[tokio::test]
async fn an_outage_answers_503_and_is_logged() {
    capture_log!(log);
    let cases = [
        ("mine", "good", 200, None),
        ("mine", "bad", 401, Some(("WARN", "InvalidToken"))),
        ("mine", "outage", 503, Some(("ERROR", "DETAIL store down"))),
        ("open", "outage", 200, Some(("ERROR", "DETAIL store down"))),
    ];
    for (path, token, status, logged) in cases {
        let context = format!("{path} with {token:?}");
        let request = Request::get(format!("/r/{path}"))
            .header("authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap();
        let service = OutageBuilder::new(Service).auth_provider(Auth).build();
        let response = service.oneshot(request).await.unwrap();
        assert_eq!(response.status().as_u16(), status, "{context}");
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        assert!(
            !String::from_utf8_lossy(&body).contains("DETAIL"),
            "{context}"
        );

        let log = log.take();
        match logged {
            None => assert_eq!(log, "", "{context}"),
            Some((level, detail)) => {
                assert_eq!(log.lines().count(), 1, "{context}: {log}");
                assert!(
                    log.contains(level) && log.contains(detail),
                    "{context}: {log}"
                );
            }
        }
    }
}
