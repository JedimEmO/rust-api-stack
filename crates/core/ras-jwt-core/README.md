# ras-jwt-core

Asymmetric JWTs for Rust API Stack services:
signing with a key ID, publishing the public keys as a JWKS document,
and validating tokens against such a document.

A token signed with HMAC can be verified only by a service that holds the secret,
and whoever holds the secret can also sign.
With several services, that puts the power to issue tokens in every one of them.
An asymmetric key splits the two roles:
one issuer holds the private key, and every other service holds public keys only.

`ras-identity-session` builds its asymmetric sessions on this crate,
and `ras-identity-oidc` verifies `id_token`s with it.
Depend on it directly when your tokens have claims of their own.

## Installation

```toml
[dependencies]
ras-jwt-core = "0.1"
```

## Usage

The issuer holds a `KeyRing`, and signs with it:

```rust
use ras_jwt_core::{KeyRing, SignatureAlgorithm, SigningKey, unix_now};
use std::sync::Arc;

let pem = std::fs::read("signing-key.pem")?;
let key = SigningKey::from_pem("2026-12", SignatureAlgorithm::EdDsa, &pem)?;
let ring = Arc::new(KeyRing::new(key));

let token = ring.sign(&serde_json::json!({
    "iss": "https://auth.example.com",
    "aud": "orders",
    "sub": "alice",
    "exp": unix_now() + 600,
}))?;
```

A validating service fetches the issuer's keys and checks tokens against them:

```rust
use ras_jwt_core::{JwtValidator, RemoteJwks, Validation};

let jwks = Arc::new(RemoteJwks::new(
    "https://auth.example.com/.well-known/jwks.json",
    http_client, // an Arc<dyn HttpClient>
));
let validator = JwtValidator::new(jwks, Validation::new("https://auth.example.com", "orders"));

let claims: MyClaims = validator.validate(&token).await?;
```

Notice that the validator is never told which algorithm to expect.
It reads that from the key.

`SigningKey::sign` writes the claims as you give them,
so `exp`, `iss` and `aud` are yours to set.
`Validation::check` requires all three.

## The algorithm belongs to the key

A `VerificationKey` verifies exactly one `SignatureAlgorithm`, fixed when the key is built.
The `alg` header of a token is attacker-controlled,
so it is only ever compared with the key's algorithm, never used to choose one.

This is what stops the algorithm confusion attack.
There, the attacker takes the issuer's *public* key, signs a token with HMAC using that key as the secret,
and writes `HS256` in the header.
A validator that picks the algorithm from the header then verifies the HMAC with the public key, and accepts.
Here `SignatureAlgorithm` has no HMAC variant and no `none`,
so such a token is refused before any key is looked up.

A key gets its algorithm from its type:

| Key | Algorithm |
| --- | --- |
| `OKP` on `Ed25519` | `EdDSA` |
| `EC` on `P-256` | `ES256` |
| `EC` on `P-384` | `ES384` |
| `RSA` with `alg` | That `alg`: `RS256`, `RS384`, `RS512`, `PS256`, `PS384` or `PS512` |
| `RSA` without `alg` | `RS256`, or the default you pass to `from_jwk_with_rsa_default` |

Some providers publish RSA keys without `alg`, which is why the last row exists.
A JWK is refused when it is symmetric (`oct`), marked for encryption,
names an `alg` that contradicts its type or curve,
or is an RSA key shorter than 2048 or longer than 8192 bits.
`KeySet::from_jwks_json` skips such keys and keeps the rest of the document.

## What a validator checks

`JwtValidator::validate` runs these steps and returns the first failure as a `JwtError`:

1. The token is a compact JWS of at most 64 KiB, with canonical base64url and a JSON header.
   A `crit` header is refused.
   The headers `jwk`, `jku`, `x5u` and `x5c` are ignored; keys only come from the key source.
2. `alg` is an asymmetric algorithm on the allow-list of the `Validation`.
3. The token has a `kid`, unless `Validation::allow_missing_kid` is set.
4. The key source knows the `kid`.
5. The key's algorithm equals `alg`.
6. The signature verifies.
7. `exp` has not passed, `nbf` and `iat` are not in the future, `iss` equals the issuer,
   and `aud` contains the audience. Times get a leeway of 60 seconds.

`JwtValidator::verify_signature` stops after step 6 and returns the token,
for claims that need rules of their own.

## Rotating keys

A `KeyRing` holds one key that signs and a list of published keys.
A rotation is three calls, with waiting in between:

```rust
// 1. Publish the next key. It is in the JWKS, and nothing is signed with it yet.
ring.publish(next_key.verification_key())?;

// 2. Once every validator has refreshed its key set, sign with it.
ring.rotate(next_key);

// 3. Once the last token of the old key has expired, remove the old key.
ring.retire("2026-11")?;
```

The waiting matters.
A key that signs before validators have seen it produces tokens they refuse,
and a key removed while its tokens are alive cuts those sessions short.
Wait at least the validators' refresh interval before step 2,
and five minutes more when an HTTP cache is in between, because `jwks_router` lets it keep the document that long,
and the token lifetime plus the clock leeway before step 3.

All three methods take `&self`, so a running service rotates through its `Arc<KeyRing>`.
The ring keeps its state in memory.
Where the private keys are stored, and what triggers a rotation, is up to the service.

With the `axum` feature, `jwks_router(ring)` serves the published keys at `/.well-known/jwks.json`.

## Fetching keys

`RemoteJwks` fetches a JWKS document through an `HttpClient` and caches it.
A token signed by a cached key is verified without any I/O, as long as the set is not due for a refresh.

An unknown `kid` is a different matter, because it has two possible causes.
The issuer may have rotated, in which case we want to fetch.
Or someone is sending made-up key IDs, in which case fetching for each of them
turns our service into a way to hammer the issuer.
So the fetches are limited:

- Concurrent fetches are coalesced into one.
- An unknown `kid` causes at most one fetch per `min_refresh_interval`, 10 seconds by default.
  Within that time the token is refused and nothing is fetched.
- A `kid` that a fetch did not contain is marked unknown for `unknown_kid_ttl`, 60 seconds by default,
  and causes no fetch in that time.

The mark is per `kid`.
A single limit for all unknown key IDs, with nothing else, would let a flood keep a rotated key out.
Here a `kid` that was refused only because of the interval is not marked,
and every fetch replaces the whole set.
A fetch that an attacker provoked therefore also brings in the key a valid token is waiting for.

The set is fetched again when it is older than `refresh_interval`, 15 minutes by default.
The request that notices it waits for the fetch, and the others go on with the old set.
`RemoteJwks::spawn_refresh` does that from a background task, so no request waits for it.
The task fetches at once. After a failed fetch it tries again after `min_refresh_interval`,
and waits twice as long after each further failure, up to its regular period.
A service that starts before its issuer has the keys seconds after the issuer answers.

When a fetch fails, the previous set stays in use.
By default it stays until a fetch succeeds, however long that takes.
A validator that cannot reach the issuer then keeps accepting the tokens of a key the issuer has retired.
`RemoteJwksConfig::with_max_stale` sets a limit: once the set is older, every token is refused until a fetch succeeds.
Set it well above `refresh_interval`, or one failed refresh empties the validator.

## The HTTP client

This crate builds no HTTP client.
`RemoteJwks` takes an `Arc<dyn HttpClient>`, a trait with one method:

```rust
#[async_trait]
impl HttpClient for MyClient {
    async fn execute(
        &self,
        request: http::Request<Vec<u8>>,
    ) -> Result<http::Response<Vec<u8>>, HttpClientError> {
        // send the request; return the status, headers and whole body
    }
}
```

The reason is that the URL often comes from someone else.
A service that lets its customers configure an identity provider fetches from URLs they chose,
and needs a client that refuses private addresses.
A client should not follow redirects, and should bound the response size and the time.

With the `reqwest` feature, `http::ReqwestHttpClient` is a ready implementation
that refuses redirects and limits size and time.
It does not restrict addresses.

## Cargo features

| Feature | Effect |
| --- | --- |
| `rust-crypto` (default) | Signatures from the RustCrypto crates |
| `aws-lc-rs` | Signatures from aws-lc-rs; needs a C toolchain |
| `axum` | `jwks_router` |
| `reqwest` | `ReqwestHttpClient`, with rustls and the ring crypto provider |
| `reqwest-no-provider` | `ReqwestHttpClient` without a crypto provider; rustls uses the one the process installed, and `ReqwestHttpClient::new` panics when there is none |

Neither crypto backend depends on `ring`.
To build on aws-lc-rs alone, turn the default off:

```toml
ras-jwt-core = { version = "0.1", default-features = false, features = ["aws-lc-rs"] }
```

Cargo unifies features across a build, so both backends can end up enabled.
`aws-lc-rs` then wins, and `crypto_backend()` reports which one is in use.
With neither feature, every key constructor fails with `JwtError::NoCryptoBackend`.

## What it does not do

- HMAC tokens. `ras-identity-session` signs those.
- Encrypted tokens (JWE).
- Key generation. `openssl genpkey -algorithm ed25519` writes a key `SigningKey::from_pem` reads.
- Post-quantum signatures. The algorithm is a property of the key,
  so moving to another one is a key rotation and not a protocol change.

## Checks

```bash
cargo test -p ras-jwt-core --all-features --locked
cargo clippy -p ras-jwt-core --all-targets --all-features --locked -- -D warnings
```

The fuzz targets are in [`fuzz/`](fuzz/README.md).
