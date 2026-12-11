#![no_main]
//! JWKS documents from another party: parsing must return, never panic, and must
//! never produce a key without a pinned asymmetric algorithm.

use libfuzzer_sys::fuzz_target;
use ras_jwt_core::{KeySet, MAX_JWKS_KEYS, SignatureAlgorithm};

fuzz_target!(|data: &[u8]| {
    if let Ok(keys) = KeySet::from_jwks_json(data) {
        assert!(keys.len() <= MAX_JWKS_KEYS);
        for key in keys.keys() {
            assert!(SignatureAlgorithm::ALL.contains(&key.algorithm()));
            assert_eq!(key.jwk().alg.as_deref(), Some(key.algorithm().as_str()));
            assert_ne!(key.jwk().kty, "oct");
        }
        // The set serializes back to a document that parses to the same keys.
        let document = serde_json::to_vec(&keys.jwks()).unwrap();
        assert_eq!(KeySet::from_jwks_json(&document).unwrap().len(), keys.len());
    }
});
