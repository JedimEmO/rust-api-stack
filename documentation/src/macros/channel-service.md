# `channel_service!`

`channel_service!` defines typed channels over a WebSocket.
You choose the messages that go in each direction,
and the generated server checks who may open a channel and who may send each message.

Use it when the server has something to say without being asked:
chat, live boards, progress updates.
For plain request and response, use [`rest_service!`](rest-service.md) or [`jsonrpc_service!`](jsonrpc-service.md).
A page that shows a board usually uses both:
it loads the board over REST, and follows its changes over a channel.

## The problem

A WebSocket is one request that stays open.
The usual middleware authenticates that request and then sees nothing more.
Whether *this* message may move *this* card, an hour later, by a user whose access was removed since,
is up to the handler, in every branch of a `match`.

This macro puts those questions in the definition.
A message that is not allowed never reaches the handler.

## Dependencies and features

Put the definition in a shared API crate,
so that the server and its clients compile against the same messages.

```toml
[dependencies]
ras-channel-core = "0.1"
ras-channel-macro = { version = "0.1", default-features = false }
serde = { version = "1", features = ["derive"] }

[features]
server = ["ras-channel-core/server"]
client = ["ras-channel-core/client"]
```

These are all the dependencies the generated code needs.
Write `feature_gated: true` in the definition to put the generated code behind these two features.
Without it, the `server` and `client` features of the macro crate decide, and both are on by default.
Cargo unifies those over a whole build,
so a crate that wants only the client could get the server code as well.

A native client that connects to `wss://` also needs `ras-channel-core/rustls`,
or `rustls-no-provider` when the process installs its own TLS crypto provider.
A browser client needs neither.

## Defining a channel

We define a board that several people edit at once.
First come the messages:

```rust,ignore
use ras_channel_core::Refusal;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MoveCard {
    pub card_id: String,
    pub column: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BoardEvent {
    CardMoved { user_id: String, card: MoveCard },
    CursorMoved { user_id: String, x: i32, y: i32 },
    Refused(Refusal),
}

impl From<Refusal> for BoardEvent {
    fn from(refusal: Refusal) -> Self {
        Self::Refused(refusal)
    }
}
```

`BoardEvent` is what the server sends, and it is an ordinary type of yours.
The `From<Refusal>` is there because the server refuses messages on its own,
and it tells the client in your protocol.

Then the service:

```rust,ignore
use ras_channel_macro::channel_service;

channel_service!({
    service_name: Live,
    base_path: "/api",
    feature_gated: true,
    resources: {
        /// A board, visible to its members.
        board(board_id: String): [read, write],
    },
    channels: [
        /// The live view of a board.
        WITH_PERMISSIONS(["board:read"]) board: boards/{board_id: String}/live {
            access: board.read(board_id),
            receive: [
                /// Moves a card to another column.
                WITH_PERMISSIONS(["board:write"]) MoveCard(MoveCard) {
                    access: board.write(board_id),
                },
                /// Shows the others where you are.
                WITH_PERMISSIONS([]) Cursor((i32, i32)) { access: channel },
            ],
            send: BoardEvent,
        },
    ],
});
```

Observe that `MoveCard` asks for more than the channel does.
Everybody who may read the board can follow it; moving a card takes `board:write` and write access to this board.

The fields of the service:

| Field | Required | Contents |
|---|---|---|
| `service_name` | yes | Prefix for the generated items. |
| `base_path` | yes | Prefix for the paths of the channels. |
| `feature_gated` | no, default `false` | Puts the generated code behind the `server` and `client` features of the invoking crate. |
| `codec` | no, default JSON | The type that encodes messages; see [Another encoding](#another-encoding). |
| `tenancy` | no | `required` limits the service to the tenant of the session; see [Tenancy](../tenancy.md). |
| `resources` | no | What the server asks your service about; see [Resource access](../resource-access.md). |
| `channels` | yes | The channels: `AUTH name: path { options }`. |

The options of a channel:

| Option | Required | Contents |
|---|---|---|
| `receive` | no | The messages a client sends. Without it the channel only sends, and closes when the client sends something. |
| `send` | yes | The type of the messages the server sends. Needs `From<Refusal>` when there is a `receive`. |
| `access` | in a service with `resources`, unless the channel is `UNAUTHORIZED` | As in the other macros: `resource.action(keys)`, `in_handler` or `permission_only`. |
| `tenant` | no | `none` admits a session without a tenant. |

A message is `AUTH Name(Payload) { access: ... }`, and the payload is optional.
A doc comment or a `#[serde(...)]` attribute on a message ends up on the generated enum variant.

## Who may send a message

The auth requirement of a message is written like that of the channel,
and it has to fit the channel's callers:

| Channel | Its messages |
|---|---|
| `UNAUTHORIZED` | `UNAUTHORIZED` |
| `OPTIONAL_AUTH` | `OPTIONAL_AUTH` or `WITH_PERMISSIONS` |
| `WITH_PERMISSIONS` | `WITH_PERMISSIONS`; use `[]` when the requirement of the channel is enough |

In a service with `resources`, a message says what it acts on:

- `board.write(board_id)` asks your service, with the key from the path of the channel.
- `board.write(board_id: message.from_board)` takes the key from a field of the message, and `message` alone is the whole payload.
- `channel` says that the check the channel was opened with is enough.
- `in_handler` and `permission_only` mean what they mean in the other macros.

There is no default; a message without `access` does not compile.

The server answers a message it does not accept with your `From<Refusal>`, and the channel stays open.
`Refusal::reason` is `Unreadable`, `Forbidden`, `NotFound` or `Unavailable`,
and `Refusal::message` is the name of the message, if the server could read it.

## Implementing the server

The macro generates `LiveTrait` with one method per channel and one per resource:

```rust,ignore
use ras_channel_core::{
    ChannelError, ChannelResult,
    auth::{AccessError, AccessResult, AuthenticatedUser},
};
use tokio::sync::broadcast;

pub struct Boards {
    boards: HashMap<String, Board>,
}

#[derive(Clone)]
pub struct Board {
    members: Vec<String>,
    editors: Vec<String>,
    events: broadcast::Sender<BoardEvent>,
}

impl LiveTrait for Boards {
    type Board = Board;

    async fn authorize_board(
        &self,
        user: &AuthenticatedUser,
        action: LiveBoardAction,
        key: LiveBoardKey<'_>,
    ) -> AccessResult<Board> {
        let board = self.boards.get(key.board_id).ok_or(AccessError::NotFound)?;
        if !board.members.contains(&user.user_id) {
            return Err(AccessError::NotFound);
        }
        match action {
            LiveBoardAction::Read => Ok(board.clone()),
            LiveBoardAction::Write if board.editors.contains(&user.user_id) => Ok(board.clone()),
            LiveBoardAction::Write => Err(AccessError::Forbidden),
        }
    }

    async fn board(
        &self,
        user: &AuthenticatedUser,
        board: Board,
        _board_id: String,
        channel: LiveBoardChannel,
    ) -> ChannelResult {
        follow(user.user_id.clone(), board, channel).await
    }
}
```

The handler receives the caller, the tenant in a service with `tenancy: required`,
the resource that the check returned, the path parameters, and the channel, in that order.
From there on the conversation is its own:

```rust,ignore
async fn follow(
    user_id: String,
    board: Board,
    mut channel: Channel<LiveBoardIncoming, BoardEvent>,
) -> ChannelResult {
    let mut events = board.events.subscribe();
    loop {
        tokio::select! {
            message = channel.recv() => {
                let user_id = user_id.clone();
                let event = match message {
                    Some(LiveBoardIncoming::MoveCard(card)) => BoardEvent::CardMoved { user_id, card },
                    Some(LiveBoardIncoming::Cursor((x, y))) => BoardEvent::CursorMoved { user_id, x, y },
                    None => return Ok(()),
                };
                let _ = board.events.send(event);
            }
            event = events.recv() => {
                // An error means that this client missed events. It has to load the board again.
                channel.send(event.map_err(ChannelError::internal)?).await?;
            }
        }
    }
}
```

`recv` gives `None` when the connection has ended, and it is safe to use in `select!`.
Keep calling it in a handler that only sends as well;
otherwise a client that vanished is noticed only when a write fails.
Returning closes the connection.
`Ok(())` is an ordinary end,
`AccessError::Forbidden` and `NotFound` tell the client that access was denied,
and `ChannelError::internal` is logged while the client sees only that something failed.

The handler and the socket run next to each other,
so pings, rechecks and outgoing messages go on while the handler waits for a database.
When the connection ends first, the handler has ten seconds to clean up, and is then dropped.

### Sending from elsewhere

`channel.sender()` gives a `ChannelSender`, which can be cloned and stored,
for example in a list of the members of a room.

`send` waits while the queue of the client is full.
When you send to many clients, one slow client would then hold up the rest.
Use `try_send` there, and `close` a client that does not keep up.

The crate has no broadcast of its own, and no topics.
What a room is and who hears what is up to you;
a `tokio::sync::broadcast` as above, or a map of senders as in the
[chat example](https://github.com/JedimEmO/rust-api-stack/tree/master/examples/bidirectional-chat), is a few lines.
Both reach the clients of one process.
With [several server processes](../several-instances.md#channels), a message broker has to carry the events between them.

### Mounting it

```rust,ignore
let live = LiveBuilder::new(Boards { boards })
    .auth_provider(my_auth_provider)
    .build();

let app = axum::Router::new().merge(live).merge(rest_routes);
```

`build` returns an axum router. It panics when the configuration is invalid.

## What the server checks

Before the connection opens, the request goes through the same steps as a REST request:

| Step | Refused with |
|---|---|
| The caller is identified, and holds the permissions of the channel. | 401, 403, or 503 when the auth provider is down |
| The path parameters decode. | 400 |
| The session has a tenant, and `authorize_<resource>` agrees. | 403, 404 or 500 |
| The service and the caller have a connection left. | 503 or 429 |

Then for each message: it is within the size limit, it decodes,
the caller holds its permissions, and `authorize_<resource>` agrees.
That is one call to your service for each such message.
It happens when the message arrives; one message can then wait until the handler calls `recv` again.
Use `access: channel` for frequent messages that need no check of their own, such as a cursor.

While the channel is open, the server authenticates the caller again and repeats the check of the channel,
at least every 30 seconds. `recheck_every` sets this.
A session that ended closes the channel, and so does access that was taken away.
Permissions that changed count for the next message.

So a user who lost access keeps an open channel for up to 30 seconds.
Where that is too long, end the channel from the code that removes the access, with `ChannelSender::close`.
That reaches the channels of this process only.

When the auth provider or your check fails or hangs, the server tries again until the 30 seconds are over.
Then it closes the channel, because nobody knows whether the caller still has access.
A database failover would disconnect everybody that way,
and `outage_grace` keeps the channels open for longer.
The price is that somebody who signs out during the outage stays connected as long.

### Limits

`LiveBuilder::config` takes a `ChannelConfig`:

| Field | Default | What it limits |
|---|---|---|
| `max_message_size` | 64 KiB | One message from a client. A larger one closes the channel. |
| `messages_per_second` | 100 | Messages from one connection, over time. Pings count too. |
| `message_burst` | 200 | Messages that a quiet client may send at once. |
| `queue` | 64 | Outgoing messages that wait for a slow client. |
| `recheck_every` | 30 s | The longest time between two checks of the session and the access. |
| `outage_grace` | 0 s | How much longer a channel stays open when the checks cannot be made. |
| `ping_every`, `idle_timeout` | 30 s, 90 s | A client that is silent for the timeout is disconnected. An answer to a ping counts. |
| `write_timeout` | 10 s | The time for one message to leave. |
| `handler_grace` | 10 s | The time a handler may go on after its connection ended. |
| `max_connections` | 10 000 | All connections of the service, in one process. |
| `max_connections_per_user` | 32 | The connections of one user. |
| `max_anonymous_connections` | 5 000 | The connections of all anonymous callers together. |

A client that sends faster is not disconnected, and no message is lost.
The server just reads no faster, so the rest waits in the network and then at the client.
Refused messages count as well, because each can cost a call to `authorize_<resource>`.
Lower the limit when a message is expensive to handle.

The server reads the next message only when the handler takes the previous one,
so a client cannot fill the memory.

### Stopping the server

A WebSocket outlives the request that opened it, so the graceful shutdown of `axum::serve` does not wait for it.
Give the builder a `Shutdown`, and close the channels before the process ends:

```rust,ignore
let shutdown = Shutdown::new();
let app = LiveBuilder::new(service).shutdown(shutdown.clone()).build();

axum::serve(listener, app).with_graceful_shutdown(terminated()).await?;
shutdown.close_channels(Duration::from_secs(10)).await;
```

Each client is told `GoingAway`, at a random moment within the 10 seconds,
so they do not all reconnect to the other instances at once.
The handlers then have `handler_grace` to finish.
Give the process that much time in total before it is killed.

## Signing in

The server reads a credential from one of three places:

- `Authorization: Bearer <token>`.
- The WebSocket subprotocol `bearer.<token>`, for browsers, which cannot set headers on a WebSocket.
  The client offers it next to `ras-channel`, and the server selects `ras-channel`, so the token is not echoed.
- The session cookie, after `LiveBuilder::auth_cookie`.

A browser sends cookies with a WebSocket request from any site, and CORS does not apply to it.
A cookie therefore counts only when the `Origin` of the page is the host of the server.
Pages on another host need `allow_origin("https://app.example.com")`.
So does your own page behind a proxy that rewrites the `Host` header.
The check compares hosts and not `http` with `https`,
because a server behind a proxy does not know which of the two the page used.
Send an HSTS header, so that no page of your host is served over `http`.

## Using the client

The client has one method per channel. It works natively and in the browser.

```rust,ignore
let mut client = LiveClient::new("https://api.example.com");
client.set_bearer_token(Some(token));

let mut board = client.board("board-1".to_string()).await?;
board.send(LiveBoardIncoming::Cursor((3, 4))).await?;

loop {
    match board.recv().await {
        Ok(event) => show(event),
        Err(ClientError::Closed(CloseReason::SessionEnded)) => return sign_in_again(),
        Err(ClientError::Closed(reason)) => return offer_reconnect(reason),
        Err(error) => eprintln!("ignored a message: {error}"),
    }
}
```

Keep calling `recv`, also in a client that only sends.
In a native client that is what answers the pings of the server.

A request that the server refuses gives `ClientError::Refused` with the HTTP status.
A browser hides that status from the page, which gets `ClientError::Connection` instead.

A channel closes with `SessionEnded` when the token it was opened with expires,
also when the client has [renewed](../identity-and-sessions.md#renewing-a-session) its session since.
Give each new token to `set_bearer_token`, and open the channel again before you ask the user to sign in.

The client does not reconnect.
Events are lost while a client is away, and only you know how to catch up;
opening the channel and then loading the board again is often enough.
In the other order, an event between the two steps is lost.

| `CloseReason` | Code | Meaning |
|---|---|---|
| `Finished` | 1000 | The handler returned, or the client closed. |
| `Unreadable` | 1002 | A broken frame, or a message over the size limit. |
| `NothingAccepted` | 1003 | The channel only sends, and the client sent something. |
| `Failed` | 1011 | The handler failed, or returned `AccessError::Internal`. |
| `Unavailable` | 1013 | The server could not check the session or the access. Try again later. |
| `SessionEnded` | 4401 | The session ended or the token expired. Open again with a renewed token, or sign in again. |
| `Denied` | 4403 | The caller may not use this channel, or not any more. |
| `Idle` | 4408 | The client was silent for too long. |
| `Lost` | none | The connection broke. |

### A client in another language

Each message is one text frame with JSON.
A message to the server is `{"type": "move_card", "data": {"card_id": "card-1", "column": 2}}`,
with the name in snake case, and without `data` when there is no payload.
A message from the server is your `send` type as serde writes it.

```javascript
const socket = new WebSocket(
  'wss://api.example.com/api/boards/board-1/live',
  ['ras-channel', `bearer.${token}`],
);
socket.onmessage = (frame) => show(JSON.parse(frame.data));
```

No OpenAPI or AsyncAPI document is generated for channels.

A server that loses its power says nothing.
The native client asks when it heard nothing for 60 seconds, and reports `Lost` after another 60.
A browser does not tell a page about pings, so there the end comes when the browser itself gives up.

## Another encoding

JSON is readable, and large.
To use another format, implement `Codec` and name it in the definition as `codec: MessagePack`.
The server and the client then both use it:

```rust,ignore
use ras_channel_core::{Codec, Frame};

pub struct MessagePack;

impl Codec for MessagePack {
    fn encode<T: Serialize>(
        message: &T,
    ) -> Result<Frame, Box<dyn std::error::Error + Send + Sync>> {
        Ok(Frame::Binary(rmp_serde::to_vec_named(message)?.into()))
    }

    fn decode<T: DeserializeOwned>(
        frame: &Frame,
    ) -> Result<T, Box<dyn std::error::Error + Send + Sync>> {
        match frame {
            Frame::Binary(bytes) => Ok(rmp_serde::from_slice(bytes)?),
            Frame::Text(_) => Err("expected a binary frame".into()),
        }
    }
}
```

The checks work on decoded messages, so they are the same for every encoding.

## Testing a handler

`Channel::detached` gives a channel without a connection, and the client's end of it:

```rust,ignore
let (channel, mut peer) = Channel::detached(8);
tokio::spawn(follow("alice".to_string(), board, channel));

peer.send(LiveBoardIncoming::Cursor((3, 4))).await?;
assert!(matches!(peer.recv().await, Some(BoardEvent::CursorMoved { x: 3, y: 4, .. })));
```

The checks do not run here. To test those, serve the router and use the generated client.

## Moving from `jsonrpc_bidirectional_service!`

That macro runs all methods of a service over one connection, with JSON-RPC in both directions.
Most of those methods are requests with an answer, and fit REST or JSON-RPC over HTTP better.
What remains is the live part, and that becomes a channel.

| `jsonrpc_bidirectional_service!` | Replacement |
|---|---|
| A `client_to_server` method whose response matters | An endpoint of `rest_service!` or a method of `jsonrpc_service!` |
| A `client_to_server` method that feeds the live view | A message in `receive` |
| `server_to_client` | A variant of the `send` type |
| `server_to_client_calls` | A message in `send`, and one in `receive` for the answer |
| Topics and `authorize_subscribe` | A channel with the topic in its path, and `access` |
| `ConnectionManager` | `ChannelSender`s that you keep where you need them |
| `on_client_connected`, `on_client_disconnected` | The start and the end of the handler |

The two speak different protocols, so a server that has clients of both serves both for a while.
Mount them on different paths.
