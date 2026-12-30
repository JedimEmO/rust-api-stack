# Summary

[Introduction](introduction.md)

- [Why typed service definitions](why-typed-service-definitions.md)
- [Auth in the API contract](auth-in-api-contract.md)
- [Resource access](resource-access.md)
- [Tenancy](tenancy.md)

# Application tutorial

- [Build a typed workspace app](tutorial/index.md)
  - [Design the contract](tutorial/design-the-contract.md)
  - [Create the API crate](tutorial/create-the-api-crate.md)
  - [Implement the server](tutorial/implement-the-server.md)
  - [Build clients](tutorial/build-clients.md)
  - [Test, ship and evolve](tutorial/test-ship-and-evolve.md)

# Macro guides

- [`jsonrpc_service!`](macros/jsonrpc-service.md)
- [`rest_service!`](macros/rest-service.md)
- [`file_service!`](macros/file-service.md)
- [`channel_service!`](macros/channel-service.md)
- [`jsonrpc_bidirectional_service!` (deprecated)](macros/bidirectional-jsonrpc-service.md)

# Integration topics

- [Generated specs and clients](generated-specs-and-clients.md)
- [Permission manifests](permission-manifests.md)
- [Identity and sessions](identity-and-sessions.md)
  - [Signing in with OpenID Connect](openid-connect.md)
  - [Asymmetric sessions and JWKS](asymmetric-sessions.md)
- [Running several instances](several-instances.md)
- [Observability](observability.md)
