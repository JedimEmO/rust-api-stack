//! The JWKS route, served through axum.

mod common;

use axum_test::TestServer;
use common::*;
use ras_jwt_core::{JWKS_PATH, JwkSet, KeyRing, KeySet, SignatureAlgorithm, jwks_router};
use std::sync::Arc;

#[tokio::test]
async fn the_route_serves_the_published_keys_and_follows_a_rotation() {
    let ring = Arc::new(KeyRing::new(ed("a", ED_A)));
    let server =
        TestServer::new(axum::Router::new().merge(jwks_router::<()>(ring.clone()))).unwrap();

    let response = server.get(JWKS_PATH).await;
    response.assert_status_ok();
    assert_eq!(response.header("content-type"), "application/jwk-set+json");
    assert_eq!(response.header("cache-control"), "public, max-age=300");
    let document: JwkSet = response.json();
    assert_eq!(document.keys.len(), 1);
    assert_eq!(document.keys[0].alg.as_deref(), Some("EdDSA"));

    // A validator built from the served document accepts the issuer's tokens.
    let keys = KeySet::from_jwks_json(response.as_bytes()).unwrap();
    let token = ring.sign(&claims()).unwrap();
    assert!(keys.verify(&token, &[SignatureAlgorithm::EdDsa]).is_ok());

    ring.rotate(es256("b", P256_A));
    let document: JwkSet = server.get(JWKS_PATH).await.json();
    let kids: Vec<_> = document
        .keys
        .iter()
        .filter_map(|key| key.kid.clone())
        .collect();
    assert_eq!(kids, ["a", "b"]);
    let text = serde_json::to_string(&document).unwrap();
    assert!(!text.contains("\"d\""), "no private member is ever served");
}
