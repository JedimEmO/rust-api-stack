//! The `resources` and `access` syntax of the Rust API Stack service macros, and the code
//! generated for it.
//!
//! An implementation detail of the four service macros. The crate exists so that they parse,
//! validate and enforce resource access alike.
//!
//! ```text
//! resources: {
//!     task(user_id: String, task_id: String): [read, write],
//! },
//! // on an operation:
//! access: task.write(user_id, task_id: id),
//! access: in_handler,
//! access: permission_only,
//! ```
//!
//! [`Resources`] and [`Access`] parse the syntax. [`AccessRules::new`] checks it against the
//! operations of the service, and is the only source of an [`AccessRules`], from which all code
//! is generated.

#![warn(missing_docs)]

mod generate;
mod rules;
mod syntax;

pub use generate::{CallerExpr, Enforcement, HookStyle, manifest_access, spec_access};
pub use rules::{AccessRules, CallerKind, Inputs, Operation};
pub use syntax::{Access, Resources};

#[cfg(test)]
mod tests;
