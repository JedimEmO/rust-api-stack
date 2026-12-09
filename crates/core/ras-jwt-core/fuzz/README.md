# Fuzz targets for ras-jwt-core

Three [cargo-fuzz](https://github.com/rust-fuzz/cargo-fuzz) targets for the code that reads input another party controls.

| Target | Input | Must hold |
| --- | --- | --- |
| `parse_token` | A token as text | `parse_token` returns; no parsed header maps to an HMAC algorithm or `none` |
| `validate_token` | Header, payload and signature bytes, separated by newlines | No token is accepted; the claim rules return for any payload |
| `parse_jwks` | A JWKS document | Parsing returns; every key that comes out has one pinned asymmetric algorithm |

Run a target from this directory, with a nightly toolchain:

```bash
cargo +nightly fuzz run validate_token corpus/validate_token seeds/validate_token -- -max_total_time=60
```

`seeds/` holds a few well-formed inputs to start from.
`corpus/`, `artifacts/` and `target/` are written by the fuzzer and are not committed.

The crate is not a member of the repository workspace, because cargo-fuzz builds with its own compiler flags.
