#![no_main]
//! The compact JWS parser on arbitrary text: it must return, never panic.

use libfuzzer_sys::fuzz_target;
use ras_jwt_core::parse_token;

fuzz_target!(|data: &[u8]| {
    let Ok(token) = std::str::from_utf8(data) else {
        return;
    };
    if let Ok(parsed) = parse_token(token) {
        // A parsed header never yields a symmetric algorithm or `none`.
        if let Ok(algorithm) = parsed.header.algorithm() {
            assert_eq!(algorithm.as_str(), parsed.header.alg);
            assert!(!parsed.header.alg.starts_with("HS"));
            assert!(!parsed.header.alg.eq_ignore_ascii_case("none"));
        }
    }
});
