# Bidirectional chat example

A chat server and a terminal client.
A room is a channel over a WebSocket: opening it enters the room, and closing it leaves.
What has a request and an answer, such as listing the rooms, goes over REST.
One `channel_service!` and two `rest_service!` definitions describe both sides.

The example has three crates:

- [`api/`](api/README.md) declares the messages in a room and the REST endpoints.
- [`server/`](server/README.md) is the Axum server, with local accounts, JWT sessions and rooms, messages and profiles saved to disk.
- [`tui/`](tui/README.md) is a Ratatui terminal client built on the generated clients.

## Run

Start the server:

```bash
cargo run -p bidirectional-chat-server --locked
```

It listens on `127.0.0.1:3000`.
Chat state is saved to `./chat_data` under the directory you start it from;
set `CHAT_DATA_DIR` to put it elsewhere.

In another terminal, start the client:

```bash
cargo run -p bidirectional-chat-tui --locked
```

Debug builds of the server create two accounts, `alice` / `alice123` and `bob` / `bob123`.
To make a new account, press Ctrl+R on the login screen.
Accounts live in memory, so registered users are gone when the server stops;
rooms, messages and profiles are kept in `chat_data`.

Run the client in two terminals and sign in as `alice` and `bob` to see messages and typing indicators arrive in both.
The [client README](tui/README.md) lists the keys.

### Admin and moderator accounts

Start the server with the example configuration to also create `admin` / `admin123456` and `moderator` / `moderator123`:

```bash
CHAT_CONFIG_FILE=examples/bidirectional-chat/server/config.example.toml \
CHAT_DATA_DIR=examples/bidirectional-chat/server/chat_data \
cargo run -p bidirectional-chat-server --locked
```

The terminal client has no commands for kicking users or sending announcements.
It shows announcements, and you send them with `curl`; the [server README](server/README.md#moderation) has the commands.

## The protocol

A client enters a room by opening `rooms/{room_id}/live`, which takes the `user` permission.
A room that does not exist is created.
In the room the client sends:

| Message | Meaning |
|---|---|
| `Say(String)` | Writes to everybody in the room. |
| `StartTyping`, `StopTyping` | Shows or ends the typing indicator, which also ends after five seconds. |

The server answers with a `RoomEvent`:
`Joined` first, with the users in the room, then `Message`, `UserJoined`, `UserLeft`,
`TypingStarted`, `TypingStopped`, `Announcement` and `Kicked`.
`Rejected` says that a message broke a rule of the chat, such as its length,
and `Refused` that the server did not accept it at all.

The REST endpoints:

| Endpoint | Permission |
|---|---|
| `GET /rooms` | `user` |
| `GET /profiles/{username}`, `PUT /profile` | `user` |
| `POST /users/{username}/kick` | `moderator` |
| `POST /announcements` | `admin` |

Every registered user gets the `user` permission.
Accounts listed under `[admin]` in the configuration get the permissions listed there.

## Signing in

1. The client sends the username and password to `POST /auth/login` and receives a JWT.
2. The client sends the JWT with every REST request and with the request that opens a room.
3. The server checks the JWT before the room opens, and again every 30 seconds while the user is in it.
4. `POST /auth/logout` ends the session. The rooms close at the next check.

Sessions are held in server memory, so a restart signs every client out.

## Configuration

The server reads `config.toml` from the directory it starts in, or the file in `CHAT_CONFIG_FILE`.
Environment variables override the file.
[server/README.md](server/README.md) lists them,
and [config.example.toml](server/config.example.toml) shows every section.

`JWT_SECRET` must be at least 32 bytes and must not contain placeholder words such as `secret` or `password`.
Generate one with `openssl rand -hex 32`.
Release builds refuse to start with the built-in development secret.
