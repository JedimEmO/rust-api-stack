use crate::jwt::{decode_jwt, encode_jwt};
use crate::{
    ActiveSession, CLOCK_SKEW_LEEWAY_SECS, InMemorySessionStore, JwtClaims, SessionConfig,
    SessionError, SessionStore, TenantClaim,
};
use ras_auth_core::{AuthenticatedUser, sanitize_log_detail};
use ras_identity_core::{IdentityError, IdentityProvider, TenantPermissions, UserPermissions};
use ras_jwt_core::{JwtValidator, KeyRing, SignatureAlgorithm, Validation};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::RwLock;
use uuid::Uuid;

/// Issues session tokens, verifies them, and ends sessions before they expire.
///
/// Everything it remembers is in the [`SessionStore`] and the [`KeyRing`]. Instances that share
/// the store and have the same keys accept each other's tokens.
pub struct SessionService {
    config: SessionConfig,
    providers: RwLock<HashMap<String, Arc<dyn IdentityProvider>>>,
    /// `None` when active sessions are not enforced.
    store: Option<Arc<dyn SessionStore>>,
    permissions_provider: Option<Arc<dyn UserPermissions>>,
    tenant_permissions: Option<Arc<dyn TenantPermissions>>,
    /// Set when the service signs with asymmetric keys; `None` means HMAC.
    asymmetric: Option<AsymmetricKeys>,
}

struct AsymmetricKeys {
    ring: Arc<KeyRing>,
    /// Verifies signatures against the ring. The claims are checked by
    /// `verify_session`, with the same rules as for HMAC tokens.
    validator: JwtValidator,
}

impl SessionService {
    pub fn new(config: SessionConfig) -> Result<Self, SessionError> {
        config.validate()?;
        Ok(Self::new_unchecked(config))
    }

    /// Build a service that signs sessions with the key ring's signing key.
    ///
    /// Tokens carry the signing key's `kid` and algorithm in their header.
    /// `verify_session` accepts a token from any key the ring publishes, under that
    /// key's algorithm only, so tokens of a rotated-out key keep working until
    /// [`KeyRing::retire`] removes it. Rotate through the same `Arc<KeyRing>` while the
    /// service runs.
    ///
    /// `config.jwt_secret` and `config.algorithm` are not used; build the config with
    /// [`SessionConfig::new_asymmetric`]. HMAC tokens are refused by a service built
    /// this way, whatever secret they were signed with.
    pub fn with_key_ring(config: SessionConfig, ring: Arc<KeyRing>) -> Result<Self, SessionError> {
        config.validate_without_secret()?;
        // Issuer and audience are checked by `verify_session`; this validation only
        // carries the algorithm allow-list for the signature check. The keys are the
        // ring's own, each pinned to its algorithm, so every algorithm a signing key
        // can have is allowed: a narrower list would refuse the tokens this service
        // signs with such a key.
        let validation = Validation::new(
            config.iss.clone().unwrap_or_default(),
            config.aud.clone().unwrap_or_default(),
        )
        .with_algorithms(SignatureAlgorithm::ALL.iter().copied());
        let validator = JwtValidator::new(ring.clone(), validation);
        let mut service = Self::new_unchecked(config);
        service.asymmetric = Some(AsymmetricKeys { ring, validator });
        Ok(service)
    }

    fn new_unchecked(config: SessionConfig) -> Self {
        let store = config
            .enforce_active_sessions
            .then(|| Arc::new(InMemorySessionStore::new()) as Arc<dyn SessionStore>);
        Self {
            config,
            providers: RwLock::new(HashMap::new()),
            store,
            permissions_provider: None,
            tenant_permissions: None,
            asymmetric: None,
        }
    }

    /// The key ring this service signs with, when it was built by
    /// [`SessionService::with_key_ring`].
    pub fn key_ring(&self) -> Option<&Arc<KeyRing>> {
        self.asymmetric.as_ref().map(|keys| &keys.ring)
    }

    /// Records active sessions in `store`, in place of this process's memory.
    ///
    /// Several instances that accept the same tokens need one they share. A store turns
    /// [`SessionConfig::enforce_active_sessions`] on, whatever the configuration says.
    pub fn with_session_store(mut self, store: Arc<dyn SessionStore>) -> Self {
        self.store = Some(store);
        self
    }

    pub fn with_permissions(mut self, provider: Arc<dyn UserPermissions>) -> Self {
        self.permissions_provider = Some(provider);
        self
    }

    pub fn set_permissions_provider(&mut self, provider: Arc<dyn UserPermissions>) {
        self.permissions_provider = Some(provider);
    }

    /// Sets where [`switch_tenant`](Self::switch_tenant) looks up memberships. Without one, it
    /// refuses every tenant.
    pub fn with_tenant_permissions(mut self, tenants: Arc<dyn TenantPermissions>) -> Self {
        self.tenant_permissions = Some(tenants);
        self
    }

    /// Register an identity provider under its `provider_id()`.
    ///
    /// # Panics
    ///
    /// Panics if the provider ID is empty or contains `:`. The part of a
    /// user ID before the first `:` names the registered provider (see
    /// [`user_id`](crate::user_id)), so a registered ID must not contain one.
    pub async fn register_provider(&self, provider: Box<dyn IdentityProvider>) {
        let provider_id = provider.provider_id().to_string();
        assert!(
            !provider_id.is_empty() && !provider_id.contains(':'),
            "identity provider ID {provider_id:?} must be non-empty and must not contain ':'"
        );
        let mut providers = self.providers.write().await;
        providers.insert(provider_id, provider.into());
    }

    /// Signs a user in: the provider verifies `auth_payload`, and the token of the new session is
    /// returned.
    ///
    /// After the session is recorded, the permission source is asked, and the provider for its
    /// [`credential_version`](IdentityProvider::credential_version). So when you change a password
    /// or what a user may do, and then call [`end_user_sessions`](Self::end_user_sessions), no
    /// sign-in that was under way gets around the change. A provider without credential versions
    /// cannot notice a disabled account that late; let the permission source return an error then.
    ///
    /// A sign-in that fails at this point may already have ended the user's oldest session, when
    /// they had as many as [`SessionConfig::max_sessions_per_user`] allows.
    pub async fn begin_session(
        &self,
        provider_id: &str,
        auth_payload: serde_json::Value,
    ) -> Result<String, SessionError> {
        let provider = self.providers.read().await.get(provider_id).cloned();
        let provider =
            provider.ok_or_else(|| IdentityError::ProviderNotFound(provider_id.to_string()))?;

        // Without a record nothing can end the session, and the second look would be of no use.
        let recorded = self.store.is_some();
        let version = async || match recorded {
            true => provider.credential_version(&auth_payload).await,
            false => Ok(None),
        };
        let version_before = version().await?;
        let identity = provider.verify(auth_payload.clone()).await?;

        // A provider may only issue identities in its own namespace: its
        // registered ID, or a sub-namespace such as `oauth2:google` under
        // `oauth2`. Otherwise one provider could mint another's user IDs.
        let in_namespace = identity
            .provider_id
            .strip_prefix(provider_id)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(':'));
        if !in_namespace {
            return Err(IdentityError::ProviderError(format!(
                "provider '{provider_id}' returned an identity for provider '{}'",
                identity.provider_id
            ))
            .into());
        }

        let now = unix_now();
        let claims = JwtClaims {
            sub: crate::user_id(&identity),
            exp: after(now, self.config.jwt_ttl),
            iat: now,
            auth_time: Some(now),
            nbf: None,
            jti: Uuid::new_v4().to_string(),
            provider_id: identity.provider_id.clone(),
            email: identity.email.clone(),
            display_name: identity.display_name.clone(),
            permissions: HashSet::new(),
            tenant: None,
            metadata: identity.metadata.clone(),
            iss: self.config.iss.clone(),
            aud: self.config.aud.clone(),
        };

        // The user ID is provider-scoped, so a login at one provider never ends a session that
        // another provider's identity owns.
        let limit = Some(self.config.max_sessions_per_user);
        self.issue(claims, limit, async |claims| {
            if version().await? != version_before {
                tracing::warn!(user = %sanitize_log_detail(&claims.sub),
                    "sign-in refused: the credential changed in the meantime");
                return Err(IdentityError::InvalidCredentials.into());
            }
            claims.permissions = self.user_permissions(claims).await?;
            Ok(())
        })
        .await
    }

    /// Records the session of `claims`, lets `grant` look up its permissions, and signs the token.
    ///
    /// The order closes a race. Whoever takes a permission away or changes a password does that
    /// first, and ends the sessions afterwards. Either the session is recorded by then, and ends
    /// with the others, or it is recorded later, and the lookup sees the change.
    async fn issue(
        &self,
        mut claims: JwtClaims,
        limit: Option<usize>,
        grant: impl AsyncFnOnce(&mut JwtClaims) -> Result<(), SessionError>,
    ) -> Result<String, SessionError> {
        if let Some(store) = &self.store {
            store.insert(ActiveSession::from(&claims), limit).await?;
        }
        let granted = grant(&mut claims).await;
        let token = granted.and_then(|()| self.sign(&claims));
        if token.is_err() {
            self.forget(&claims).await;
        }
        token
    }

    /// What the user of `claims` may do outside of a tenant now.
    async fn user_permissions(&self, claims: &JwtClaims) -> Result<HashSet<String>, SessionError> {
        Ok(match &self.permissions_provider {
            Some(source) => {
                let permissions = source.get_permissions(&claims.identity()?).await?;
                permissions.into_iter().collect()
            }
            None => HashSet::new(),
        })
    }

    /// Takes back the record of a session whose token is not handed out. A record that stays is
    /// harmless, since nobody has a token for it.
    async fn forget(&self, claims: &JwtClaims) {
        if let Some(store) = &self.store
            && let Err(error) = store.remove(&claims.sub, &claims.jti).await
        {
            tracing::warn!(%error, "an unused session stays recorded until it expires");
        }
    }

    fn sign(&self, claims: &JwtClaims) -> Result<String, SessionError> {
        match &self.asymmetric {
            Some(keys) => keys.ring.sign(claims).map_err(crate::jwt_error),
            None => encode_jwt(claims, &self.config.jwt_secret, self.config.algorithm),
        }
    }

    /// Returns a new token for the session of `token`, valid for another
    /// [`SessionConfig::jwt_ttl`]. With it a short `jwt_ttl` does not make users sign in often.
    ///
    /// The permissions are looked up again, and the membership of a session with a tenant. Email,
    /// display name and metadata stay as they were at the sign-in.
    ///
    /// Both tokens belong to the same session. The old one stays valid until it expires, so two
    /// browser tabs can share a session, and a client whose answer got lost can ask again. Ending
    /// the session ends both.
    ///
    /// The new token expires no later than [`SessionConfig::max_session_lifetime`] after the
    /// sign-in. Once that is reached, a renewal still looks up the permissions, but no longer moves
    /// the expiry.
    ///
    /// # Errors
    ///
    /// The errors of [`verify_session`](Self::verify_session) and of the permission sources, so an
    /// expired token cannot be renewed, and [`SessionError::NotATenantMember`] when the user left
    /// the tenant. [`SessionError::InvalidConfig`] when the service does not record sessions:
    /// nothing could stop somebody with a stolen token then.
    pub async fn renew_session(&self, token: &str) -> Result<String, SessionError> {
        let store = self.recorded()?;
        let current = self.verify_session(token).await?;
        let now = unix_now();
        let signed_in = current.auth_time.unwrap_or(current.iat);
        let latest = after(signed_in, self.config.max_session_lifetime);
        let mut next = JwtClaims {
            iat: now,
            auth_time: Some(signed_in),
            exp: after(now, self.config.jwt_ttl).min(latest).max(current.exp),
            ..current
        };
        // Asked for a session with a tenant too, because it refuses an account that is disabled.
        let permissions = self.user_permissions(&next).await?;
        match &mut next.tenant {
            Some(tenant) => {
                tenant.permissions = self.tenant_permissions(&next.sub, &tenant.id).await?;
            }
            None => next.permissions = permissions,
        }
        // The session may have ended in the meantime, and then stays ended.
        if !store.extend(&next.sub, &next.jti, next.exp).await? {
            return Err(SessionError::SessionNotFound);
        }
        self.sign(&next)
    }

    /// Exchanges the session of `token` for one that is limited to `tenant`.
    ///
    /// The new token has the same user ID and carries the permissions the user has in the tenant,
    /// and none of those of the old session. Use it to pick a tenant after sign-in, and to change
    /// to another one later.
    ///
    /// The new session replaces the old one and expires when the old one would have, so switching
    /// cannot prolong a sign-in. When the service does not track active sessions, the old token
    /// stays valid until it expires. A user who works in two tenants at the same time signs in
    /// twice.
    ///
    /// # Errors
    ///
    /// [`SessionError::NotATenantMember`] when the user is not a member, when the tenant does not
    /// exist, and when no [`with_tenant_permissions`](Self::with_tenant_permissions) was set. The
    /// old session stays as it was after any error, except that it may have ended when the session
    /// store failed in the middle.
    pub async fn switch_tenant(&self, token: &str, tenant: &str) -> Result<String, SessionError> {
        let current = self.verify_session(token).await?;
        let next = JwtClaims {
            jti: Uuid::new_v4().to_string(),
            iat: unix_now(),
            permissions: HashSet::new(),
            tenant: Some(TenantClaim {
                id: tenant.to_string(),
                permissions: HashSet::new(),
            }),
            ..current.clone()
        };
        // No limit: a switch replaces a session, and must not end another one for it.
        let token = self
            .issue(next.clone(), None, async |claims| {
                if let Some(claim) = &mut claims.tenant {
                    claim.permissions = self.tenant_permissions(&current.sub, tenant).await?;
                }
                Ok(())
            })
            .await?;

        // Of the calls that end or exchange one session, a single one finds it. A session that was
        // ended in the meantime, or already exchanged, must not live on under a new ID.
        if let Some(store) = &self.store {
            let ended = store.remove(&current.sub, &current.jti).await;
            if !matches!(ended, Ok(true)) {
                self.forget(&next).await;
                ended?;
                return Err(SessionError::SessionNotFound);
            }
        }
        Ok(token)
    }

    async fn tenant_permissions(
        &self,
        user_id: &str,
        tenant: &str,
    ) -> Result<HashSet<String>, SessionError> {
        let permissions = match &self.tenant_permissions {
            Some(tenants) if !tenant.is_empty() => {
                tenants.tenant_permissions(user_id, tenant).await?
            }
            _ => None,
        };
        let permissions = permissions.ok_or_else(|| {
            tracing::warn!(
                user = %sanitize_log_detail(user_id),
                tenant = %sanitize_log_detail(tenant),
                "session refused: not a member of the tenant"
            );
            SessionError::NotATenantMember
        })?;
        Ok(permissions.into_iter().collect())
    }

    /// Verifies a token and returns its claims: the signature, the times, the issuer and audience,
    /// and that the session has not ended.
    ///
    /// [`SessionError::Unavailable`] means that the session store or the keys could not be reached.
    /// The token may be fine then.
    pub async fn verify_session(&self, token: &str) -> Result<JwtClaims, SessionError> {
        let claims = match &self.asymmetric {
            Some(keys) => keys
                .validator
                .verify_signature(token)
                .await
                .and_then(|verified| verified.claims::<JwtClaims>())
                .map_err(crate::jwt_error)?,
            None => decode_jwt::<JwtClaims>(token, &self.config.jwt_secret, self.config.algorithm)?,
        };

        check_claims(
            &claims,
            self.config.iss.as_deref(),
            self.config.aud.as_deref(),
            unix_now(),
        )?;

        if let Some(store) = &self.store
            && !store.is_active(&claims.sub, &claims.jti).await?
        {
            return Err(SessionError::SessionNotFound);
        }

        Ok(claims)
    }

    /// Ends the session `user` made the request with, as a sign-out does. Its token is refused from
    /// then on. Nothing happens when it ended already.
    pub async fn end_session(&self, user: &AuthenticatedUser) -> Result<(), SessionError> {
        let session_id = user.session_id.as_deref();
        let session_id = session_id.ok_or(SessionError::InvalidSession)?;
        self.recorded()?.remove(&user.user_id, session_id).await?;
        Ok(())
    }

    /// Ends every session of a user, in every tenant, and returns how many there were.
    ///
    /// Call it after an account was disabled, its password changed, or a permission taken away:
    /// the permissions in a token are not reloaded. Make the change first; a sign-in that is under
    /// way then sees it.
    pub async fn end_user_sessions(&self, user_id: &str) -> Result<usize, SessionError> {
        self.recorded()?.remove_user(user_id).await
    }

    /// Ends every session `user_id` has in `tenant`, and returns how many there were.
    ///
    /// Call it after a member was removed or lost a permission. Change the membership first; a
    /// switch that is under way then sees the change.
    pub async fn end_tenant_sessions(
        &self,
        user_id: &str,
        tenant: &str,
    ) -> Result<usize, SessionError> {
        self.recorded()?.remove_tenant(user_id, tenant).await
    }

    /// The store, or an error for a service that does not record sessions. Such a service cannot
    /// end one, and must not look as if it had. Nor may it renew one that it could not end.
    fn recorded(&self) -> Result<&dyn SessionStore, SessionError> {
        self.store.as_deref().ok_or_else(|| {
            SessionError::InvalidConfig(
                "a session cannot be ended or renewed without `enforce_active_sessions`"
                    .to_string(),
            )
        })
    }
}

/// Seconds since the Unix epoch, the unit of the `exp`, `iat` and `nbf` claims.
pub(crate) fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            i64::try_from(since.as_secs()).unwrap_or(i64::MAX)
        })
}

/// The Unix second `duration` after `start`.
fn after(start: i64, duration: std::time::Duration) -> i64 {
    start.saturating_add(i64::try_from(duration.as_secs()).unwrap_or(i64::MAX))
}

/// The claim checks of `verify_session`: expiry without leeway, `iat` and `nbf` with
/// [`CLOCK_SKEW_LEEWAY_SECS`], and the issuer and audience when one is expected.
fn check_claims(
    claims: &JwtClaims,
    expected_iss: Option<&str>,
    expected_aud: Option<&str>,
    now: i64,
) -> Result<(), SessionError> {
    if claims.exp <= now {
        return Err(SessionError::TokenExpired);
    }

    // Time-validity guards (S4): a token issued or valid only in the
    // future (beyond clock-skew leeway) is not accepted.
    if claims.iat > now + CLOCK_SKEW_LEEWAY_SECS {
        return Err(SessionError::InvalidSession);
    }
    if let Some(nbf) = claims.nbf
        && nbf > now + CLOCK_SKEW_LEEWAY_SECS
    {
        return Err(SessionError::InvalidSession);
    }

    // Cross-service confused-deputy guard: reject tokens minted for a
    // different issuer/audience when this service configures them.
    if let Some(expected_iss) = expected_iss
        && claims.iss.as_deref() != Some(expected_iss)
    {
        return Err(SessionError::InvalidSession);
    }
    if let Some(expected_aud) = expected_aud
        && claims.aud.as_deref() != Some(expected_aud)
    {
        return Err(SessionError::InvalidSession);
    }

    Ok(())
}

#[cfg(test)]
mod renewal_tests;
#[cfg(test)]
mod tenant_tests;
#[cfg(test)]
mod tests;
