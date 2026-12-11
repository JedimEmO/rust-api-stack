use crate::{IdTokenError, OidcProviderConfig};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ras_jwt_core::{SignatureAlgorithm, VerifiedToken};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256, Sha384, Sha512};
use subtle::ConstantTimeEq;

/// The claims of a verified `id_token`.
///
/// Every value here was covered by the provider's signature, and the issuer,
/// audience, expiry and nonce have been checked.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct IdTokenClaims {
    /// The issuer.
    pub iss: String,
    /// The subject: the user's identifier at this issuer. Unique only together
    /// with the issuer.
    pub sub: String,
    /// The audiences; this client's ID is among them.
    pub aud: Vec<String>,
    /// Expiry, in Unix seconds.
    pub exp: i64,
    /// Issue time, in Unix seconds.
    pub iat: i64,
    /// When the user last authenticated, in Unix seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_time: Option<i64>,
    /// The nonce of the authorization request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nonce: Option<String>,
    /// The authorized party.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub azp: Option<String>,
    /// The email address, when the provider released it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    /// Whether the provider vouches for the email address. Treat an address without
    /// `Some(true)` here as unverified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email_verified: Option<bool>,
    /// The display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The login name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_username: Option<String>,
    /// Every other claim of the token.
    #[serde(flatten)]
    pub additional: serde_json::Map<String, serde_json::Value>,
}

/// The claims as they arrive, before the required ones are known to be present.
#[derive(Deserialize)]
struct RawClaims {
    #[serde(default)]
    iss: Option<String>,
    #[serde(default)]
    sub: Option<String>,
    #[serde(default)]
    exp: Option<serde_json::Number>,
    #[serde(default)]
    iat: Option<serde_json::Number>,
    #[serde(default)]
    nonce: Option<String>,
    #[serde(default)]
    azp: Option<String>,
    #[serde(default)]
    at_hash: Option<String>,
}

fn timestamp(number: Option<serde_json::Number>) -> Option<i64> {
    let number = number?;
    number.as_i64().or_else(|| {
        number
            .as_f64()
            .filter(|value| value.is_finite() && value.abs() < 9.0e15)
            .map(|value| value.floor() as i64)
    })
}

/// Applies the `id_token` rules of OpenID Connect Core 3.1.3.7 to a token whose
/// signature has been verified.
pub(crate) fn validate_claims(
    verified: &VerifiedToken,
    config: &OidcProviderConfig,
    expected_nonce: &str,
    access_token: Option<&str>,
    now: i64,
) -> Result<IdTokenClaims, IdTokenError> {
    let raw: RawClaims = verified.claims().map_err(IdTokenError::Signature)?;
    let registered = verified
        .registered_claims()
        .map_err(IdTokenError::Signature)?;
    let leeway = i64::try_from(config.leeway_secs).unwrap_or(i64::MAX);

    if raw.iss.as_deref() != Some(config.issuer.as_str()) {
        return Err(IdTokenError::Issuer);
    }

    if !registered.aud.contains(&config.client_id) {
        return Err(IdTokenError::Audience);
    }
    // With several audiences the token must say which client it was issued to, and
    // an `azp` that is present must always name this client.
    match raw.azp.as_deref() {
        Some(azp) if azp != config.client_id => return Err(IdTokenError::AuthorizedParty),
        None if registered.aud.len() > 1 => return Err(IdTokenError::AuthorizedParty),
        _ => {}
    }

    let exp = timestamp(raw.exp).ok_or(IdTokenError::MissingClaim("exp"))?;
    if now >= exp.saturating_add(leeway) {
        return Err(IdTokenError::Expired);
    }
    let iat = timestamp(raw.iat).ok_or(IdTokenError::MissingClaim("iat"))?;
    if iat > now.saturating_add(leeway) {
        return Err(IdTokenError::IssuedInFuture);
    }

    // Every authorization request carries a nonce, so the token must echo it.
    let nonce_matches = raw
        .nonce
        .as_deref()
        .is_some_and(|nonce| bool::from(nonce.as_bytes().ct_eq(expected_nonce.as_bytes())));
    if !nonce_matches {
        return Err(IdTokenError::Nonce);
    }

    match raw.sub.as_deref() {
        Some(sub) if !sub.is_empty() && sub.len() <= 255 => {}
        _ => return Err(IdTokenError::Subject),
    }

    if let (Some(at_hash), Some(access_token)) = (raw.at_hash.as_deref(), access_token)
        && at_hash != access_token_hash(verified.algorithm(), access_token)
    {
        return Err(IdTokenError::AccessTokenHash);
    }

    let mut claims: IdTokenClaims = {
        // `aud` may be one string; read it through the registered claims instead.
        let mut value: serde_json::Value = verified.claims().map_err(IdTokenError::Signature)?;
        value["aud"] = serde_json::json!(registered.aud);
        value["exp"] = serde_json::json!(exp);
        value["iat"] = serde_json::json!(iat);
        serde_json::from_value(value).map_err(|err| {
            IdTokenError::Signature(ras_jwt_core::JwtError::InvalidClaims(err.to_string()))
        })?
    };
    claims.additional.remove("at_hash");
    Ok(claims)
}

/// The `at_hash` value for an access token: the left half of its hash, base64url.
/// The hash is the one of the `id_token`'s signature algorithm.
pub(crate) fn access_token_hash(algorithm: SignatureAlgorithm, access_token: &str) -> String {
    let digest = match algorithm {
        SignatureAlgorithm::Es384 | SignatureAlgorithm::Rs384 | SignatureAlgorithm::Ps384 => {
            Sha384::digest(access_token).to_vec()
        }
        SignatureAlgorithm::EdDsa | SignatureAlgorithm::Rs512 | SignatureAlgorithm::Ps512 => {
            Sha512::digest(access_token).to_vec()
        }
        _ => Sha256::digest(access_token).to_vec(),
    };
    URL_SAFE_NO_PAD.encode(&digest[..digest.len() / 2])
}
