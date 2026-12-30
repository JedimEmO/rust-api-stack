# Bidirectional chat server

The Axum server for the [bidirectional chat example](../README.md). It combines:

- the rooms, a channel over a WebSocket generated from `bidirectional_chat_api`
- REST endpoints for rooms, profiles and moderation, and for login and registration
- JWT sessions from `ras-identity-session`
- in-memory username and password accounts from `ras-identity-local`
- rooms, messages and profiles saved as files under the data directory

## Run

From the workspace root:

```bash
CHAT_CONFIG_FILE=examples/bidirectional-chat/server/config.example.toml \
CHAT_DATA_DIR=examples/bidirectional-chat/server/chat_data \
cargo run -p bidirectional-chat-server --locked
```

The server listens on `127.0.0.1:3000`:

- HTTP base URL: `http://127.0.0.1:3000`
- A room: `ws://127.0.0.1:3000/rooms/general/live`
- Runtime data: `examples/bidirectional-chat/server/chat_data/`, which git ignores

Without `CHAT_CONFIG_FILE` the server looks for `config.toml` in the current directory and otherwise uses built-in defaults.
It also loads a `.env` file from the current directory before it reads the configuration.

## Accounts

Debug builds create `alice` / `alice123` and `bob` / `bob123`.
With `config.example.toml` loaded, the server also creates `admin` / `admin123456`
with the `admin`, `moderator` and `user` permissions,
and `moderator` / `moderator123` with `moderator` and `user`.
Every other account gets `user`.

Accounts are kept in memory and are lost when the server stops.

## Configuration

These environment variables override the configuration file directly:

- `HOST`, an IP address such as `0.0.0.0`, and `PORT`
- `JWT_SECRET`, at least 32 bytes and free of placeholder words; generate one with `openssl rand -hex 32`
- `CHAT_DATA_DIR`
- `RUST_LOG`, a plain level such as `debug` or a filter such as `info,ras_channel_core=debug`

Other values use the `CHAT__SECTION__FIELD` form:

```bash
CHAT__RATE_LIMIT__ENABLED=true \
CHAT__RATE_LIMIT__MESSAGES_PER_MINUTE=10 \
cargo run -p bidirectional-chat-server --locked
```

Lists, such as the `[[admin.users]]` entries, cannot be set this way; put them in the configuration file.
[config.example.toml](config.example.toml) shows every section.
Replace its `jwt_secret` and passwords for anything other than local development.

With rate limiting enabled, the server enforces `messages_per_minute` on the messages of a user, over all rooms and connections.
It validates `connections_per_ip` and `login_attempts_per_hour` but does not enforce them;
they are left for a proxy or the deployment to apply.

## Auth endpoints

These endpoints are mounted at the root:

- `GET /health`
- `POST /auth/register`
- `POST /auth/login`
- `POST /auth/logout`, which ends the session of the token

A username has up to 32 letters, digits, dots, dashes and underscores, and a password at least 8 characters.

Register a user:

```bash
curl -fsS -X POST http://127.0.0.1:3000/auth/register \
  -H 'content-type: application/json' \
  --data '{"username":"demo","password":"demo12345","email":"demo@example.com","display_name":"Demo User"}'
```

Sign in:

```bash
curl -fsS -X POST http://127.0.0.1:3000/auth/login \
  -H 'content-type: application/json' \
  --data '{"username":"demo","password":"demo12345"}'
```

The response holds the JWT in `token`, its expiry in `expires_at` and the user id in `user_id`.
The user id names the identity provider as well as the username, here `local:demo`,
and the chat shows it as the user's name.

## Moderation

With the token of `moderator` or `admin` in `TOKEN`:

```bash
curl -fsS -X POST http://127.0.0.1:3000/users/local:demo/kick \
  -H "authorization: Bearer $TOKEN" -H 'content-type: application/json' \
  --data '{"reason":"spam"}'
```

This closes the connections of the user. It does not end the session, so the user can come back.

With the token of `admin`:

```bash
curl -fsS -X POST http://127.0.0.1:3000/announcements \
  -H "authorization: Bearer $TOKEN" -H 'content-type: application/json' \
  --data '{"message":"The server restarts at noon","level":"warning"}'
```

## Opening a room

The request that opens a room needs a valid JWT, in one of these headers:

- `Authorization: Bearer <token>`
- `Sec-WebSocket-Protocol: ras-channel, bearer.<token>`, for browsers, which cannot set headers on a WebSocket

A room ID has letters, digits, spaces, dashes and underscores,
because it names the file with the messages of the room.

## Tests

```bash
cargo test -p bidirectional-chat-server --locked
cargo test -p bidirectional-chat-server --test server_tests --locked
cargo test -p bidirectional-chat-server --test auth_lifecycle_tests --locked
cargo clippy -p bidirectional-chat-server --all-targets --all-features --locked -- -D warnings
```

Most tests run without a network socket:
HTTP tests use the `axum-test` mock transport,
and the tests of the rooms use `Channel::detached`.
Two router-level tests bind a local port and use the generated clients.
[tests/README.md](tests/README.md) maps the coverage.
