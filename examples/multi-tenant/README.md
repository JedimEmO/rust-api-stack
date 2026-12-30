# Multi-tenant example

A project tracker for two companies that share one server and one store.
A user signs in, picks a company, and from then on reaches only what belongs to it.

It shows:

- `tenancy: required` in a `rest_service!` definition, with two operations exempted by `tenant: none`
- sessions limited to a tenant, through `SessionService::switch_tenant`
- different permissions for the same user in each tenant
- a store whose every query takes the tenant, and answers the membership in the same read
- removing a member, which ends their sessions in that tenant
- signing out, with `SessionService::end_session`

The [tenancy guide](../../documentation/src/tenancy.md) explains the parts.

## Run

```bash
cargo run -p multi-tenant-example --locked
```

The server listens on `127.0.0.1:3000`, and keeps its data in memory.

## Demo data

| User | `acme` | `globex` |
| --- | --- | --- |
| `alice` | read, write, manage members | read |
| `bob` | read | not a member |
| `eve` | not a member | read, write, manage members |

The password is the name followed by `-demo-password`.
Projects 1 and 3 belong to `acme`, and project 2 to `globex`.

## Try it

Sign in as Eve and enter `globex`:

```bash
token=$(curl -fsS http://127.0.0.1:3000/api/sessions \
  -H 'content-type: application/json' \
  --data '{"username":"eve","password":"eve-demo-password"}' | jq -r .token)
token=$(curl -fsS -X POST http://127.0.0.1:3000/api/tenants/globex/session \
  -H "authorization: Bearer $token" | jq -r .token)
```

Her own project is there. The one of `acme` answers like one that does not exist:

```bash
curl -i http://127.0.0.1:3000/api/projects/2 -H "authorization: Bearer $token"
curl -i http://127.0.0.1:3000/api/projects/1 -H "authorization: Bearer $token"
curl -i http://127.0.0.1:3000/api/projects/99 -H "authorization: Bearer $token"
```

## Layout

- [`src/projects.rs`](src/projects.rs): the types, and the store traits the service depends on
- [`src/memory.rs`](src/memory.rs): the in-memory store
- [`src/api.rs`](src/api.rs): the service definition and its implementation
- [`tests/boundary.rs`](tests/boundary.rs): requests from one tenant against the other, on every route

## Checks

```bash
cargo test -p multi-tenant-example --locked
cargo clippy -p multi-tenant-example --all-targets --locked -- -D warnings
```
