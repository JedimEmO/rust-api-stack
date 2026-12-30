//! JWT sessions for Rust API Stack services.
//!
//! [`SessionService`] routes a login payload to a registered
//! `ras_identity_core::IdentityProvider`, collects permissions from an optional
//! `UserPermissions` source, and returns a signed JWT. [`JwtAuthProvider`] implements
//! `ras_auth_core::AuthProvider` on top of [`SessionService::verify_session`], so the
//! generated services accept those tokens.
//!
//! The user ID in a session is `"<provider_id>:<subject>"`, such as `local:alice`, because a
//! subject is only unique within its provider. It is the JWT `sub` claim and
//! `AuthenticatedUser::user_id`; [`user_id`] builds it from a verified identity.
//!
//! Tokens are signed in one of two ways. [`SessionService::new`] signs with HMAC and a
//! shared secret: [`SessionConfig::new`] takes the secret, issuer and audience, and rejects
//! short or placeholder secrets. [`SessionService::with_key_ring`] signs with an Ed25519,
//! ECDSA or RSA key from a [`KeyRing`], and other services verify through the published JWKS with a
//! [`SessionValidator`], without holding anything that could sign.
//!
//! By default sessions last 24 hours and are recorded in a [`SessionStore`], so
//! [`SessionService::end_session`] revokes a token at once. The built-in
//! [`InMemorySessionStore`] is per process: a restart ends every session, and another instance
//! refuses the tokens of this one. Several instances share a store of your own. Permissions are
//! copied into the token at login and are not reloaded on verify.
//! [`SessionService::renew_session`] returns a new token with the current ones.
//!
//! [`SessionService::switch_tenant`] exchanges a session for one that is limited to a tenant, with
//! the permissions a `ras_identity_core::TenantPermissions` source gives the user there.
//!
//! # Cargo features
//!
//! - `rust-crypto` (default): asymmetric signatures from the RustCrypto crates.
//! - `aws-lc-rs`: asymmetric signatures from aws-lc-rs. It wins when both are enabled.
//! - `axum`: [`jwks_router`], a route that serves the key ring's JWKS document.
//! - `reqwest`, `reqwest-no-provider`: `ReqwestHttpClient`, for a [`RemoteJwks`].
//! - `testing`: `session_store_contract`, a test for your own [`SessionStore`].
//!
//! HMAC signing needs none of them. See the
//! [README](https://github.com/JedimEmO/rust-api-stack/blob/master/crates/identity/ras-identity-session/README.md)
//! for configuration, verification order, key rotation and revocation.
mod auth;
mod claims;
mod config;
mod jwt;
mod session;
mod store;
#[cfg(any(test, feature = "testing"))]
mod testing;
mod validator;

pub use auth::JwtAuthProvider;
pub use claims::{JwtClaims, TenantClaim};
pub use config::SessionConfig;
pub use jwt::JwtAlgorithm;
use ras_auth_core::AuthError;
use ras_identity_core::{IdentityError, VerifiedIdentity};
#[cfg(feature = "reqwest-no-provider")]
pub use ras_jwt_core::http::ReqwestHttpClient;
pub use ras_jwt_core::{
    CryptoBackend, HttpClient, HttpClientError, HttpLimits, Jwk, JwkSet, JwtError, JwtValidator,
    KeyRing, KeySet, KeySource, RemoteJwks, RemoteJwksConfig, SignatureAlgorithm, SigningKey,
    Validation, VerificationKey, crypto_backend,
};
#[cfg(feature = "axum")]
pub use ras_jwt_core::{JWKS_PATH, jwks_router};
pub use session::SessionService;
pub use store::{ActiveSession, InMemorySessionStore, SessionStore};
#[cfg(any(test, feature = "testing"))]
pub use testing::session_store_contract;
use thiserror::Error;
pub use validator::{JwksAuthProvider, SessionValidator};

/// Clock-skew leeway applied to the `iat` and `nbf` claims: a token whose
/// `iat`/`nbf` lies further than this in the future is rejected.
pub const CLOCK_SKEW_LEEWAY_SECS: i64 = 60;

/// The user ID a session gives a verified identity: `"<provider_id>:<subject>"`.
///
/// Subjects are only unique within one identity provider, so the provider ID is
/// part of the user ID. Alice at the `local` provider is `local:alice`, and the
/// Google account `1234` behind `ras-identity-oauth2` is `oauth2:google:1234`.
/// [`SessionService`] writes this value to the JWT `sub` claim, and
/// [`JwtAuthProvider`] passes it on as `AuthenticatedUser::user_id`.
///
/// Registered provider IDs cannot contain `:`, so the text before the first `:`
/// always names the provider that verified the login, and two providers never
/// produce the same user ID.
pub fn user_id(identity: &VerifiedIdentity) -> String {
    format!("{}:{}", identity.provider_id, identity.subject)
}

/// Default cap on concurrently recorded sessions per user.
pub const DEFAULT_MAX_SESSIONS_PER_USER: usize = 32;

#[derive(Debug, Error)]
pub enum SessionError {
    #[error("JWT error: {0}")]
    JwtError(String),

    #[error("JWT token expired")]
    TokenExpired,

    #[error("Identity error: {0}")]
    IdentityError(#[from] IdentityError),

    #[error("Session not found")]
    SessionNotFound,

    #[error("Invalid session")]
    InvalidSession,

    /// The user asked for a tenant they are not a member of, or that does not exist.
    #[error("Not a member of the tenant")]
    NotATenantMember,

    #[error("Invalid session configuration: {0}")]
    InvalidConfig(String),

    /// The session store or the verification keys could not be reached, so nothing is known about
    /// the session. The auth providers answer 503 to it, and not 401.
    #[error("Sessions are unavailable: {0}")]
    Unavailable(String),
}

impl SessionError {
    /// Wraps a failure of a [`SessionStore`]. The text goes to the log only.
    pub fn unavailable(cause: impl std::fmt::Display) -> Self {
        Self::Unavailable(cause.to_string())
    }

    /// Whether the question could not be answered, as when a database or an identity provider is
    /// down. A sign-in endpoint answers 503 then, and 401 to every other error.
    pub fn is_outage(&self) -> bool {
        matches!(
            self,
            Self::Unavailable(_) | Self::IdentityError(IdentityError::ProviderError(_))
        )
    }
}

impl From<SessionError> for AuthError {
    /// The answer of an auth provider. The reason for a refusal is not passed on.
    fn from(error: SessionError) -> Self {
        match error {
            SessionError::TokenExpired => Self::TokenExpired,
            SessionError::Unavailable(cause) => Self::Internal(cause),
            _ => Self::InvalidToken,
        }
    }
}

/// Maps a refusal from the asymmetric path to the session error type.
pub(crate) fn jwt_error(error: JwtError) -> SessionError {
    match error {
        JwtError::Expired => SessionError::TokenExpired,
        JwtError::KeysUnavailable(_) => SessionError::unavailable(error),
        other => SessionError::JwtError(other.to_string()),
    }
}
