//! The store of the demo: two tables in memory.

use crate::projects::{MemberStore, ProjectRow, ProjectStore};
use async_trait::async_trait;
use ras_auth_core::TenantId;
use ras_identity_core::{IdentityResult, TenantPermissions};
use std::sync::{Mutex, MutexGuard};

struct MemberRow {
    tenant_id: &'static str,
    user_id: &'static str,
    permissions: &'static [&'static str],
}

struct Tables {
    projects: Vec<ProjectRow>,
    members: Vec<MemberRow>,
}

impl Tables {
    fn is_member(&self, tenant: &TenantId, user_id: &str) -> bool {
        self.members
            .iter()
            .any(|member| member.tenant_id == tenant.as_str() && member.user_id == user_id)
    }
}

pub struct MemoryStore(Mutex<Tables>);

const READ: &str = "projects:read";
const WRITE: &str = "projects:write";
const MANAGE: &str = "members:manage";

impl MemoryStore {
    /// Alice runs acme and may read at globex. Bob reads at acme. Eve runs globex.
    pub fn demo() -> Self {
        let member = |tenant_id, user_id, permissions| MemberRow {
            tenant_id,
            user_id,
            permissions,
        };
        let project = |tenant_id: &str, id, name: &str| ProjectRow {
            tenant_id: tenant_id.to_string(),
            id,
            name: name.to_string(),
        };
        Self(Mutex::new(Tables {
            members: vec![
                member("acme", "local:alice", &[READ, WRITE, MANAGE]),
                member("globex", "local:alice", &[READ]),
                member("acme", "local:bob", &[READ]),
                member("globex", "local:eve", &[READ, WRITE, MANAGE]),
            ],
            projects: vec![
                project("acme", 1, "Anvil"),
                project("globex", 2, "Weather machine"),
                project("acme", 3, "Rocket skates"),
            ],
        }))
    }

    fn tables(&self) -> MutexGuard<'_, Tables> {
        self.0.lock().expect("no panic while the lock is held")
    }
}

#[async_trait]
impl ProjectStore for MemoryStore {
    async fn find(
        &self,
        tenant: &TenantId,
        user_id: &str,
        id: u32,
    ) -> anyhow::Result<Option<ProjectRow>> {
        let projects = self.list(tenant, user_id).await?;
        Ok(projects.into_iter().find(|project| project.id == id))
    }

    async fn list(&self, tenant: &TenantId, user_id: &str) -> anyhow::Result<Vec<ProjectRow>> {
        let tables = self.tables();
        if !tables.is_member(tenant, user_id) {
            return Ok(Vec::new());
        }
        let projects = tables.projects.iter();
        Ok(projects
            .filter(|project| project.tenant_id == tenant.as_str())
            .cloned()
            .collect())
    }

    async fn create(&self, tenant: &TenantId, name: String) -> anyhow::Result<ProjectRow> {
        let mut tables = self.tables();
        let last = tables.projects.iter().map(|project| project.id).max();
        let project = ProjectRow {
            tenant_id: tenant.to_string(),
            id: last.unwrap_or(0) + 1,
            name,
        };
        tables.projects.push(project.clone());
        Ok(project)
    }

    async fn rename(
        &self,
        tenant: &TenantId,
        id: u32,
        name: String,
    ) -> anyhow::Result<Option<ProjectRow>> {
        let mut tables = self.tables();
        let project = tables
            .projects
            .iter_mut()
            .find(|project| project.tenant_id == tenant.as_str() && project.id == id);
        Ok(project.map(|project| {
            project.name = name;
            project.clone()
        }))
    }
}

#[async_trait]
impl MemberStore for MemoryStore {
    async fn tenants_of(&self, user_id: &str) -> anyhow::Result<Vec<String>> {
        let tables = self.tables();
        let members = tables.members.iter();
        Ok(members
            .filter(|member| member.user_id == user_id)
            .map(|member| member.tenant_id.to_string())
            .collect())
    }

    async fn remove(&self, tenant: &TenantId, user_id: &str) -> anyhow::Result<bool> {
        let members = &mut self.tables().members;
        let before = members.len();
        members.retain(|member| member.tenant_id != tenant.as_str() || member.user_id != user_id);
        Ok(members.len() < before)
    }
}

/// What the session service asks when a user picks a tenant.
#[async_trait]
impl TenantPermissions for MemoryStore {
    async fn tenant_permissions(
        &self,
        user_id: &str,
        tenant: &str,
    ) -> IdentityResult<Option<Vec<String>>> {
        let tables = self.tables();
        let member = tables
            .members
            .iter()
            .find(|member| member.tenant_id == tenant && member.user_id == user_id);
        Ok(member.map(|member| member.permissions.iter().map(ToString::to_string).collect()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The routes cannot show this: the sessions of a removed member end, so nobody gets here.
    #[tokio::test]
    async fn only_a_member_finds_the_projects_of_a_tenant() {
        let store = MemoryStore::demo();
        let acme = TenantId::new("acme").unwrap();
        for (user, seen) in [("local:bob", 2), ("local:eve", 0), ("local:nobody", 0)] {
            assert_eq!(store.list(&acme, user).await.unwrap().len(), seen, "{user}");
            let found = store.find(&acme, user, 1).await.unwrap();
            assert_eq!(found.is_some(), seen > 0, "{user}");
        }
        assert!(store.remove(&acme, "local:bob").await.unwrap());
        assert!(store.list(&acme, "local:bob").await.unwrap().is_empty());
    }
}
