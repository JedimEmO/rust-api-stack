# Changelog

Notable changes to the crates in this repository.
Each crate has its own version;
[VERSIONING.md](VERSIONING.md) says which changes bump which part.

## [Unreleased]

### Added

- `ras-channel-macro` 0.1.0 and `ras-channel-core` 0.1.0, two crates:
  `channel_service!` defines typed messages over a WebSocket.
  Opening a channel is checked like a REST request, and each message has its own permissions and resource check.
  Both are repeated while the channel is open.
  See the [guide](documentation/src/macros/channel-service.md).
- `ras-jsonrpc-bidirectional-server` 0.6.0: `CallerLimits`, and `caller_limits` on the generated builder.
- `ras-permission-manifest` 0.2.0: `TransportKind::Channel`, `OperationKind::Channel`, `OperationKind::ChannelMessage` and `WireTarget::Channel`.
- `ras-rest-macro` 0.5.0, `ras-file-macro` 0.4.0, `ras-jsonrpc-macro` 0.5.0, `ras-jsonrpc-bidirectional-macro` 0.5.0:
  the service field `resources` and the operation option `access` declare which resource an operation is about.
  The generated server calls the service's `authorize_<resource>` method after the permission check and before the handler,
  and the handler receives what it returned.
  In a service with `resources`, an operation with a caller and no `access` is a compile error.
  A definition without `resources` generates the same trait as before.
  See the [resource access guide](documentation/src/resource-access.md).
- The same macros write the check into OpenAPI and OpenRPC documents as `x-resource-access`,
  with the 404 response or the `-32005` error it can cause.
- `channel_service!` and the same four macros: the service field `tenancy: required` limits a service to the tenant of the caller's session.
  Handlers and `authorize_<resource>` methods receive a `&TenantId`,
  a session without a tenant is refused unless the operation says `tenant: none`,
  and a resource of another tenant is answered like a missing one.
  A WebSocket service sees only the connections and topics of the connection's tenant.
  See the [tenancy guide](documentation/src/tenancy.md).
- `ras-auth-core` 0.4.0: `TenantId`, `TenantOwned`, `confirm_tenant`, `require_tenant` and `refuse_tenant`.
- `ras-identity-session` 0.6.0: `SessionService::renew_session` returns a new token for a session, with the current permissions,
  so `jwt_ttl` can be short without making users sign in often.
  `SessionConfig::max_session_lifetime` limits the time since the sign-in.
- `ras-identity-session` 0.6.0: `SessionService::switch_tenant` exchanges a session for one limited to a tenant,
  `end_tenant_sessions` ends a user's sessions in one, and `with_tenant_permissions` sets where memberships come from.
- `ras-identity-session` 0.6.0: the `SessionStore` trait, for sessions that several instances share.
  Pass one to `SessionService::with_session_store` or `SessionValidator::with_session_store`.
  The `testing` feature has `session_store_contract`, which checks an implementation.
- `ras-identity-session` 0.6.0: `SessionService::end_user_sessions` ends all sessions of a user.
- `ras-identity-session` 0.6.0: `SessionError::is_outage`, for the choice between 401 and 503 at a sign-in endpoint.
- `ras-auth-core` 0.4.0: `AuthenticatedUser::session_id` and `with_session_id`.
- `ras-identity-local` 0.3.1: the `LocalUserStore` trait and `LocalUserProvider::with_store`, for users in a database,
  and `LocalUserProvider::hash_password`.
- `ras-identity-core` 0.1.2: the `TenantPermissions` trait.
- `ras-identity-core` 0.1.2: `IdentityProvider::credential_version`, which has a default.
  With it, a sign-in that is under way during a password change does not outlive the change.
- `ras-jsonrpc-bidirectional-types` 0.5.0: `TenantConnectionManager`, the `tenant` module and `ConnectionInfo::tenant`.
- `ras-jsonrpc-bidirectional-server` 0.6.0: `MessageHandler::scope_topic`.
- OpenAPI and OpenRPC documents mark an operation that needs a tenant with `x-tenant-required`.
- `ras-permission-manifest` 0.2.0: `TenantInfo`, and `PermissionManifest::tenant_exempt_operations`.
- `multi-instance`, an example: any number of server processes on one Postgres database, with tests that stop and kill them.
- `multi-tenant`, an example: two tenants on one server, with tests that try every route across them.
- `ras-auth-core` 0.4.0: `AccessError`, `AccessResult` and `log_access_denied`.
- `ras-rest-core` 0.3.0, `ras-file-core` 0.3.0, `ras-jsonrpc-bidirectional-server` 0.6.0:
  `AccessError` converts into `RestError`, `FileError` and `ServerError`.
- `ras-jsonrpc-core` 0.4.0: `access_error_to_rpc` and `handler_error_to_rpc`.
- `ras-jsonrpc-types` 0.3.1: `error_codes::RESOURCE_NOT_FOUND` (`-32005`) and `JsonRpcError::resource_not_found`,
  `error_codes::AUTHENTICATION_UNAVAILABLE` (`-32006`) and `JsonRpcError::authentication_unavailable`.
- `ras-auth-core` 0.4.0: `AuthorizeError::status` and `AuthorizeError::log`.
- `ras-file-core` 0.3.0: `FileError::log_hidden`, and `AuthorizeError` converts into `FileError`.
- `ras-jsonrpc-core` 0.4.0: `hidden_error_to_rpc`.
- `ras-jsonrpc-bidirectional-server` 0.6.0: `ServerError::ResourceNotFound`.
- `ras-permission-manifest` 0.2.0: `AccessInfo`, and `PermissionManifest::unchecked_operations`,
  which lists the operations the generated server checks no resource for.
- `ras-access-codegen` 0.1.0, a crate: the syntax and generated check the service macros share. It is not used directly.

### Deprecated

- `jsonrpc_bidirectional_service!` and the `ras-jsonrpc-bidirectional-*` crates. They get security fixes only.
  Use `channel_service!`; its guide has a table for
  [moving over](documentation/src/macros/channel-service.md#moving-from-jsonrpc_bidirectional_service).

### Changed

- **Breaking:** `ras-auth-core` 0.4.0: `AuthenticatedUser` has a new field `tenant` and is `#[non_exhaustive]`.
  Construct one with `AuthenticatedUser::new(user_id).with_permissions(permissions)`,
  followed by `with_tenant` and `with_metadata` where you need them.
  A token without a tenant works as before.
- **Breaking:** the crates that expose `ras-auth-core` types move with it:
  `ras-rest-core` 0.3.0, `ras-file-core` 0.3.0, `ras-jsonrpc-core` 0.4.0, `ras-identity-session` 0.6.0,
  `ras-jsonrpc-bidirectional-types` 0.5.0, `ras-jsonrpc-bidirectional-server` 0.6.0, `ras-jsonrpc-bidirectional-client` 0.6.0,
  `ras-observability-core` 0.3.0 and `ras-observability-otel` 0.3.0.
  Bump them together.
- **Breaking:** `ras-identity-session` 0.6.0: `JwtClaims` has the new fields `tenant` and `auth_time`,
  `SessionConfig` has `max_session_lifetime`,
  and `SessionError` the new variants `NotATenantMember` and `Unavailable`.
- **Breaking:** `ras-identity-session` 0.6.0: `end_session` takes the `AuthenticatedUser` in place of the `jti`, and returns a `Result`.
  `start_cleanup_task`, `cleanup_expired_sessions` and `active_session_count` are gone;
  `InMemorySessionStore` drops expired sessions by itself.
- **Breaking:** `ras-permission-manifest` 0.2.0: `OperationPermissions` has new fields `access` and `tenant`, and `SCHEMA_VERSION` is 3.
  A version 2 manifest still deserializes, with both as `Undeclared`.
  The `permissions` feature of the macros needs this version, so bump both together.
- **Breaking:** `ras-permission-manifest` 0.2.0: `TransportKind`, `OperationKind` and `WireTarget` have new variants for channels,
  so a `match` on one of them needs another arm.
- **Breaking:** `ras-rest-macro` 0.5.0: a path and query parameter, or two of either, with the same name is a compile error.
- **Breaking:** `ras-jsonrpc-macro` 0.5.0: two methods or versions with the same wire name are a compile error.
  Only the first one could be called.
- **Breaking:** `ras-jsonrpc-macro` 0.5.0: with `docs_require_auth: true`, `<service>_explorer_routes` is private.
  Its routes ask for no caller; those that `build()` adds do.
- `ras-jsonrpc-macro` 0.5.0 reads no credential for an `UNAUTHORIZED` method, so a slow auth provider does not delay it.
- **Breaking:** `ras-file-core` 0.3.0: `FileError` has a new variant `Unavailable`, answered with 503.
- `ras-rest-macro` 0.5.0, `ras-file-macro` 0.4.0, `ras-jsonrpc-macro` 0.5.0:
  an auth provider that fails with `AuthError::Internal` is answered with 503 instead of 401,
  so a client no longer discards a good session during an outage.
  JSON-RPC sends the error code `-32006`.
- `ras-file-macro` 0.4.0: a request without a credential, to a service without an auth provider, is answered with 401 instead of 500.
- `ras-file-macro` 0.4.0 sends `X-Content-Type-Options: nosniff` with every download, unless the handler sets that header.
- `ras-rest-macro` 0.5.0: a request that a version migration refuses is answered with `Invalid request`.
  The text of the migration error is logged instead of sent.
- `ras-jsonrpc-macro` 0.5.0 generates code that needs `ras-jsonrpc-core` 0.4.0 and `ras-jsonrpc-types` 0.3.1.
- **Breaking:** `ras-jsonrpc-bidirectional-server` 0.6.0: `WebSocketUpgrade::new` and `WebSocketService::handle_upgrade` take the request extensions,
  `WebSocketService::handle_connection` takes a `Credential` in place of the token,
  `AuthRevalidation` has a new field `extensions`, and a `WebSocketService` provides `caller_slots`.
  `websocket_handler` and the generated builder are used as before.
- `ras-jsonrpc-bidirectional-server` 0.6.0 admits 32 connections per user and 5,000 of all anonymous callers together, and answers more with 429.
  Set other limits with `caller_limits`.
- `bidirectional-chat`: a room is a channel, and rooms, profiles and moderation are REST endpoints. Clients of the previous version cannot connect.
- `ras-jsonrpc-bidirectional-server` 0.6.0 closes a connection whose token belongs to another user or tenant on re-validation.

### Fixed

- `ras-jsonrpc-bidirectional-server` 0.6.0: the auth provider did not get the extensions of the upgrade request,
  so a provider that reads them, for example for mutual TLS, could not apply its rule to a WebSocket.
- `ras-jsonrpc-bidirectional-server` 0.6.0: one caller could take every connection of a service.
- `bidirectional-chat`: a room name could point the message file outside the data directory.
- `ras-jsonrpc-macro` 0.5.0, `ras-jsonrpc-core` 0.4.0: the cause of a `-32603` answer was dropped.
  A failed handler, access check, response encoding or response migration is logged at `error`.
- `ras-file-macro` 0.4.0, `ras-file-core` 0.3.0: rejected requests, and the detail of `UploadFailed` and `DownloadFailed`, were not logged.
- `ras-identity-session` 0.6.0, `ras-jwt-core` 0.1.1: a good token was answered with 401 while the JWKS could not be fetched.
  It is a 503 now.
- `ras-identity-oidc` 0.1.1, `ras-identity-oauth2` 0.4.1: a login that is refused, such as one with a stale `state`,
  is `IdentityError::InvalidCredentials`. It was a `ProviderError`, like an outage of the provider.
- `ras-identity-local` 0.3.1: a stored password hash that cannot be read gave another error, sooner, than a wrong password.
  Both are `InvalidCredentials` now, and the bad hash is logged.
- `ras-jwt-core` 0.1.1: a request that was cancelled during a JWKS fetch took the fetch with it, and the limit on fetches did not count it.
  A caller of `RemoteJwks::refresh` that waited for another fetch got `Ok` when that one had failed.
- `ras-identity-session` 0.6.0: a login waited for the slow identity provider of another login.
- `ras-identity-oauth2` 0.4.1: the `Debug` output of `PkceChallenge` contained the code verifier.
- An outage of the auth provider is logged at `error`, also where a public endpoint continues with an anonymous caller.
- `ras-identity-oidc` 0.1.1: a login started with an empty `LoginBinding::Provided` accepted a callback from any browser.
  `start_login` refuses an empty binding.
- `bidirectional-chat`: anyone could register the name of a configured administrator that had no account yet, and got its permissions.
- `bidirectional-chat`: a crash while saving could destroy the state, message IDs started again after a restart,
  only the last configured CORS origin worked, registration accepted an empty password and any name,
  and the terminal client logged the password.
  `POST /auth/logout` is new. The options `persist_messages`, `persist_rooms` and `persist_profiles` had no effect and are gone.
- `oauth2-demo`: a failed sign-in was answered with 200 and the internal error. `sign_out` ends the session.
- `basic-jsonrpc`: every user could read, change and delete the tasks of all others.
- `rest-wasm-example`: a very large `page` made every later task request fail.
- `wasm-ui-demo`: ticking a task while the list changed could overwrite another one.
- `file-service-wasm`: an upload has at most 10 MiB, because the server holds it in memory.
- `file-service-wasm`: a signed-in user could not store files, because the user ID was refused as a folder name.
- `oauth2-demo`: the API page inserted server responses as HTML.
- `basic-jsonrpc`: the sign-in handler printed the password.
- `rest-wasm-example`: any user could read and change any other user's tasks.
  The demo tokens belong to the demo users, and each task endpoint checks the owner of the list.

### Documentation

- Guides on [resource access](documentation/src/resource-access.md), [tenancy](documentation/src/tenancy.md)
  and [running several instances](documentation/src/several-instances.md).
- The tutorial declares the resources its later chapters check, and tells an outage from a bad token.
- The OpenID Connect guide passes on the `iss` parameter, without which some providers' logins are refused.
- Corrected the advice to override `AuthProvider::check_permissions` for tenant rules:
  it never sees which resource a request is about.
- The file service guide enables the `multipart` feature of axum, which the generated code needs,
  and describes what happens to an upload when the client disconnects.

## 2026-12-11

| Crate | Version |
| --- | --- |
| `ras-auth-core` | 0.3.1 |
| `ras-file-macro` | 0.3.1 |
| `ras-identity-oauth2` | 0.4.0 |
| `ras-identity-oidc` | 0.1.0, new |
| `ras-identity-session` | 0.5.0 |
| `ras-jsonrpc-bidirectional-client` | 0.5.0 |
| `ras-jsonrpc-bidirectional-macro` | 0.4.0 |
| `ras-jsonrpc-bidirectional-server` | 0.5.0 |
| `ras-jsonrpc-bidirectional-types` | 0.4.0 |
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
- `ras-identity-session` 0.5.0: `SessionService::with_key_ring` signs sessions with a `KeyRing`,
  and `SessionConfig::new_asymmetric` builds the config for it.
  Sessions of a rotated-out key verify until `KeyRing::retire` removes it.
- `ras-identity-session` 0.5.0: `SessionValidator` and `JwksAuthProvider` verify sessions in a service that did not issue them, from a JWKS.
- `ras-identity-session` 0.5.0: the features `rust-crypto` (default), `aws-lc-rs`, `axum`, `reqwest` and `reqwest-no-provider`,
  and re-exports of the `ras-jwt-core` types.
  Services that sign with HMAC behave as before.

### Fixed

- `ras-rest-macro` 0.4.1, `ras-jsonrpc-macro` 0.4.1: a versioned endpoint or method whose migration has the error type `Infallible`
  no longer makes Rust 1.100 report unreachable code in the crate that invokes the macro.

### Changed

The crates no longer depend on chrono, which is unmaintained ([RUSTSEC-2026-0543](https://rustsec.org/advisories/RUSTSEC-2026-0543)).
Their public time types are the ones of the standard library. These changes are breaking:

- `ras-identity-session` 0.5.0: `SessionConfig::jwt_ttl` is a `std::time::Duration`, where it was a `chrono::Duration`.
  Write `Duration::from_secs(3600)` for `chrono::Duration::hours(1)`.
  A lifetime under one second is refused; `exp` counts whole seconds.
- `ras-identity-oauth2` 0.4.0: `OAuth2State::created_at` and `expires_at` are `std::time::SystemTime`.
  They serialize as seconds and nanoseconds since the Unix epoch, where they were RFC 3339 strings,
  so a state store that keeps serialized states cannot read the ones written by 0.3.
  A state lives for minutes; logins in flight during the upgrade start over.
- `ras-jsonrpc-bidirectional-types` 0.4.0: `ConnectionInfo::connected_at` is a `std::time::SystemTime`.
- `ras-jsonrpc-bidirectional-server` 0.5.0, `ras-jsonrpc-bidirectional-client` 0.5.0, `ras-jsonrpc-bidirectional-macro` 0.4.0:
  they build on `ras-jsonrpc-bidirectional-types` 0.4.0 and have no other change.
  The `connected_at` entry of the connection metadata is still an RFC 3339 string in UTC; its offset now reads `Z`, where it read `+00:00`.

- `ras-file-macro` 0.3.1: the generated server needs `ras-auth-core` 0.3.1.
  A consumer whose lockfile holds 0.3.0 runs `cargo update -p ras-auth-core`.
- `ras-identity-session` 0.5.0 depends on `ras-jwt-core`, and with its default features on `jsonwebtoken` 12 and the RustCrypto signature crates.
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
