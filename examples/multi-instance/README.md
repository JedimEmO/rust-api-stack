# Multi-instance example

A board of notes that any number of server processes can serve together.
A user signs in at one instance and goes on at any other,
and a channel hears about a note that was added elsewhere.

It shows:

- a `SessionStore` and a `LocalUserStore` over Postgres, in place of the in-memory ones
- channels that hear from every instance, through `LISTEN` and `NOTIFY`
- a 503 instead of a 401 while the database is down, so nobody is signed out
- channels that outlive a short outage, and close in order when an instance stops
- tests that stop and kill real server processes

The [guide to running several instances](../../documentation/src/several-instances.md) explains the parts.

## Run

Start a database and two instances. They need the same `SESSION_KEY`, of at least 32 bytes:

```bash
docker run --rm -d --name boards -e POSTGRES_HOST_AUTH_METHOD=trust -p 127.0.0.1:5432:5432 postgres:18
export DATABASE_URL=postgres://postgres@127.0.0.1:5432/postgres
export SESSION_KEY=$(openssl rand -hex 32)
LISTEN=127.0.0.1:3001 cargo run -p multi-instance-example --locked &
LISTEN=127.0.0.1:3002 cargo run -p multi-instance-example --locked &
```

The board is called `plans`. `alice` owns it and `bob` is a member.
The password is the name followed by `-demo-password`.

## Try it

Sign in at the first instance, and use the session at the second:

```bash
token=$(curl -fsS http://127.0.0.1:3001/api/sessions \
  -H 'content-type: application/json' \
  --data '{"username":"alice","password":"alice-demo-password"}' | jq -r .token)
curl -i http://127.0.0.1:3002/api/boards/plans/notes -H "authorization: Bearer $token"
```

A token is valid for 15 minutes. Renew it at any instance before that:

```bash
token=$(curl -fsS -X POST http://127.0.0.1:3001/api/sessions/current \
  -H "authorization: Bearer $token" | jq -r .token)
```

Sign out at the second, and the first refuses the session as well:

```bash
curl -i -X DELETE http://127.0.0.1:3002/api/sessions/current -H "authorization: Bearer $token"
curl -i http://127.0.0.1:3001/api/boards/plans/notes -H "authorization: Bearer $token"
```

## Layout

- [`src/boards.rs`](src/boards.rs): the types, and the store trait the service depends on
- [`src/postgres.rs`](src/postgres.rs) and [`src/schema.sql`](src/schema.sql): everything the instances share
- [`src/api.rs`](src/api.rs): the REST and channel definitions, and their implementation
- [`src/main.rs`](src/main.rs): one instance, and how it stops
- [`tests/instances.rs`](tests/instances.rs): three processes on one database

## Checks

The tests need the database from above, and create one of their own in it for each test:

```bash
cargo test -p multi-instance-example --locked -- --ignored
cargo clippy -p multi-instance-example --all-targets --locked -- -D warnings
```
