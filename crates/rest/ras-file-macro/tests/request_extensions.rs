//! Request extensions in `file_service!`: a provider that overrides
//! `authenticate_request` sees what a layer inserted, on `WITH_PERMISSIONS` and
//! `OPTIONAL_AUTH` endpoints.

use axum::Extension;
use axum::http::Extensions;
use ras_auth_core::{AuthError, AuthFuture, AuthProvider, AuthenticatedUser};
use ras_file_core::{DownloadResponse, FileRequestContext};
use ras_file_macro::file_service;
use std::collections::HashSet;

/// What a transport layer knows about the connection, such as a mutual-TLS peer.
#[derive(Clone)]
struct Peer(&'static str);

/// Accepts the token only on a request that carries a [`Peer`], and names the user after it.
#[derive(Clone)]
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
                Some(Peer(peer)) if token == "good" => Ok(AuthenticatedUser {
                    user_id: (*peer).to_string(),
                    permissions: HashSet::from(["admin".to_string()]),
                    tenant: None,
                    metadata: None,
                }),
                _ => Err(AuthError::InvalidToken),
            }
        })
    }
}

file_service!({
    service_name: ExtFiles,
    base_path: "/files",
    endpoints: [
        DOWNLOAD WITH_PERMISSIONS(["admin"]) guarded/{id: String},
        DOWNLOAD OPTIONAL_AUTH peek/{id: String},
    ]
});

struct ExtFilesImpl;

fn caller_name(ctx: &FileRequestContext<'_>) -> String {
    ctx.user
        .map(|user| user.user_id.clone())
        .unwrap_or_else(|| "anonymous".to_string())
}

#[async_trait::async_trait]
impl ExtFilesTrait for ExtFilesImpl {
    async fn guarded_by_id(
        &self,
        ctx: &FileRequestContext<'_>,
        _path: ExtFilesGuardedByIdPath,
    ) -> ras_file_core::FileResult<DownloadResponse> {
        Ok(DownloadResponse::bytes(caller_name(ctx)))
    }

    async fn peek_by_id(
        &self,
        ctx: &FileRequestContext<'_>,
        _path: ExtFilesPeekByIdPath,
    ) -> ras_file_core::FileResult<DownloadResponse> {
        Ok(DownloadResponse::bytes(caller_name(ctx)))
    }
}

fn server(peer: Option<&'static str>) -> axum_test::TestServer {
    let mut router = ExtFilesBuilder::<ExtFilesImpl, PeerBound>::new(ExtFilesImpl)
        .auth_provider(PeerBound)
        .build();
    if let Some(peer) = peer {
        router = router.layer(Extension(Peer(peer)));
    }
    axum_test::TestServer::builder()
        .mock_transport()
        .build(router)
        .unwrap()
}

#[tokio::test]
async fn provider_sees_extensions_set_by_a_layer() {
    let server = server(Some("gateway"));

    let response = server
        .get("/files/guarded/a")
        .add_header("authorization", "Bearer good")
        .await;
    response.assert_status_ok();
    assert_eq!(response.text(), "gateway");

    let response = server
        .get("/files/peek/a")
        .add_header("authorization", "Bearer good")
        .await;
    assert_eq!(response.text(), "gateway");
}

#[tokio::test]
async fn provider_rejects_when_no_layer_set_the_extension() {
    let server = server(None);

    let response = server
        .get("/files/guarded/a")
        .add_header("authorization", "Bearer good")
        .expect_failure()
        .await;
    assert_eq!(response.status_code().as_u16(), 401);

    let response = server
        .get("/files/peek/a")
        .add_header("authorization", "Bearer good")
        .await;
    assert_eq!(response.text(), "anonymous");
}
