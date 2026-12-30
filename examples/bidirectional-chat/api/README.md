# Bidirectional chat API

The contract crate for the [bidirectional chat example](../README.md).
It holds the messages in a room, the REST endpoints,
and the types that the server and the terminal client share.

## Generated APIs

[src/lib.rs](src/lib.rs) declares `Chat` with `channel_service!`.
Its one channel is a room, with the messages a client sends and the `RoomEvent` the server sends.

[src/rest.rs](src/rest.rs) declares `ChatApi` with `rest_service!`:
rooms, profiles, moderator kicks and admin announcements.
The [example README](../README.md#the-protocol) lists messages and endpoints with their permissions.

[src/auth.rs](src/auth.rs) declares `ChatAuthService` with `rest_service!`:

- `GET /health`
- `POST /auth/register`
- `POST /auth/login`

The server is documented in [../server/README.md](../server/README.md)
and the terminal client in [../tui/README.md](../tui/README.md).

## Features

The services use `feature_gated: true`, so this crate's features choose what is generated:

- `server` generates the traits and the router builders.
- `client` generates the channel client and the REST clients, with the default reqwest transport.
- With no features, neither side is generated and the crate holds the shared types.

## Checks

```bash
cargo check -p bidirectional-chat-api --locked
cargo check -p bidirectional-chat-api --no-default-features --features server --locked
cargo check -p bidirectional-chat-api --no-default-features --features client --locked
cargo test -p bidirectional-chat-api --locked
cargo test -p bidirectional-chat-api --no-default-features --features server --locked
cargo test -p bidirectional-chat-api --no-default-features --features client --locked
cargo clippy -p bidirectional-chat-api --all-targets --all-features --locked -- -D warnings
```
