//! The tenant a session belongs to, and the checks that keep requests inside it.
//!
//! A service definition with `tenancy: required` makes the generated server call
//! [`require_tenant`] before a handler runs and [`confirm_tenant`] on every resource an
//! `authorize_<resource>` method returns.

use crate::{AccessError, AccessResult, AuthenticatedUser, sanitize_log_detail};
use std::{borrow::Cow, fmt};
use thiserror::Error;

/// The tenant a session was issued for.
///
/// It comes from a verified credential, never from the request: the type does not implement
/// `Deserialize`, so it cannot be a path parameter or a field of a request body. An auth provider
/// constructs it from the token.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TenantId(String);

/// A tenant ID was empty.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("a tenant ID must not be empty")]
pub struct EmptyTenantId;

impl TenantId {
    /// A tenant ID from a verified credential.
    ///
    /// # Errors
    ///
    /// Refuses an empty ID, which would match every row whose tenant was never filled in.
    pub fn new(id: impl Into<String>) -> Result<Self, EmptyTenantId> {
        let id = id.into();
        if id.is_empty() {
            return Err(EmptyTenantId);
        }
        Ok(Self(id))
    }

    /// The ID as text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for TenantId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The `tenant` field of a serialized [`AuthenticatedUser`]. [`TenantId`] itself stays without
/// serde implementations, so that a request type cannot contain one.
pub(crate) mod serde_field {
    use super::TenantId;
    use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error};

    pub(crate) fn serialize<S: Serializer>(
        tenant: &Option<TenantId>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        tenant.as_ref().map(TenantId::as_str).serialize(serializer)
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<TenantId>, D::Error> {
        Option::<String>::deserialize(deserializer)?
            .map(TenantId::new)
            .transpose()
            .map_err(D::Error::custom)
    }
}

/// Something that belongs to one tenant, such as a database row.
///
/// In a service with `tenancy: required`, every resource type implements it, and the generated
/// server compares the answer with the tenant of the session.
///
/// ```
/// # use std::borrow::Cow;
/// struct ProjectRow {
///     tenant_id: String,
///     name: String,
/// }
///
/// impl ras_auth_core::TenantOwned for ProjectRow {
///     fn tenant_id(&self) -> Cow<'_, str> {
///         self.tenant_id.as_str().into()
///     }
/// }
/// ```
pub trait TenantOwned {
    /// The tenant the value was stored under.
    ///
    /// Return what the store says. A value copied from the session makes the comparison
    /// compare the session with itself.
    fn tenant_id(&self) -> Cow<'_, str>;
}

/// Passes `resource` on when it belongs to `tenant`.
///
/// The generated server calls this on what an `authorize_<resource>` method returns. Call it
/// yourself on what a handler loads, such as the rows of a list.
///
/// # Errors
///
/// A resource of another tenant is [`AccessError::NotFound`], as if it did not exist. It is logged
/// as an error, because it means that a query did not filter on the tenant.
pub fn confirm_tenant<R: TenantOwned>(resource: R, tenant: &TenantId) -> AccessResult<R> {
    if resource.tenant_id() == tenant.as_str() {
        return Ok(resource);
    }
    tracing::error!(
        resource = std::any::type_name::<R>(),
        tenant = %sanitize_log_detail(tenant.as_str()),
        "a resource of another tenant was loaded and withheld; its query does not filter on the tenant"
    );
    Err(AccessError::NotFound)
}

/// The tenant of the session, for an operation that needs one. The generated servers call this.
///
/// # Errors
///
/// A session without a tenant is [`AccessError::Forbidden`].
pub fn require_tenant<'a>(
    operation: &str,
    user: &'a AuthenticatedUser,
) -> AccessResult<&'a TenantId> {
    user.tenant.as_ref().ok_or_else(|| {
        log_refusal(operation, user, "the session has no tenant");
        AccessError::Forbidden
    })
}

/// Refuses a session with a tenant, for an operation that requires a permission but no tenant.
/// The generated servers call this.
///
/// Such a session carries the permissions its user has in the tenant. An `admin` of one tenant is
/// not an `admin` of the platform, so those permissions do not count here.
///
/// # Errors
///
/// A session with a tenant is [`AccessError::Forbidden`].
pub fn refuse_tenant(operation: &str, user: &AuthenticatedUser) -> AccessResult<()> {
    if user.tenant.is_none() {
        return Ok(());
    }
    log_refusal(
        operation,
        user,
        "a permission granted in a tenant does not count outside it",
    );
    Err(AccessError::Forbidden)
}

fn log_refusal(operation: &str, user: &AuthenticatedUser, reason: &str) {
    tracing::warn!(
        operation,
        user = %sanitize_log_detail(&user.user_id),
        tenant = user.tenant.as_ref().map(|tenant| sanitize_log_detail(tenant.as_str())),
        reason,
        "access denied"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Does not compile once `TenantId` implements `Deserialize`, because `_` is ambiguous then. A
    /// request could name its own tenant.
    #[test]
    fn a_tenant_cannot_come_from_a_request() {
        trait NotDeserialize<Marker> {
            fn check() {}
        }
        impl<T> NotDeserialize<()> for T {}
        impl<T: serde::de::DeserializeOwned> NotDeserialize<u8> for T {}
        <TenantId as NotDeserialize<_>>::check();
    }

    struct Row(&'static str);

    impl TenantOwned for Row {
        fn tenant_id(&self) -> Cow<'_, str> {
            self.0.into()
        }
    }

    fn user(tenant: Option<&str>) -> AuthenticatedUser {
        AuthenticatedUser::new("u").with_tenant(tenant.map(|id| TenantId::new(id).unwrap()))
    }

    #[test]
    fn only_a_resource_of_the_tenant_is_passed_on() {
        let acme = TenantId::new("acme").unwrap();
        assert!(confirm_tenant(Row("acme"), &acme).is_ok());
        for other in ["globex", "", "ACME", "acme ", "acme\0"] {
            assert!(
                matches!(
                    confirm_tenant(Row(other), &acme),
                    Err(AccessError::NotFound)
                ),
                "{other:?}"
            );
        }
    }

    #[test]
    fn an_empty_tenant_id_cannot_be_constructed() {
        assert_eq!(TenantId::new(""), Err(EmptyTenantId));
    }

    #[test]
    fn an_operation_needs_the_kind_of_session_it_declares() {
        assert_eq!(
            require_tenant("op", &user(Some("acme"))).unwrap().as_str(),
            "acme"
        );
        assert!(matches!(
            require_tenant("op", &user(None)),
            Err(AccessError::Forbidden)
        ));
        assert!(refuse_tenant("op", &user(None)).is_ok());
        assert!(matches!(
            refuse_tenant("op", &user(Some("acme"))),
            Err(AccessError::Forbidden)
        ));
    }

    #[test]
    fn a_serialized_user_keeps_its_tenant_and_refuses_an_empty_one() {
        let json = serde_json::to_value(user(Some("acme"))).unwrap();
        assert_eq!(json["tenant"], "acme");
        let back: AuthenticatedUser = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(back.tenant.unwrap().as_str(), "acme");

        let mut none = serde_json::to_value(user(None)).unwrap();
        assert!(none.get("tenant").is_none());
        let back: AuthenticatedUser = serde_json::from_value(none.clone()).unwrap();
        assert!(back.tenant.is_none());

        none["tenant"] = "".into();
        assert!(serde_json::from_value::<AuthenticatedUser>(none).is_err());
    }
}
