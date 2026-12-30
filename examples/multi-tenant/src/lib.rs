//! A project tracker for several companies in one database.
//!
//! - [`projects`] holds the types, and the ports the service needs;
//! - [`memory`] implements the ports;
//! - [`api`] is the contract and its implementation.

pub mod api;
pub mod memory;
pub mod projects;

use memory::MemoryStore;
use ras_identity_local::LocalUserProvider;
use ras_identity_session::{JwtAuthProvider, SessionConfig, SessionService};
use std::sync::Arc;

/// The demo users. The password of each is `<name>-demo-password`.
pub const USERS: [&str; 3] = ["alice", "bob", "eve"];

/// Builds the application around `store`. `signing_key` signs the session tokens.
pub async fn app(store: Arc<MemoryStore>, signing_key: String) -> anyhow::Result<axum::Router> {
    let users = LocalUserProvider::new();
    for name in USERS {
        let password = format!("{name}-demo-password");
        users
            .add_user(name.to_string(), password, None, None)
            .await?;
    }

    let config = SessionConfig::new(signing_key, "multi-tenant-example", "multi-tenant-example")?;
    let sessions = Arc::new(SessionService::new(config)?.with_tenant_permissions(store.clone()));
    sessions.register_provider(Box::new(users)).await;

    let service = api::Tracker {
        sessions: sessions.clone(),
        projects: store.clone(),
        members: store,
    };
    Ok(api::TrackerServiceBuilder::new(service)
        .auth_provider(JwtAuthProvider::new(sessions))
        .build())
}
