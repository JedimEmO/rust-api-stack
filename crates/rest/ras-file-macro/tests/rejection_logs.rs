//! What a file service logs about the requests it does not serve, and what the client sees.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use ras_auth_core::{AuthError, AuthFuture, AuthProvider, AuthenticatedUser};
use ras_file_core::{DownloadResponse, FileError, FileRequestContext, FileResult};
use ras_file_macro::file_service;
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

file_service!({
    service_name: Logged,
    base_path: "/f",
    endpoints: [
        DOWNLOAD WITH_PERMISSIONS([]) mine {},
        DOWNLOAD WITH_PERMISSIONS(["admin"]) admin {},
        DOWNLOAD OPTIONAL_AUTH open {},
        DOWNLOAD UNAUTHORIZED broken {},
        DOWNLOAD UNAUTHORIZED missing {},
        DOWNLOAD UNAUTHORIZED sniffable {},
    ]
});

struct Service;

type Ctx<'a> = FileRequestContext<'a>;

#[async_trait::async_trait]
impl LoggedTrait for Service {
    async fn mine(&self, _: &Ctx<'_>, _: LoggedMinePath) -> FileResult<DownloadResponse> {
        Ok(DownloadResponse::bytes("mine"))
    }
    async fn admin(&self, _: &Ctx<'_>, _: LoggedAdminPath) -> FileResult<DownloadResponse> {
        Ok(DownloadResponse::bytes("admin"))
    }
    async fn open(&self, ctx: &Ctx<'_>, _: LoggedOpenPath) -> FileResult<DownloadResponse> {
        assert!(ctx.user.is_none());
        Ok(DownloadResponse::bytes("open"))
    }
    async fn broken(&self, _: &Ctx<'_>, _: LoggedBrokenPath) -> FileResult<DownloadResponse> {
        Err(FileError::download_failed("DETAIL bucket\nunreachable"))
    }
    async fn missing(&self, _: &Ctx<'_>, _: LoggedMissingPath) -> FileResult<DownloadResponse> {
        Err(FileError::NotFound)
    }
    async fn sniffable(&self, _: &Ctx<'_>, _: LoggedSniffablePath) -> FileResult<DownloadResponse> {
        Ok(DownloadResponse::bytes("x").header(
            axum::http::header::X_CONTENT_TYPE_OPTIONS,
            axum::http::HeaderValue::from_static("custom"),
        ))
    }
}

async fn get(path: &str, token: &str) -> axum::response::Response {
    let request = Request::get(format!("/f/{path}"))
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    LoggedBuilder::new(Service)
        .auth_provider(Auth)
        .build()
        .oneshot(request)
        .await
        .unwrap()
}

#[tokio::test]
async fn rejections_and_hidden_failures_are_logged() {
    capture_log!(log);
    // The path, the token, the status, and what the log says, if anything.
    let cases = [
        ("mine", "good", 200, None),
        ("mine", "bad", 401, Some(("WARN", "InvalidToken"))),
        (
            "admin",
            "good",
            403,
            Some(("WARN", "InsufficientPermissions")),
        ),
        ("mine", "outage", 503, Some(("ERROR", "DETAIL store down"))),
        // A public endpoint still serves the request, as an anonymous one.
        ("open", "outage", 200, Some(("ERROR", "DETAIL store down"))),
        ("open", "bad", 200, None),
        (
            "broken",
            "",
            500,
            Some(("ERROR", "DETAIL bucket?unreachable")),
        ),
        ("missing", "", 404, None),
    ];
    for (path, token, status, logged) in cases {
        let context = format!("{path} with {token:?}");
        let response = get(path, token).await;
        assert_eq!(response.status().as_u16(), status, "{context}");
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let body = String::from_utf8_lossy(&body);
        assert!(!body.contains("DETAIL"), "{context}: {body}");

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

#[tokio::test]
async fn a_browser_may_not_guess_the_type_of_a_download() {
    let header = |response: axum::response::Response| {
        assert_eq!(response.status(), StatusCode::OK);
        response.headers()["x-content-type-options"].clone()
    };
    assert_eq!(header(get("mine", "good").await), "nosniff");
    assert_eq!(header(get("sniffable", "").await), "custom");
}
