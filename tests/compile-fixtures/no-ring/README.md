# compile-fixture-no-ring

A consumer crate that generates a server and a reqwest-backed client from `rest_service!` and `jsonrpc_service!`,
and must not have the `ring` crate anywhere in its dependency graph.

It depends on the macro crates and on `ras-transport-core` with `reqwest-no-provider` in place of `reqwest`.

It also uses `ras-identity-oidc`, `ras-identity-session` and `ras-jwt-core`
with `default-features = false` and the `aws-lc-rs` feature,
so signatures come from aws-lc-rs and the RustCrypto backend is not compiled.
Its one test signs and verifies a token, and asserts that aws-lc-rs is the backend in use.

CI compiles it, and then fails if `ring` shows up in its tree:

```bash
cargo check -p compile-fixture-no-ring --locked
cargo test -p compile-fixture-no-ring --locked
cargo tree -p compile-fixture-no-ring -e normal,build --prefix none --locked | grep '^ring '
```

The last command prints nothing here.
Cargo unifies features across a build, so the check only means something for this package on its own;
a workspace-wide build still compiles `ring` for the crates that ask for it.

The fixture never opens a TLS connection.
A program built this way installs a rustls crypto provider before its first `build()`,
or `ReqwestTransport::new()` panics.
`ReqwestHttpClient::new()` needs the same provider, and panics without it too.
