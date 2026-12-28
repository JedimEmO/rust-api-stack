# ras-access-codegen

The `resources` and `access` syntax of the Rust API Stack service macros, and the code generated for it.

This crate is an implementation detail of `ras-rest-macro`, `ras-file-macro`, `ras-jsonrpc-macro`
and `ras-jsonrpc-bidirectional-macro`.
You do not depend on it yourself; its API follows the needs of those macros.

A permission says what kind of thing a caller may do.
It does not say which task, document or room they may do it to.
A service definition declares that second check, and the four macros must enforce it alike.
Keeping the grammar, the validation and the generated check in one crate is what makes them alike.

The [resource access guide](https://github.com/JedimEmO/rust-api-stack/blob/master/documentation/src/resource-access.md)
describes the syntax and how to implement the checks.

## Shape

- `Resources` and `Access` parse the two pieces of syntax.
- `AccessRules::new` checks them against the operations of the service.
  It is the only way to get an `AccessRules`, so no code is generated from unchecked syntax.
- `AccessRules` generates the action enums, the key structs, the `authorize_<resource>` trait items
  and the call that runs before a handler.

The macros supply what differs between transports:
the expressions for the caller and the request values, and the response sent on a denial.
