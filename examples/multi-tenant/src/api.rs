//! The contract of the tracker, and the service behind it.

use crate::projects::{MemberStore, Project, ProjectRow, ProjectStore};
use async_trait::async_trait;
use axum::http::{HeaderMap, header::AUTHORIZATION};
use ras_auth_core::{AccessError, AccessResult, AuthenticatedUser, TenantId};
use ras_identity_session::{SessionError, SessionService};
use ras_rest_core::{RestError, RestResponse, RestResult};
use ras_rest_macro::rest_service;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::Arc;

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct Login {
    pub username: String,
    pub password: String,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct Session {
    pub token: String,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct ProjectName {
    pub name: String,
}

rest_service!({
    service_name: TrackerService,
    base_path: "/api",
    openapi: false,
    tenancy: required,
    resources: {
        project(id: u32): [read, write],
    },
    endpoints: [
        /// Sign in. The session has no tenant yet, and no permissions.
        POST UNAUTHORIZED sessions(Login) -> Session,

        /// Sign out.
        DELETE WITH_PERMISSIONS([]) sessions/current() -> () { access: in_handler, tenant: none },

        /// The tenants the caller can work in.
        GET WITH_PERMISSIONS([]) tenants() -> Vec<String> { access: in_handler, tenant: none },

        /// Exchange the session for one in this tenant.
        POST WITH_PERMISSIONS([]) tenants/{name: String}/session() -> Session {
            access: in_handler,
            tenant: none,
            headers: true,
        },

        GET WITH_PERMISSIONS(["projects:read"]) projects() -> Vec<Project> { access: in_handler },
        POST WITH_PERMISSIONS(["projects:write"]) projects(ProjectName) -> Project {
            access: permission_only,
        },
        GET WITH_PERMISSIONS(["projects:read"]) projects/{id: u32}() -> Project {
            access: project.read(id),
        },
        PUT WITH_PERMISSIONS(["projects:write"]) projects/{id: u32}(ProjectName) -> Project {
            access: project.write(id),
        },

        /// Remove a member, and end the sessions they have in this tenant.
        DELETE WITH_PERMISSIONS(["members:manage"]) members/{user_id: String}() -> () {
            access: in_handler,
        },
    ]
});

pub struct Tracker {
    pub sessions: Arc<SessionService>,
    pub projects: Arc<dyn ProjectStore>,
    pub members: Arc<dyn MemberStore>,
}

#[async_trait]
impl TrackerServiceTrait for Tracker {
    type Project = ProjectRow;

    /// The permission says whether the caller may write at all, so the action adds nothing here.
    async fn authorize_project(
        &self,
        user: &AuthenticatedUser,
        tenant: &TenantId,
        _action: TrackerServiceProjectAction,
        key: TrackerServiceProjectKey<'_>,
    ) -> AccessResult<ProjectRow> {
        self.projects
            .find(tenant, &user.user_id, *key.id)
            .await
            .map_err(AccessError::internal)?
            .ok_or(AccessError::NotFound)
    }

    async fn post_sessions(&self, login: Login) -> RestResult<Session> {
        let payload = json!({ "username": login.username, "password": login.password });
        match self.sessions.begin_session("local", payload).await {
            Ok(token) => Ok(RestResponse::created(Session { token })),
            Err(error) => Err(session_error(error, "Sign-in failed")),
        }
    }

    async fn delete_sessions_current(&self, user: &AuthenticatedUser) -> RestResult<()> {
        let ended = self.sessions.end_session(user).await;
        ended.map_err(|error| session_error(error, "Not signed in"))?;
        Ok(RestResponse::ok(()))
    }

    async fn get_tenants(&self, user: &AuthenticatedUser) -> RestResult<Vec<String>> {
        let tenants = self.members.tenants_of(&user.user_id).await;
        Ok(RestResponse::ok(tenants.map_err(AccessError::internal)?))
    }

    async fn post_tenants_by_name_session(
        &self,
        _user: &AuthenticatedUser,
        headers: HeaderMap,
        name: String,
    ) -> RestResult<Session> {
        let token = headers
            .get(AUTHORIZATION)
            .and_then(|value| value.to_str().ok()?.split_once(' '))
            .map(|(_scheme, token)| token.trim())
            .ok_or_else(|| RestError::unauthorized("A bearer token is required"))?;
        match self.sessions.switch_tenant(token, &name).await {
            Ok(token) => Ok(RestResponse::created(Session { token })),
            // The same answer whether the tenant exists or not.
            Err(SessionError::NotATenantMember) => Err(RestError::not_found("No such tenant")),
            Err(error) => Err(session_error(error, "Sign in again")),
        }
    }

    async fn get_projects(
        &self,
        user: &AuthenticatedUser,
        tenant: &TenantId,
    ) -> RestResult<Vec<Project>> {
        let projects = self.projects.list(tenant, &user.user_id).await;
        let projects = projects.map_err(AccessError::internal)?;
        Ok(RestResponse::ok(
            projects.into_iter().map(Project::from).collect(),
        ))
    }

    async fn post_projects(
        &self,
        _user: &AuthenticatedUser,
        tenant: &TenantId,
        request: ProjectName,
    ) -> RestResult<Project> {
        let project = self.projects.create(tenant, request.name).await;
        Ok(RestResponse::created(
            project.map_err(AccessError::internal)?.into(),
        ))
    }

    async fn get_projects_by_id(
        &self,
        _user: &AuthenticatedUser,
        _tenant: &TenantId,
        project: ProjectRow,
        _id: u32,
    ) -> RestResult<Project> {
        Ok(RestResponse::ok(project.into()))
    }

    async fn put_projects_by_id(
        &self,
        _user: &AuthenticatedUser,
        tenant: &TenantId,
        project: ProjectRow,
        _id: u32,
        request: ProjectName,
    ) -> RestResult<Project> {
        let renamed = self.projects.rename(tenant, project.id, request.name).await;
        match renamed.map_err(AccessError::internal)? {
            Some(project) => Ok(RestResponse::ok(project.into())),
            None => Err(AccessError::NotFound.into()),
        }
    }

    async fn delete_members_by_user_id(
        &self,
        _user: &AuthenticatedUser,
        tenant: &TenantId,
        user_id: String,
    ) -> RestResult<()> {
        // The membership goes first, so that no session can be issued after the others ended.
        let removed = self.members.remove(tenant, &user_id).await;
        if !removed.map_err(AccessError::internal)? {
            return Err(RestError::not_found("No such member"));
        }
        // When this fails the member may still be signed in, so the caller has to know.
        self.sessions
            .end_tenant_sessions(&user_id, tenant.as_str())
            .await
            .map_err(AccessError::internal)?;
        Ok(RestResponse::ok(()))
    }
}

/// An outage is answered with 503. A client that got 401 would throw a good session away.
fn session_error(error: SessionError, refused: &'static str) -> RestError {
    match error {
        SessionError::Unavailable(_) => RestError::with_internal(503, "Try again later", error),
        _ => RestError::with_internal(401, refused, error),
    }
}
