# ras-identity-session

JWT sessions for Rust API Stack services.
`SessionService` turns a login verified by an `IdentityProvider` into a signed JWT,
and `JwtAuthProvider` lets the generated services accept that JWT as their `AuthProvider`.

Tokens are signed in one of two ways.
With HMAC (`HS256`, `HS384` or `HS512`), one shared secret both signs and verifies.
With an asymmetric key (`EdDSA` on Ed25519, or `ES256`), the issuer holds the private key,
and other services verify through its published JWKS.

The service does not issue refresh tokens.
It verifies its own tokens only;
for an OpenID Connect provider's `id_token`, see `ras-identity-oidc`.

## Installation

```toml
[dependencies]
ras-identity-session = "0.6"
ras-identity-local = "0.3" # or another IdentityProvider
```

## Usage

```rust
use ras_identity_local::LocalUserProvider;
use ras_identity_session::{JwtAuthProvider, SessionConfig, SessionService};
use std::sync::Arc;

let provider = LocalUserProvider::new();
provider
    .add_user("alice".to_string(), "correct-horse-battery-staple".to_string(), None, None)
    .await?;

// A random secret of at least 32 bytes, for instance from `openssl rand -hex 32`.
let session_config = SessionConfig::new(
    std::env::var("JWT_SECRET")?,
    "my-service", // iss
    "my-service", // aud
)?;
let session_service = Arc::new(SessionService::new(session_config)?);
session_service.register_provider(Box::new(provider)).await;

let token = session_service
    .begin_session(
        "local",
        serde_json::json!({
            "username": "alice",
            "password": "correct-horse-battery-staple"
        }),
    )
    .await?;

let claims = session_service.verify_session(&token).await?;
assert_eq!(claims.sub, "local:alice");

// Pass this to a generated service builder's `auth_provider(...)`.
let auth_provider = JwtAuthProvider::new(session_service.clone());
```

`begin_session` takes the provider ID and that provider's login payload.
To put permissions into the token, attach a `UserPermissions` source
with `SessionService::with_permissions` before wrapping the service in an `Arc`.
Without one, tokens carry no permissions.

## User IDs

A subject is only unique within the identity provider that issued it.
The local user `alice` and an OAuth2 account whose subject is also `alice` are different people.
So the session's user ID is the provider ID and the subject together,
`"<provider_id>:<subject>"`: `local:alice`, or `oauth2:google:12345` for a Google sign-in through `ras-identity-oauth2`.
`ras_identity_session::user_id(&identity)` builds it from a `VerifiedIdentity`.

The JWT `sub` claim holds this user ID,
and `JwtAuthProvider` hands it to your handlers as `AuthenticatedUser::user_id`.
Key ownership and other per-user data on it, never on the bare subject or the username.
The per-user session cap counts by the same ID,
so a login at one provider never evicts a session that belongs to another provider's user.

Two rules keep the user ID unambiguous.
`register_provider` panics on a provider ID that is empty or contains `:`,
so the text before the first `:` always names the provider that verified the login.
And `begin_session` refuses an identity whose `provider_id` is neither the registered ID
nor a sub-namespace of it such as `oauth2:google` under `oauth2`,
so one provider cannot mint another provider's users.

If one person should keep one account across several providers,
map these user IDs to your own account ID in your application.
The session service does not link identities.

## Sessions in a tenant

A session starts without a tenant.
`switch_tenant` exchanges it for one that is limited to a tenant,
with the permissions your `TenantPermissions` source gives the user there:

```rust
let session_service = SessionService::new(session_config)?
    .with_tenant_permissions(Arc::new(members));

let token = session_service.switch_tenant(&token, "acme").await?;
```

The new session replaces the old one and keeps its expiry.
A user who is not a member gets `SessionError::NotATenantMember`, whether the tenant exists or not.
`JwtAuthProvider` hands the tenant to your handlers as `AuthenticatedUser::tenant`.

Permissions are not reloaded into a token.
When a member is removed or loses a permission, change the membership first
and then call `end_tenant_sessions(user_id, tenant)`.

The [tenancy guide](https://github.com/JedimEmO/rust-api-stack/blob/master/documentation/src/tenancy.md)
shows the services that require such a session.

## Configuration

`SessionConfig::new(secret, issuer, audience)` returns a config with these defaults:

| Field | Default | Meaning |
|---|---|---|
| `jwt_ttl` | 24 hours | Token lifetime, a `std::time::Duration`. At least one second. |
| `algorithm` | `JwtAlgorithm::HS256` | HMAC algorithm. Tokens with any other `alg` header are rejected. Not used with a key ring. |
| `enforce_active_sessions` | `true` | Keep a registry of live sessions, so they can be revoked. |
| `max_sessions_per_user` | 32 | Sessions per user in the registry; the oldest is evicted at the cap. |
| `iss`, `aud` | the arguments | Written into each token and required to match on verify. |

Change a field with struct update syntax, for example
`SessionConfig { jwt_ttl: std::time::Duration::from_secs(3600), ..config }`.
`SessionService::new` validates the config again, so an invalid edit fails there.

The secret is used as raw bytes; a hex string is not decoded.
Validation requires at least 32 bytes after trimming whitespace,
at least 10 distinct byte values, and no run of 8 or more identical bytes.
It also rejects secrets that contain placeholder words such as `secret`, `password`, `example` or `change-me`.
`SessionConfig`'s `Debug` output redacts the secret.

`iss` and `aud` are required by default,
so a token minted by another service that shares the secret is rejected here.
`SessionConfig::new_unscoped(secret)` and `allow_unscoped_tokens()` opt out;
use them only for a single service whose secret is never shared.

## Signing with asymmetric keys

A shared secret works while one service both issues and verifies.
With several services it becomes a liability:
every service that verifies a token holds the secret, and can therefore also sign one.

`SessionService::with_key_ring` signs with a private key instead.

```rust
use ras_identity_session::{KeyRing, SessionConfig, SessionService, SignatureAlgorithm, SigningKey};
use std::sync::Arc;

// A PKCS#8 key, for instance from `openssl genpkey -algorithm ed25519`.
let pem = std::fs::read("session-key.pem")?;
let key = SigningKey::from_pem("2026-12", SignatureAlgorithm::EdDsa, &pem)?;
let ring = Arc::new(KeyRing::new(key));

let config = SessionConfig::new_asymmetric("https://auth.example.com", "orders")?;
let session_service = Arc::new(SessionService::with_key_ring(config, ring.clone())?);
```

Everything else stays the same: `begin_session`, `verify_session`, `end_session` and `JwtAuthProvider`.
The token header carries the key's ID and algorithm,
and `SignatureAlgorithm::Es256` with a P-256 key works the same way.

`SessionConfig::new_asymmetric` leaves `jwt_secret` empty.
`SessionService::new` refuses such a config,
so an asymmetric setup cannot fall back to HMAC with an empty secret.

### Publishing the keys

Other services need the public keys.
With the `axum` feature, `jwks_router` serves them at `/.well-known/jwks.json`:

```rust
use ras_identity_session::jwks_router;

let app = axum::Router::new().merge(jwks_router(ring.clone()));
```

Without axum, `ring.jwks()` returns the document, and it serializes with serde.

### Verifying in another service

A service that did not issue the tokens verifies them with a `SessionValidator`.
It holds public keys only.

```rust
use ras_identity_session::{JwksAuthProvider, RemoteJwks, ReqwestHttpClient, SessionValidator};

let jwks = Arc::new(RemoteJwks::new(
    "https://auth.example.com/.well-known/jwks.json",
    Arc::new(ReqwestHttpClient::new()?), // needs the `reqwest` feature
));
jwks.spawn_refresh();

let validator = SessionValidator::new(jwks, "https://auth.example.com", "orders");
let auth_provider = JwksAuthProvider::new(validator);
```

`JwksAuthProvider` is an `AuthProvider`, like `JwtAuthProvider`, and goes to the same builder method.
`RemoteJwks::new` takes any `HttpClient`; `ReqwestHttpClient` is one implementation.

There is one difference from verifying in the issuer: this side has no session registry.
A session the issuer ended with `end_session` stays valid here until its token expires.
Keep `jwt_ttl` short when sessions are verified this way.

The audience matters more here, too.
A `SessionValidator` for `orders` refuses a token issued for `billing`,
so issue each service its own audience and a stolen token is useful in one place only.

### Rotating keys

A rotation is three calls on the `KeyRing`, spread over time:

```rust
ring.publish(next_key.verification_key())?; // in the JWKS, not signing yet
// wait until every validator has refreshed its key set
ring.rotate(next_key);                      // new sessions are signed with it
// wait for `jwt_ttl`, plus a minute of clock leeway
ring.retire("2026-11")?;                    // the old key's sessions are refused
```

Sessions signed by the old key keep verifying until it is retired,
in the issuer and in every `SessionValidator`.
The [`ras-jwt-core` README](../../core/ras-jwt-core/README.md#rotating-keys) explains the waiting,
and how a validator limits its key fetches.

### The algorithm is pinned to the key

Every published key verifies exactly one algorithm.
A token whose header names another one is refused, and so is `alg: none`.
A service built with `with_key_ring` refuses every HMAC token,
including one "signed" with the public key as the HMAC secret.

## Verification

`verify_session` checks, in order:

1. The token has three segments, its `alg` matches the configured algorithm,
   and its HMAC signature is valid. The signature is compared in constant time.
   With a key ring, the `kid` names a published key, `alg` is that key's algorithm,
   and the signature verifies under it.
2. `exp` is in the future. There is no leeway on expiry.
3. `iat`, and `nbf` when present, are no more than 60 seconds in the future.
4. `iss` and `aud` match the configured values, when configured.
5. With `enforce_active_sessions`, the token's `jti` is still in the session registry.

`JwtAuthProvider` maps an expired token to `AuthError::TokenExpired`
and every other failure to `AuthError::InvalidToken`.
It builds the `AuthenticatedUser` from the `sub`, `permissions` and `metadata` claims,
so `user_id` is the provider-scoped user ID described above.

## Sessions and revocation

With `enforce_active_sessions` on, `begin_session` records each token's `jti`,
and `end_session(jti)` removes it, so the token stops working at once:

```rust
let claims = session_service.verify_session(&token).await?;
session_service.end_session(&claims.jti).await;
```

There is no call that ends all of one user's sessions.

The registry lives in process memory.
A restart ends every session,
and in a deployment with several instances, each instance accepts only the tokens it issued.
Turn `enforce_active_sessions` off to accept any valid, unexpired token on any instance;
`end_session` then has no effect, and a token stays valid until `exp`.

Expired sessions are removed from the registry lazily,
at most once a minute, when `begin_session` or `verify_session` runs.
Call `start_cleanup_task(interval)` on the `Arc<SessionService>` to sweep them during quiet periods too.

## Permissions are fixed at login

The permissions from the `UserPermissions` source are copied into the token when the session begins.
They are not reloaded on verify.
A permission change therefore reaches a user at their next login,
or sooner if you end the session and they sign in again.
Keep `jwt_ttl` short when permissions change often and revocation is off.

## JWT claims

- `sub`: the user ID, `"<provider_id>:<subject>"`.
- `exp` and `iat`: expiry and issue time, in Unix seconds. `nbf` is read when present but never written.
- `iss` and `aud`: the configured issuer and audience, when set. `aud` is a single string.
- `jti`: a random UUID that identifies the session.
- `provider_id`: the identity provider that verified the login, such as `local` or `oauth2:google`.
- `email`, `display_name`, `permissions` and `metadata`, from the identity and the permission source.

The claims are signed, not encrypted.
Anyone holding the token can read them, so keep secrets out of identity metadata.

## Cargo features

| Feature | Effect |
| --- | --- |
| `rust-crypto` (default) | Asymmetric signatures from the RustCrypto crates |
| `aws-lc-rs` | Asymmetric signatures from aws-lc-rs; wins when both are enabled |
| `axum` | `jwks_router` |
| `reqwest` | `ReqwestHttpClient`, with rustls and the ring crypto provider |
| `reqwest-no-provider` | `ReqwestHttpClient` without a crypto provider; rustls uses the one the process installed, and `ReqwestHttpClient::new` panics when there is none |

HMAC signing needs none of them.
To build on aws-lc-rs alone:

```toml
ras-identity-session = { version = "0.6", default-features = false, features = ["aws-lc-rs"] }
```

## Checks

```bash
cargo test -p ras-identity-session --all-features --locked
cargo clippy -p ras-identity-session --all-targets --all-features --locked -- -D warnings
```
