//! The `resources`, `access` and `tenancy` syntax of the Rust API Stack service macros, and the
//! code generated for it.
//!
//! An implementation detail of the service macros. The crate exists so that they parse,
//! validate and enforce resource access and tenancy alike.
//!
//! ```text
//! tenancy: required,
//! resources: {
//!     task(user_id: String, task_id: String): [read, write],
//! },
//! // on an operation:
//! access: task.write(user_id, task_id: id),
//! access: in_handler,
//! access: permission_only,
//! tenant: none,
//! ```
//!
//! [`Declarations`] and [`GuardOptions`] parse the syntax. [`AccessRules::new`] checks it against the
//! operations of the service, and is the only source of an [`AccessRules`], from which all code
//! is generated.

#![warn(missing_docs)]

mod generate;
mod manifest;
mod rules;
mod syntax;

pub use generate::{Checks, Enforcement, HookStyle};
pub use manifest::{ManifestAuth, ManifestEntry, permission_manifest};
pub use rules::{AccessRules, CallerKind, Guard, Inputs, Operation};
pub use syntax::{Declarations, GuardOptions};

#[cfg(test)]
mod tests;
