use crate::jwt::{decode_jwt, encode_jwt};
use crate::{CLOCK_SKEW_LEEWAY_SECS, JwtClaims, SessionConfig, SessionError};
use ras_auth_core::sanitize_log_detail;
use ras_identity_core::{IdentityError, IdentityProvider, TenantPermissions, UserPermissions};
use ras_jwt_core::{JwtValidator, KeyRing, SignatureAlgorithm, Validation};
use std::collections::HashMap;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::RwLock;
use uuid::Uuid;

/// Minimum spacing between lazy expired-session sweeps triggered from
/// `begin_session`/`verify_session`.
const LAZY_CLEANUP_INTERVAL_SECS: u64 = 60;

pub struct SessionService {
    config: SessionConfig,
    providers: Arc<RwLock<HashMap<String, Box<dyn IdentityProvider>>>>,
    /// Keyed by `jti`.
    active_sessions: Arc<RwLock<HashMap<String, JwtClaims>>>,
    permissions_provider: Option<Arc<dyn UserPermissions>>,
    tenant_permissions: Option<Arc<dyn TenantPermissions>>,
    /// Counts the calls to `end_tenant_sessions`. Changes only under the write lock of
    /// `active_sessions`.
    tenant_revocations: AtomicU64,
    /// Reference point for `next_lazy_cleanup`.
    created_at: Instant,
    /// Seconds since `created_at` at which the next lazy sweep is due.
    next_lazy_cleanup: AtomicU64,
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
        Self {
            config,
            providers: Arc::new(RwLock::new(HashMap::new())),
            active_sessions: Arc::new(RwLock::new(HashMap::new())),
            permissions_provider: None,
            tenant_permissions: None,
            tenant_revocations: AtomicU64::new(0),
            created_at: Instant::now(),
            next_lazy_cleanup: AtomicU64::new(0),
            asymmetric: None,
        }
    }

    /// The key ring this service signs with, when it was built by
    /// [`SessionService::with_key_ring`].
    pub fn key_ring(&self) -> Option<&Arc<KeyRing>> {
        self.asymmetric.as_ref().map(|keys| &keys.ring)
    }

    /// Lazy fallback sweep: prunes expired sessions at most once per
    /// [`LAZY_CLEANUP_INTERVAL_SECS`], so deployments that never start
    /// [`start_cleanup_task`](Self::start_cleanup_task) still get bounded
    /// growth without taking the write lock on every request.
    async fn maybe_lazy_cleanup(&self) {
        if !self.config.enforce_active_sessions {
            return;
        }
        let now = self.created_at.elapsed().as_secs();
        let next = self.next_lazy_cleanup.load(Ordering::Relaxed);
        // The first call sweeps (next == 0), then at most once per interval.
        // compare_exchange ensures only one of several concurrent callers
        // performs the sweep; the losers see the bumped deadline and skip.
        if now >= next
            && self
                .next_lazy_cleanup
                .compare_exchange(
                    next,
                    now + LAZY_CLEANUP_INTERVAL_SECS,
                    Ordering::AcqRel,
                    Ordering::Relaxed,
                )
                .is_ok()
        {
            self.cleanup_expired_sessions().await;
        }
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
        providers.insert(provider_id, provider);
    }

    pub async fn begin_session(
        &self,
        provider_id: &str,
        auth_payload: serde_json::Value,
    ) -> Result<String, SessionError> {
        self.maybe_lazy_cleanup().await;

        let providers = self.providers.read().await;
        let provider = providers
            .get(provider_id)
            .ok_or_else(|| IdentityError::ProviderNotFound(provider_id.to_string()))?;

        let identity = provider.verify(auth_payload).await?;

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
        let ttl = i64::try_from(self.config.jwt_ttl.as_secs()).unwrap_or(i64::MAX);
        let exp = now.saturating_add(ttl);
        let jti = Uuid::new_v4().to_string();

        let permissions = if let Some(ref perm_provider) = self.permissions_provider {
            perm_provider.get_permissions(&identity).await?
        } else {
            Vec::new()
        };

        let claims = JwtClaims {
            sub: crate::user_id(&identity),
            exp,
            iat: now,
            nbf: None,
            jti: jti.clone(),
            provider_id: identity.provider_id.clone(),
            email: identity.email.clone(),
            display_name: identity.display_name.clone(),
            permissions: permissions.into_iter().collect(),
            tenant: None,
            metadata: identity.metadata,
            iss: self.config.iss.clone(),
            aud: self.config.aud.clone(),
        };

        if self.config.enforce_active_sessions {
            let mut sessions = self.active_sessions.write().await;
            // Per-user cap (S5): evict the oldest sessions (by iat) so this
            // user never holds more than `max_sessions_per_user` entries.
            // `sub` is provider-scoped, so a login at one provider never
            // evicts a session that another provider's identity owns.
            let max = self.config.max_sessions_per_user;
            let mut owned: Vec<(i64, String)> = sessions
                .iter()
                .filter(|(_, c)| c.sub == claims.sub)
                .map(|(jti, c)| (c.iat, jti.clone()))
                .collect();
            if owned.len() >= max {
                owned.sort();
                let surplus = owned.len() + 1 - max;
                for (_, old_jti) in owned.into_iter().take(surplus) {
                    sessions.remove(&old_jti);
                }
            }
            sessions.insert(jti.clone(), claims.clone());
        }

        self.sign(&claims)
    }

    fn sign(&self, claims: &JwtClaims) -> Result<String, SessionError> {
        match &self.asymmetric {
            Some(keys) => keys.ring.sign(claims).map_err(crate::jwt_error),
            None => encode_jwt(claims, &self.config.jwt_secret, self.config.algorithm),
        }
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
    /// old session stays as it was after any error.
    pub async fn switch_tenant(&self, token: &str, tenant: &str) -> Result<String, SessionError> {
        let current = self.verify_session(token).await?;
        loop {
            let revocations = self.tenant_revocations.load(Ordering::Acquire);
            let permissions = self.tenant_permissions(&current.sub, tenant).await?;
            let claims = JwtClaims {
                jti: Uuid::new_v4().to_string(),
                iat: unix_now(),
                permissions: permissions.into_iter().collect(),
                tenant: Some(tenant.to_string()),
                ..current.clone()
            };
            let token = self.sign(&claims)?;
            if !self.config.enforce_active_sessions {
                return Ok(token);
            }

            let mut sessions = self.active_sessions.write().await;
            // Sessions were revoked during the lookup, maybe because this membership changed. The
            // permissions could be the old ones, so look them up again.
            if self.tenant_revocations.load(Ordering::Acquire) != revocations {
                continue;
            }
            // The session may have ended during the lookup. A session that was revoked, or already
            // exchanged, must not live on under a new ID.
            if sessions.remove(&current.jti).is_none() {
                return Err(SessionError::SessionNotFound);
            }
            sessions.insert(claims.jti.clone(), claims);
            return Ok(token);
        }
    }

    async fn tenant_permissions(
        &self,
        user_id: &str,
        tenant: &str,
    ) -> Result<Vec<String>, SessionError> {
        let permissions = match &self.tenant_permissions {
            Some(tenants) if !tenant.is_empty() => {
                tenants.tenant_permissions(user_id, tenant).await?
            }
            _ => None,
        };
        permissions.ok_or_else(|| {
            tracing::warn!(
                user = %sanitize_log_detail(user_id),
                tenant = %sanitize_log_detail(tenant),
                "tenant switch refused: not a member"
            );
            SessionError::NotATenantMember
        })
    }

    pub async fn verify_session(&self, token: &str) -> Result<JwtClaims, SessionError> {
        self.maybe_lazy_cleanup().await;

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

        if self.config.enforce_active_sessions {
            let sessions = self.active_sessions.read().await;
            if !sessions.contains_key(&claims.jti) {
                return Err(SessionError::SessionNotFound);
            }
        }

        Ok(claims)
    }

    /// Number of sessions currently held in the in-memory store
    /// (only populated when `enforce_active_sessions` is on).
    pub async fn active_session_count(&self) -> usize {
        self.active_sessions.read().await.len()
    }

    /// Spawn a background task pruning expired sessions every `interval`.
    ///
    /// Start this whenever `enforce_active_sessions` is on. Without it,
    /// expired sessions are only pruned lazily (at most once a minute, and
    /// only when begin_session/verify_session run), so a traffic lull leaves
    /// them in memory until the next request. The task holds only a weak
    /// reference and stops when the service is dropped (or when the returned
    /// handle is aborted).
    pub fn start_cleanup_task(
        self: &std::sync::Arc<Self>,
        interval: std::time::Duration,
    ) -> tokio::task::JoinHandle<()> {
        let service = std::sync::Arc::downgrade(self);
        tokio::spawn(async move {
            let mut timer = tokio::time::interval(interval);
            timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                timer.tick().await;
                let Some(service) = service.upgrade() else {
                    break;
                };
                service.cleanup_expired_sessions().await;
            }
        })
    }

    pub async fn end_session(&self, jti: &str) -> Option<JwtClaims> {
        let mut sessions = self.active_sessions.write().await;
        sessions.remove(jti)
    }

    /// Ends every session `user_id` has in `tenant`, and returns how many there were.
    ///
    /// Call it after a member was removed or lost a permission: the permissions in a token are not
    /// reloaded. Change the membership first; a switch that is under way then sees the change.
    ///
    /// It needs `enforce_active_sessions`, and reaches the sessions in this process's registry. A
    /// service that verifies through a JWKS accepts the token until it expires.
    pub async fn end_tenant_sessions(&self, user_id: &str, tenant: &str) -> usize {
        let mut sessions = self.active_sessions.write().await;
        self.tenant_revocations.fetch_add(1, Ordering::AcqRel);
        let before = sessions.len();
        sessions
            .retain(|_, claims| claims.sub != user_id || claims.tenant.as_deref() != Some(tenant));
        before - sessions.len()
    }

    pub async fn cleanup_expired_sessions(&self) -> usize {
        let now = unix_now();
        let mut sessions = self.active_sessions.write().await;
        let before = sessions.len();
        sessions.retain(|_, claims| claims.exp > now);
        before - sessions.len()
    }
}

/// Seconds since the Unix epoch, the unit of the `exp`, `iat` and `nbf` claims.
fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            i64::try_from(since.as_secs()).unwrap_or(i64::MAX)
        })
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
mod tests;

#[cfg(test)]
mod tenant_tests;
