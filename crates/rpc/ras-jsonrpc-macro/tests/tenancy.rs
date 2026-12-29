//! `tenancy: required` keeps every call of `jsonrpc_service!` inside the tenant of its session.

use axum::{body::Body, http::Request};
use ras_jsonrpc_core::{
    AccessError, AccessResult, AuthError, AuthFuture, AuthProvider, AuthenticatedUser, Caller,
    TenantId, TenantOwned, VersionMigration,
};
use ras_jsonrpc_macro::jsonrpc_service;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    borrow::Cow,
    convert::Infallible,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
};
use tower::ServiceExt;

type HandlerResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ProjectRef {
    pub id: u32,
}

/// The legacy request names the key differently.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ProjectRefV1 {
    pub number: u32,
}

pub struct ProjectMigration;

impl VersionMigration<ProjectRefV1, ProjectRef> for ProjectMigration {
    type Error = Infallible;

    fn migrate(old: ProjectRefV1) -> Result<ProjectRef, Infallible> {
        Ok(ProjectRef { id: old.number })
    }
}

impl VersionMigration<String, String> for ProjectMigration {
    type Error = Infallible;

    fn migrate(response: String) -> Result<String, Infallible> {
        Ok(response)
    }
}

jsonrpc_service!({
    service_name: Space,
    openrpc: true,
    tenancy: required,
    resources: {
        project(id: u32): [read, write],
    },
    methods: [
        UNAUTHORIZED health(()) -> String,
        WITH_PERMISSIONS(["member"]) get_project(ProjectRef) -> String {
            access: project.read(id),
        },
        WITH_PERMISSIONS(["member"]) edit_project(ProjectRef) -> String {
            access: project.write(id),
            version: v2,
            wire: "edit_project.v2",
            versions: [
                v1 {
                    wire: "edit_project.v1",
                    request: ProjectRefV1,
                    response: String,
                    migration: ProjectMigration,
                },
            ],
        },
        WITH_PERMISSIONS(["member"]) list_projects(()) -> String { access: in_handler },
        WITH_PERMISSIONS([]) profile(()) -> String { access: in_handler },
        OPTIONAL_AUTH banner(()) -> String { access: in_handler, tenant: none },
        WITH_PERMISSIONS([]) tenants(()) -> String { access: in_handler, tenant: none },
        WITH_PERMISSIONS(["member"]) clear_caches(()) -> String {
            access: permission_only,
            tenant: none,
        },
    ]
});

// The same kinds of methods in a service that knows nothing of tenants.
jsonrpc_service!({
    service_name: Plain,
    openrpc: false,
    methods: [
        WITH_PERMISSIONS(["member"]) report(()) -> String,
        WITH_PERMISSIONS([]) whoami(()) -> String,
    ]
});

/// A row of the only table. Project 1 is acme's, 2 is globex's, and 3 has no tenant filled in.
#[derive(Clone, Copy)]
pub struct Project {
    id: u32,
    tenant: &'static str,
}

const PROJECTS: [Project; 3] = [
    Project {
        id: 1,
        tenant: "acme",
    },
    Project {
        id: 2,
        tenant: "globex",
    },
    Project { id: 3, tenant: "" },
];

impl TenantOwned for Project {
    fn tenant_id(&self) -> Cow<'_, str> {
        self.tenant.into()
    }
}

#[derive(Clone)]
struct Service {
    /// Whether the query filters on the tenant, as it should. The server has to give the same
    /// answers when it does not.
    filters: bool,
    looked_up: Arc<AtomicBool>,
    handled: Arc<Mutex<Vec<String>>>,
}

impl Service {
    fn handled(&self, what: impl Into<String>) -> HandlerResult<String> {
        let what = what.into();
        self.handled.lock().unwrap().push(what.clone());
        Ok(what)
    }
}

impl SpaceTrait for Service {
    type Project = Project;

    async fn authorize_project(
        &self,
        _user: &AuthenticatedUser,
        tenant: &TenantId,
        _action: SpaceProjectAction,
        key: SpaceProjectKey<'_>,
    ) -> AccessResult<Project> {
        self.looked_up.store(true, SeqCst);
        PROJECTS
            .into_iter()
            .filter(|project| !self.filters || project.tenant == tenant.as_str())
            .find(|project| project.id == *key.id)
            .ok_or(AccessError::NotFound)
    }

    async fn health(&self, _: ()) -> HandlerResult<String> {
        self.handled("health")
    }

    async fn get_project(
        &self,
        _user: &AuthenticatedUser,
        tenant: &TenantId,
        project: Project,
        _request: ProjectRef,
    ) -> HandlerResult<String> {
        self.handled(format!("{}/{} in {tenant}", project.tenant, project.id))
    }

    async fn edit_project(
        &self,
        _user: &AuthenticatedUser,
        tenant: &TenantId,
        project: Project,
        _request: ProjectRef,
    ) -> HandlerResult<String> {
        self.handled(format!("{}/{} in {tenant}", project.tenant, project.id))
    }

    async fn list_projects(
        &self,
        _user: &AuthenticatedUser,
        tenant: &TenantId,
        _: (),
    ) -> HandlerResult<String> {
        self.handled(format!("list {tenant}"))
    }

    async fn profile(
        &self,
        _user: &AuthenticatedUser,
        tenant: &TenantId,
        _: (),
    ) -> HandlerResult<String> {
        self.handled(format!("profile {tenant}"))
    }

    async fn banner(&self, _caller: Caller, _: ()) -> HandlerResult<String> {
        self.handled("banner")
    }

    async fn tenants(&self, _user: &AuthenticatedUser, _: ()) -> HandlerResult<String> {
        self.handled("tenants")
    }

    async fn clear_caches(&self, _user: &AuthenticatedUser, _: ()) -> HandlerResult<String> {
        self.handled("caches")
    }
}

impl PlainTrait for Service {
    async fn report(&self, _user: &AuthenticatedUser, _: ()) -> HandlerResult<String> {
        self.handled("report")
    }

    async fn whoami(&self, _user: &AuthenticatedUser, _: ()) -> HandlerResult<String> {
        self.handled("whoami")
    }
}

/// The token is `<user>` or `<user>@<tenant>`. Everybody is a `member`, except `guest`.
struct Tokens;

impl AuthProvider for Tokens {
    fn authenticate(&self, token: String) -> AuthFuture<'_> {
        Box::pin(async move {
            let (user, tenant) = match token.split_once('@') {
                Some((user, tenant)) => {
                    let tenant = TenantId::new(tenant).map_err(|_| AuthError::InvalidToken)?;
                    (user, Some(tenant))
                }
                None => (&*token, None),
            };
            let permission = if user == "guest" { "none" } else { "member" };
            Ok(AuthenticatedUser {
                user_id: user.to_string(),
                permissions: [permission.to_string()].into(),
                tenant,
                metadata: None,
            })
        })
    }
}

struct Outcome {
    text: String,
    handled: Vec<String>,
    looked_up: bool,
}

impl Outcome {
    /// `None` for a success.
    fn code(&self) -> Option<i64> {
        serde_json::from_str::<Value>(&self.text).unwrap()["error"]["code"].as_i64()
    }
}

async fn call(
    path: &str,
    filters: bool,
    caller: Option<&str>,
    method: &str,
    params: Value,
) -> Outcome {
    let service = Service {
        filters,
        looked_up: Arc::default(),
        handled: Arc::default(),
    };
    let app = SpaceBuilder::new(service.clone())
        .base_url("/space")
        .auth_provider(Tokens)
        .build()
        .unwrap()
        .merge(
            PlainBuilder::new(service.clone())
                .base_url("/plain")
                .auth_provider(Tokens)
                .build()
                .unwrap(),
        );
    let mut request = Request::post(path).header("content-type", "application/json");
    if let Some(caller) = caller {
        request = request.header("authorization", format!("Bearer {caller}"));
    }
    let message = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
    let request = request.body(Body::from(message.to_string())).unwrap();
    let response = app.oneshot(request).await.unwrap();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    Outcome {
        text: String::from_utf8(bytes.to_vec()).unwrap(),
        handled: service.handled.lock().unwrap().clone(),
        looked_up: service.looked_up.load(SeqCst),
    }
}

/// The code a call for one project should answer with, written out independently of the service.
/// `None` is a grant.
fn expected(caller: Option<&str>, id: u32) -> Option<i64> {
    match (caller, id) {
        (None, _) => Some(-32001),
        (Some("guest" | "guest@acme" | "alice"), _) => Some(-32002),
        (Some("alice@acme"), 1) | (Some("alice@globex"), 2) => None,
        _ => Some(-32005),
    }
}

#[tokio::test]
async fn a_call_reaches_only_the_projects_of_its_tenant() {
    let callers = [
        None,
        Some("guest"),
        Some("guest@acme"),
        Some("alice"),
        Some("alice@acme"),
        Some("alice@globex"),
        Some("alice@ACME"),
    ];
    let mut grants = 0;
    for filters in [true, false] {
        for caller in callers {
            for id in 1..=4 {
                for (method, params) in [
                    ("get_project", json!({ "id": id })),
                    ("edit_project.v2", json!({ "id": id })),
                    ("edit_project.v1", json!({ "number": id })),
                ] {
                    let context = format!("{caller:?} {method} {id} filters={filters}");
                    let outcome = call("/space", filters, caller, method, params).await;
                    let expected = expected(caller, id);
                    assert_eq!(outcome.code(), expected, "{context}");
                    match expected {
                        None => {
                            grants += 1;
                            let tenant = ["acme", "globex"][id as usize - 1];
                            let handled = format!("{tenant}/{id} in {tenant}");
                            assert_eq!(outcome.handled, [handled], "{context}");
                        }
                        Some(code) => {
                            assert!(outcome.handled.is_empty(), "{context}");
                            assert_eq!(outcome.looked_up, code == -32005, "{context}");
                        }
                    }
                }
            }
        }
    }
    assert_eq!(grants, 2 * 2 * 3);
}

#[tokio::test]
async fn a_project_of_another_tenant_answers_like_a_missing_one() {
    for filters in [true, false] {
        let get = |id: u32| {
            call(
                "/space",
                filters,
                Some("alice@acme"),
                "get_project",
                json!({ "id": id }),
            )
        };
        let missing = get(4).await;
        for id in [2, 3] {
            assert_eq!(get(id).await.text, missing.text);
        }
    }
}

#[tokio::test]
async fn every_other_method_needs_a_tenant_unless_it_is_exempt() {
    const LOGIN: Option<i64> = Some(-32001);
    const DENIED: Option<i64> = Some(-32002);
    // Codes for: anonymous, a member without a tenant, a member of acme.
    let methods = [
        ("/space", "health", [None, None, None]),
        ("/space", "list_projects", [LOGIN, DENIED, None]),
        ("/space", "profile", [LOGIN, DENIED, None]),
        ("/space", "banner", [None, None, None]),
        ("/space", "tenants", [LOGIN, None, None]),
        // A permission held in a tenant does not count outside it.
        ("/space", "clear_caches", [LOGIN, None, DENIED]),
        ("/plain", "report", [LOGIN, None, DENIED]),
        ("/plain", "whoami", [LOGIN, None, None]),
    ];
    for (path, method, codes) in methods {
        for (caller, code) in [None, Some("alice"), Some("alice@acme")]
            .into_iter()
            .zip(codes)
        {
            let outcome = call(path, true, caller, method, Value::Null).await;
            assert_eq!(outcome.code(), code, "{caller:?} {path} {method}");
            assert_eq!(outcome.handled.len(), usize::from(code.is_none()));
        }
    }
}

#[tokio::test]
async fn a_session_without_a_tenant_learns_nothing_about_the_params() {
    for method in ["get_project", "edit_project.v2", "edit_project.v1"] {
        let outcome = call(
            "/space",
            true,
            Some("alice"),
            method,
            json!("no such shape"),
        )
        .await;
        assert_eq!(outcome.code(), Some(-32002), "{method}");
        assert!(!outcome.text.contains("tenant"), "{}", outcome.text);
    }
}

#[test]
fn the_openrpc_document_marks_the_methods_that_need_a_tenant() {
    let document = generate_space_openrpc();
    let marked: Vec<_> = document["methods"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|method| method.get("x-tenant-required") == Some(&json!(true)))
        .map(|method| method["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        marked,
        [
            "get_project",
            "edit_project.v2",
            "edit_project.v1",
            "list_projects",
            "profile"
        ]
    );
}
