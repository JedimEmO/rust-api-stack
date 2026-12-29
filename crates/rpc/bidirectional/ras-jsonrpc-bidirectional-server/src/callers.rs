//! How many connections one caller may hold, so that no caller takes every connection slot.

use ras_auth_core::AuthenticatedUser;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

/// Limits on the connections of one caller. `None` lifts a limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CallerLimits {
    /// Connections one user holds at a time.
    pub per_user: Option<usize>,
    /// Connections all anonymous callers hold together; the server cannot tell them apart.
    /// Keep it below the connection cap, so that signed-in users still get in.
    pub anonymous: Option<usize>,
}

impl Default for CallerLimits {
    fn default() -> Self {
        Self {
            per_user: Some(32),
            anonymous: Some(5_000),
        }
    }
}

/// The connections every caller of a service holds, shared by all clones of the service.
#[derive(Debug, Default)]
pub struct CallerSlots {
    limits: CallerLimits,
    /// Connections by user id; anonymous callers count under `None`.
    held: Mutex<HashMap<Option<String>, usize>>,
}

/// The place of one connection. Dropping it frees the place.
#[derive(Debug)]
pub struct CallerSlot {
    slots: Arc<CallerSlots>,
    caller: Option<String>,
}

impl CallerSlots {
    /// No connections yet, and these limits.
    pub fn new(limits: CallerLimits) -> Self {
        Self {
            limits,
            held: Mutex::default(),
        }
    }

    /// Takes a place for a connection of `user`, or `None` when the caller has no place left.
    pub fn take(self: Arc<Self>, user: Option<&AuthenticatedUser>) -> Option<CallerSlot> {
        let limit = match user {
            Some(_) => self.limits.per_user,
            None => self.limits.anonymous,
        };
        let caller = user.map(|user| user.user_id.clone());
        {
            let mut all = self.lock();
            let held = all.get(&caller).copied().unwrap_or(0);
            if limit.is_some_and(|limit| held >= limit) {
                return None;
            }
            all.insert(caller.clone(), held + 1);
        }
        Some(CallerSlot {
            slots: self,
            caller,
        })
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<Option<String>, usize>> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for CallerSlot {
    fn drop(&mut self) {
        let mut all = self.slots.lock();
        if let Some(held) = all.get_mut(&self.caller) {
            *held -= 1;
            if *held == 0 {
                all.remove(&self.caller);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_caller_has_a_limit_and_gets_a_place_back() {
        let slots = Arc::new(CallerSlots::new(CallerLimits {
            per_user: Some(1),
            anonymous: Some(1),
        }));
        let [alice, bob] = ["alice", "bob"].map(AuthenticatedUser::new);
        let take = |user: Option<&AuthenticatedUser>| slots.clone().take(user);

        let first = take(Some(&alice)).unwrap();
        assert!(take(Some(&alice)).is_none());
        let _bob = take(Some(&bob)).unwrap();
        let _anonymous = take(None).unwrap();
        assert!(take(None).is_none());

        drop(first);
        assert!(!slots.lock().contains_key(&Some("alice".to_string())));
        assert!(take(Some(&alice)).is_some());
    }

    #[test]
    fn a_lifted_limit_admits_everybody() {
        let slots = Arc::new(CallerSlots::new(CallerLimits {
            per_user: None,
            anonymous: None,
        }));
        let held: Vec<_> = (0..100).map(|_| slots.clone().take(None)).collect();
        assert!(held.iter().all(Option::is_some));
    }
}
