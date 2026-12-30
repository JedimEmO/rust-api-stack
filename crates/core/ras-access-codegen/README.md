# ras-access-codegen

The `resources`, `access` and `tenancy` syntax of the Rust API Stack service macros, and the code generated for it.

This crate is an implementation detail of `ras-rest-macro`, `ras-file-macro`, `ras-jsonrpc-macro`,
`ras-channel-macro` and the deprecated `ras-jsonrpc-bidirectional-macro`.
You do not depend on it yourself; its API follows the needs of those macros.

A permission says what kind of thing a caller may do.
It does not say which task, document or room they may do it to.
A service definition declares that second check, and the macros must enforce it alike.
Keeping the grammar, the validation and the generated check in one crate is what makes them alike.

The [resource access guide](https://github.com/JedimEmO/rust-api-stack/blob/master/documentation/src/resource-access.md)
describes the syntax and how to implement the checks,
and the [tenancy guide](https://github.com/JedimEmO/rust-api-stack/blob/master/documentation/src/tenancy.md)
what `tenancy: required` adds.

## Shape

- `Declarations` parses the service fields `resources` and `tenancy`,
  and `GuardOptions` the operation options `access` and `tenant`.
- `AccessRules::new` checks them against the operations of the service.
  It is the only way to get an `AccessRules`, so no code is generated from unchecked syntax.
- `AccessRules` generates the action enums, the key structs, the `authorize_<resource>` trait items
  and the checks that run before a handler: first the tenant, which needs only the caller, then the resource.

The macros supply what differs between transports:
the expressions for the caller and the request values, and the response sent on a denial.
