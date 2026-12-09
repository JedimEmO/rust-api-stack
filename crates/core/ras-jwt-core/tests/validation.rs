//! Signature verification, algorithm pinning and claim validation.

mod common;

use common::*;
use hmac::{Hmac, Mac};
use ras_jwt_core::{
    Jwk, JwkSet, JwtError, JwtValidator, KeyRing, KeySet, SignatureAlgorithm, SigningKey,
    Validation, VerificationKey,
};
use serde_json::json;
use sha2::{Sha256, Sha384, Sha512};
use std::sync::Arc;

fn validator(keys: KeySet) -> JwtValidator {
    JwtValidator::new(Arc::new(keys), Validation::new(ISSUER, AUDIENCE))
}

fn key_set(keys: &[&SigningKey]) -> KeySet {
    KeySet::new(keys.iter().map(|key| key.verification_key()))
}

async fn refusal(validator: &JwtValidator, token: &str) -> JwtError {
    validator
        .validate::<serde_json::Value>(token)
        .await
        .expect_err("the token must be refused")
}

#[tokio::test]
async fn tokens_of_every_supported_algorithm_validate() {
    let keys = [
        SigningKey::from_pem("ed", SignatureAlgorithm::EdDsa, ED_A).unwrap(),
        SigningKey::from_pem("es256", SignatureAlgorithm::Es256, P256_A).unwrap(),
        SigningKey::from_pem("es384", SignatureAlgorithm::Es384, P384_A).unwrap(),
        SigningKey::from_pem("rs256", SignatureAlgorithm::Rs256, RSA_A).unwrap(),
        SigningKey::from_pem("ps256", SignatureAlgorithm::Ps256, RSA_A).unwrap(),
    ];
    let validator = validator(KeySet::new(keys.iter().map(SigningKey::verification_key)));

    for key in &keys {
        let token = key.sign(&claims()).unwrap();
        let validated: serde_json::Value = validator
            .validate(&token)
            .await
            .unwrap_or_else(|err| panic!("{} token refused: {err}", key.algorithm()));
        assert_eq!(validated["sub"], "alice");
    }
}

#[tokio::test]
async fn a_token_with_a_bad_signature_is_refused() {
    let key = ed("a", ED_A);
    let validator = validator(key_set(&[&key]));
    let token = key.sign(&claims()).unwrap();

    // Another key's signature under the same key ID.
    let impostor = ed("a", ED_B).sign(&claims()).unwrap();
    assert!(matches!(
        refusal(&validator, &impostor).await,
        JwtError::InvalidSignature
    ));

    // The original signature over changed claims.
    let mut parts: Vec<&str> = token.split('.').collect();
    let mut changed = claims();
    changed["sub"] = json!("mallory");
    let payload = b64(changed.to_string());
    parts[1] = &payload;
    assert!(matches!(
        refusal(&validator, &parts.join(".")).await,
        JwtError::InvalidSignature
    ));

    // A truncated signature.
    let truncated = &token[..token.len() - 4];
    assert!(matches!(
        refusal(&validator, truncated).await,
        JwtError::InvalidSignature | JwtError::Malformed(_)
    ));
}

/// The algorithm confusion attack: the attacker knows the public key, signs with
/// HMAC using it as the secret, and names an HMAC algorithm in the header.
#[tokio::test]
async fn an_hmac_token_signed_with_the_public_key_as_the_secret_is_refused() {
    let ed_key = ed("ed", ED_A);
    let ec_key = es256("ec", P256_A);
    let rsa_key = SigningKey::from_pem("rsa", SignatureAlgorithm::Rs256, RSA_A).unwrap();
    let validator = validator(key_set(&[&ed_key, &ec_key, &rsa_key]));

    let secrets_per_kid: Vec<(&str, Vec<Vec<u8>>)> = vec![
        (
            "ed",
            public_key_encodings(ED_A_PUBLIC, ed_key.verification_key().jwk()),
        ),
        (
            "ec",
            public_key_encodings(P256_A_PUBLIC, ec_key.verification_key().jwk()),
        ),
        (
            "rsa",
            public_key_encodings(RSA_A_PUBLIC, rsa_key.verification_key().jwk()),
        ),
    ];

    for (kid, secrets) in secrets_per_kid {
        for secret in secrets {
            for alg in ["HS256", "HS384", "HS512"] {
                let header = json!({"alg": alg, "typ": "JWT", "kid": kid});
                let signing_input =
                    format!("{}.{}", b64(header.to_string()), b64(claims().to_string()));
                let signature = hmac(alg, &secret, signing_input.as_bytes());
                let token = format!("{signing_input}.{}", b64(signature));

                let error = refusal(&validator, &token).await;
                assert!(
                    matches!(error, JwtError::UnsupportedAlgorithm),
                    "{alg} with the {kid} public key: {error}"
                );
            }
        }
    }
}

/// The forms of a public key an attacker would try as the HMAC secret.
fn public_key_encodings(pem: &[u8], jwk: &Jwk) -> Vec<Vec<u8>> {
    use base64::Engine;
    let pem_text = std::str::from_utf8(pem).unwrap();
    let der_base64: String = pem_text
        .lines()
        .filter(|line| !line.starts_with("-----"))
        .collect();
    let der = base64::engine::general_purpose::STANDARD
        .decode(der_base64)
        .unwrap();
    let raw = jwk.x.as_ref().or(jwk.n.as_ref()).unwrap();
    let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(raw)
        .unwrap();
    vec![
        pem.to_vec(),
        pem_text.trim_end().as_bytes().to_vec(),
        der,
        raw,
        serde_json::to_vec(jwk).unwrap(),
    ]
}

fn hmac(alg: &str, secret: &[u8], message: &[u8]) -> Vec<u8> {
    match alg {
        "HS256" => {
            let mut mac = Hmac::<Sha256>::new_from_slice(secret).unwrap();
            mac.update(message);
            mac.finalize().into_bytes().to_vec()
        }
        "HS384" => {
            let mut mac = Hmac::<Sha384>::new_from_slice(secret).unwrap();
            mac.update(message);
            mac.finalize().into_bytes().to_vec()
        }
        _ => {
            let mut mac = Hmac::<Sha512>::new_from_slice(secret).unwrap();
            mac.update(message);
            mac.finalize().into_bytes().to_vec()
        }
    }
}

#[tokio::test]
async fn a_token_whose_header_names_another_algorithm_than_its_key_is_refused() {
    // The key ID "a" belongs to an Ed25519 key. The token is properly signed, but by
    // a P-256 key that claims the same key ID.
    let published = ed("a", ED_A);
    let validator = validator(key_set(&[&published]));
    let token = es256("a", P256_A).sign(&claims()).unwrap();
    assert!(matches!(
        refusal(&validator, &token).await,
        JwtError::AlgorithmMismatch
    ));

    // The same RSA key, pinned to RS256. A PS256 signature by that very key is valid
    // cryptographically, and is still refused because the key is not a PS256 key.
    let rs256 = SigningKey::from_pem("rsa", SignatureAlgorithm::Rs256, RSA_A).unwrap();
    let ps256 = SigningKey::from_pem("rsa", SignatureAlgorithm::Ps256, RSA_A).unwrap();
    let pinned = JwtValidator::new(
        Arc::new(key_set(&[&rs256])),
        Validation::new(ISSUER, AUDIENCE).with_algorithms(SignatureAlgorithm::ALL.iter().copied()),
    );
    let token = ps256.sign(&claims()).unwrap();
    assert!(matches!(
        refusal(&pinned, &token).await,
        JwtError::AlgorithmMismatch
    ));
    let accepted: serde_json::Value = pinned
        .validate(&rs256.sign(&claims()).unwrap())
        .await
        .unwrap();
    assert_eq!(accepted["sub"], "alice");

    // A header that keeps the real signature but renames the algorithm.
    let token = published.sign(&claims()).unwrap();
    let parts: Vec<&str> = token.split('.').collect();
    let renamed = format!(
        "{}.{}.{}",
        b64(json!({"alg": "ES256", "typ": "JWT", "kid": "a"}).to_string()),
        parts[1],
        parts[2]
    );
    assert!(matches!(
        refusal(&validator, &renamed).await,
        JwtError::AlgorithmMismatch
    ));
}

#[tokio::test]
async fn alg_none_is_refused() {
    let key = ed("a", ED_A);
    let validator = validator(key_set(&[&key]));
    let signed = key.sign(&claims()).unwrap();
    let real_signature = signed.rsplit('.').next().unwrap().to_string();

    for alg in ["none", "None", "NONE", "nOnE", ""] {
        for kid in [json!("a"), serde_json::Value::Null] {
            let mut header = json!({"alg": alg, "typ": "JWT"});
            if !kid.is_null() {
                header["kid"] = kid;
            }
            let unsigned = forge(&header, &claims(), b"");
            assert!(
                matches!(
                    refusal(&validator, &unsigned).await,
                    JwtError::UnsupportedAlgorithm
                ),
                "alg {alg:?} without a signature"
            );
            let with_signature = format!(
                "{}.{}.{real_signature}",
                b64(header.to_string()),
                b64(claims().to_string())
            );
            assert!(
                matches!(
                    refusal(&validator, &with_signature).await,
                    JwtError::UnsupportedAlgorithm
                ),
                "alg {alg:?} with a borrowed signature"
            );
        }
    }

    // Two segments, as some libraries write unsigned tokens.
    let header = b64(json!({"alg": "none"}).to_string());
    let two_segments = format!("{header}.{}", b64(claims().to_string()));
    assert!(matches!(
        refusal(&validator, &two_segments).await,
        JwtError::Malformed(_)
    ));
}

#[tokio::test]
async fn an_algorithm_outside_the_allow_list_is_refused_even_with_a_valid_key() {
    let key = ed("a", ED_A);
    let only_es256 = JwtValidator::new(
        Arc::new(key_set(&[&key])),
        Validation::new(ISSUER, AUDIENCE).with_algorithms([SignatureAlgorithm::Es256]),
    );
    let token = key.sign(&claims()).unwrap();
    assert!(matches!(
        refusal(&only_es256, &token).await,
        JwtError::UnsupportedAlgorithm
    ));
}

#[tokio::test]
async fn claims_are_checked_after_the_signature() {
    let key = ed("a", ED_A);
    let validator = validator(key_set(&[&key]));
    let sign = |edit: &dyn Fn(&mut serde_json::Value)| {
        let mut claims = claims();
        edit(&mut claims);
        key.sign(&claims).unwrap()
    };

    let expired = sign(&|c| c["exp"] = json!(now() - 120));
    assert!(matches!(
        refusal(&validator, &expired).await,
        JwtError::Expired
    ));

    let within_leeway = sign(&|c| c["exp"] = json!(now() - 5));
    assert!(
        validator
            .validate::<serde_json::Value>(&within_leeway)
            .await
            .is_ok()
    );

    let no_expiry = sign(&|c| {
        c.as_object_mut().unwrap().remove("exp");
    });
    assert!(matches!(
        refusal(&validator, &no_expiry).await,
        JwtError::MissingClaim("exp")
    ));

    let text_expiry = sign(&|c| c["exp"] = json!("9999999999"));
    assert!(matches!(
        refusal(&validator, &text_expiry).await,
        JwtError::InvalidClaims(_)
    ));

    let not_yet = sign(&|c| c["nbf"] = json!(now() + 600));
    assert!(matches!(
        refusal(&validator, &not_yet).await,
        JwtError::NotYetValid
    ));

    let issued_in_future = sign(&|c| c["iat"] = json!(now() + 600));
    assert!(matches!(
        refusal(&validator, &issued_in_future).await,
        JwtError::NotYetValid
    ));

    let wrong_issuer = sign(&|c| c["iss"] = json!("https://evil.example.test"));
    assert!(matches!(
        refusal(&validator, &wrong_issuer).await,
        JwtError::InvalidIssuer
    ));

    let wrong_audience = sign(&|c| c["aud"] = json!("billing"));
    assert!(matches!(
        refusal(&validator, &wrong_audience).await,
        JwtError::InvalidAudience
    ));

    let no_audience = sign(&|c| {
        c.as_object_mut().unwrap().remove("aud");
    });
    assert!(matches!(
        refusal(&validator, &no_audience).await,
        JwtError::MissingClaim("aud")
    ));

    let several_audiences = sign(&|c| c["aud"] = json!(["billing", AUDIENCE]));
    assert!(
        validator
            .validate::<serde_json::Value>(&several_audiences)
            .await
            .is_ok()
    );

    let fractional_expiry = sign(&|c| c["exp"] = json!(now() as f64 + 300.5));
    assert!(
        validator
            .validate::<serde_json::Value>(&fractional_expiry)
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn an_unknown_key_id_is_refused() {
    let key = ed("a", ED_A);
    let validator = validator(key_set(&[&key]));
    let token = ed("zz", ED_A).sign(&claims()).unwrap();
    assert!(matches!(
        refusal(&validator, &token).await,
        JwtError::UnknownKey
    ));
}

#[tokio::test]
async fn malformed_tokens_are_refused() {
    let key = ed("a", ED_A);
    let validator = validator(key_set(&[&key]));
    let good = key.sign(&claims()).unwrap();
    let parts: Vec<&str> = good.split('.').collect();

    let critical = forge(
        &json!({"alg": "EdDSA", "kid": "a", "crit": ["exp"], "exp": 1}),
        &claims(),
        b"sig",
    );
    let padded = format!("{}=.{}.{}", parts[0], parts[1], parts[2]);
    let four_segments = format!("{good}.extra");
    let numeric_kid = forge(&json!({"alg": "EdDSA", "kid": 7}), &claims(), b"sig");
    let array_header = format!("{}.{}.{}", b64("[]"), parts[1], parts[2]);
    let oversized = format!("{good}{}", "A".repeat(ras_jwt_core::MAX_TOKEN_BYTES));

    for token in [
        "",
        "..",
        "a.b",
        &critical,
        &padded,
        &four_segments,
        &numeric_kid,
        &array_header,
        &oversized,
    ] {
        assert!(
            matches!(refusal(&validator, token).await, JwtError::Malformed(_)),
            "token of {} bytes",
            token.len()
        );
    }
}

#[test]
fn a_jwk_pins_its_algorithm_and_unusable_keys_are_refused() {
    let ed_jwk = ed("ed", ED_A).verification_key().jwk().clone();
    assert_eq!(ed_jwk.alg.as_deref(), Some("EdDSA"));
    assert_eq!(ed_jwk.public_key_use.as_deref(), Some("sig"));

    let from_json = |value: serde_json::Value| {
        VerificationKey::from_jwk(&serde_json::from_value::<Jwk>(value).unwrap())
    };

    // Symmetric keys never become verification keys.
    assert!(from_json(json!({"kty": "oct", "k": "c2VjcmV0", "alg": "HS256"})).is_err());
    assert!(from_json(json!({"kty": "oct", "k": "c2VjcmV0"})).is_err());

    // Neither do encryption keys, or keys whose `alg` contradicts their type.
    let mut value = serde_json::to_value(&ed_jwk).unwrap();
    value["use"] = json!("enc");
    assert!(from_json(value.clone()).is_err());
    value["use"] = json!("sig");
    value["alg"] = json!("ES256");
    assert!(from_json(value.clone()).is_err());
    value["alg"] = json!("HS256");
    assert!(from_json(value).is_err());

    let mut ec = serde_json::to_value(es256("ec", P256_A).verification_key().jwk()).unwrap();
    ec["alg"] = json!("ES384");
    assert!(from_json(ec.clone()).is_err());
    ec["alg"] = json!("ES256");
    ec["crv"] = json!("secp256k1");
    assert!(from_json(ec).is_err());

    // An RSA key without `alg` is pinned to RS256, or to the default the caller names.
    let rsa = SigningKey::from_pem("rsa", SignatureAlgorithm::Rs256, RSA_A).unwrap();
    let mut rsa_jwk = rsa.verification_key().jwk().clone();
    rsa_jwk.alg = None;
    assert_eq!(
        VerificationKey::from_jwk(&rsa_jwk).unwrap().algorithm(),
        SignatureAlgorithm::Rs256
    );
    assert_eq!(
        VerificationKey::from_jwk_with_rsa_default(&rsa_jwk, SignatureAlgorithm::Ps256)
            .unwrap()
            .algorithm(),
        SignatureAlgorithm::Ps256
    );
    assert!(
        VerificationKey::from_jwk_with_rsa_default(&rsa_jwk, SignatureAlgorithm::EdDsa).is_err()
    );

    // Short RSA keys are refused on both sides.
    assert!(SigningKey::from_pem("weak", SignatureAlgorithm::Rs256, RSA_WEAK).is_err());
    let mut weak = rsa_jwk.clone();
    weak.n = Some(b64(vec![0xff; 128]));
    assert!(VerificationKey::from_jwk(&weak).is_err());

    // A key of the wrong type for the algorithm is refused at construction.
    assert!(SigningKey::from_pem("x", SignatureAlgorithm::Es256, ED_A).is_err());
    assert!(SigningKey::from_pem("x", SignatureAlgorithm::EdDsa, P256_A).is_err());
    assert!(SigningKey::from_pem("x", SignatureAlgorithm::Es384, P256_A).is_err());
    assert!(SigningKey::from_pem("", SignatureAlgorithm::EdDsa, ED_A).is_err());
}

#[test]
fn a_jwks_document_keeps_usable_keys_and_drops_private_members() {
    let ed_key = ed("ed", ED_A);
    let mut ed_jwk = serde_json::to_value(ed_key.verification_key().jwk()).unwrap();
    ed_jwk["d"] = json!("cHJpdmF0ZSBrZXkgbWF0ZXJpYWw");
    let document = json!({
        "keys": [
            ed_jwk,
            {"kty": "oct", "k": "c2VjcmV0", "kid": "symmetric"},
            {"kty": "EC", "crv": "P-521", "x": "AA", "y": "AA", "kid": "p521"},
            {"kty": "future", "kid": "unknown-type"},
            "not an object",
        ]
    });
    let keys = KeySet::from_jwks_json(document.to_string().as_bytes()).unwrap();
    assert_eq!(keys.len(), 1);
    assert!(keys.contains("ed"));
    let published = serde_json::to_string(&keys.jwks()).unwrap();
    assert!(!published.contains("\"d\""));

    assert!(KeySet::from_jwks_json(b"[]").is_err());
    let too_many = json!({"keys": vec![json!({"kty": "oct"}); ras_jwt_core::MAX_JWKS_KEYS + 1]});
    assert!(KeySet::from_jwks_json(too_many.to_string().as_bytes()).is_err());
}

#[tokio::test]
async fn rotation_keeps_old_tokens_valid_until_the_old_key_is_retired() {
    let ring = Arc::new(KeyRing::new(ed("2026-11", ED_A)));
    let validator = JwtValidator::new(ring.clone(), Validation::new(ISSUER, AUDIENCE));
    let old_token = ring.sign(&claims()).unwrap();
    assert!(
        validator
            .validate::<serde_json::Value>(&old_token)
            .await
            .is_ok()
    );

    // Publish the next key first: it is in the JWKS, and nothing is signed with it.
    let next = es256("2026-12", P256_A);
    ring.publish(next.verification_key()).unwrap();
    assert_eq!(ring.signing_kid(), "2026-11");
    assert_eq!(ring.kids(), ["2026-11", "2026-12"]);
    assert_eq!(kids(&ring.jwks()), ["2026-11", "2026-12"]);

    // Rotate: new tokens carry the new key ID, old tokens still verify.
    ring.rotate(next);
    assert_eq!(ring.signing_kid(), "2026-12");
    let new_token = ring.sign(&claims()).unwrap();
    assert_eq!(
        ras_jwt_core::parse_token(&new_token)
            .unwrap()
            .header
            .kid
            .as_deref(),
        Some("2026-12")
    );
    assert!(
        validator
            .validate::<serde_json::Value>(&old_token)
            .await
            .is_ok()
    );
    assert!(
        validator
            .validate::<serde_json::Value>(&new_token)
            .await
            .is_ok()
    );

    // The signing key cannot be retired, and its key ID cannot be re-published.
    assert!(ring.retire("2026-12").is_err());
    assert!(
        ring.publish(es256("2026-12", P256_B).verification_key())
            .is_err()
    );

    // Retire the old key: its tokens are refused, the new ones are not.
    assert!(ring.retire("2026-11").unwrap());
    assert!(!ring.retire("2026-11").unwrap());
    assert_eq!(kids(&ring.jwks()), ["2026-12"]);
    assert!(matches!(
        refusal(&validator, &old_token).await,
        JwtError::UnknownKey
    ));
    assert!(
        validator
            .validate::<serde_json::Value>(&new_token)
            .await
            .is_ok()
    );
}

fn kids(jwks: &JwkSet) -> Vec<String> {
    jwks.keys.iter().filter_map(|key| key.kid.clone()).collect()
}

#[test]
fn key_set_verify_is_the_synchronous_path() {
    let key = ed("a", ED_A);
    let keys = key_set(&[&key]);
    let token = key.sign(&claims()).unwrap();
    let verified = keys.verify(&token, &[SignatureAlgorithm::EdDsa]).unwrap();
    assert_eq!(verified.algorithm(), SignatureAlgorithm::EdDsa);
    assert_eq!(
        verified.registered_claims().unwrap().sub.as_deref(),
        Some("alice")
    );
    assert!(matches!(
        keys.verify(&token, &[SignatureAlgorithm::Es256]),
        Err(JwtError::UnsupportedAlgorithm)
    ));
}

#[test]
fn debug_output_shows_no_key_material() {
    let key = ed("a", ED_A);
    let debug = format!(
        "{key:?} {:?} {:?}",
        key.verification_key(),
        KeyRing::new(key.clone())
    );
    let public = key.verification_key().jwk().x.clone().unwrap();
    assert!(!debug.contains(&public));
    assert!(debug.contains("EdDsa"));
}
