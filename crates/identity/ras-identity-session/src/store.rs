//! Where active sessions are recorded.

use crate::{JwtClaims, SessionError};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant};

/// A session that was issued and has not ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ActiveSession {
    /// Identifies the session among those of its user. It is the `jti` claim of the token.
    pub id: String,
    /// The user, as the `sub` claim of the token names them.
    pub user_id: String,
    /// The tenant the session is limited to.
    pub tenant: Option<String>,
    /// When the session was issued, in Unix seconds.
    pub issued_at: i64,
    /// When its token expires, in Unix seconds. The record is of no use after that.
    pub expires_at: i64,
}

impl ActiveSession {
    /// A session without a tenant.
    pub fn new(
        id: impl Into<String>,
        user_id: impl Into<String>,
        issued_at: i64,
        expires_at: i64,
    ) -> Self {
        Self {
            id: id.into(),
            user_id: user_id.into(),
            tenant: None,
            issued_at,
            expires_at,
        }
    }

    /// Limits the session to a tenant.
    pub fn with_tenant(mut self, tenant: impl Into<String>) -> Self {
        self.tenant = Some(tenant.into());
        self
    }
}

impl From<&JwtClaims> for ActiveSession {
    fn from(claims: &JwtClaims) -> Self {
        Self {
            id: claims.jti.clone(),
            user_id: claims.sub.clone(),
            tenant: claims.tenant.as_ref().map(|tenant| tenant.id.clone()),
            issued_at: claims.iat,
            expires_at: claims.exp,
        }
    }
}

/// Records which sessions are active, so that a session can end before its token expires.
///
/// [`InMemorySessionStore`] serves one process. When several instances accept the same tokens,
/// implement the trait over something they share, such as Redis or a database, and pass it to
/// [`SessionService::with_session_store`](crate::SessionService::with_session_store).
///
/// Every method gets the user ID, so all sessions of a user can live in one place: one Redis
/// hash, or one partition of a table.
///
/// # Requirements
///
/// - A call sees what earlier calls completed, on every instance. Reading from a replica that
///   lags keeps an ended session alive for as long as it lags.
/// - Two calls of [`remove`](Self::remove) for one session do not both return `true`.
/// - A failure is an error, never an answer. [`SessionError::unavailable`] wraps it; the request
///   is then answered with 503, and nobody is signed out or let in.
/// - [`remove_user`](Self::remove_user) and [`remove_tenant`](Self::remove_tenant) leave no session
///   behind whose [`insert`](Self::insert) completed before they did. A tenant switch records the
///   new session and then removes the old one, and must not slip through between the two. In
///   Postgres a `DELETE` does not see rows that were committed while it ran, so take a lock for
///   the user in both. `DEL` on one hash per user in Redis does it alone.
///
/// A record is of no use after its `expires_at`, and
/// removing it then is up to the store: with a time to live in Redis, or a scheduled `DELETE` in
/// a database.
///
/// The function `session_store_contract`, behind the `testing` feature, checks an implementation.
#[async_trait]
pub trait SessionStore: Send + Sync {
    /// Records a session. When its user then has more than `limit`, the oldest of the others
    /// end. Without a limit, none does.
    async fn insert(
        &self,
        session: ActiveSession,
        limit: Option<usize>,
    ) -> Result<(), SessionError>;

    /// Whether the session is recorded. Every authenticated request asks this. The expiry was
    /// checked before.
    async fn is_active(&self, user_id: &str, session_id: &str) -> Result<bool, SessionError>;

    /// Moves the expiry of a session to `expires_at`, unless it is later already. Returns whether the
    /// session was recorded. One that ended is not recorded again, so this has to be one step:
    /// `UPDATE … WHERE` in a database, a script in Redis.
    async fn extend(
        &self,
        user_id: &str,
        session_id: &str,
        expires_at: i64,
    ) -> Result<bool, SessionError>;

    /// Ends one session. Returns whether it was recorded.
    async fn remove(&self, user_id: &str, session_id: &str) -> Result<bool, SessionError>;

    /// Ends all sessions of a user, with and without a tenant. Returns how many there were.
    async fn remove_user(&self, user_id: &str) -> Result<usize, SessionError>;

    /// Ends the sessions a user has in one tenant. Returns how many there were.
    async fn remove_tenant(&self, user_id: &str, tenant: &str) -> Result<usize, SessionError>;
}

/// How often [`InMemorySessionStore`] looks for expired sessions when a new one is recorded.
const SWEEP_INTERVAL: Duration = Duration::from_secs(60);

/// A [`SessionStore`] in process memory.
///
/// A restart ends every session, and another process does not know them. Expired sessions are
/// removed when a new one is recorded, at most once a minute.
#[derive(Debug)]
pub struct InMemorySessionStore(RwLock<State>);

#[derive(Debug)]
struct State {
    /// Keyed by user ID. No list is empty.
    users: HashMap<String, Vec<ActiveSession>>,
    next_sweep: Instant,
}

impl InMemorySessionStore {
    /// A store without sessions.
    pub fn new() -> Self {
        Self(RwLock::new(State {
            users: HashMap::new(),
            next_sweep: Instant::now() + SWEEP_INTERVAL,
        }))
    }

    /// How many sessions are recorded, expired ones included until they are removed.
    pub fn len(&self) -> usize {
        self.read().users.values().map(Vec::len).sum()
    }

    /// Whether no session is recorded.
    pub fn is_empty(&self) -> bool {
        self.read().users.is_empty()
    }

    fn read(&self) -> RwLockReadGuard<'_, State> {
        self.0.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self) -> RwLockWriteGuard<'_, State> {
        self.0.write().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Default for InMemorySessionStore {
    fn default() -> Self {
        Self::new()
    }
}

impl State {
    /// Removes the sessions of `user_id` that `ends` picks.
    fn end(&mut self, user_id: &str, ends: impl Fn(&ActiveSession) -> bool) -> usize {
        let Some(sessions) = self.users.get_mut(user_id) else {
            return 0;
        };
        let before = sessions.len();
        sessions.retain(|session| !ends(session));
        let ended = before - sessions.len();
        if sessions.is_empty() {
            self.users.remove(user_id);
        }
        ended
    }

    fn sweep(&mut self, now: i64) {
        self.users.retain(|_, sessions| {
            sessions.retain(|session| session.expires_at > now);
            !sessions.is_empty()
        });
    }
}

#[async_trait]
impl SessionStore for InMemorySessionStore {
    async fn insert(
        &self,
        session: ActiveSession,
        limit: Option<usize>,
    ) -> Result<(), SessionError> {
        let mut state = self.write();
        if Instant::now() >= state.next_sweep {
            state.next_sweep = Instant::now() + SWEEP_INTERVAL;
            state.sweep(crate::session::unix_now());
        }
        let sessions = state.users.entry(session.user_id.clone()).or_default();
        if let Some(limit) = limit {
            // The new session is not a candidate, even when its clock makes it look the oldest.
            sessions.sort_by_key(|session| session.issued_at);
            let surplus = (sessions.len() + 1).saturating_sub(limit);
            sessions.drain(..surplus.min(sessions.len()));
        }
        sessions.push(session);
        Ok(())
    }

    async fn is_active(&self, user_id: &str, session_id: &str) -> Result<bool, SessionError> {
        let state = self.read();
        let sessions = state.users.get(user_id);
        Ok(
            sessions
                .is_some_and(|sessions| sessions.iter().any(|session| session.id == session_id)),
        )
    }

    async fn extend(
        &self,
        user_id: &str,
        session_id: &str,
        expires_at: i64,
    ) -> Result<bool, SessionError> {
        let mut state = self.write();
        let mut sessions = state.users.get_mut(user_id).into_iter().flatten();
        let session = sessions.find(|session| session.id == session_id);
        Ok(session
            .map(|session| session.expires_at = session.expires_at.max(expires_at))
            .is_some())
    }

    async fn remove(&self, user_id: &str, session_id: &str) -> Result<bool, SessionError> {
        Ok(self
            .write()
            .end(user_id, |session| session.id == session_id)
            > 0)
    }

    async fn remove_user(&self, user_id: &str) -> Result<usize, SessionError> {
        Ok(self.write().end(user_id, |_| true))
    }

    async fn remove_tenant(&self, user_id: &str, tenant: &str) -> Result<usize, SessionError> {
        Ok(self
            .write()
            .end(user_id, |session| session.tenant.as_deref() == Some(tenant)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[tokio::test]
    async fn the_memory_store_holds_to_the_contract() {
        let store = Arc::new(InMemorySessionStore::new());
        crate::session_store_contract(store.clone()).await;
        assert!(store.is_empty(), "no user is left behind without sessions");
    }

    #[tokio::test]
    async fn expired_sessions_are_removed_by_a_later_insert() {
        let store = InMemorySessionStore::new();
        let now = crate::session::unix_now();
        let session = |user: &str, expires| ActiveSession::new("id", user, now - 60, expires);
        store.insert(session("a", now), None).await.unwrap();
        store.insert(session("b", now + 60), None).await.unwrap();
        assert_eq!(store.len(), 2, "not before the interval has passed");

        store.write().next_sweep = Instant::now();
        store.insert(session("c", now + 60), None).await.unwrap();
        assert_eq!(store.len(), 2);
        assert!(!store.is_active("a", "id").await.unwrap());
        assert!(store.is_active("b", "id").await.unwrap());

        store.insert(session("d", now), None).await.unwrap();
        assert_eq!(store.len(), 3, "once per interval");

        // An extended session stays, and one is never cut short.
        assert!(store.extend("d", "id", now + 60).await.unwrap());
        assert!(store.extend("b", "id", now).await.unwrap());
        store.write().next_sweep = Instant::now();
        store.insert(session("e", now + 60), None).await.unwrap();
        assert_eq!(store.len(), 4);
    }
}
