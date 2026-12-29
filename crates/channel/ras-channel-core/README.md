# ras-channel-core

The runtime of [`channel_service!`](../ras-channel-macro): typed messages over a WebSocket,
with a check on each.

You define a channel with the macro, and meet this crate in your handler:

```rust
use ras_channel_core::{Channel, ChannelResult};

async fn echo(mut channel: Channel<u32, u32>) -> ChannelResult {
    while let Some(number) = channel.recv().await {
        channel.send(number * 2).await?;
    }
    Ok(())
}
```

The handler owns the conversation; returning from it closes the connection.
While it runs, the runtime authenticates the caller again at an interval,
limits message sizes, queues and connections, and pings the client.

## Main types

| Type | Use |
|---|---|
| `Channel` | The handler's end: `recv`, `send` and `sender`. |
| `ChannelSender` | Sends to one client from anywhere. `try_send` does not wait for a slow client. |
| `ChannelError` | How a handler gives up. Detail is logged, and not sent. |
| `Peer` | The client's end of `Channel::detached`, for testing a handler without a socket. |
| `ChannelConfig` | Limits and intervals. |
| `Refusal` | What the client hears about a message that was not accepted. |
| `Connection` | The client's end of a channel. |
| `CloseReason` | Why a channel ended, on both sides. |
| `Codec` | The encoding of messages, JSON unless the definition names another. |

The [guide](../../../documentation/src/macros/channel-service.md) shows them in use.
The items in the `server` module are what the generated server is made of,
and change with the macro.

## Features

None is on by default.

| Feature | Effect |
|---|---|
| `server` | The axum server. Not on `wasm32`. |
| `client` | The client, on `tokio-tungstenite` natively and on the browser's WebSocket on `wasm32`. |
| `rustls` | `wss://` in the native client, with the Mozilla root certificates and ring. |
| `rustls-no-provider` | As `rustls`, with the crypto provider that the process installs. |

## License

Licensed under either MIT or Apache-2.0, at your option.
See [LICENSE-MIT](../../../LICENSE-MIT) and [LICENSE-APACHE](../../../LICENSE-APACHE).
