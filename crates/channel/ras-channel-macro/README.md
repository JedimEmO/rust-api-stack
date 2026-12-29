# ras-channel-macro

The `channel_service!` macro defines typed channels over a WebSocket,
and checks who may open a channel and who may send each message.

A WebSocket is one request that stays open.
The usual middleware authenticates that request and then sees nothing more,
so whether a message is allowed ends up in the branches of a handler.
This macro puts it in the definition,
with the permissions, resource checks and tenancy of the other Rust API Stack service macros.

```rust,ignore
channel_service!({
    service_name: Live,
    base_path: "/api",
    resources: {
        /// A board, visible to its members.
        board(board_id: String): [read, write],
    },
    channels: [
        /// The live view of a board.
        WITH_PERMISSIONS(["board:read"]) board: boards/{board_id: String}/live {
            access: board.read(board_id),
            receive: [
                WITH_PERMISSIONS(["board:write"]) MoveCard(MoveCard) {
                    access: board.write(board_id),
                },
                WITH_PERMISSIONS([]) Cursor((i32, i32)) { access: channel },
            ],
            send: BoardEvent,
        },
    ],
});
```

Notice that `MoveCard` has a requirement of its own.
A user who may only read the board can follow it,
and a `MoveCard` from that user is refused before the handler sees it.

This generates the enum `LiveBoardIncoming`, the trait `LiveTrait` to implement,
`LiveBuilder`, which gives an axum router, and `LiveClient`.
The handler receives the caller, the board and the channel, and runs until it returns:

```rust,ignore
while let Some(message) = channel.recv().await {
    // Every message that arrives here is allowed.
}
```

It is not a messaging system.
There are no topics and no broadcast; the [guide] shows how to build a room from a few lines.

## Installing

```toml
[dependencies]
ras-channel-core = "0.1"
ras-channel-macro = { version = "0.1", default-features = false }
serde = { version = "1", features = ["derive"] }

[features]
server = ["ras-channel-core/server"]
client = ["ras-channel-core/client"]
```

With `feature_gated: true` in the definition,
the generated code is behind these two features of your crate.

| Feature of the macro | Default | Effect without `feature_gated` |
|---|---|---|
| `server` | on | Generates the trait and the builder. |
| `client` | on | Generates the client. |

The feature `permissions` adds a permission manifest, with or without `feature_gated`.
It needs `ras-permission-manifest`.

## Where to go next

- The [guide] covers every option, the limits, signing in from a browser, and testing.
- [`ras-channel-core`](../ras-channel-core) is the runtime.
- [`examples/bidirectional-chat`](../../../examples/bidirectional-chat) is a chat with rooms, built on a channel.

[guide]: ../../../documentation/src/macros/channel-service.md

## License

Licensed under either MIT or Apache-2.0, at your option.
See [LICENSE-MIT](../../../LICENSE-MIT) and [LICENSE-APACHE](../../../LICENSE-APACHE).
