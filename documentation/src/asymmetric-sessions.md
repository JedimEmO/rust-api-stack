# Asymmetric sessions and JWKS

A session token signed with HMAC is verified with the same secret that signed it.
That is fine for one service.
With several, every service that verifies tokens holds the secret,
and a break-in at any of them lets the attacker issue tokens for all.

With an asymmetric key, one issuer signs, and everyone else holds public keys.
This page sets up an issuer and a validating service, and then rotates the key.

## The issuer

The issuer signs with a `KeyRing`: one private key that signs, and the public keys it publishes.

```rust,ignore
use ras_identity_session::{
    KeyRing, SessionConfig, SessionService, SignatureAlgorithm, SigningKey, jwks_router,
};

let pem = std::fs::read("session-key.pem")?;
let key = SigningKey::from_pem("2026-12", SignatureAlgorithm::EdDsa, &pem)?;
let ring = Arc::new(KeyRing::new(key));

let config = SessionConfig::new_asymmetric("https://auth.example.com", "orders")?;
let session_service = Arc::new(SessionService::with_key_ring(config, ring.clone())?);

let app = axum::Router::new().merge(jwks_router(ring.clone()));
```

`openssl genpkey -algorithm ed25519 -out session-key.pem` writes a key in the right format.
The first argument to `from_pem` is the key ID; it ends up in every token's `kid` header,
so give each key its own.

`jwks_router` needs the `axum` feature, and serves the public keys at `/.well-known/jwks.json`.
Logins and `JwtAuthProvider` work as they do with HMAC.

## A validating service

```rust,ignore
use ras_identity_session::{JwksAuthProvider, RemoteJwks, ReqwestHttpClient, SessionValidator};

let jwks = Arc::new(RemoteJwks::new(
    "https://auth.example.com/.well-known/jwks.json",
    Arc::new(ReqwestHttpClient::new()?),
));
jwks.spawn_refresh();

let auth = JwksAuthProvider::new(SessionValidator::new(
    jwks,
    "https://auth.example.com", // the issuer to trust
    "orders",                   // this service's audience
));

let app = OrderServiceBuilder::new(OrderServiceImpl).auth_provider(auth).build();
```

Notice that nothing here names an algorithm or a secret.
The validator reads the algorithm from each published key,
and refuses a token whose header claims another one.
That includes `alg: none`, and an HMAC token signed with the public key as its secret.

By default the validating side does not know which sessions ended.
A session ended at the issuer keeps working here until its token expires,
so set a short `jwt_ttl` on the issuer.
When this service can reach the issuer's session store,
`SessionValidator::with_session_store` makes it ask there as well.

## Rotating the key

Rotation has an order, and the order has a reason.
A validator only knows the keys it has fetched.
A key that starts signing before validators have fetched it produces tokens they refuse.

So publish first, sign later, and remove last:

```rust,ignore
// The next key appears in the JWKS. The current key still signs.
ring.publish(next_key.verification_key())?;

// After five minutes, so that every validator has fetched it: sign with the next key.
ring.rotate(next_key);

// After `jwt_ttl`, plus a minute for clock differences: drop the old key.
ring.retire("2026-11")?;
```

All three calls take `&self`, so a running service makes them on its shared `Arc<KeyRing>`.
The ring lives in memory.
Storing the private keys, and deciding when to rotate, belongs to your service.

## What happens with an unknown key ID

If a token arrives with a `kid` the validator has not seen, the issuer may have rotated,
so the validator fetches the JWKS again.
Left at that, anyone could make the validator fetch at will by sending made-up key IDs.

`RemoteJwks` therefore fetches for unknown key IDs at most once per 10 seconds,
and remembers for a minute each key ID that a fetch did not contain.
Tokens from known keys are verified from the cache throughout, with no request at all.
The [`ras-jwt-core` README](https://github.com/JedimEmO/rust-api-stack/blob/master/crates/core/ras-jwt-core/README.md#fetching-keys)
has the details, and `RemoteJwksConfig` holds the intervals.

## Tokens with claims of your own

`SessionValidator` reads the claims `SessionService` writes.
For tokens with another shape, use `ras-jwt-core` directly:
`KeyRing::sign` takes any serializable claims,
and `JwtValidator::validate::<C>` returns them as your own type after the same checks.

## Choosing a crypto backend

Asymmetric signatures come from the RustCrypto crates by default.
The `aws-lc-rs` feature selects aws-lc-rs, and wins when both are enabled:

```toml
ras-identity-session = { version = "0.6", default-features = false, features = ["aws-lc-rs", "axum"] }
```

Neither backend depends on `ring`.
