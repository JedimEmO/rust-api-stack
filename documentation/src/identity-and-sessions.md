# Identity and sessions

A generated service only needs to answer one question per request:
which user does this token belong to, and what may they do?
It asks an `AuthProvider` from `ras-auth-core`.
The identity crates answer the questions before that one:
how a user proves who they are, and how that proof becomes a token.

## The crates

- `ras-auth-core` defines `AuthProvider`, `AuthenticatedUser`, `AuthError`, `Caller`,
  the bearer and cookie transport helpers, and `CsrfConfig`.
- `ras-identity-core` defines `IdentityProvider`, which verifies a login,
  `UserPermissions`, which maps a verified identity to permissions,
  and `TenantPermissions`, which says what a user may do in one tenant.
- `ras-identity-local` verifies usernames and passwords against Argon2id hashes held in memory.
- `ras-identity-oauth2` runs the OAuth2 authorization-code flow with PKCE, state and login-CSRF binding.
- `ras-identity-oidc` signs in through an OpenID Connect provider:
  discovery, PKCE, and an `id_token` whose signature is verified against the provider's JWKS.
  [Signing in with OpenID Connect](openid-connect.md) walks through it.
- `ras-identity-session` issues and verifies JWTs, signed with HMAC or with an asymmetric key such as Ed25519 or ECDSA,
  and its `JwtAuthProvider` implements `AuthProvider` on top of them.
- `ras-jwt-core` holds the asymmetric part: signing keys, the JWKS document, and validation against it.

## Typical flow

1. A public endpoint, such as `sign_in` or an OAuth2 callback,
   passes the login payload to `SessionService::begin_session`.
2. The session service asks the registered `IdentityProvider` to verify it,
   asks the `UserPermissions` source for permissions, and returns a signed JWT.
3. The client sends the JWT as a bearer token or in a secure cookie.
4. The generated service passes it to the configured `AuthProvider`,
   which is `JwtAuthProvider` in this setup.
5. A `WITH_PERMISSIONS` handler runs only after authentication and the permission check succeed,
   and receives `&AuthenticatedUser`.
   An `OPTIONAL_AUTH` handler always runs, and receives a `Caller`.

```rust,ignore
let session_service = Arc::new(SessionService::new(session_config)?);
let jwt_auth = JwtAuthProvider::new(session_service.clone());

let app = UserServiceBuilder::new(UserServiceImpl)
    .auth_provider(jwt_auth)
    .build();
```

## User IDs

A subject is only unique within the identity provider that verified it,
so the session service puts the provider ID in front of it.
The user ID is `"<provider_id>:<subject>"`,
such as `local:alice`, `oauth2:google:1234` or `oidc:google:1234`.
It is the JWT `sub` claim, and the `user_id` your handlers receive on `AuthenticatedUser`.
Key ownership and per-user data on it, never on the bare subject or username;
otherwise a user at one provider can reach the data of a namesake at another.

Registered provider IDs cannot contain `:`,
and a provider can only issue identities under its own ID,
so the text before the first `:` always names the provider that verified the login.
To give one person the same account across several providers,
map these user IDs to your own account IDs in the application.

## Permissions at login

The permissions are copied into the JWT when the session begins.
They are not reloaded on each request,
so a permission change reaches a user at their next login or [renewal](#renewing-a-session),
or sooner if you end their session.

## Sessions and revocation

`SessionConfig::new(secret, issuer, audience)` requires a secret of at least 32 bytes,
and rejects secrets that look like placeholders.
Tokens expire after 24 hours unless you set `jwt_ttl`.

By default `enforce_active_sessions` is on:
the service records each session, and refuses a token whose session is not recorded.
That is what makes signing out work before the token expires:

| Call | Ends |
| --- | --- |
| `end_session(user)` | the session of this request, for a sign-out |
| `end_user_sessions(user_id)` | everything the user has, for instance after a password change |
| `end_tenant_sessions(user_id, tenant)` | the user's sessions in one tenant |

Make the change first and end the sessions afterwards.
A sign-in that is under way then notices the change, or its session ends with the others.
An `IdentityProvider` of your own needs `credential_version` for that,
if its credentials can be used more than once.

The records are kept in a `SessionStore`.
The default one is in memory, so it belongs to one process:
a restart signs everybody out, and a second instance refuses the tokens of the first.
Give several instances a store they share, over Redis or your database:

```rust,ignore
let sessions = SessionService::new(config)?.with_session_store(Arc::new(PostgresSessions::new(pool)));
```

Every authenticated request asks the store once.
When the store fails, requests are answered with 503 and nobody is signed out.
[Running several instances](several-instances.md) covers the store and everything else the instances share.

Turn `enforce_active_sessions` off to do without a store.
Any instance then accepts a valid token until it expires, and no session can end before that.

## Renewing a session

A token that lives for a day carries permissions that can be a day old.
One that lives for fifteen minutes would make people sign in all the time.
`renew_session` lets you choose the short one:

```rust,ignore
let config = SessionConfig::new(secret, issuer, audience)?
    .with_jwt_ttl(Duration::from_secs(15 * 60))
    .with_max_session_lifetime(Duration::from_secs(30 * 24 * 3600));

// In an endpoint that needs a signed-in caller, with the token of the request:
let token = sessions.renew_session(token).await?;
```

The new token is valid for another `jwt_ttl`, with the permissions the user has now.
The client asks for it some time before the old one expires; an expired token cannot be renewed.

Both tokens belong to the same session, and the old one stays valid until it expires.
So two browser tabs do not sign each other out, and a client that lost the answer asks again.
A sign-out ends both.

Someone who stole a token can renew it too, until the session ends.
`max_session_lifetime`, 30 days by default, is the end in any case, counted from the sign-in.
This is why a renewal needs the session store:
with `enforce_active_sessions` off it is an error, because nothing could end the session earlier.

The [multi-instance example](https://github.com/JedimEmO/rust-api-stack/tree/master/examples/multi-instance)
has such an endpoint.

## Tenants

`switch_tenant(token, tenant)` exchanges a session for one that is limited to a tenant,
with the permissions the user has there.
`end_tenant_sessions(user_id, tenant)` ends those sessions again, for instance when a member is removed.
[Tenancy](tenancy.md) covers both, and the service definitions that require a tenant.

## Several services

With HMAC, whoever verifies a token can also issue one.
That is fine for the instances of one service.
When other services verify the tokens too, sign with an asymmetric key:
the issuer keeps the private key and publishes the public ones as a JWKS document,
and each other service verifies with a `SessionValidator`.
[Asymmetric sessions and JWKS](asymmetric-sessions.md) sets that up and covers key rotation.

## Permissions

Permissions are plain strings stored on `AuthenticatedUser`.
A `WITH_PERMISSIONS` requirement is a list of groups;
the user must hold every permission in at least one group.
The default `AuthProvider::check_permissions` does the per-group check.
Override it when permissions are role-derived, time-bound,
or held by an external policy service.
The method sees the user and the permission names, not the request.
A rule about one resource, such as its owner or its tenant, goes in a [resource check](resource-access.md).

Use `WITH_PERMISSIONS([])` when an operation needs a signed-in user and no specific permission.

## Browser sessions

A browser client can carry the JWT in a secure `HttpOnly` cookie
instead of keeping a bearer token where JavaScript can read it.
The browser attaches that cookie to cross-site requests too,
so cookie auth always comes with CSRF protection.
Calling `.auth_cookie(...)` on a generated builder installs a default double-submit `CsrfConfig`,
and `build()` refuses a transport that has cookies without a CSRF config:
the REST and file builders panic, and the JSON-RPC builder returns an error.
Override the default with `.csrf_protection(...)` to use a custom header or cookie name.

`CsrfConfig` also has two weaker modes,
`dangerous_header_presence_only(...)` and `dangerous_static_value(...)`.
Neither binds the CSRF token to the session,
and pairing either with cookie auth logs a `tracing::warn!`.
Prefer the default double-submit cookie.

CSRF is enforced only for cookie credentials on unsafe methods (`POST`, `PUT`, `PATCH`, `DELETE`).
Bearer tokens and safe methods are exempt.

The [OAuth2 example](https://github.com/JedimEmO/rust-api-stack/tree/master/examples/oauth2-demo)
puts these pieces together with Google sign-in.
