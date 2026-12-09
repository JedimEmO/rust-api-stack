use crate::KeyRing;
use axum::Router;
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::response::IntoResponse;
use axum::routing::get;
use std::sync::Arc;

/// The path [`jwks_router`] serves the JWKS document at.
pub const JWKS_PATH: &str = "/.well-known/jwks.json";

/// A router that serves the ring's published keys at [`JWKS_PATH`].
///
/// The document is built on every request, so a rotation is visible at once. The
/// response allows caches to keep it for five minutes; publish a key at least that
/// long, plus the validators' refresh interval, before signing with it.
///
/// Merge it into the service's router:
///
/// ```
/// # use ras_jwt_core::{KeyRing, jwks_router};
/// # use std::sync::Arc;
/// # fn mount(ring: Arc<KeyRing>) -> axum::Router {
/// axum::Router::new().merge(jwks_router(ring))
/// # }
/// ```
pub fn jwks_router<S>(ring: Arc<KeyRing>) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new().route(
        JWKS_PATH,
        get(move || {
            let ring = ring.clone();
            async move {
                let body = serde_json::to_vec(&ring.jwks()).unwrap_or_default();
                (
                    [
                        (CONTENT_TYPE, "application/jwk-set+json"),
                        (CACHE_CONTROL, "public, max-age=300"),
                    ],
                    body,
                )
                    .into_response()
            }
        }),
    )
}
