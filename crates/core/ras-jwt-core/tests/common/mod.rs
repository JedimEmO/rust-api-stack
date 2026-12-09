//! Fixtures shared by the integration tests.
#![allow(dead_code)]

use async_trait::async_trait;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ras_jwt_core::{HttpClient, HttpClientError, JwkSet, SignatureAlgorithm, SigningKey};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

pub const ISSUER: &str = "https://auth.example.test";
pub const AUDIENCE: &str = "orders";

pub const ED_A: &[u8] = include_bytes!("../keys/ed25519-a.pem");
pub const ED_B: &[u8] = include_bytes!("../keys/ed25519-b.pem");
pub const ED_C: &[u8] = include_bytes!("../keys/ed25519-c.pem");
pub const ED_A_PUBLIC: &[u8] = include_bytes!("../keys/ed25519-a.pub.pem");
pub const P256_A: &[u8] = include_bytes!("../keys/p256-a.pem");
pub const P256_A_PUBLIC: &[u8] = include_bytes!("../keys/p256-a.pub.pem");
pub const P256_B: &[u8] = include_bytes!("../keys/p256-b.pem");
pub const P384_A: &[u8] = include_bytes!("../keys/p384-a.pem");
pub const RSA_A: &[u8] = include_bytes!("../keys/rsa-a.pem");
pub const RSA_A_PUBLIC: &[u8] = include_bytes!("../keys/rsa-a.pub.pem");
pub const RSA_WEAK: &[u8] = include_bytes!("../keys/rsa-weak.pem");

pub fn ed(kid: &str, pem: &[u8]) -> SigningKey {
    SigningKey::from_pem(kid, SignatureAlgorithm::EdDsa, pem).expect("Ed25519 test key")
}

pub fn es256(kid: &str, pem: &[u8]) -> SigningKey {
    SigningKey::from_pem(kid, SignatureAlgorithm::Es256, pem).expect("P-256 test key")
}

pub fn now() -> i64 {
    ras_jwt_core::unix_now()
}

/// Claims that pass `Validation::new(ISSUER, AUDIENCE)`.
pub fn claims() -> serde_json::Value {
    serde_json::json!({
        "iss": ISSUER,
        "aud": AUDIENCE,
        "sub": "alice",
        "iat": now(),
        "exp": now() + 300,
    })
}

pub fn b64(bytes: impl AsRef<[u8]>) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

/// A compact JWS from arbitrary parts, for tokens no honest signer would produce.
pub fn forge(header: &serde_json::Value, claims: &serde_json::Value, signature: &[u8]) -> String {
    format!(
        "{}.{}.{}",
        b64(header.to_string()),
        b64(claims.to_string()),
        b64(signature)
    )
}

/// An issuer's JWKS endpoint that counts how often it is fetched.
pub struct MockJwksEndpoint {
    fetches: AtomicUsize,
    document: Mutex<Vec<u8>>,
    status: Mutex<u16>,
    delay: Mutex<Duration>,
}

impl MockJwksEndpoint {
    pub fn new(jwks: &JwkSet) -> Self {
        Self {
            fetches: AtomicUsize::new(0),
            document: Mutex::new(serde_json::to_vec(jwks).unwrap()),
            status: Mutex::new(200),
            delay: Mutex::new(Duration::ZERO),
        }
    }

    pub fn fetches(&self) -> usize {
        self.fetches.load(Ordering::SeqCst)
    }

    pub fn publish(&self, jwks: &JwkSet) {
        *self.document.lock().unwrap() = serde_json::to_vec(jwks).unwrap();
    }

    pub fn set_body(&self, body: Vec<u8>) {
        *self.document.lock().unwrap() = body;
    }

    pub fn set_status(&self, status: u16) {
        *self.status.lock().unwrap() = status;
    }

    pub fn set_delay(&self, delay: Duration) {
        *self.delay.lock().unwrap() = delay;
    }
}

#[async_trait]
impl HttpClient for MockJwksEndpoint {
    async fn execute(
        &self,
        _request: http::Request<Vec<u8>>,
    ) -> Result<http::Response<Vec<u8>>, HttpClientError> {
        self.fetches.fetch_add(1, Ordering::SeqCst);
        let delay = *self.delay.lock().unwrap();
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        let status = *self.status.lock().unwrap();
        let body = self.document.lock().unwrap().clone();
        Ok(http::Response::builder().status(status).body(body).unwrap())
    }
}
