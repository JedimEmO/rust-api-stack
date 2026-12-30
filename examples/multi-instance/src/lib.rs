//! A board of notes, served by any number of instances.
//!
//! - [`boards`] holds the types, and the port to the store;
//! - [`postgres`] implements that port, and those for sessions and users;
//! - [`api`] is the contract and its implementation.

pub mod api;
pub mod boards;
pub mod postgres;

use boards::Role;
use postgres::Postgres;
use ras_channel_core::{ChannelConfig, Shutdown};
use ras_identity_local::LocalUserProvider;
use ras_identity_session::{JwtAuthProvider, SessionConfig, SessionService};
use std::{sync::Arc, time::Duration};

/// The demo users of the board `plans`. The password of each is `<name>-demo-password`.
pub const USERS: [(&str, Role); 2] = [("alice", Role::Owner), ("bob", Role::Member)];

/// Builds one instance. Every instance gets the same database and the same `signing_key`.
pub async fn app(
    database_url: &str,
    signing_key: String,
    shutdown: Shutdown,
) -> anyhow::Result<axum::Router> {
    let store = Arc::new(Postgres::connect(database_url).await?);

    let users = LocalUserProvider::with_store(store.clone());
    for (name, role) in USERS {
        let hash = users.hash_password(format!("{name}-demo-password")).await?;
        store.add_user(name, &hash, "plans", role).await?;
    }

    // Short, since a client renews its token. Permissions are at most this old.
    let config = SessionConfig::new(signing_key, "multi-instance", "multi-instance")?
        .with_jwt_ttl(Duration::from_secs(15 * 60));
    let sessions = Arc::new(SessionService::new(config)?.with_session_store(store.clone()));
    sessions.register_provider(Box::new(users)).await;

    let boards = api::Boards {
        sessions: sessions.clone(),
        store,
    };
    let mut channels = ChannelConfig::default();
    // Two queries per open channel in this time.
    channels.recheck_every = Duration::from_secs(5);
    // Enough for the database to fail over to a replica.
    channels.outage_grace = Duration::from_secs(30);
    let live = api::BoardLiveBuilder::new(boards.clone())
        .auth_provider(JwtAuthProvider::new(sessions.clone()))
        .config(channels)
        .shutdown(shutdown)
        .build();
    let rest = api::BoardServiceBuilder::new(boards)
        .auth_provider(JwtAuthProvider::new(sessions))
        .build();
    Ok(axum::Router::new().merge(live).merge(rest))
}
