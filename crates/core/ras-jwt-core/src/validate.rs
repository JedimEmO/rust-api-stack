use crate::key::{accepted_algorithm, verify_with_candidates};
use crate::token::{RegisteredClaims, VerifiedToken, parse_token};
use crate::{JwtError, KeySet, SignatureAlgorithm, VerificationKey};
use async_trait::async_trait;
use serde::de::DeserializeOwned;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

/// Default tolerance for clock differences between issuer and validator, in seconds.
pub const DEFAULT_LEEWAY_SECS: u64 = 60;

/// Where a validator gets its verification keys.
///
/// [`KeySet`] is a fixed set, [`crate::KeyRing`] the signer's own keys, and
/// [`crate::RemoteJwks`] a JWKS document fetched over HTTP.
#[async_trait]
pub trait KeySource: Send + Sync {
    /// The keys a token with this `kid` may have been signed by.
    ///
    /// With `Some(kid)`, returns the keys with that ID; an empty list means the key is
    /// unknown. With `None`, returns every key. Fails only when no key set is
    /// available at all.
    async fn keys_for(&self, kid: Option<&str>) -> Result<Vec<Arc<VerificationKey>>, JwtError>;
}

#[async_trait]
impl KeySource for KeySet {
    async fn keys_for(&self, kid: Option<&str>) -> Result<Vec<Arc<VerificationKey>>, JwtError> {
        Ok(self.candidates(kid))
    }
}

/// The claim rules a token must meet: issuer, audience and time.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Validation {
    /// The `iss` the token must carry.
    pub issuer: String,
    /// The audience that `aud` must name. A token for another service is refused.
    pub audience: String,
    /// Tolerance applied to `exp`, `nbf` and `iat`, in seconds.
    pub leeway_secs: u64,
    /// Algorithms a token may be signed with. A key pinned to an algorithm outside
    /// this list is never used.
    pub allowed_algorithms: Vec<SignatureAlgorithm>,
    /// Whether a token must carry a `kid` header.
    pub require_kid: bool,
}

impl Validation {
    /// Rules for tokens from `issuer` meant for `audience`.
    ///
    /// The defaults are a leeway of [`DEFAULT_LEEWAY_SECS`], a required `kid`, and
    /// the allow-list `EdDSA`, `ES256`, `ES384`, `RS256` and `PS256`.
    pub fn new(issuer: impl Into<String>, audience: impl Into<String>) -> Self {
        Self {
            issuer: issuer.into(),
            audience: audience.into(),
            leeway_secs: DEFAULT_LEEWAY_SECS,
            allowed_algorithms: vec![
                SignatureAlgorithm::EdDsa,
                SignatureAlgorithm::Es256,
                SignatureAlgorithm::Es384,
                SignatureAlgorithm::Rs256,
                SignatureAlgorithm::Ps256,
            ],
            require_kid: true,
        }
    }

    /// Sets the clock tolerance.
    pub fn with_leeway_secs(mut self, leeway_secs: u64) -> Self {
        self.leeway_secs = leeway_secs;
        self
    }

    /// Replaces the algorithm allow-list.
    pub fn with_algorithms(
        mut self,
        algorithms: impl IntoIterator<Item = SignatureAlgorithm>,
    ) -> Self {
        self.allowed_algorithms = algorithms.into_iter().collect();
        self
    }

    /// Accepts tokens without a `kid` header, when exactly one key has the token's
    /// algorithm. Some OpenID Connect providers with a single key omit the header.
    pub fn allow_missing_kid(mut self) -> Self {
        self.require_kid = false;
        self
    }

    /// Checks the registered claims at `now`, in Unix seconds.
    ///
    /// `exp` is required and must lie less than the leeway in the past. `nbf` and
    /// `iat`, when present, must not lie more than the leeway in the future. `iss` must
    /// equal the issuer, and `aud` must contain the audience.
    pub fn check(&self, claims: &RegisteredClaims, now: i64) -> Result<(), JwtError> {
        let leeway = i64::try_from(self.leeway_secs).unwrap_or(i64::MAX);
        let exp = claims.exp.ok_or(JwtError::MissingClaim("exp"))?;
        if now >= exp.saturating_add(leeway) {
            return Err(JwtError::Expired);
        }
        let latest_start = now.saturating_add(leeway);
        if claims.nbf.is_some_and(|nbf| nbf > latest_start)
            || claims.iat.is_some_and(|iat| iat > latest_start)
        {
            return Err(JwtError::NotYetValid);
        }
        match &claims.iss {
            None => return Err(JwtError::MissingClaim("iss")),
            Some(iss) if *iss != self.issuer => return Err(JwtError::InvalidIssuer),
            Some(_) => {}
        }
        if claims.aud.is_empty() {
            return Err(JwtError::MissingClaim("aud"));
        }
        if !claims.aud.contains(&self.audience) {
            return Err(JwtError::InvalidAudience);
        }
        Ok(())
    }
}

/// The current time in Unix seconds.
pub fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// Validates tokens against a [`KeySource`].
///
/// The steps run in this order, and the first failure is returned:
///
/// 1. The token parses ([`parse_token`]).
/// 2. Its `alg` is an asymmetric algorithm on the allow-list. `none` and the HMAC
///    algorithms stop here, before any key is looked up.
/// 3. It has a `kid`, unless [`Validation::allow_missing_kid`] was set.
/// 4. The key source knows the `kid`.
/// 5. The key's pinned algorithm equals the header's `alg`.
/// 6. The signature verifies.
/// 7. The registered claims pass [`Validation::check`].
#[derive(Clone)]
pub struct JwtValidator {
    keys: Arc<dyn KeySource>,
    validation: Validation,
}

impl JwtValidator {
    /// A validator that takes keys from `keys` and applies `validation`.
    pub fn new(keys: Arc<dyn KeySource>, validation: Validation) -> Self {
        Self { keys, validation }
    }

    /// The rules this validator applies.
    pub fn validation(&self) -> &Validation {
        &self.validation
    }

    /// Verifies the signature only, and returns the token with its claims unchecked.
    ///
    /// Use it when the claims need rules [`Validation`] does not have; an OpenID Connect
    /// `id_token` is one such case.
    pub async fn verify_signature(&self, token: &str) -> Result<VerifiedToken, JwtError> {
        let parsed = parse_token(token)?;
        let algorithm = accepted_algorithm(&parsed, &self.validation.allowed_algorithms)?;
        let kid = parsed.header.kid.as_deref();
        if kid.is_none() && self.validation.require_kid {
            return Err(JwtError::MissingKeyId);
        }
        let candidates = self.keys.keys_for(kid).await?;
        verify_with_candidates(&parsed, algorithm, &candidates)
    }

    /// Validates `token` and returns its claims as `C`.
    pub async fn validate<C: DeserializeOwned>(&self, token: &str) -> Result<C, JwtError> {
        let verified = self.verify_signature(token).await?;
        self.validation
            .check(&verified.registered_claims()?, unix_now())?;
        verified.claims()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SigningKey;
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};

    const ED_A: &[u8] = include_bytes!("../tests/keys/ed25519-a.pem");
    const ED_B: &[u8] = include_bytes!("../tests/keys/ed25519-b.pem");

    fn key(kid: &str, pem: &[u8]) -> SigningKey {
        SigningKey::from_pem(kid, SignatureAlgorithm::EdDsa, pem).unwrap()
    }

    /// A token with a valid signature under a header that has no `kid`.
    fn token_without_kid(key: &SigningKey) -> String {
        let header = serde_json::json!({"alg": "EdDSA", "typ": "JWT"});
        let claims =
            serde_json::json!({"iss": "issuer", "aud": "audience", "exp": unix_now() + 60});
        let signing_input = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(header.to_string()),
            URL_SAFE_NO_PAD.encode(claims.to_string())
        );
        let signature = key.sign_bytes(signing_input.as_bytes()).unwrap();
        format!("{signing_input}.{}", URL_SAFE_NO_PAD.encode(signature))
    }

    #[tokio::test]
    async fn a_token_without_kid_needs_the_opt_in_and_a_single_matching_key() {
        let signer = key("a", ED_A);
        let other = key("b", ED_B);
        let token = token_without_kid(&signer);
        let one_key = Arc::new(KeySet::new([signer.verification_key()]));
        let two_keys = Arc::new(KeySet::new([
            signer.verification_key(),
            other.verification_key(),
        ]));

        let strict = JwtValidator::new(one_key.clone(), Validation::new("issuer", "audience"));
        assert!(matches!(
            strict.validate::<serde_json::Value>(&token).await,
            Err(JwtError::MissingKeyId)
        ));

        let lenient = Validation::new("issuer", "audience").allow_missing_kid();
        let accepted = JwtValidator::new(one_key, lenient.clone());
        assert!(accepted.validate::<serde_json::Value>(&token).await.is_ok());

        let ambiguous = JwtValidator::new(two_keys, lenient);
        assert!(matches!(
            ambiguous.validate::<serde_json::Value>(&token).await,
            Err(JwtError::MissingKeyId)
        ));
    }
}
