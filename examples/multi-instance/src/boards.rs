//! Boards with notes, and the port to the store that holds them.

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Note {
    pub id: i64,
    pub author: String,
    pub text: String,
}

/// The role of a member. An owner decides who is a member.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Member,
    Owner,
}

/// Which board changed. `None` when that is not known, because the connection to the store was
/// lost for a while.
pub type Changed = Option<String>;

#[async_trait]
pub trait BoardStore: Send + Sync {
    /// The role `user_id` has on a board. `None` when it has none, or there is no such board.
    async fn role(&self, board: &str, user_id: &str) -> anyhow::Result<Option<Role>>;

    async fn notes(&self, board: &str) -> anyhow::Result<Vec<Note>>;

    /// Adds a note, and tells the subscribers of every instance.
    async fn add_note(&self, board: &str, author: &str, text: &str) -> anyhow::Result<Note>;

    async fn remove_member(&self, board: &str, user_id: &str) -> anyhow::Result<()>;

    /// The changes from now on, whichever instance made them.
    fn changes(&self) -> broadcast::Receiver<Changed>;
}
