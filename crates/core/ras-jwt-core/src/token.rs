use crate::{JwtError, SignatureAlgorithm};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::Deserialize;
use serde::de::DeserializeOwned;

/// Longest token [`parse_token`] reads, in bytes.
pub const MAX_TOKEN_BYTES: usize = 64 * 1024;

/// The JOSE header fields a validator acts on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenHeader {
    /// The `alg` value exactly as the token gives it. It is attacker-controlled and
    /// only ever compared with the algorithm pinned to a key.
    pub alg: String,
    /// The `kid` value, when present.
    pub kid: Option<String>,
    /// The `typ` value, when present.
    pub typ: Option<String>,
}

impl TokenHeader {
    /// The header's algorithm, when it is an asymmetric algorithm this crate verifies.
    ///
    /// Fails with [`JwtError::UnsupportedAlgorithm`] for `none`, the HMAC algorithms
    /// and anything unknown.
    pub fn algorithm(&self) -> Result<SignatureAlgorithm, JwtError> {
        SignatureAlgorithm::from_name(&self.alg).ok_or(JwtError::UnsupportedAlgorithm)
    }
}

/// A compact JWS split into its parts. Nothing in it is verified.
#[derive(Debug, Clone)]
pub struct ParsedToken<'a> {
    /// The decoded header.
    pub header: TokenHeader,
    pub(crate) signing_input: &'a str,
    pub(crate) payload: &'a str,
    pub(crate) signature: Vec<u8>,
}

/// Splits a compact JWS and decodes its header and signature.
///
/// Refuses a token longer than [`MAX_TOKEN_BYTES`], one that does not have exactly three
/// segments, non-canonical base64url, a header that is not a JSON object with a string
/// `alg`, and any `crit` header: no critical extension is understood here, and RFC 7515
/// says such a token must then be rejected.
///
/// The header fields `jwk`, `jku`, `x5u` and `x5c` are ignored. Keys only ever come from
/// the validator's own key source.
pub fn parse_token(token: &str) -> Result<ParsedToken<'_>, JwtError> {
    if token.len() > MAX_TOKEN_BYTES {
        return Err(JwtError::Malformed("token is too long"));
    }
    let mut parts = token.split('.');
    let (Some(header), Some(payload), Some(signature), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(JwtError::Malformed("expected three segments"));
    };
    if header.is_empty() || payload.is_empty() {
        return Err(JwtError::Malformed("empty segment"));
    }

    let header_bytes = URL_SAFE_NO_PAD
        .decode(header)
        .map_err(|_| JwtError::Malformed("header is not base64url"))?;
    let header_json: serde_json::Value = serde_json::from_slice(&header_bytes)
        .map_err(|_| JwtError::Malformed("header is not JSON"))?;
    let serde_json::Value::Object(fields) = header_json else {
        return Err(JwtError::Malformed("header is not a JSON object"));
    };
    if fields.contains_key("crit") {
        return Err(JwtError::Malformed(
            "critical header extensions are not supported",
        ));
    }
    let Some(serde_json::Value::String(alg)) = fields.get("alg") else {
        return Err(JwtError::Malformed("header has no `alg` string"));
    };
    let kid = optional_string(&fields, "kid")?;
    let typ = optional_string(&fields, "typ")?;

    let signature = URL_SAFE_NO_PAD
        .decode(signature)
        .map_err(|_| JwtError::Malformed("signature is not base64url"))?;

    Ok(ParsedToken {
        header: TokenHeader {
            alg: alg.clone(),
            kid,
            typ,
        },
        signing_input: &token[..header.len() + 1 + payload.len()],
        payload,
        signature,
    })
}

fn optional_string(
    fields: &serde_json::Map<String, serde_json::Value>,
    name: &'static str,
) -> Result<Option<String>, JwtError> {
    match fields.get(name) {
        None => Ok(None),
        Some(serde_json::Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(JwtError::Malformed("header field has the wrong type")),
    }
}

/// A token whose signature has been verified. Its claims are not validated yet.
#[derive(Debug, Clone)]
pub struct VerifiedToken {
    header: TokenHeader,
    algorithm: SignatureAlgorithm,
    payload: Vec<u8>,
}

impl VerifiedToken {
    pub(crate) fn new(
        parsed: &ParsedToken<'_>,
        algorithm: SignatureAlgorithm,
    ) -> Result<Self, JwtError> {
        let payload = URL_SAFE_NO_PAD
            .decode(parsed.payload)
            .map_err(|_| JwtError::Malformed("payload is not base64url"))?;
        Ok(Self {
            header: parsed.header.clone(),
            algorithm,
            payload,
        })
    }

    /// The token's header.
    pub fn header(&self) -> &TokenHeader {
        &self.header
    }

    /// The algorithm the signature was verified with, which is the key's.
    pub fn algorithm(&self) -> SignatureAlgorithm {
        self.algorithm
    }

    /// The payload bytes, which are the claims as JSON.
    pub fn payload(&self) -> &[u8] {
        &self.payload
    }

    /// Deserializes the claims into `C`.
    pub fn claims<C: DeserializeOwned>(&self) -> Result<C, JwtError> {
        serde_json::from_slice(&self.payload)
            .map_err(|err| JwtError::InvalidClaims(err.to_string()))
    }

    /// Reads the registered claims, such as `iss`, `aud` and `exp`.
    pub fn registered_claims(&self) -> Result<RegisteredClaims, JwtError> {
        self.claims()
    }
}

/// The registered JWT claims of RFC 7519. Absent claims are `None`, or empty for `aud`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct RegisteredClaims {
    /// Issuer.
    #[serde(default)]
    pub iss: Option<String>,
    /// Subject.
    #[serde(default)]
    pub sub: Option<String>,
    /// Audiences. A token may give one string or an array of strings.
    #[serde(default, deserialize_with = "deserialize_audience")]
    pub aud: Vec<String>,
    /// Expiry, in Unix seconds.
    #[serde(default, deserialize_with = "deserialize_timestamp")]
    pub exp: Option<i64>,
    /// Not-before, in Unix seconds.
    #[serde(default, deserialize_with = "deserialize_timestamp")]
    pub nbf: Option<i64>,
    /// Issue time, in Unix seconds.
    #[serde(default, deserialize_with = "deserialize_timestamp")]
    pub iat: Option<i64>,
    /// Token ID.
    #[serde(default)]
    pub jti: Option<String>,
}

fn deserialize_audience<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Audience {
        One(String),
        Many(Vec<String>),
    }
    Ok(match Option::<Audience>::deserialize(deserializer)? {
        None => Vec::new(),
        Some(Audience::One(aud)) => vec![aud],
        Some(Audience::Many(auds)) => auds,
    })
}

// A NumericDate may carry a fraction. Anything that is not a finite number in the range
// of an `i64` is an error, never "claim absent".
fn deserialize_timestamp<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<i64>, D::Error> {
    let Some(number) = Option::<serde_json::Number>::deserialize(deserializer)? else {
        return Ok(None);
    };
    if let Some(seconds) = number.as_i64() {
        return Ok(Some(seconds));
    }
    match number.as_f64() {
        Some(seconds) if seconds.is_finite() && seconds.abs() < 9.0e15 => {
            Ok(Some(seconds.floor() as i64))
        }
        _ => Err(serde::de::Error::custom("timestamp out of range")),
    }
}
