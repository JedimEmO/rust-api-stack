# Bidirectional chat terminal client

A Ratatui terminal client for the [bidirectional chat example](../README.md).
It signs in and lists the rooms over REST, and talks in a room over a channel.
The clients for both are generated in the [chat API crate](../api/README.md).

## Run

Start the [server](../server/README.md) first, then run the client in another terminal:

```bash
cargo run -p bidirectional-chat-server --locked
cargo run -p bidirectional-chat-tui --locked
```

The client connects to `http://localhost:3000`.
Set `SERVER_URL`, in the environment or in a `.env` file in the current directory, to use another server:

```env
SERVER_URL=http://127.0.0.1:4000
```

## Accounts

Debug builds of the server create `alice` / `alice123` and `bob` / `bob123`.
Press Ctrl+R on the login screen to register a new account.
When the server runs with `config.example.toml`, `admin` / `admin123456` and `moderator` / `moderator123` also exist.

## Keys

Login and registration screens:

- Tab switches between the username and password fields.
- Enter signs in, or registers and then signs in.
- Ctrl+R opens the registration screen.
- Esc quits from the login screen and goes back from the registration screen.

Room list:

- 1 to 9 join the room with that number.
- R refreshes the list.
- Q disconnects and quits.

Chat:

- Enter sends the message.
- Esc leaves the room and returns to the room list.
- `/quit` or `/exit` disconnects and quits.

The sidebar shows the users in the room with their cat avatars.
When someone types, their avatar shows a speech bubble and a line at the bottom names them;
both clear after five seconds without a keystroke.

## How it uses the generated clients

`ChatSession` in [src/app.rs](src/app.rs) holds a `ChatApiClient` for REST and a `ChatClient` for the rooms,
both with the JWT from the login response.
Entering a room opens a channel and waits for its first event.
A task then reads the events and passes them to the UI loop, and sends what the user writes.
When the server closes the room, the client shows why and returns to the room list.
Login and registration in [src/auth.rs](src/auth.rs) use `reqwest` with the request and response types from the API crate.

## Checks

```bash
cargo test -p bidirectional-chat-tui --locked
```
