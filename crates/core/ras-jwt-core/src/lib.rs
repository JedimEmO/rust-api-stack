//! Asymmetric JWTs for Rust API Stack services: signing, JWKS publishing and validation.
//!
//! An issuer holds a [`KeyRing`]: one [`SigningKey`] that signs, and the public keys it
//! publishes as a JWKS document. Every other service holds a [`JwtValidator`] over a
//! [`KeySource`], typically a [`RemoteJwks`] that fetches that document. No validating
//! service ever holds a secret that could sign.
//!
//! ```
//! # #[tokio::main(flavor = "current_thread")]
//! # async fn main() -> Result<(), ras_jwt_core::JwtError> {
//! use ras_jwt_core::{JwtValidator, KeyRing, SignatureAlgorithm, SigningKey, Validation};
//! use std::sync::Arc;
//!
//! # let pem = include_bytes!("../tests/keys/ed25519-a.pem");
//! let key = SigningKey::from_pem("2026-12", SignatureAlgorithm::EdDsa, pem)?;
//! let ring = Arc::new(KeyRing::new(key));
//!
//! let exp = ras_jwt_core::unix_now() + 600;
//! let token = ring.sign(&serde_json::json!({
//!     "iss": "https://auth.example.com",
//!     "aud": "orders",
//!     "sub": "alice",
//!     "exp": exp,
//! }))?;
//!
//! let validator = JwtValidator::new(
//!     ring.clone(),
//!     Validation::new("https://auth.example.com", "orders"),
//! );
//! let claims: serde_json::Value = validator.validate(&token).await?;
//! assert_eq!(claims["sub"], "alice");
//! # Ok(())
//! # }
//! ```
//!
//! # The algorithm belongs to the key
//!
//! A [`VerificationKey`] verifies exactly one [`SignatureAlgorithm`], fixed when the key
//! is built. The `alg` header of a token is only ever compared with it, and a token that
//! names another algorithm is refused. [`SignatureAlgorithm`] has no HMAC variant and no
//! `none`, so a token "signed" with HMAC under a public key as the secret, the algorithm
//! confusion attack, is refused before any key is looked up.
//!
//! # Cargo features
//!
//! - `rust-crypto` (default): signatures from the RustCrypto crates.
//! - `aws-lc-rs`: signatures from aws-lc-rs. It wins when both backends are enabled.
//!   With neither, every key constructor fails with [`JwtError::NoCryptoBackend`].
//! - `axum`: [`jwks_router`], a route that serves a [`KeyRing`]'s JWKS document.
//! - `reqwest`: [`http::ReqwestHttpClient`], with rustls and the ring crypto provider.
//! - `reqwest-no-provider`: the same client without a crypto provider compiled in.
//!
//! Neither backend depends on `ring`. See the
//! [README](https://github.com/JedimEmO/rust-api-stack/blob/master/crates/core/ras-jwt-core/README.md)
//! for key rotation and the JWKS fetch limits.

mod algorithm;
mod backend;
mod error;
pub mod http;
mod key;
mod remote;
mod ring;
#[cfg(feature = "axum")]
mod route;
mod token;
mod validate;

pub use algorithm::SignatureAlgorithm;
pub use backend::{CryptoBackend, crypto_backend};
pub use error::JwtError;
pub use http::{HttpClient, HttpClientError, HttpLimits};
pub use key::{Jwk, JwkSet, KeySet, MAX_JWKS_KEYS, SigningKey, VerificationKey};
pub use remote::{RemoteJwks, RemoteJwksConfig};
pub use ring::KeyRing;
#[cfg(feature = "axum")]
pub use route::{JWKS_PATH, jwks_router};
pub use token::{
    MAX_TOKEN_BYTES, ParsedToken, RegisteredClaims, TokenHeader, VerifiedToken, parse_token,
};
pub use validate::{DEFAULT_LEEWAY_SECS, JwtValidator, KeySource, Validation, unix_now};
