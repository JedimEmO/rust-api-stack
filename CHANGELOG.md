# Changelog

Notable changes to the crates in this repository.
Each crate has its own version;
[VERSIONING.md](VERSIONING.md) says which changes bump which part.

## [Unreleased]

## 2026-12-09

| Crate | Version |
| --- | --- |
| `ras-auth-core` | 0.3.1 |
| `ras-file-macro` | 0.3.1 |
| `ras-identity-oidc` | 0.1.0, new |
| `ras-identity-session` | 0.4.1 |
| `ras-jsonrpc-core` | 0.3.1 |
| `ras-jsonrpc-macro` | 0.4.1 |
| `ras-jwt-core` | 0.1.0, new |
| `ras-rest-macro` | 0.4.1 |
| `ras-transport-core` | 0.2.1 |

### Added

- `ras-auth-core` 0.3.1: `AuthProvider::authenticate_request(token, &http::Extensions)`.
  The generated servers call it for every credential on an HTTP request,
  so a provider can read what a tower or axum layer attached, such as a mutual-TLS peer identity.
  The default calls `authenticate`; existing providers compile and behave as before.
- `ras-auth-core` 0.3.1: `authorize_request_with_extensions` and `resolve_caller_with_extensions`.
  `authorize_request` and `resolve_caller` are unchanged and pass empty extensions.
- `ras-rest-macro` 0.4.1, `ras-jsonrpc-macro` 0.4.1, `ras-file-macro` 0.3.1:
  the generated servers pass the request's extensions to the auth provider,
  on endpoints and on the gated docs and explorer routes.
- `ras-rest-macro` 0.4.1: the endpoint option `extensions: true` passes `axum::http::Extensions` to the handler, after the headers.
- `ras-transport-core` 0.2.1: the `reqwest-no-provider` feature builds `ReqwestTransport` without the ring crypto provider.
  rustls uses the provider the process installed; without one, `ReqwestTransport::new()` panics.
  The `reqwest` feature still compiles ring in.
- `ras-rest-macro` 0.4.1, `ras-jsonrpc-macro` 0.4.1, `ras-file-macro` 0.3.1:
  the `reqwest-no-provider` feature generates the same client `build()` as `reqwest`, on top of `ras-transport-core/reqwest-no-provider`.
- `ras-jsonrpc-core` 0.3.1 re-exports the `ras-auth-core` additions.
- `ras-identity-oidc` 0.1.0, a crate: OpenID Connect sign-in with discovery, PKCE, state and nonce.
  The `id_token` signature is verified through the provider's JWKS, with the key chosen by `kid` and the algorithm taken from the key.
  `OidcProvider::complete_login` returns the issuer, the subject and the verified claims,
  and `OidcProvider` implements `IdentityProvider` under the ID `oidc`.
  Requests go through an injected `HttpClient`, and pending logins live in an `OidcStateStore`.
- `ras-jwt-core` 0.1.0, a crate: `SigningKey` and `KeyRing` sign JWTs with EdDSA, ES256, ES384 or RSA under a key ID;
  `KeyRing::jwks` and `jwks_router` (feature `axum`) publish the public keys;
  `JwtValidator` validates against a `KeySource`, which is a `KeySet`, a `KeyRing` or a `RemoteJwks`.
  Each key verifies one algorithm. A token whose header names another one, an HMAC algorithm or `none` is refused.
- `ras-jwt-core` 0.1.0: `RemoteJwks` caches a fetched JWKS, coalesces concurrent fetches,
  fetches for unknown key IDs at most once per interval, and remembers unknown key IDs per ID.
- `ras-jwt-core` 0.1.0: `RemoteJwks::spawn_refresh` refreshes from a background task.
  After a failed fetch it retries after `min_refresh_interval` and doubles the wait up to its regular period.
- `ras-jwt-core` 0.1.0: `RemoteJwksConfig::with_max_stale` limits how long a key set stays in use while fetches fail.
  Without it the previous set is kept until a fetch succeeds.
- `ras-jwt-core` 0.1.0: the features `rust-crypto` (default) and `aws-lc-rs` select the crypto backend. Neither depends on ring.
  `reqwest` and `reqwest-no-provider` add `ReqwestHttpClient`.
- `ras-identity-session` 0.4.1: `SessionService::with_key_ring` signs sessions with a `KeyRing`,
  and `SessionConfig::new_asymmetric` builds the config for it.
  Sessions of a rotated-out key verify until `KeyRing::retire` removes it.
- `ras-identity-session` 0.4.1: `SessionValidator` and `JwksAuthProvider` verify sessions in a service that did not issue them, from a JWKS.
- `ras-identity-session` 0.4.1: the features `rust-crypto` (default), `aws-lc-rs`, `axum`, `reqwest` and `reqwest-no-provider`,
  and re-exports of the `ras-jwt-core` types.
  Services that sign with HMAC behave as before.

### Fixed

- `ras-rest-macro` 0.4.1, `ras-jsonrpc-macro` 0.4.1: a versioned endpoint or method whose migration has the error type `Infallible`
  no longer makes Rust 1.100 report unreachable code in the crate that invokes the macro.

### Changed

- `ras-file-macro` 0.3.1: the generated server needs `ras-auth-core` 0.3.1.
  A consumer whose lockfile holds 0.3.0 runs `cargo update -p ras-auth-core`.
- `ras-identity-session` 0.4.1 depends on `ras-jwt-core`, and with its default features on `jsonwebtoken` 12 and the RustCrypto signature crates.
  `default-features = false` leaves the crypto backend out; HMAC sessions work without one.

### Documentation

- The guide has the pages "Signing in with OpenID Connect" and "Asymmetric sessions and JWKS".

### Maintenance

- `tests/compile-fixtures/no-ring` uses both service macros with `reqwest-no-provider`, and CI fails if `ring` appears in its dependency tree.
- `tests/compile-fixtures/no-ring` also uses `ras-identity-oidc`, `ras-identity-session` and `ras-jwt-core` with `aws-lc-rs`,
  and its test asserts that aws-lc-rs is the backend in use.
- `crates/core/ras-jwt-core/fuzz` holds cargo-fuzz targets for the token parser, the validator and the JWKS parser. CI builds them.
- CI tests the identity crates with the RustCrypto backend on their own; the workspace test run enables every feature and uses aws-lc-rs.
- `ras-identity-oidc` has an ignored test that signs in at Dex in Docker.

Not covered: `jsonrpc_bidirectional_service!` still calls `authenticate` at the WebSocket upgrade,
and `ras-identity-oauth2` still builds reqwest with ring.
`ras-identity-oidc` does not call the UserInfo endpoint, and has no refresh or logout.
`ras-jwt-core` does not generate keys.

## First release, 2026-11-01

The first release on crates.io.
No earlier version was published,
so this section describes what the release contains rather than what changed.
The development history before it is in the git log.

### Crates

| Crate | Version |
| --- | --- |
| `ras-jsonrpc-macro` | 0.4.0 |
| `ras-rest-macro` | 0.4.0 |
| `ras-file-macro` | 0.3.0 |
| `ras-jsonrpc-bidirectional-macro` | 0.3.0 |
| `ras-jsonrpc-core` | 0.3.0 |
| `ras-jsonrpc-types` | 0.3.0 |
| `ras-rest-core` | 0.2.1 |
| `ras-file-core` | 0.2.1 |
| `ras-transport-core` | 0.2.0 |
| `ras-jsonrpc-bidirectional-server` | 0.4.0 |
| `ras-jsonrpc-bidirectional-client` | 0.4.0 |
| `ras-jsonrpc-bidirectional-types` | 0.3.0 |
| `ras-auth-core` | 0.3.0 |
| `ras-identity-core` | 0.1.1 |
| `ras-identity-local` | 0.3.0 |
| `ras-identity-oauth2` | 0.3.0 |
| `ras-identity-session` | 0.4.0 |
| `ras-observability-core` | 0.2.0 |
| `ras-observability-otel` | 0.2.0 |
| `ras-version-core` | 0.1.0 |
| `ras-openrpc-types` | 0.1.1 |
| `ras-permission-manifest` | 0.1.0 |
| `ras-spec-components` | 0.1.0 |
| `ras-api-explorer-assets` | 0.1.1 |

The versions are not all `0.1.0`, because they were bumped during development, before anything was published.
Publish order follows the dependencies: `cargo publish --workspace` handles it.

### Service macros

- `jsonrpc_service!` generates a JSON-RPC 2.0 service over HTTP on axum: a handler trait, a router builder and a typed Rust client.
  With `openrpc: true` it also builds an OpenRPC 1.3.2 document, with parameters by name, and can serve an API explorer page.
- `rest_service!` generates a JSON REST service with path and query parameters, a typed client, an OpenAPI 3.0.3 document and an explorer page.
- `file_service!` generates streaming multipart uploads and streaming downloads, a typed client and an OpenAPI document.
- `jsonrpc_bidirectional_service!` generates JSON-RPC in both directions over a WebSocket:
  client-to-server methods, server-to-client notifications and calls, and a native or WASM client.
- Methods and endpoints can carry typed request and response examples, including error examples,
  which appear in the OpenRPC and OpenAPI documents and in the explorer.
- Versioned JSON-RPC methods and REST endpoints migrate older request and response shapes with `ras-version-core`.
- `feature_gated: true` puts the generated server and client behind the API crate's own `server`, `client` and `reqwest` features,
  so a browser client does not compile axum.
- The generated code compiles in consumer crates on any edition from 2018.
- The crates need Rust 1.95 or newer.

### Auth

- All four macros share one auth syntax: `UNAUTHORIZED`, `OPTIONAL_AUTH`, and `WITH_PERMISSIONS([...])` with permission groups separated by `|`.
- `ras-auth-core` defines the `AuthProvider` trait and reads credentials from a bearer header or a cookie, with CSRF protection for cookies.
- `UNAUTHORIZED` and `OPTIONAL_AUTH` operations ignore a credential that fails to authenticate, in every macro.
- A JSON-RPC or WebSocket handler error reaches the client as a generic internal error,
  unless it is a `PublicRpcError`, whose code and message are meant for the client.
  A REST handler returns a `RestError`, which sets the status and message the client sees.
- With their `permissions` feature, the macros list the permissions each operation requires, using `ras-permission-manifest`.

### Identity and sessions

- `ras-identity-local`: username and password sign-in with Argon2id hashes, for users held in memory.
- `ras-identity-oauth2`: OAuth2 authorization-code sign-in with PKCE and state, and ID token claim validation.
- `ras-identity-session`: HMAC-signed JWT sessions with `iss` and `aud` checks, an in-memory session registry for revocation,
  and a `JwtAuthProvider` that the generated services accept.
  User IDs name the identity provider as well as the subject, such as `local:alice`.

### Observability

- `ras-observability-core` defines hooks for request counts and method durations, with each call's outcome.
- `ras-observability-otel` records them with OpenTelemetry and exports them for Prometheus.

### Supporting crates

- `ras-openrpc-types`: Rust types for the OpenRPC 1.3.2 specification, with builders and validation.
- `ras-transport-core`: the HTTP transport behind generated clients, using reqwest in production and axum-test in tests.
- `ras-spec-components` and `ras-api-explorer-assets` are used by the macros' generated code, not directly.
