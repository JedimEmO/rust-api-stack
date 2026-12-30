# Signing in with OpenID Connect

`ras-identity-oidc` signs users in through an OpenID Connect provider,
such as Google, Microsoft Entra, Keycloak or Dex.
This page walks through one login, and then through the two decisions the crate leaves to you:
which HTTP client makes the requests, and where pending logins are kept.

You need a client registered with the provider: a client ID, a client secret and a redirect URI.
At the end you have the user's issuer and subject, and a session token if you want one.

## Configure a provider

Only the issuer is configured.
The authorization endpoint, the token endpoint and the signing keys come from the provider's discovery document.

```rust,ignore
use ras_identity_oidc::{InMemoryStateStore, OidcProvider, OidcProviderConfig, ReqwestHttpClient};
use std::sync::Arc;

let oidc = OidcProvider::new(
    Arc::new(ReqwestHttpClient::new()?),
    Arc::new(InMemoryStateStore::new()),
);
oidc.add_provider(
    OidcProviderConfig::new(
        "google",
        "https://accounts.google.com",
        client_id,
        "https://app.example.com/auth/callback",
    )
    .with_client_secret(client_secret),
)?;
```

The first argument is the ID you refer to the provider by.
One `OidcProvider` holds any number of them, and `add_provider` works while the service runs.

The issuer must match the provider's own spelling exactly, trailing slash included.
Call `oidc.metadata("google").await?` at start-up to find a wrong one before a user does.

## Start a login

```rust,ignore
use ras_identity_oidc::LoginRequest;

let redirect = oidc
    .start_login("google", LoginRequest::new().with_context(json!({ "return_to": "/orders" })))
    .await?;
```

Set `redirect.binding` in a cookie that is `HttpOnly`, `Secure` and `SameSite=Lax`,
and redirect the browser to `redirect.url`.

The binding may look like one random value too many, next to `state`.
They guard against different things.
The `state` ties the callback to a login the server started.
The binding ties it to the *browser* that started it;
without it, an attacker can start a login and get a victim to finish it, signed in as the attacker.

The context is stored with the pending login and handed back at the end.
It never travels through the browser, which makes it a safe place for the return URL.

## Complete the login

The provider redirects the browser to the redirect URI with `state` and `code` in the query string.

```rust,ignore
use ras_identity_oidc::LoginCallback;

let mut callback = LoginCallback::new(query.state, query.code).with_binding(binding_cookie);
callback.iss = query.iss;
let login = oidc.complete_login("google", callback).await?;

let account = (login.issuer.as_str(), login.subject.as_str());
```

Pass on the `iss` parameter whenever the query string has one.
Some providers announce that they always send it, and a login without it is then refused.

Observe that the account is the issuer and the subject together.
A subject is only unique within its issuer.
An email address is not an identifier at all:
check `login.claims.email_verified` before using `login.claims.email`, and never key an account on it.

`complete_login` exchanges the code, then verifies the `id_token`:
its signature against the provider's published keys, and its issuer, audience, expiry and nonce.
The [crate README](https://github.com/JedimEmO/rust-api-stack/blob/master/crates/identity/ras-identity-oidc/README.md#what-a-login-checks)
lists every check in order.

A `state` works once.
A second callback with the same `state` fails with `OidcError::StateNotFound`,
whether the first one succeeded or not.

## Issue a session

`OidcProvider` is an `IdentityProvider` with the ID `"oidc"`.
Register a clone with the session service, and pass the callback to `begin_session`
in place of calling `complete_login` yourself:

```rust,ignore
session_service.register_provider(Box::new(oidc.clone())).await;

let jwt = session_service
    .begin_session("oidc", json!({
        "provider_id": "google",
        "state": query.state,
        "code": query.code,
        "binding": binding_cookie,
        "iss": query.iss,
    }))
    .await?;
```

The session's user ID is `oidc:google:<sub>`.
The login's `context` and the provider's tokens are not returned this way;
call `complete_login` yourself when you need them.

## Choosing the HTTP client

The crate builds no HTTP client.
Every request, from discovery to the key fetches, goes through the `HttpClient` you pass in.

`ReqwestHttpClient`, behind the `reqwest` feature, refuses redirects and limits response size and time.
Use it when you chose the issuers yourself.

When your users configure the issuer, they also choose where your server sends requests,
and `https://10.0.0.1/` is a perfectly valid issuer URL.
Implement the trait over a client that resolves the host, refuses private and loopback addresses,
and connects to the address it checked:

```rust,ignore
#[async_trait]
impl HttpClient for HardenedClient {
    async fn execute(
        &self,
        request: http::Request<Vec<u8>>,
    ) -> Result<http::Response<Vec<u8>>, HttpClientError> {
        // resolve, check the address, send without following redirects
    }
}
```

## Keeping pending logins

A login is pending between the redirect and the callback.
`InMemoryStateStore` keeps pending logins in one process,
so with two instances the callback must reach the instance that started the login.

To share them, implement `OidcStateStore` over your database.
It has two methods, `store` and `take`.
`take` must delete the row and return it in one atomic step;
that is what keeps a `state` single use when two callbacks arrive at once.

## Building without ring

The crate has two crypto backends, and neither depends on `ring`.
To use aws-lc-rs alone, and reqwest without a crypto provider compiled in:

```toml
ras-identity-oidc = { version = "0.1", default-features = false, features = ["aws-lc-rs", "reqwest-no-provider"] }
```

Install a rustls crypto provider in the process before building a `ReqwestHttpClient`;
without one, `ReqwestHttpClient::new` panics.
