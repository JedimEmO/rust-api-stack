//! Outcome of a resource access check, independent of the transport that asked for it.
//!
//! A service definition with a `resources` block makes the service macros generate an
//! `authorize_<resource>` method on the service trait. The service answers with an
//! [`AccessResult`]; each transport turns an [`AccessError`] into its own response.

use crate::{AuthenticatedUser, sanitize_log_detail};
use thiserror::Error;

/// Why a caller did not get access to a resource.
///
/// The enum is `#[non_exhaustive]`. Code that maps it to a response sends an internal error for a
/// variant it does not know, so an unknown outcome is never a grant.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum AccessError {
    /// The resource does not exist, or the caller may not know that it does.
    ///
    /// Return it for both. Different answers would tell a caller which IDs exist.
    #[error("Resource not found")]
    NotFound,

    /// The caller may know about the resource, but not perform this action on it.
    #[error("Access to the resource is forbidden")]
    Forbidden,

    /// The decision could not be made, for instance because the database did not answer.
    ///
    /// The client gets an internal error without detail.
    #[error("Access check failed: {0}")]
    Internal(#[source] Box<dyn std::error::Error + Send + Sync>),
}

impl AccessError {
    /// Wraps the error that kept the service from deciding.
    ///
    /// Suits `map_err`, as in `load(id).await.map_err(AccessError::internal)?`.
    pub fn internal(error: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> Self {
        Self::Internal(error.into())
    }
}

/// The loaded resource, or why the caller does not get it.
pub type AccessResult<T> = Result<T, AccessError>;

/// Logs a denied access check. The generated servers call this for every denial.
///
/// A denial is a warning and a failed check is an error. The record names the operation, the
/// resource type, the action, the user ID and the tenant, so that repeated probing by one user is visible.
/// It leaves out the resource key, which is request input.
pub fn log_access_denied(
    operation: &str,
    resource: &str,
    action: &str,
    user: Option<&AuthenticatedUser>,
    error: &AccessError,
) {
    let tenant = user.and_then(|user| user.tenant.as_ref());
    let tenant = tenant.map(|tenant| sanitize_log_detail(tenant.as_str()));
    let user = user.map(|user| sanitize_log_detail(&user.user_id));
    let user = user.as_deref().unwrap_or("anonymous");
    match error {
        AccessError::Internal(detail) => {
            // An error of a database can quote the key, which the client chose.
            let detail = sanitize_log_detail(&detail.to_string());
            tracing::error!(operation, resource, action, user, tenant, error = %detail, "access check failed");
        }
        AccessError::NotFound | AccessError::Forbidden => {
            tracing::warn!(operation, resource, action, user, tenant, reason = %error, "access denied");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn internal_keeps_the_cause_as_its_source() {
        let error = AccessError::internal(std::io::Error::other("db down"));
        let source = std::error::Error::source(&error).expect("source");
        assert_eq!(source.to_string(), "db down");
    }

    #[test]
    fn denials_do_not_describe_the_resource() {
        assert_eq!(AccessError::NotFound.to_string(), "Resource not found");
        assert_eq!(
            AccessError::Forbidden.to_string(),
            "Access to the resource is forbidden"
        );
    }
}
