use thiserror::Error;

/// Why a token was refused, or why a key could not be used.
///
/// The `Display` text never contains token or key material, so it is safe to log.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum JwtError {
    /// The token is not a compact JWS with a readable header.
    #[error("malformed token: {0}")]
    Malformed(&'static str),

    /// The header names `none`, an HMAC algorithm, an unknown algorithm, or an algorithm
    /// outside the validator's allow-list.
    #[error("token algorithm is not accepted")]
    UnsupportedAlgorithm,

    /// The header names another algorithm than the one pinned to the key.
    #[error("token algorithm does not match the key's algorithm")]
    AlgorithmMismatch,

    /// The token has no `kid` header and the validator requires one.
    #[error("token has no key ID")]
    MissingKeyId,

    /// No published key has the token's `kid`.
    #[error("token is signed by an unknown key")]
    UnknownKey,

    /// The signature does not verify under the key.
    #[error("invalid token signature")]
    InvalidSignature,

    /// `exp` has passed.
    #[error("token has expired")]
    Expired,

    /// `nbf` or `iat` lies in the future.
    #[error("token is not valid yet")]
    NotYetValid,

    /// `iss` is not the expected issuer.
    #[error("token issuer is not accepted")]
    InvalidIssuer,

    /// `aud` does not name the expected audience.
    #[error("token audience is not accepted")]
    InvalidAudience,

    /// A required claim is absent.
    #[error("token is missing the `{0}` claim")]
    MissingClaim(&'static str),

    /// The claims are not a JSON object of the expected shape.
    #[error("invalid token claims: {0}")]
    InvalidClaims(String),

    /// A key is unusable: wrong type for its algorithm, too short, or not parseable.
    #[error("invalid key: {0}")]
    InvalidKey(String),

    /// Neither the `rust-crypto` nor the `aws-lc-rs` feature is enabled.
    #[error("no crypto backend: enable the `rust-crypto` or the `aws-lc-rs` feature")]
    NoCryptoBackend,

    /// The key set could not be fetched, and no earlier copy is held.
    #[error("verification keys are unavailable: {0}")]
    KeysUnavailable(String),

    /// Signing failed.
    #[error("signing failed: {0}")]
    Signing(String),
}
