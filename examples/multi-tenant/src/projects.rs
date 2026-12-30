//! Projects and memberships, and the ports to the store that holds them.

use async_trait::async_trait;
use ras_auth_core::{TenantId, TenantOwned};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;

/// A row of the `projects` table. The ID is unique across all tenants, so it can be guessed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectRow {
    pub tenant_id: String,
    pub id: u32,
    pub name: String,
}

impl TenantOwned for ProjectRow {
    fn tenant_id(&self) -> Cow<'_, str> {
        self.tenant_id.as_str().into()
    }
}

/// A project as the API shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Project {
    pub id: u32,
    pub name: String,
}

impl From<ProjectRow> for Project {
    fn from(row: ProjectRow) -> Self {
        Self {
            id: row.id,
            name: row.name,
        }
    }
}

/// The projects. Every method takes the tenant, so there is no query without one.
#[async_trait]
pub trait ProjectStore: Send + Sync {
    /// The project, when it belongs to `tenant` and `user_id` is a member there. One query answers
    /// both:
    ///
    /// ```sql
    /// SELECT p.* FROM projects p
    /// JOIN members m ON m.tenant_id = p.tenant_id AND m.user_id = $2
    /// WHERE p.tenant_id = $1 AND p.id = $3
    /// ```
    async fn find(
        &self,
        tenant: &TenantId,
        user_id: &str,
        id: u32,
    ) -> anyhow::Result<Option<ProjectRow>>;

    /// The projects of `tenant`, when `user_id` is a member there.
    async fn list(&self, tenant: &TenantId, user_id: &str) -> anyhow::Result<Vec<ProjectRow>>;

    async fn create(&self, tenant: &TenantId, name: String) -> anyhow::Result<ProjectRow>;

    /// Renames a project of `tenant`. `None` when it is gone.
    async fn rename(
        &self,
        tenant: &TenantId,
        id: u32,
        name: String,
    ) -> anyhow::Result<Option<ProjectRow>>;
}

/// Who belongs to which tenant.
#[async_trait]
pub trait MemberStore: Send + Sync {
    /// The tenants `user_id` can work in.
    async fn tenants_of(&self, user_id: &str) -> anyhow::Result<Vec<String>>;

    /// Removes a member of `tenant`. False when there was none.
    async fn remove(&self, tenant: &TenantId, user_id: &str) -> anyhow::Result<bool>;
}
