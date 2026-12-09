#![no_main]
//! The whole validator, with the three segments under the fuzzer's control.
//!
//! The input is split at the first two newlines into header, payload and signature
//! bytes, and each part is base64url-encoded, so the fuzzer works on the JSON and the
//! signature directly and does not have to discover base64 first.
//!
//! Without a private key no input can carry a valid signature, so every token must be
//! refused. The claim rules sit behind the signature check, where the fuzzer cannot
//! reach them, so the payload is also run through them directly.

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use libfuzzer_sys::fuzz_target;
use ras_jwt_core::{KeySet, RegisteredClaims, SignatureAlgorithm, SigningKey, Validation};
use std::sync::OnceLock;

struct Fixture {
    keys: KeySet,
    validation: Validation,
}

fn fixture() -> &'static Fixture {
    static FIXTURE: OnceLock<Fixture> = OnceLock::new();
    FIXTURE.get_or_init(|| {
        let ed = SigningKey::from_pem(
            "ed",
            SignatureAlgorithm::EdDsa,
            include_bytes!("../../tests/keys/ed25519-a.pem"),
        )
        .unwrap();
        let ec = SigningKey::from_pem(
            "ec",
            SignatureAlgorithm::Es256,
            include_bytes!("../../tests/keys/p256-a.pem"),
        )
        .unwrap();
        let rsa = SigningKey::from_pem(
            "rsa",
            SignatureAlgorithm::Rs256,
            include_bytes!("../../tests/keys/rsa-a.pem"),
        )
        .unwrap();
        Fixture {
            keys: KeySet::new([
                ed.verification_key(),
                ec.verification_key(),
                rsa.verification_key(),
            ]),
            validation: Validation::new("issuer", "audience"),
        }
    })
}

fuzz_target!(|data: &[u8]| {
    let fixture = fixture();
    let mut parts = data.splitn(3, |byte| *byte == b'\n');
    let (Some(header), Some(payload), Some(signature)) = (parts.next(), parts.next(), parts.next())
    else {
        return;
    };
    let token = format!(
        "{}.{}.{}",
        URL_SAFE_NO_PAD.encode(header),
        URL_SAFE_NO_PAD.encode(payload),
        URL_SAFE_NO_PAD.encode(signature)
    );

    let outcome = fixture.keys.verify(&token, SignatureAlgorithm::ALL);
    assert!(outcome.is_err(), "a token nobody signed was accepted: {token}");

    if let Ok(claims) = serde_json::from_slice::<RegisteredClaims>(payload) {
        for now in [0, 1_800_000_000, i64::MAX, i64::MIN] {
            let _ = fixture.validation.check(&claims, now);
        }
    }
});
