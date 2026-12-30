use ras_identity_core::IdentityError;
use ras_jwt_core::JwtError;
use thiserror::Error;

/// Result type of this crate.
pub type OidcResult<T> = Result<T, OidcError>;

/// Why a login could not be started or completed.
///
/// The `Display` text never contains a token, an authorization code, a client secret
/// or a response body from the provider, so it is safe to log and to show.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum OidcError {
    /// A provider configuration is invalid.
    #[error("invalid OpenID Connect configuration: {0}")]
    Config(String),

    /// No provider is registered under this ID.
    #[error("OpenID Connect provider is not configured: {0}")]
    UnknownProvider(String),

    /// The discovery document could not be fetched, or it is not acceptable.
    #[error("OpenID Connect discovery failed: {0}")]
    Discovery(String),

    /// The `state` is unknown, has expired, or was used before.
    #[error("login state not found or expired")]
    StateNotFound,

    /// The callback does not belong to the login it claims: another provider or
    /// issuer, a missing or wrong binding, or a wrong `iss` response parameter.
    #[error("login state does not match the callback")]
    InvalidState,

    /// The provider redirected back with an `error` parameter, for instance because
    /// the user declined. Only the error code is carried.
    #[error("provider denied the authorization request: {error}")]
    ProviderDenied {
        /// The OAuth 2.0 error code, such as `access_denied`.
        error: String,
    },

    /// The callback carried neither a `code` nor an `error`.
    #[error("invalid callback: neither code nor error")]
    InvalidCallback,

    /// The token endpoint refused the code, or its answer was unusable.
    #[error("token exchange failed: {0}")]
    TokenExchange(String),

    /// The token response held no `id_token`.
    #[error("token response has no id_token")]
    MissingIdToken,

    /// The `id_token` was refused.
    #[error("invalid id_token: {0}")]
    InvalidIdToken(#[from] IdTokenError),

    /// The state store failed.
    #[error("login state store failed: {0}")]
    StateStore(String),
}

impl From<OidcError> for IdentityError {
    /// A callback that is stale, forged or denied is a refused login. Everything else means that
    /// the login could not be checked.
    fn from(error: OidcError) -> Self {
        match error {
            OidcError::StateNotFound
            | OidcError::InvalidState
            | OidcError::ProviderDenied { .. }
            | OidcError::InvalidCallback => {
                tracing::info!(%error, "login refused");
                Self::InvalidCredentials
            }
            _ => Self::ProviderError(error.to_string()),
        }
    }
}

/// Why an `id_token` was refused.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum IdTokenError {
    /// The token is malformed, signed by an unknown key, signed with an algorithm
    /// that is not accepted, or its signature does not verify.
    #[error("{0}")]
    Signature(#[from] JwtError),

    /// `iss` is not the configured issuer.
    #[error("issuer mismatch")]
    Issuer,

    /// `aud` does not contain the client ID.
    #[error("audience does not include this client")]
    Audience,

    /// `azp` is absent from a token with several audiences, or names another client.
    #[error("authorized party is not this client")]
    AuthorizedParty,

    /// `exp` has passed.
    #[error("token has expired")]
    Expired,

    /// `iat` lies in the future.
    #[error("token was issued in the future")]
    IssuedInFuture,

    /// `nonce` is absent, or is not the one sent in the authorization request.
    #[error("nonce mismatch")]
    Nonce,

    /// `sub` is absent, empty or longer than 255 characters.
    #[error("missing or invalid subject")]
    Subject,

    /// `at_hash` does not match the access token.
    #[error("access token hash mismatch")]
    AccessTokenHash,

    /// A required claim is absent.
    #[error("missing claim `{0}`")]
    MissingClaim(&'static str),
}
