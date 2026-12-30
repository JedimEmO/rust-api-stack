# Running several instances

One process is easy: whatever it remembers, it remembers for everybody.
Behind a load balancer, the next request of a user goes to another process.
What the first one kept in memory is then missing.

The generated services keep nothing between requests.
The state is in a few places next to them, each behind a trait,
and the default implementation of each is in memory.
Give the instances something they share instead:

| What | In memory by default | Replace it through | Without it |
| --- | --- | --- | --- |
| Active sessions | `InMemorySessionStore` | `SessionStore` | Another instance answers 401. |
| Users with a password | `InMemoryUserStore` | `LocalUserStore` | Users exist on one instance only. |
| Started OpenID Connect logins | `InMemoryStateStore` | `OidcStateStore` | The callback fails at another instance. |
| Started OAuth 2.0 logins | `InMemoryStateStore` | `OAuth2StateStore` | The callback fails at another instance. |
| Events for open channels | a `broadcast` or map in your service | your message broker or database | A client misses events from other instances. |
| The signing key | your configuration | the same key everywhere | Another instance answers 401. |

The [multi-instance example](https://github.com/JedimEmO/rust-api-stack/tree/master/examples/multi-instance)
does this with one Postgres database.
Its tests run three server processes, then stop one, kill another and cut the database off.

## Sessions

A `SessionStore` has six methods:

```rust,ignore
let sessions = SessionService::new(config)?.with_session_store(Arc::new(store));
```

Every authenticated request asks `is_active`, so this is the query to make cheap.
In a table with the primary key `(user_id, id)` it is one index lookup.
In Redis, one hash per user does the same.

Four things decide whether signing out can be trusted:

- Read from the primary. A replica that lags keeps an ended session alive for as long as it lags.
- Return an error when the store fails, never `false`. `false` signs the user out.
- Lock the user in `insert`, `remove_user` and `remove_tenant`, unless one command does the work.
  A `DELETE` in Postgres misses a row that is committed while it runs,
  so a session that switches its tenant at that moment would survive.
- Fail soon. A pool that waits 30 seconds for a connection lets requests pile up during an outage.

`session_store_contract`, behind the `testing` feature, checks an implementation against the rest of the contract.

Without a store, set `enforce_active_sessions` to `false`.
Every instance then accepts a token until it expires, and a sign-out cannot end it sooner.

## An outage is not a refusal

Suppose the database is gone for ten seconds.
If the service answered 401, every client would throw its session away,
and all of them would sign in again at the moment the database comes back.

A store that returns an error leads to a 503 instead, and the client keeps its token.
Do the same in your own sign-in endpoint, where `SessionError::is_outage` tells the two apart:

```rust,ignore
if error.is_outage() {
    return RestError::with_internal(503, "Try again later", error);
}
RestError::with_internal(401, "Sign in again", error)
```

A custom `AuthProvider` returns `AuthError::Internal` for an outage and `AuthError::InvalidToken` for a bad token.

## Channels

A channel stays with the instance that accepted it, so a load balancer needs no sticky sessions.
Events from elsewhere have to reach that instance.
Subscribe each instance to your broker once, and pass its messages on through a `tokio::sync::broadcast`.

A broker connection can break, and most brokers do not keep what was sent meanwhile.
Tell the clients to load their data again after it was restored,
as the example does; otherwise they show old data until something else changes.

Each open channel is checked again within `recheck_every`, with a call to the auth provider and one to `authorize_<resource>`.
With 10,000 channels and the default of 30 seconds, that is roughly 500 of each per second.
The checks are spread out, so they do not come in bursts.
Set `outage_grace` to the time a failover of your database takes, and channels stay open through it.

An idle channel takes about 22 KiB of memory in the server, plus what your handler holds.

## Stopping an instance

A new version replaces the instances one after another.
Requests finish through the graceful shutdown of axum, and channels through a
[`Shutdown`](macros/channel-service.md#stopping-the-server), which spreads the reconnects over a few seconds.
Without it, every client of the stopped instance reconnects in the same moment.

Allow for the time of both before the process is killed.
In Kubernetes that is `terminationGracePeriodSeconds`.

## Keys

With HMAC, all instances get the same secret.
Changing it signs everybody out, because the service accepts one secret at a time.
If you need to change keys while people are signed in, start with an asymmetric key.

A [key ring](asymmetric-sessions.md#rotating-the-key) can change keys without that,
but each instance has its own ring in memory.
So each step of a rotation has to reach every instance before the next one starts:
publish the new key everywhere, wait five minutes for the validators, sign with it,
and retire the old key once its last token has expired.

## What stays per instance

These limits count in one process, so the total is the limit times the number of instances:

- `max_connections`, `max_connections_per_user` and `max_anonymous_connections` of a channel service
- the five password hashes at a time of a `LocalUserProvider`

Nothing limits requests or login attempts, and there is no lockout after wrong passwords.
Before you go live, put a limit on the sign-in endpoint in your proxy or gateway, where it sees all instances.
Without one, anybody can try passwords as fast as your servers check them.
Inside a channel no proxy can count, so the server does:
see `messages_per_second` in the [limits of a channel](macros/channel-service.md#limits).

The JWKS and OpenID Connect discovery caches are per instance as well, and need no sharing.

A cookie is accepted for a channel when the `Origin` of the page matches the `Host` of the request.
A proxy that rewrites `Host` breaks that; keep the header, or list the origin with `allow_origin`.
