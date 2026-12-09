//! OpenID Connect sign-in for Rust API Stack services.
//!
//! [`OidcProvider`] runs the authorization code flow with PKCE against any provider
//! that publishes a discovery document: Google, Microsoft Entra, Keycloak, Dex and the
//! like. The endpoints and signing keys come from discovery, and the `id_token`
//! signature is verified through the provider's JWKS.
//!
//! ```no_run
//! # async fn run(http: std::sync::Arc<dyn ras_identity_oidc::HttpClient>) -> Result<(), ras_identity_oidc::OidcError> {
//! use ras_identity_oidc::{
//!     InMemoryStateStore, LoginCallback, LoginRequest, OidcProvider, OidcProviderConfig,
//! };
//! use std::sync::Arc;
//!
//! let oidc = OidcProvider::new(http, Arc::new(InMemoryStateStore::new()));
//! oidc.add_provider(
//!     OidcProviderConfig::new(
//!         "google",
//!         "https://accounts.google.com",
//!         "my-client-id",
//!         "https://app.example.com/auth/callback",
//!     )
//!     .with_client_secret("my-client-secret"),
//! )?;
//!
//! // Send the browser to `redirect.url`, with `redirect.binding` in a cookie.
//! let redirect = oidc.start_login("google", LoginRequest::new()).await?;
//!
//! // On the callback, pass the query parameters and the cookie back in.
//! # let (state, code, cookie) = (String::new(), String::new(), String::new());
//! let login = oidc
//!     .complete_login("google", LoginCallback::new(state, code).with_binding(cookie))
//!     .await?;
//! println!("{} at {}", login.subject, login.issuer);
//! # Ok(())
//! # }
//! ```
//!
//! The result of a login is the pair of [`OidcLogin::issuer`] and
//! [`OidcLogin::subject`], with the verified claims. [`OidcProvider`] also implements
//! `ras_identity_core::IdentityProvider` under the ID `"oidc"`, so
//! `ras-identity-session` can issue a session from a callback.
//!
//! No HTTP client is built in. Every request goes through the [`HttpClient`] you pass
//! to [`OidcProvider::new`], and pending logins live in an [`OidcStateStore`].
//!
//! # Cargo features
//!
//! - `rust-crypto` (default): signature verification from the RustCrypto crates.
//! - `aws-lc-rs`: signature verification from aws-lc-rs. It wins when both are enabled.
//! - `reqwest`: `ReqwestHttpClient`, with rustls and the ring crypto provider.
//! - `reqwest-no-provider`: the same client without a crypto provider compiled in.
//!
//! See the
//! [README](https://github.com/JedimEmO/rust-api-stack/blob/master/crates/identity/ras-identity-oidc/README.md)
//! for the full list of checks.

mod config;
mod discovery;
mod error;
mod id_token;
mod provider;
mod state;

pub use config::{ClientAuthMethod, OidcProviderConfig, OidcSettings};
pub use discovery::{ProviderMetadata, discovery_url};
pub use error::{IdTokenError, OidcError, OidcResult};
pub use id_token::IdTokenClaims;
pub use provider::{
    LoginBinding, LoginCallback, LoginRedirect, LoginRequest, OidcAuthPayload, OidcLogin,
    OidcProvider, TokenSet,
};
pub use state::{InMemoryStateStore, OidcStateStore, PendingLogin};

#[cfg(feature = "reqwest-no-provider")]
pub use ras_jwt_core::http::ReqwestHttpClient;
pub use ras_jwt_core::{
    HttpClient, HttpClientError, HttpLimits, JwtError, RemoteJwksConfig, SignatureAlgorithm,
};
// Re-exported for convenience, as `ras-identity-oauth2` does.
pub use ras_identity_core::{IdentityProvider, VerifiedIdentity};
