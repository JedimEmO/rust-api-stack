use crate::OidcResult;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;
use std::sync::Mutex;

/// A login that was started and has not come back yet.
///
/// It holds everything the callback is checked against. `Debug` redacts the PKCE
/// verifier and the binding.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PendingLogin {
    /// The `state` parameter; the key the login is stored under.
    pub state: String,
    /// The provider the login was started for.
    pub provider_id: String,
    /// That provider's issuer at the time the login started.
    pub issuer: String,
    /// The client ID the authorization request carried.
    pub client_id: String,
    /// The redirect URI the authorization request carried.
    pub redirect_uri: String,
    /// The PKCE code verifier.
    pub code_verifier: String,
    /// The nonce the `id_token` must echo.
    pub nonce: String,
    /// The value the callback must present to prove it comes from the browser that
    /// started the login. `None` for a login started without a binding.
    pub binding: Option<String>,
    /// When the login was started, in Unix seconds.
    pub created_at: i64,
    /// When the login stops being accepted, in Unix seconds.
    pub expires_at: i64,
    /// Whatever the caller attached when starting the login, such as the URL to
    /// return to. It comes back in [`crate::OidcLogin::context`].
    pub context: Option<serde_json::Value>,
}

impl fmt::Debug for PendingLogin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingLogin")
            .field("state", &self.state)
            .field("provider_id", &self.provider_id)
            .field("issuer", &self.issuer)
            .field("client_id", &self.client_id)
            .field("redirect_uri", &self.redirect_uri)
            .field("code_verifier", &"[REDACTED]")
            .field("nonce", &self.nonce)
            .field("binding", &self.binding.as_ref().map(|_| "[REDACTED]"))
            .field("created_at", &self.created_at)
            .field("expires_at", &self.expires_at)
            .field("context", &self.context)
            .finish()
    }
}

/// Where pending logins are kept between the redirect and the callback.
///
/// [`InMemoryStateStore`] keeps them in one process. Implement the trait over a
/// database or a cache when several instances serve the same callback URL.
#[async_trait]
pub trait OidcStateStore: Send + Sync {
    /// Stores a pending login under its `state`.
    async fn store(&self, login: PendingLogin) -> OidcResult<()>;

    /// Removes the login stored under `state` and returns it.
    ///
    /// The removal must be atomic: of two concurrent calls with the same `state`,
    /// only one may get the login. A `state` is single use, and this is where that
    /// is enforced. An implementation may return an expired login; the caller checks
    /// `expires_at`.
    async fn take(&self, state: &str) -> OidcResult<Option<PendingLogin>>;
}

/// Default cap on pending logins held in memory.
const DEFAULT_MAX_PENDING: usize = 10_000;

/// An [`OidcStateStore`] in process memory.
///
/// It holds a bounded number of pending logins. When it is full, expired logins are
/// dropped, and if that frees nothing the login closest to expiry is evicted. A burst
/// of started logins therefore costs the oldest pending login, not everyone's ability
/// to sign in. Rate-limit login starts in front of it.
pub struct InMemoryStateStore {
    logins: Mutex<HashMap<String, PendingLogin>>,
    max_pending: usize,
}

impl InMemoryStateStore {
    /// A store for up to 10 000 pending logins.
    pub fn new() -> Self {
        Self::with_capacity(DEFAULT_MAX_PENDING)
    }

    /// A store for up to `max_pending` pending logins.
    pub fn with_capacity(max_pending: usize) -> Self {
        Self {
            logins: Mutex::new(HashMap::new()),
            max_pending: max_pending.max(1),
        }
    }

    /// Number of logins held, expired ones included until they are dropped.
    pub fn len(&self) -> usize {
        self.lock().len()
    }

    /// Whether no login is pending.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, PendingLogin>> {
        self.logins
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl Default for InMemoryStateStore {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl OidcStateStore for InMemoryStateStore {
    async fn store(&self, login: PendingLogin) -> OidcResult<()> {
        let mut logins = self.lock();
        if logins.len() >= self.max_pending {
            let now = ras_jwt_core::unix_now();
            logins.retain(|_, pending| pending.expires_at > now);
        }
        if logins.len() >= self.max_pending {
            let oldest = logins
                .values()
                .min_by_key(|pending| (pending.expires_at, pending.created_at))
                .map(|pending| pending.state.clone());
            if let Some(state) = oldest {
                logins.remove(&state);
            }
        }
        logins.insert(login.state.clone(), login);
        Ok(())
    }

    async fn take(&self, state: &str) -> OidcResult<Option<PendingLogin>> {
        Ok(self.lock().remove(state))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn login(state: &str, expires_at: i64) -> PendingLogin {
        PendingLogin {
            state: state.to_string(),
            provider_id: "p".to_string(),
            issuer: "https://issuer.example.test".to_string(),
            client_id: "client".to_string(),
            redirect_uri: "https://app.example.test/callback".to_string(),
            code_verifier: "verifier-value".to_string(),
            nonce: "nonce-value".to_string(),
            binding: Some("binding-value".to_string()),
            created_at: 0,
            expires_at,
            context: None,
        }
    }

    #[tokio::test]
    async fn a_state_is_taken_once() {
        let store = InMemoryStateStore::new();
        store.store(login("s", i64::MAX)).await.unwrap();
        assert!(store.take("s").await.unwrap().is_some());
        assert!(store.take("s").await.unwrap().is_none());
        assert!(store.is_empty());
    }

    #[tokio::test]
    async fn a_full_store_drops_expired_logins_before_live_ones() {
        let store = InMemoryStateStore::with_capacity(2);
        store.store(login("expired", 1)).await.unwrap();
        store.store(login("live", i64::MAX)).await.unwrap();
        store.store(login("new", i64::MAX - 1)).await.unwrap();
        assert_eq!(store.len(), 2);
        assert!(store.take("live").await.unwrap().is_some());
        assert!(store.take("expired").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn a_full_store_evicts_the_login_closest_to_expiry() {
        let store = InMemoryStateStore::with_capacity(2);
        let far = i64::MAX - 10;
        store.store(login("oldest", far)).await.unwrap();
        store.store(login("middle", far + 1)).await.unwrap();
        store.store(login("newest", far + 2)).await.unwrap();
        assert!(store.take("oldest").await.unwrap().is_none());
        assert!(store.take("middle").await.unwrap().is_some());
        assert!(store.take("newest").await.unwrap().is_some());
    }

    #[test]
    fn debug_redacts_the_verifier_and_the_binding() {
        let debug = format!("{:?}", login("s", 1));
        assert!(!debug.contains("verifier-value"));
        assert!(!debug.contains("binding-value"));
    }
}
