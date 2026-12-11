# ras-identity-oidc

OpenID Connect sign-in for Rust API Stack services.
It runs the authorization code flow with PKCE against any provider that publishes a discovery document,
and verifies the `id_token` signature through the provider's JWKS.

You configure an issuer, a client ID and a redirect URI.
The endpoints and the signing keys come from discovery,
so Google, Microsoft Entra, Keycloak and Dex need the same four values.

`ras-identity-oauth2` covers providers that speak OAuth2 without OpenID Connect.
It checks the claims of an `id_token` but not its signature.
For an OpenID Connect provider, use this crate.

## Installation

```toml
[dependencies]
ras-identity-oidc = { version = "0.1", features = ["reqwest"] }
```

## Usage

```rust
use ras_identity_oidc::{
    InMemoryStateStore, LoginCallback, LoginRequest, OidcProvider, OidcProviderConfig,
    ReqwestHttpClient,
};
use std::sync::Arc;

let oidc = OidcProvider::new(
    Arc::new(ReqwestHttpClient::new()?),
    Arc::new(InMemoryStateStore::new()),
);
oidc.add_provider(
    OidcProviderConfig::new(
        "google",                                // the ID you register it under
        "https://accounts.google.com",           // the issuer
        std::env::var("GOOGLE_CLIENT_ID")?,
        "https://app.example.com/auth/callback", // the redirect URI
    )
    .with_client_secret(std::env::var("GOOGLE_CLIENT_SECRET")?),
)?;

// 1. Start the login.
let redirect = oidc.start_login("google", LoginRequest::new()).await?;
// Set `redirect.binding` in an HttpOnly, Secure, SameSite=Lax cookie,
// then redirect the browser to `redirect.url`.

// 2. On the callback, pass the query parameters and the cookie back in.
let callback = LoginCallback::new(query.state, query.code).with_binding(binding_from_cookie);
let login = oidc.complete_login("google", callback).await?;

println!("{} at {}", login.subject, login.issuer);
```

`LoginCallback` deserializes from the callback's query string,
so the `error` and `iss` parameters come along when the provider sends them.

The binding cookie needs `SameSite=Lax`, not `Strict`.
The callback is a top-level redirect from the provider's site,
and the browser leaves `Strict` cookies off that request.

## The result of a login

`complete_login` returns an `OidcLogin`.
The user is the pair of `issuer` and `subject`.
A subject is unique only within its issuer,
so two users at two providers can share one.

`claims` holds the verified claims of the `id_token`:
the standard ones as fields, and everything else in `claims.additional`.
`context` returns whatever you attached with `LoginRequest::with_context`, such as the page to return to.
`tokens` holds the raw `id_token` and the access and refresh tokens the provider issued.

An email address is not an identity.
Providers reassign addresses, and some let users set one freely.
Read `claims.email_verified` before using `claims.email` for anything,
and key accounts on the issuer and subject.

The UserInfo endpoint is not called.
Everything in an `OidcLogin` comes from the signed `id_token`.

## Issuing a session

`OidcProvider` implements `IdentityProvider` under the ID `"oidc"`,
so `ras-identity-session` can turn a callback into a session:

```rust
session_service.register_provider(Box::new(oidc.clone())).await;

let jwt = session_service
    .begin_session("oidc", serde_json::json!({
        "provider_id": "google",
        "state": query.state,
        "code": query.code,
        "binding": binding_from_cookie,
    }))
    .await?;
```

The identity has the provider ID `oidc:google` and the `sub` claim as its subject,
so the session's user ID is `oidc:google:<sub>`.
Its metadata holds `issuer`, `email_verified`,
and the claims you name with `OidcProviderConfig::with_metadata_claims`.
Other claims stay out of the session token.

## What a login checks

`complete_login` fails unless all of these hold. They are checked in this order.

- **State.** The `state` parameter names a pending login.
  The login is removed from the store when it is looked up,
  so a `state` works once, even when a later check fails.
- **Scope of the login.** It has not expired, and it was started for this provider,
  with the issuer, client ID and redirect URI the provider has at the callback.
- **Binding.** The callback presents the binding of the login, compared in constant time.
  This stops login CSRF, where an attacker gets a victim to finish the attacker's login.
- **The `iss` response parameter** (RFC 9207) equals the issuer when it is present.
  It must be present when the discovery document announces it.
- **PKCE.** The token request carries the verifier for the `S256` challenge of this login. PKCE is always on.
- **The signature.** The `id_token` is signed by a key from the provider's JWKS.
  The key is chosen by `kid`, and the algorithm is the key's, not the header's.
  A header that names another algorithm, an HMAC algorithm or `none` is refused,
  and so is an algorithm outside `allowed_algorithms`.
- **The claims.** `iss` equals the issuer.
  `aud` contains the client ID; with several audiences `azp` must be present,
  and an `azp` must always equal the client ID.
  `exp` has not passed and `iat` is not in the future, with a leeway of 60 seconds.
  `nonce` equals the one sent with this login.
  `sub` is present.
  `at_hash` matches the access token when the token carries one.

`OidcError::InvalidIdToken` carries an `IdTokenError` that says which check failed.
A callback with an `error` from the provider fails with that error code;
the description goes to the log.

## Discovery

The discovery document is fetched from `<issuer>/.well-known/openid-configuration`
at the first login, and cached for an hour.
`OidcProvider::metadata(provider_id)` fetches it on demand,
which is a good check to run at start-up.

A document is refused when its `issuer` is not the configured one, character for character.
A trailing slash counts.
Every endpoint in it must be an `https://` URL.
`OidcProviderConfig::allow_insecure_endpoints` lifts that for a provider on your own machine.

When a refresh fails, the previous document stays in use.
After a failed attempt, no new one is made for 10 seconds, so a broken issuer is not fetched once per login.

## Keys

The provider's keys are held in a `RemoteJwks` from `ras-jwt-core`, one per provider.
Tokens signed by a cached key need no request.
A token with an unknown `kid` causes a fetch, at most once per 10 seconds,
so a stream of tokens with made-up key IDs costs the provider one request per interval.
The [`ras-jwt-core` README](../../core/ras-jwt-core/README.md#fetching-keys) describes the limits,
and `OidcSettings::jwks` changes them.

## The HTTP client

`OidcProvider::new` takes an `Arc<dyn HttpClient>`, and every request goes through it:
discovery, the token exchange and the key fetches.
The crate builds no client of its own.

With the `reqwest` feature, `ReqwestHttpClient` is a ready one.
It refuses redirects and limits response size and time, which is enough for issuers you chose yourself.

It is not enough when your users choose the issuer.
The issuer URL then decides where your server sends requests,
and an internal address is a valid URL.
Implement `HttpClient` over a client that resolves the address, refuses private ranges,
and connects to the address it checked.

## Pending logins

Between the redirect and the callback, a login is a `PendingLogin` in an `OidcStateStore`.
`InMemoryStateStore` keeps up to 10 000 of them in one process.
With several instances behind one callback URL, implement the trait over a shared store:

```rust
#[async_trait]
impl OidcStateStore for MyStore {
    async fn store(&self, login: PendingLogin) -> OidcResult<()> { /* insert by login.state */ }
    async fn take(&self, state: &str) -> OidcResult<Option<PendingLogin>> { /* delete and return */ }
}
```

`take` must remove and return in one atomic step, such as `DELETE ... RETURNING`.
That is what makes a `state` single use when two callbacks race.
`PendingLogin` implements `Serialize` and `Deserialize`.
It contains the PKCE verifier, so treat the stored rows as secrets.

## Cargo features

| Feature | Effect |
| --- | --- |
| `rust-crypto` (default) | Signature verification from the RustCrypto crates |
| `aws-lc-rs` | Signature verification from aws-lc-rs; wins when both are enabled |
| `reqwest` | `ReqwestHttpClient`, with rustls and the ring crypto provider |
| `reqwest-no-provider` | `ReqwestHttpClient` without a crypto provider; rustls uses the one the process installed, and `ReqwestHttpClient::new` panics when there is none |

Without `reqwest`, the crate has no HTTP client and no TLS stack in its dependencies.
Neither crypto backend depends on `ring`.

## What it does not do

- Other flows than the authorization code flow: no implicit flow, no device flow, no refresh.
- UserInfo requests, logout, and dynamic client registration.
- Client authentication with `private_key_jwt` or mutual TLS.
  The methods are `client_secret_basic`, `client_secret_post` and `none`.
- Encrypted `id_token`s.

## Checks

```bash
cargo test -p ras-identity-oidc --all-features --locked
cargo clippy -p ras-identity-oidc --all-targets --all-features --locked -- -D warnings
```

The tests run against an issuer inside the test process, which signs with real keys.
One ignored test signs in at [Dex](https://dexidp.io/) and needs Docker;
`tests/dex_login.rs` has the commands.
