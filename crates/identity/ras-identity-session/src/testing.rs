//! Checks for your own [`SessionStore`].

use crate::{ActiveSession, SessionError, SessionStore};
use std::sync::Arc;
use tokio::task::JoinSet;
use uuid::Uuid;

/// Checks that a [`SessionStore`] keeps what [`SessionStore`] requires, and panics when it does
/// not. Call it from a test, against the real database:
///
/// ```rust,ignore
/// #[tokio::test]
/// async fn the_store_holds_to_the_contract() {
///     session_store_contract(Arc::new(RedisSessionStore::connect(&url).await?)).await;
/// }
/// ```
///
/// It uses user IDs of its own, so it can share a database with other tests, and removes what it
/// recorded. It cannot tell whether reads come from a replica that lags, whether
/// [`SessionStore::extend`] stored the new expiry, nor whether a session can
/// slip through while all sessions of its user end; that takes a test which holds up the database.
pub async fn session_store_contract(store: Arc<dyn SessionStore>) {
    let store = Contract {
        store,
        run: Uuid::new_v4().to_string(),
        now: crate::session::unix_now(),
    };
    store.ends_only_what_it_is_asked_to().await.unwrap();
    store.keeps_unusual_ids_apart().await.unwrap();
    store.ends_the_oldest_above_the_limit().await.unwrap();
    store.extends_only_what_is_recorded().await.unwrap();
    store.holds_under_concurrent_calls().await.unwrap();
}

struct Contract {
    store: Arc<dyn SessionStore>,
    run: String,
    now: i64,
}

type Checked = Result<(), SessionError>;

impl Contract {
    fn user(&self, name: &str) -> String {
        format!("contract-{}:{name}", self.run)
    }

    /// A session of `user` that was issued `age` seconds ago.
    fn session(&self, user: &str, id: &str, age: i64) -> ActiveSession {
        ActiveSession::new(id, user, self.now - age, self.now + 3_600)
    }

    async fn active(&self, user: &str, ids: &[&str]) -> Result<Vec<bool>, SessionError> {
        let mut active = Vec::new();
        for id in ids {
            active.push(self.store.is_active(user, id).await?);
        }
        Ok(active)
    }

    async fn ends_only_what_it_is_asked_to(&self) -> Checked {
        let [alice, bob] = ["alice", "bob"].map(|name| self.user(name));
        assert!(!self.store.is_active(&alice, "a").await?, "nothing yet");
        assert!(!self.store.remove(&alice, "a").await?, "nothing to end");
        assert_eq!(self.store.remove_user(&alice).await?, 0);

        for (user, id, tenant) in [
            (&alice, "a", None),
            (&alice, "b", Some("acme")),
            (&alice, "c", Some("acme")),
            (&alice, "d", Some("acme2")),
            (&alice, "e", Some("ACME")),
            (&bob, "a", None),
            (&bob, "b", Some("acme")),
        ] {
            let mut session = self.session(user, id, 0);
            session.tenant = tenant.map(str::to_string);
            self.store.insert(session, Some(32)).await?;
        }
        let all = ["a", "b", "c", "d", "e"];
        assert_eq!(self.active(&alice, &all).await?, [true; 5]);
        assert!(
            !self.store.is_active(&bob, "c").await?,
            "an ID counts for its user only"
        );

        assert_eq!(self.store.remove_tenant(&alice, "acme").await?, 2);
        assert_eq!(
            self.active(&alice, &all).await?,
            [true, false, false, true, true],
            "only the sessions of the tenant ended"
        );
        assert!(self.store.remove(&alice, "a").await?);
        assert!(
            !self.store.remove(&alice, "a").await?,
            "a session ends once"
        );
        assert_eq!(self.active(&bob, &["a", "b"]).await?, [true, true]);

        assert_eq!(self.store.remove_user(&alice).await?, 2);
        assert_eq!(self.active(&alice, &all).await?, [false; 5]);
        assert_eq!(self.active(&bob, &["a", "b"]).await?, [true, true]);
        assert_eq!(self.store.remove_user(&bob).await?, 2);
        Ok(())
    }

    /// IDs come from identity providers, so nothing about their characters is certain.
    async fn keeps_unusual_ids_apart(&self) -> Checked {
        let names = [
            "a", "a*", "a%", "a_", "a:b", "a'b", "a\"b", "a b", "a\\", "a{b}", "A", "ä", "a\n",
        ];
        for name in names {
            let user = self.user(name);
            let session = self.session(&user, name, 0).with_tenant(name);
            self.store.insert(session, Some(32)).await?;
        }
        for name in names {
            let user = self.user(name);
            assert_eq!(self.store.remove_tenant(&user, name).await?, 1, "{name:?}");
            assert!(!self.store.is_active(&user, name).await?, "{name:?}");
            self.store
                .insert(self.session(&user, name, 0), Some(32))
                .await?;
            assert_eq!(self.store.remove_user(&user).await?, 1, "{name:?}");
        }
        Ok(())
    }

    async fn ends_the_oldest_above_the_limit(&self) -> Checked {
        let [user, other] = ["limited", "other"].map(|name| self.user(name));
        self.store
            .insert(self.session(&other, "x", 900), Some(1))
            .await?;
        for (id, age) in [("middle", 20), ("oldest", 30), ("newest", 10)] {
            self.store
                .insert(self.session(&user, id, age), Some(3))
                .await?;
        }
        let ids = ["oldest", "middle", "newest", "late"];
        assert_eq!(self.active(&user, &ids).await?, [true, true, true, false]);

        // Issued by an instance whose clock is behind. It still counts as the new one.
        self.store
            .insert(self.session(&user, "late", 40), Some(3))
            .await?;
        assert_eq!(self.active(&user, &ids).await?, [false, true, true, true]);
        self.store
            .insert(self.session(&user, "more", 0), None)
            .await?;
        assert_eq!(
            self.active(&user, &ids).await?,
            [false, true, true, true],
            "nothing ends without a limit"
        );
        self.store
            .insert(self.session(&user, "only", 0), Some(1))
            .await?;
        assert_eq!(self.active(&user, &ids).await?, [false; 4]);
        assert!(self.store.is_active(&user, "only").await?);
        assert!(
            self.store.is_active(&other, "x").await?,
            "another user keeps theirs"
        );
        self.store.remove_user(&user).await?;
        self.store.remove_user(&other).await?;
        Ok(())
    }

    async fn extends_only_what_is_recorded(&self) -> Checked {
        let [user, other] = ["extended", "not extended"].map(|name| self.user(name));
        let later = self.now + 7_200;
        assert!(!self.store.extend(&user, "a", later).await?, "nothing yet");
        assert!(!self.store.is_active(&user, "a").await?, "still nothing");

        self.store.insert(self.session(&user, "a", 0), None).await?;
        assert!(!self.store.extend(&other, "a", later).await?);
        assert!(!self.store.extend(&user, "b", later).await?);
        for expires_at in [later, later, self.now] {
            assert!(self.store.extend(&user, "a", expires_at).await?);
            assert!(self.store.is_active(&user, "a").await?);
        }
        assert!(self.store.remove(&user, "a").await?);
        assert!(!self.store.extend(&user, "a", later).await?, "it ended");
        assert!(!self.store.is_active(&user, "a").await?, "it stays ended");
        Ok(())
    }

    async fn holds_under_concurrent_calls(&self) -> Checked {
        const CALLS: usize = 16;
        let user = self.user("busy");
        let mut inserts = JoinSet::new();
        for call in 0..CALLS {
            let (store, session) = (
                self.store.clone(),
                self.session(&user, &call.to_string(), 0),
            );
            inserts.spawn(async move { store.insert(session, Some(CALLS)).await });
        }
        while let Some(inserted) = inserts.join_next().await {
            inserted.expect("an insert panicked")?;
        }
        for call in 0..CALLS {
            let kept = self.store.is_active(&user, &call.to_string()).await?;
            assert!(kept, "concurrent inserts overwrite each other");
        }

        let mut removals = JoinSet::new();
        for _ in 0..CALLS {
            let (store, user) = (self.store.clone(), user.clone());
            removals.spawn(async move { store.remove(&user, "0").await });
        }
        let mut ended = 0;
        while let Some(removed) = removals.join_next().await {
            ended += usize::from(removed.expect("a removal panicked")?);
        }
        assert_eq!(
            ended, 1,
            "of several removals of one session, one returns true"
        );
        assert_eq!(self.store.remove_user(&user).await?, CALLS - 1);
        Ok(())
    }
}
