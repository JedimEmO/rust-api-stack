use crate::SessionError;
use ras_auth_core::{AuthError, AuthenticatedUser, TenantId};
use ras_identity_core::VerifiedIdentity;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JwtClaims {
    /// The provider-scoped user ID, `"<provider_id>:<subject>"`, built by
    /// [`crate::user_id`]. Key application data on this, never on the bare subject.
    pub sub: String,
    pub exp: i64,
    pub iat: i64,
    /// When the user signed in, in Unix seconds. It stays the same when the session is renewed or
    /// changes its tenant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_time: Option<i64>,
    /// Not-before. Optional; when present the token is rejected until then
    /// (with [`crate::CLOCK_SKEW_LEEWAY_SECS`] leeway).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nbf: Option<i64>,
    pub jti: String,
    /// The provider ID from the verified identity, such as `local` or `oauth2:google`.
    pub provider_id: String,
    pub email: Option<String>,
    pub display_name: Option<String>,
    /// What the user may do. Empty in a session that is limited to a tenant; its permissions are in
    /// [`TenantClaim`].
    pub permissions: HashSet<String>,
    /// The tenant the session is limited to. Set by
    /// [`SessionService::switch_tenant`](crate::SessionService::switch_tenant).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant: Option<TenantClaim>,
    pub metadata: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iss: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aud: Option<String>,
}

impl JwtClaims {
    /// The identity the provider verified at the sign-in.
    pub(crate) fn identity(&self) -> Result<VerifiedIdentity, SessionError> {
        let subject = self.sub.strip_prefix(&self.provider_id);
        let subject = subject.and_then(|rest| rest.strip_prefix(':'));
        Ok(VerifiedIdentity {
            provider_id: self.provider_id.clone(),
            subject: subject.ok_or(SessionError::InvalidSession)?.to_string(),
            email: self.email.clone(),
            display_name: self.display_name.clone(),
            metadata: self.metadata.clone(),
        })
    }
}

/// The tenant of a session, and what the user may do there.
///
/// The permissions are here and not in [`JwtClaims::permissions`], so that a verifier that does not
/// know tenants sees a user without permissions. It would otherwise take an administrator of one
/// tenant for an administrator of the whole service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TenantClaim {
    pub id: String,
    pub permissions: HashSet<String>,
}

impl TryFrom<JwtClaims> for AuthenticatedUser {
    type Error = AuthError;

    /// The user the verified claims describe. An empty tenant makes the token invalid, rather than
    /// a session without a tenant.
    fn try_from(claims: JwtClaims) -> Result<Self, AuthError> {
        let (tenant, permissions) = match claims.tenant {
            Some(TenantClaim { id, permissions }) => {
                let id = TenantId::new(id).map_err(|_| AuthError::InvalidToken)?;
                (Some(id), permissions)
            }
            None => (None, claims.permissions),
        };
        Ok(Self::new(claims.sub)
            .with_permissions(permissions)
            .with_tenant(tenant)
            .with_session_id(claims.jti)
            .with_metadata(claims.metadata))
    }
}
