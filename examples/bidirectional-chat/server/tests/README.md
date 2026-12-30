# Bidirectional chat server tests

Integration tests for the [chat server](../README.md).
They call `build_application` with explicit configuration, an in-memory identity provider
and a temporary data directory, so they run in parallel without touching your local `chat_data`.

## `server_tests.rs`

Configuration, persistence and startup:

- default values, configuration validation and invalid values
- loading `../config.example.toml` and creating a session service with its JWT secret
- room, admin, rate-limit, CORS and logging settings
- the persistence layer: saving and reloading server state and room messages
- startup and the health check through the `axum-test` mock transport
- entering a room over a local port with the generated client, with and without a session,
  and the messages that are saved
- the REST endpoints for moderation, with and without the permission

## `auth_lifecycle_tests.rs`

Login, registration and permissions through the real REST handlers:

- login with valid, invalid and missing credentials
- registration, duplicate usernames and login after registration
- admin and regular-user permissions in the JWT claims
- several users signing in at the same time

## Tests of the rooms

The unit tests in [`../src/chat/tests.rs`](../src/chat/tests.rs) run the handler of the channel
against the real `ChatServer`, with `Channel::detached` in place of a connection. They cover:

- a message reaches everybody in the room and nobody else, and is saved
- entering and leaving, also with two connections of one user, and however a connection ends
- rooms that are created by the first visit, and the rules for their names and size
- typing that ends with a message, a stop or after five seconds
- the `messages_per_minute` limit, also after coming back
- kicks, announcements, and a guest who does not keep up
- profiles, including multi-word cat avatar values

## Running them

```bash
cargo test -p bidirectional-chat-server --all-targets --all-features --locked
cargo test -p bidirectional-chat-server --test server_tests --locked
cargo test -p bidirectional-chat-server --test auth_lifecycle_tests --locked
cargo test -p bidirectional-chat-server --locked test_user_authentication
```

## Not covered

- connection and login-attempt rate limits, which the server validates but does not enforce
- reconnecting after a disconnect
- performance and load
