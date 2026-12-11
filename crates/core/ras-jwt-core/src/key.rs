use crate::algorithm::KeyFamily;
use crate::backend::provider;
use crate::token::{ParsedToken, VerifiedToken, parse_token};
use crate::{JwtError, SignatureAlgorithm};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use jsonwebtoken::{DecodingKey, EncodingKey};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::sync::Arc;

/// Smallest RSA modulus accepted, in bytes: 2048 bits.
const MIN_RSA_MODULUS_BYTES: usize = 256;
/// Largest RSA modulus accepted, in bytes: 8192 bits. Verification cost grows with the
/// modulus, and the keys come from a document another party controls.
const MAX_RSA_MODULUS_BYTES: usize = 1024;

/// Most keys read from one JWKS document.
pub const MAX_JWKS_KEYS: usize = 64;

/// A public key in JWK form (RFC 7517), limited to the members a verifier needs.
///
/// Private members such as `d` are never read into this type, so a `Jwk` cannot leak a
/// private key that a JWKS document carried by mistake.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Jwk {
    /// Key type: `OKP`, `EC` or `RSA`.
    pub kty: String,
    /// Key ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kid: Option<String>,
    /// Intended use; `sig` for the keys this crate publishes.
    #[serde(rename = "use", default, skip_serializing_if = "Option::is_none")]
    pub public_key_use: Option<String>,
    /// The algorithm the key is for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alg: Option<String>,
    /// Curve, for `OKP` and `EC` keys.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crv: Option<String>,
    /// Public key, or the x coordinate for `EC`; base64url.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<String>,
    /// The y coordinate for `EC`; base64url.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<String>,
    /// RSA modulus; base64url.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub n: Option<String>,
    /// RSA public exponent; base64url.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub e: Option<String>,
}

/// A JWKS document: `{"keys": [...]}`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JwkSet {
    /// The keys, in publication order.
    pub keys: Vec<Jwk>,
}

fn invalid_key(message: impl Into<String>) -> JwtError {
    JwtError::InvalidKey(message.into())
}

fn decode_member(value: &Option<String>, name: &str) -> Result<Vec<u8>, JwtError> {
    let value = value
        .as_deref()
        .ok_or_else(|| invalid_key(format!("JWK has no `{name}`")))?;
    URL_SAFE_NO_PAD
        .decode(value)
        .map_err(|_| invalid_key(format!("JWK `{name}` is not base64url")))
}

/// A public key with the one algorithm it verifies.
///
/// The algorithm is fixed when the key is built and never taken from a token. A token
/// whose header names another algorithm is refused with
/// [`JwtError::AlgorithmMismatch`], which is what stops a key from being used under an
/// algorithm its owner never intended.
#[derive(Clone)]
pub struct VerificationKey {
    kid: Option<String>,
    algorithm: SignatureAlgorithm,
    decoding: DecodingKey,
    jwk: Jwk,
}

impl fmt::Debug for VerificationKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VerificationKey")
            .field("kid", &self.kid)
            .field("algorithm", &self.algorithm)
            .finish_non_exhaustive()
    }
}

impl VerificationKey {
    /// Builds a key from a JWK, pinning an RSA key that names no `alg` to `RS256`.
    ///
    /// See [`VerificationKey::from_jwk_with_rsa_default`] for the rules.
    pub fn from_jwk(jwk: &Jwk) -> Result<Self, JwtError> {
        Self::from_jwk_with_rsa_default(jwk, SignatureAlgorithm::Rs256)
    }

    /// Builds a key from a JWK and pins its algorithm.
    ///
    /// The algorithm comes from the key alone. An `OKP` key on `Ed25519` verifies
    /// `EdDSA`, and an `EC` key verifies `ES256` on `P-256` or `ES384` on `P-384`. An
    /// `RSA` key verifies its `alg` member; some providers publish RSA keys without
    /// one, and such a key is pinned to `rsa_default`.
    ///
    /// Fails for symmetric (`oct`) keys, encryption keys (`use` other than `sig`),
    /// an `alg` that contradicts the key type or curve, unknown key types and curves,
    /// and RSA keys shorter than 2048 or longer than 8192 bits.
    pub fn from_jwk_with_rsa_default(
        jwk: &Jwk,
        rsa_default: SignatureAlgorithm,
    ) -> Result<Self, JwtError> {
        if let Some(public_key_use) = &jwk.public_key_use
            && public_key_use != "sig"
        {
            return Err(invalid_key("JWK is not a signature key"));
        }
        let declared = match &jwk.alg {
            Some(name) => Some(
                SignatureAlgorithm::from_name(name)
                    .ok_or_else(|| invalid_key("JWK names an unsupported algorithm"))?,
            ),
            None => None,
        };

        let (algorithm, decoding) = match jwk.kty.as_str() {
            "OKP" => {
                if jwk.crv.as_deref() != Some("Ed25519") {
                    return Err(invalid_key("unsupported OKP curve"));
                }
                if decode_member(&jwk.x, "x")?.len() != 32 {
                    return Err(invalid_key("Ed25519 public key must be 32 bytes"));
                }
                let x = jwk.x.as_deref().unwrap_or_default();
                let key = DecodingKey::from_ed_components(x)
                    .map_err(|err| invalid_key(err.to_string()))?;
                (SignatureAlgorithm::EdDsa, key)
            }
            "EC" => {
                let (algorithm, coordinate_bytes) = match jwk.crv.as_deref() {
                    Some("P-256") => (SignatureAlgorithm::Es256, 32),
                    Some("P-384") => (SignatureAlgorithm::Es384, 48),
                    _ => return Err(invalid_key("unsupported EC curve")),
                };
                if decode_member(&jwk.x, "x")?.len() != coordinate_bytes
                    || decode_member(&jwk.y, "y")?.len() != coordinate_bytes
                {
                    return Err(invalid_key("EC coordinate has the wrong length"));
                }
                let key = DecodingKey::from_ec_components(
                    jwk.x.as_deref().unwrap_or_default(),
                    jwk.y.as_deref().unwrap_or_default(),
                )
                .map_err(|err| invalid_key(err.to_string()))?;
                (algorithm, key)
            }
            "RSA" => {
                let modulus = decode_member(&jwk.n, "n")?;
                let significant = modulus.iter().skip_while(|byte| **byte == 0).count();
                if significant < MIN_RSA_MODULUS_BYTES {
                    return Err(invalid_key("RSA key is shorter than 2048 bits"));
                }
                if significant > MAX_RSA_MODULUS_BYTES {
                    return Err(invalid_key("RSA key is longer than 8192 bits"));
                }
                decode_member(&jwk.e, "e")?;
                if rsa_default.family() != KeyFamily::Rsa {
                    return Err(invalid_key(
                        "the RSA default algorithm is not an RSA algorithm",
                    ));
                }
                let key = DecodingKey::from_rsa_components(
                    jwk.n.as_deref().unwrap_or_default(),
                    jwk.e.as_deref().unwrap_or_default(),
                )
                .map_err(|err| invalid_key(err.to_string()))?;
                match declared {
                    Some(algorithm) if algorithm.family() == KeyFamily::Rsa => (algorithm, key),
                    Some(_) => return Err(invalid_key("JWK `alg` does not fit an RSA key")),
                    None => (rsa_default, key),
                }
            }
            "oct" => return Err(invalid_key("symmetric keys are not accepted")),
            _ => return Err(invalid_key("unsupported key type")),
        };

        if let Some(declared) = declared
            && declared != algorithm
        {
            return Err(invalid_key("JWK `alg` does not fit the key type or curve"));
        }

        let mut jwk = jwk.clone();
        jwk.alg = Some(algorithm.as_str().to_string());
        jwk.public_key_use = Some("sig".to_string());
        Ok(Self {
            kid: jwk.kid.clone(),
            algorithm,
            decoding,
            jwk,
        })
    }

    /// The key ID, when the key has one.
    pub fn kid(&self) -> Option<&str> {
        self.kid.as_deref()
    }

    /// The one algorithm this key verifies.
    pub fn algorithm(&self) -> SignatureAlgorithm {
        self.algorithm
    }

    /// The key as a JWK, with `alg` and `use` filled in.
    pub fn jwk(&self) -> &Jwk {
        &self.jwk
    }

    pub(crate) fn verify_signature(&self, message: &[u8], signature: &[u8]) -> bool {
        let Ok(provider) = provider() else {
            return false;
        };
        let algorithm = self.algorithm.to_jsonwebtoken();
        match (provider.verifier_factory)(&algorithm, &self.decoding) {
            Ok(verifier) => verifier.verify(message, &signature.to_vec()).is_ok(),
            Err(_) => false,
        }
    }
}

/// A private key that signs tokens under one algorithm and one key ID.
///
/// `Debug` prints the key ID and algorithm only.
#[derive(Clone)]
pub struct SigningKey {
    kid: String,
    algorithm: SignatureAlgorithm,
    encoding: EncodingKey,
    verification: VerificationKey,
}

impl fmt::Debug for SigningKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SigningKey")
            .field("kid", &self.kid)
            .field("algorithm", &self.algorithm)
            .finish_non_exhaustive()
    }
}

impl SigningKey {
    /// Reads a private key from PEM.
    ///
    /// Ed25519 and ECDSA keys must be PKCS#8 (`BEGIN PRIVATE KEY`). RSA keys may be
    /// PKCS#8 or PKCS#1. `openssl genpkey -algorithm ed25519` writes a usable Ed25519
    /// key, and `openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256` an
    /// `ES256` key.
    ///
    /// Fails when `kid` is empty, when the PEM does not hold a key of the type
    /// `algorithm` needs, or when an RSA key is shorter than 2048 bits.
    pub fn from_pem(
        kid: impl Into<String>,
        algorithm: SignatureAlgorithm,
        pem: &[u8],
    ) -> Result<Self, JwtError> {
        let encoding = match algorithm.family() {
            KeyFamily::Ed => EncodingKey::from_ed_pem(pem),
            KeyFamily::Ec => EncodingKey::from_ec_pem(pem),
            KeyFamily::Rsa => EncodingKey::from_rsa_pem(pem),
        }
        .map_err(|err| invalid_key(err.to_string()))?;
        Self::new(kid.into(), algorithm, encoding)
    }

    /// Reads a private key from DER: PKCS#8 for Ed25519 and ECDSA, PKCS#1 for RSA.
    ///
    /// Fails in the same cases as [`SigningKey::from_pem`].
    pub fn from_der(
        kid: impl Into<String>,
        algorithm: SignatureAlgorithm,
        der: &[u8],
    ) -> Result<Self, JwtError> {
        let encoding = match algorithm.family() {
            KeyFamily::Ed => EncodingKey::from_ed_der(der),
            KeyFamily::Ec => EncodingKey::from_ec_der(der),
            KeyFamily::Rsa => EncodingKey::from_rsa_der(der),
        };
        Self::new(kid.into(), algorithm, encoding)
    }

    fn new(
        kid: String,
        algorithm: SignatureAlgorithm,
        encoding: EncodingKey,
    ) -> Result<Self, JwtError> {
        if kid.is_empty() {
            return Err(invalid_key("a signing key needs a key ID"));
        }
        let provider = provider()?;
        let utils = &provider.key_utils;
        let der = encoding.as_bytes();
        let encode = |bytes: Vec<u8>| Some(URL_SAFE_NO_PAD.encode(bytes));
        let mut jwk = Jwk {
            kid: Some(kid.clone()),
            ..Jwk::default()
        };
        match algorithm.family() {
            KeyFamily::Ed => {
                let x = (utils.ed_pub_components_from_private_key)(
                    der,
                    &jsonwebtoken::jwk::EllipticCurve::Ed25519,
                )
                .map_err(|err| invalid_key(err.to_string()))?;
                jwk.kty = "OKP".to_string();
                jwk.crv = Some("Ed25519".to_string());
                jwk.x = encode(x);
            }
            KeyFamily::Ec => {
                let (_, x, y) =
                    (utils.ec_pub_components_from_private_key)(der, algorithm.to_jsonwebtoken())
                        .map_err(|err| invalid_key(err.to_string()))?;
                jwk.kty = "EC".to_string();
                jwk.crv = Some(
                    match algorithm {
                        SignatureAlgorithm::Es384 => "P-384",
                        _ => "P-256",
                    }
                    .to_string(),
                );
                jwk.x = encode(x);
                jwk.y = encode(y);
            }
            KeyFamily::Rsa => {
                let (n, e) = (utils.rsa_pub_components_from_private_key)(der)
                    .map_err(|err| invalid_key(err.to_string()))?;
                jwk.kty = "RSA".to_string();
                jwk.alg = Some(algorithm.as_str().to_string());
                jwk.n = encode(n);
                jwk.e = encode(e);
            }
        }
        let verification = VerificationKey::from_jwk(&jwk)?;
        if verification.algorithm() != algorithm {
            return Err(invalid_key("the key does not fit the algorithm"));
        }

        let key = Self {
            kid,
            algorithm,
            encoding,
            verification,
        };
        // Sign once, so a key the backend cannot use fails here and not at the first login.
        let probe = key.sign_bytes(b"ras-jwt-core")?;
        if !key.verification.verify_signature(b"ras-jwt-core", &probe) {
            return Err(invalid_key("the key does not verify its own signature"));
        }
        Ok(key)
    }

    /// The key ID written to the `kid` header of every token this key signs.
    pub fn kid(&self) -> &str {
        &self.kid
    }

    /// The algorithm this key signs with.
    pub fn algorithm(&self) -> SignatureAlgorithm {
        self.algorithm
    }

    /// The public half, with the same key ID and algorithm.
    pub fn verification_key(&self) -> VerificationKey {
        self.verification.clone()
    }

    pub(crate) fn sign_bytes(&self, message: &[u8]) -> Result<Vec<u8>, JwtError> {
        let signer =
            (provider()?.signer_factory)(&self.algorithm.to_jsonwebtoken(), &self.encoding)
                .map_err(|err| invalid_key(err.to_string()))?;
        signer
            .try_sign(message)
            .map_err(|err| JwtError::Signing(err.to_string()))
    }

    /// Signs `claims` as a compact JWS with the header `{"alg", "typ": "JWT", "kid"}`.
    ///
    /// The claims are written as given; `exp`, `iss` and `aud` are the caller's to set.
    pub fn sign<C: Serialize>(&self, claims: &C) -> Result<String, JwtError> {
        let header = serde_json::json!({
            "alg": self.algorithm.as_str(),
            "typ": "JWT",
            "kid": self.kid,
        });
        let claims =
            serde_json::to_vec(claims).map_err(|err| JwtError::InvalidClaims(err.to_string()))?;
        let signing_input = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(header.to_string()),
            URL_SAFE_NO_PAD.encode(claims)
        );
        let signature = self.sign_bytes(signing_input.as_bytes())?;
        Ok(format!(
            "{signing_input}.{}",
            URL_SAFE_NO_PAD.encode(signature)
        ))
    }
}

/// An immutable set of verification keys.
#[derive(Clone, Debug, Default)]
pub struct KeySet {
    keys: Vec<Arc<VerificationKey>>,
}

impl KeySet {
    /// Builds a set from keys.
    pub fn new(keys: impl IntoIterator<Item = VerificationKey>) -> Self {
        Self {
            keys: keys.into_iter().map(Arc::new).collect(),
        }
    }

    /// Builds a set from a JWKS, skipping every key [`VerificationKey::from_jwk`] refuses.
    ///
    /// A provider may publish encryption keys or key types this crate does not verify
    /// next to its signing keys, so one unusable key does not fail the document.
    pub fn from_jwk_set(jwks: &JwkSet, rsa_default: SignatureAlgorithm) -> Self {
        Self::new(
            jwks.keys.iter().filter_map(|jwk| {
                VerificationKey::from_jwk_with_rsa_default(jwk, rsa_default).ok()
            }),
        )
    }

    /// Parses a JWKS document, pinning RSA keys without `alg` to `RS256`.
    ///
    /// Fails when the document is not a JSON object with a `keys` array, or holds more
    /// than [`MAX_JWKS_KEYS`] keys. Unusable keys are skipped, as in
    /// [`KeySet::from_jwk_set`].
    pub fn from_jwks_json(document: &[u8]) -> Result<Self, JwtError> {
        Self::from_jwks_json_with_rsa_default(document, SignatureAlgorithm::Rs256)
    }

    /// Parses a JWKS document, pinning RSA keys without `alg` to `rsa_default`.
    pub fn from_jwks_json_with_rsa_default(
        document: &[u8],
        rsa_default: SignatureAlgorithm,
    ) -> Result<Self, JwtError> {
        #[derive(Deserialize)]
        struct Document {
            keys: Vec<serde_json::Value>,
        }
        let document: Document = serde_json::from_slice(document)
            .map_err(|_| invalid_key("JWKS document is not a JSON object with `keys`"))?;
        if document.keys.len() > MAX_JWKS_KEYS {
            return Err(invalid_key("JWKS document holds too many keys"));
        }
        Ok(Self::new(document.keys.into_iter().filter_map(|value| {
            let jwk: Jwk = serde_json::from_value(value).ok()?;
            VerificationKey::from_jwk_with_rsa_default(&jwk, rsa_default).ok()
        })))
    }

    /// The keys, in the order they were given.
    pub fn keys(&self) -> &[Arc<VerificationKey>] {
        &self.keys
    }

    /// Number of keys.
    pub fn len(&self) -> usize {
        self.keys.len()
    }

    /// Whether the set holds no key.
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    /// Whether a key with this ID is in the set.
    pub fn contains(&self, kid: &str) -> bool {
        self.keys.iter().any(|key| key.kid() == Some(kid))
    }

    /// The keys a token with this `kid` may have been signed by: those with the same
    /// key ID, or every key when the token has none.
    pub fn candidates(&self, kid: Option<&str>) -> Vec<Arc<VerificationKey>> {
        match kid {
            Some(kid) => self
                .keys
                .iter()
                .filter(|key| key.kid() == Some(kid))
                .cloned()
                .collect(),
            None => self.keys.clone(),
        }
    }

    /// The set as a JWKS document.
    pub fn jwks(&self) -> JwkSet {
        JwkSet {
            keys: self.keys.iter().map(|key| key.jwk().clone()).collect(),
        }
    }

    /// Parses `token` and verifies its signature against this set.
    ///
    /// `allowed` is the algorithm allow-list. The claims of the returned token are not
    /// validated; see [`crate::Validation::check`]. A token without `kid` is accepted
    /// only when exactly one key in the set has the token's algorithm.
    pub fn verify(
        &self,
        token: &str,
        allowed: &[SignatureAlgorithm],
    ) -> Result<VerifiedToken, JwtError> {
        let parsed = parse_token(token)?;
        let algorithm = accepted_algorithm(&parsed, allowed)?;
        verify_with_candidates(
            &parsed,
            algorithm,
            &self.candidates(parsed.header.kid.as_deref()),
        )
    }
}

/// The header's algorithm, when it is asymmetric and on the allow-list.
pub(crate) fn accepted_algorithm(
    parsed: &ParsedToken<'_>,
    allowed: &[SignatureAlgorithm],
) -> Result<SignatureAlgorithm, JwtError> {
    let algorithm = parsed.header.algorithm()?;
    if !allowed.contains(&algorithm) {
        return Err(JwtError::UnsupportedAlgorithm);
    }
    Ok(algorithm)
}

/// Verifies the signature with the candidates whose pinned algorithm is the header's.
pub(crate) fn verify_with_candidates(
    parsed: &ParsedToken<'_>,
    algorithm: SignatureAlgorithm,
    candidates: &[Arc<VerificationKey>],
) -> Result<VerifiedToken, JwtError> {
    if candidates.is_empty() {
        return Err(JwtError::UnknownKey);
    }
    let matching: Vec<_> = candidates
        .iter()
        .filter(|key| key.algorithm() == algorithm)
        .collect();
    if matching.is_empty() {
        return Err(JwtError::AlgorithmMismatch);
    }
    if parsed.header.kid.is_none() && matching.len() != 1 {
        return Err(JwtError::MissingKeyId);
    }
    if matching
        .iter()
        .any(|key| key.verify_signature(parsed.signing_input.as_bytes(), &parsed.signature))
    {
        VerifiedToken::new(parsed, algorithm)
    } else {
        Err(JwtError::InvalidSignature)
    }
}
