//! Admission limits: how many connections a service, a user and all anonymous callers hold.

use super::ChannelConfig;
use ras_auth_core::Caller;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

#[derive(Default)]
struct Counts {
    total: usize,
    anonymous: usize,
    /// Users with at least one connection.
    users: HashMap<String, usize>,
}

/// The connections of one service.
#[derive(Clone, Default)]
pub(super) struct Slots(Arc<Mutex<Counts>>);

/// One admitted connection. Dropping it frees the place.
pub(super) struct Slot {
    counts: Arc<Mutex<Counts>>,
    user: Option<String>,
}

/// Which limit is reached.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum NoSlot {
    Service,
    Caller,
}

impl Slots {
    pub(super) fn take(&self, caller: &Caller, config: &ChannelConfig) -> Result<Slot, NoSlot> {
        let user = caller.authenticated().map(|user| user.user_id.clone());
        let mut counts = lock(&self.0);
        if counts.total >= config.max_connections {
            return Err(NoSlot::Service);
        }
        match &user {
            Some(user) => {
                let held = counts.users.get(user).copied().unwrap_or(0);
                if held >= config.max_connections_per_user {
                    return Err(NoSlot::Caller);
                }
                counts.users.insert(user.clone(), held + 1);
            }
            None if counts.anonymous >= config.max_anonymous_connections => {
                return Err(NoSlot::Caller);
            }
            None => counts.anonymous += 1,
        }
        counts.total += 1;
        Ok(Slot {
            counts: self.0.clone(),
            user,
        })
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut counts = lock(&self.counts);
        counts.total -= 1;
        match &self.user {
            None => counts.anonymous -= 1,
            Some(user) => {
                if let Some(held) = counts.users.get_mut(user) {
                    *held -= 1;
                    if *held == 0 {
                        counts.users.remove(user);
                    }
                }
            }
        }
    }
}

/// The counters stay consistent if a holder of the lock panics: nothing in between can.
fn lock(counts: &Mutex<Counts>) -> MutexGuard<'_, Counts> {
    counts.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ras_auth_core::AuthenticatedUser;

    #[test]
    fn each_limit_holds_and_a_dropped_slot_is_free_again() {
        let config = ChannelConfig {
            max_connections: 4,
            max_connections_per_user: 2,
            max_anonymous_connections: 1,
            ..Default::default()
        };
        let slots = Slots::default();
        let take = |caller: &Caller| slots.take(caller, &config);
        let [alice, bob] =
            ["alice", "bob"].map(|name| Caller::Authenticated(AuthenticatedUser::new(name)));

        let first = take(&alice).ok().unwrap();
        let _second = take(&alice).ok().unwrap();
        assert_eq!(take(&alice).err(), Some(NoSlot::Caller));
        let _anonymous = take(&Caller::Anonymous).ok().unwrap();
        assert_eq!(take(&Caller::Anonymous).err(), Some(NoSlot::Caller));
        let _bob = take(&bob).ok().unwrap();
        assert_eq!(take(&bob).err(), Some(NoSlot::Service));

        drop(first);
        let _again = take(&alice).ok().unwrap();
        assert_eq!(take(&alice).err(), Some(NoSlot::Service));
    }

    #[test]
    fn users_without_connections_are_forgotten() {
        let slots = Slots::default();
        let alice = Caller::Authenticated(AuthenticatedUser::new("alice"));
        drop(slots.take(&alice, &ChannelConfig::default()).ok().unwrap());
        assert!(lock(&slots.0).users.is_empty());
        assert_eq!(lock(&slots.0).total, 0);
    }
}
