//! `tenancy: required` keeps every request of `rest_service!` inside the tenant of its session.

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use ras_auth_core::{
    AuthError, AuthFuture, AuthProvider, AuthenticatedUser, Caller, TenantId, TenantOwned,
};
use ras_permission_manifest::{PermissionManifest, TenantInfo};
use ras_rest_core::{AccessError, AccessResult, RestResponse, RestResult, VersionMigration};
use ras_rest_macro::rest_service;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::{
    borrow::Cow,
    convert::Infallible,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
};
use tower::ServiceExt;

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Rename {
    pub name: String,
}

pub struct RenameMigration;

impl VersionMigration<SpacePutProjectsByIdV1Request, SpacePutProjectsByIdV2Request>
    for RenameMigration
{
    type Error = Infallible;

    fn migrate(
        old: SpacePutProjectsByIdV1Request,
    ) -> Result<SpacePutProjectsByIdV2Request, Infallible> {
        Ok(SpacePutProjectsByIdV2Request {
            path: SpacePutProjectsByIdV2Path {
                id: old.path.number,
            },
            query: SpacePutProjectsByIdV2Query {},
            body: old.body,
        })
    }
}

impl VersionMigration<String, String> for RenameMigration {
    type Error = Infallible;

    fn migrate(response: String) -> Result<String, Infallible> {
        Ok(response)
    }
}

rest_service!({
    service_name: Space,
    base_path: "/api",
    openapi: true,
    tenancy: required,
    resources: {
        project(id: u32): [read, write],
    },
    endpoints: [
        GET UNAUTHORIZED health() -> String,
        GET WITH_PERMISSIONS(["member"]) projects/{id: u32}() -> String {
            access: project.read(id),
        },
        PUT WITH_PERMISSIONS(["member"]) projects/{id: u32}(Rename) -> String {
            access: project.write(id),
            version: v2,
            versions: [
                v1 {
                    path: v1/projects/{number: u32},
                    body: Rename,
                    response: String,
                    migration: RenameMigration,
                },
            ],
        },
        GET WITH_PERMISSIONS(["member"]) projects() -> String { access: in_handler },
        GET WITH_PERMISSIONS([]) profile() -> String { access: in_handler },
        GET OPTIONAL_AUTH banner() -> String { access: in_handler, tenant: none },
        GET WITH_PERMISSIONS([]) tenants() -> String { access: in_handler, tenant: none },
        DELETE WITH_PERMISSIONS(["member"]) caches() -> String {
            access: permission_only,
            tenant: none,
        },
    ]
});

// The same kinds of endpoints in a service that knows nothing of tenants.
rest_service!({
    service_name: Plain,
    base_path: "/plain",
    openapi: false,
    endpoints: [
        GET WITH_PERMISSIONS(["member"]) report() -> String,
        GET WITH_PERMISSIONS([]) whoami() -> String,
        GET OPTIONAL_AUTH banner() -> String,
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

struct Service {
    /// Whether the query filters on the tenant, as it should. The server has to give the same
    /// answers when it does not.
    filters: bool,
    looked_up: Arc<AtomicBool>,
    handled: Arc<Mutex<Vec<String>>>,
}

impl Service {
    fn handled(&self, what: impl Into<String>) -> RestResult<String> {
        let what = what.into();
        self.handled.lock().unwrap().push(what.clone());
        Ok(RestResponse::ok(what))
    }
}

#[async_trait::async_trait]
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

    async fn get_health(&self) -> RestResult<String> {
        self.handled("health")
    }

    async fn get_projects_by_id(
        &self,
        _user: &AuthenticatedUser,
        tenant: &TenantId,
        project: Project,
        _id: u32,
    ) -> RestResult<String> {
        self.handled(format!(
            "read {}/{} in {tenant}",
            project.tenant, project.id
        ))
    }

    async fn put_projects_by_id(
        &self,
        _user: &AuthenticatedUser,
        tenant: &TenantId,
        project: Project,
        _id: u32,
        _rename: Rename,
    ) -> RestResult<String> {
        self.handled(format!(
            "write {}/{} in {tenant}",
            project.tenant, project.id
        ))
    }

    async fn get_projects(
        &self,
        _user: &AuthenticatedUser,
        tenant: &TenantId,
    ) -> RestResult<String> {
        self.handled(format!("list {tenant}"))
    }

    async fn get_profile(
        &self,
        _user: &AuthenticatedUser,
        tenant: &TenantId,
    ) -> RestResult<String> {
        self.handled(format!("profile {tenant}"))
    }

    async fn get_banner(&self, _caller: Caller) -> RestResult<String> {
        self.handled("banner")
    }

    async fn get_tenants(&self, _user: &AuthenticatedUser) -> RestResult<String> {
        self.handled("tenants")
    }

    async fn delete_caches(&self, _user: &AuthenticatedUser) -> RestResult<String> {
        self.handled("caches")
    }
}

#[async_trait::async_trait]
impl PlainTrait for Service {
    async fn get_report(&self, _user: &AuthenticatedUser) -> RestResult<String> {
        self.handled("report")
    }

    async fn get_whoami(&self, _user: &AuthenticatedUser) -> RestResult<String> {
        self.handled("whoami")
    }

    async fn get_banner(&self, _caller: Caller) -> RestResult<String> {
        self.handled("banner")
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
    status: StatusCode,
    text: String,
    handled: Vec<String>,
    looked_up: bool,
    body_read: bool,
}

async fn send(filters: bool, caller: Option<&str>, method: &str, uri: &str) -> Outcome {
    let service = || Service {
        filters,
        looked_up: Arc::default(),
        handled: Arc::default(),
    };
    let (space, plain) = (service(), service());
    let looked_up = space.looked_up.clone();
    let handled = [space.handled.clone(), plain.handled.clone()];
    let app = SpaceBuilder::new(space)
        .auth_provider(Tokens)
        .build()
        .merge(PlainBuilder::new(plain).auth_provider(Tokens).build());

    let read = Arc::new(AtomicBool::new(false));
    let probe = read.clone();
    let body = Body::from_stream(futures::stream::once(async move {
        probe.store(true, SeqCst);
        Ok::<_, Infallible>(r#"{"name":"n"}"#)
    }));
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json");
    if let Some(caller) = caller {
        request = request.header("authorization", format!("Bearer {caller}"));
    }
    let response = app.oneshot(request.body(body).unwrap()).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let handled = handled
        .iter()
        .flat_map(|handled| handled.lock().unwrap().clone())
        .collect();
    Outcome {
        status,
        text: String::from_utf8(bytes.to_vec()).unwrap(),
        handled,
        looked_up: looked_up.load(SeqCst),
        body_read: read.load(SeqCst),
    }
}

/// What a request for one project should answer, written out independently of the service.
fn expected(caller: Option<&str>, id: u32) -> u16 {
    match (caller, id) {
        (None, _) => 401,
        (Some("guest" | "guest@acme" | "alice"), _) => 403,
        (Some("alice@acme"), 1) | (Some("alice@globex"), 2) => 200,
        _ => 404,
    }
}

#[tokio::test]
async fn a_request_reaches_only_the_projects_of_its_tenant() {
    let callers = [
        None,
        Some("guest"),
        Some("guest@acme"),
        Some("alice"),
        Some("alice@acme"),
        Some("alice@globex"),
        Some("alice@ACME"),
        Some("alice@acmes"),
    ];
    let mut grants = 0;
    for filters in [true, false] {
        for caller in callers {
            for id in 1..=4 {
                for (method, uri) in [
                    ("GET", format!("/api/projects/{id}")),
                    ("HEAD", format!("/api/projects/{id}")),
                    ("PUT", format!("/api/projects/{id}")),
                    ("PUT", format!("/api/v1/projects/{id}")),
                ] {
                    let context = format!("{caller:?} {method} {uri} filters={filters}");
                    let outcome = send(filters, caller, method, &uri).await;
                    let expected = expected(caller, id);
                    assert_eq!(outcome.status.as_u16(), expected, "{context}");
                    assert_eq!(
                        outcome.handled.len(),
                        usize::from(expected == 200),
                        "{context}"
                    );
                    if matches!(expected, 401 | 403) {
                        assert!(!outcome.looked_up, "{context}");
                        assert!(!outcome.body_read, "{context}");
                    }
                    if expected == 200 {
                        grants += 1;
                        let tenant = ["acme", "globex"][id as usize - 1];
                        let handled = &outcome.handled[0];
                        assert!(
                            handled.ends_with(&format!("{tenant}/{id} in {tenant}")),
                            "{context}: {handled}"
                        );
                    }
                }
            }
        }
    }
    assert_eq!(grants, 2 * 2 * 4);
}

#[tokio::test]
async fn a_project_of_another_tenant_answers_like_a_missing_one() {
    for filters in [true, false] {
        let missing = send(filters, Some("alice@acme"), "GET", "/api/projects/4").await;
        for id in [2, 3] {
            let uri = format!("/api/projects/{id}");
            let hidden = send(filters, Some("alice@acme"), "GET", &uri).await;
            assert_eq!(hidden.status, missing.status);
            assert_eq!(hidden.text, missing.text);
        }
    }
}

#[tokio::test]
async fn every_other_operation_needs_a_tenant_unless_it_is_exempt() {
    // Statuses for: anonymous, a member without a tenant, a member of acme.
    let routes = [
        ("GET", "/api/health", [200, 200, 200]),
        ("GET", "/api/projects", [401, 403, 200]),
        ("GET", "/api/profile", [401, 403, 200]),
        ("GET", "/api/banner", [200, 200, 200]),
        ("GET", "/api/tenants", [401, 200, 200]),
        // A permission held in a tenant does not count outside it.
        ("DELETE", "/api/caches", [401, 200, 403]),
        ("GET", "/plain/report", [401, 200, 403]),
        ("GET", "/plain/whoami", [401, 200, 200]),
        ("GET", "/plain/banner", [200, 200, 200]),
    ];
    for (method, uri, statuses) in routes {
        for (caller, status) in [None, Some("alice"), Some("alice@acme")]
            .into_iter()
            .zip(statuses)
        {
            let outcome = send(true, caller, method, uri).await;
            assert_eq!(outcome.status.as_u16(), status, "{caller:?} {method} {uri}");
            assert_eq!(outcome.handled.len(), usize::from(status == 200));
        }
    }
}

#[tokio::test]
async fn a_tenant_named_in_the_request_changes_nothing() {
    let outcome = send(
        true,
        Some("alice@acme"),
        "GET",
        "/api/projects?tenant=globex",
    )
    .await;
    assert_eq!(outcome.handled, ["list acme"]);
}

#[tokio::test]
async fn a_tenant_refusal_does_not_say_why() {
    let without_tenant = send(true, Some("alice"), "GET", "/api/projects/1").await;
    assert_eq!(without_tenant.status, 403);
    assert!(
        !without_tenant.text.contains("tenant"),
        "{}",
        without_tenant.text
    );
}

#[test]
fn the_manifest_says_which_operations_need_a_tenant() {
    let manifest = PermissionManifest::from_services([
        generate_space_permission_manifest(),
        generate_plain_permission_manifest(),
    ]);
    let exempt: Vec<_> = manifest
        .tenant_exempt_operations()
        .map(|(_, operation)| &*operation.operation_name)
        .collect();
    assert_eq!(exempt, ["delete_caches", "get_banner", "get_tenants"]);

    for service in &manifest.services {
        for operation in &service.operations {
            let expected = match &*operation.operation_name {
                "get_health" => TenantInfo::Undeclared,
                name if exempt.contains(&name) && service.service_name == "Space" => {
                    TenantInfo::Exempt
                }
                _ if service.service_name == "Space" => TenantInfo::Required,
                _ => TenantInfo::Undeclared,
            };
            assert_eq!(operation.tenant, expected, "{}", operation.operation_id);
        }
    }
}

#[test]
fn the_openapi_document_marks_the_operations_that_need_a_tenant() {
    let document = generate_space_openapi();
    let mut marked = Vec::new();
    for (path, operations) in document["paths"].as_object().unwrap() {
        for (method, operation) in operations.as_object().unwrap() {
            // An exemption is for the reviewer of the manifest, not for a reader of the API.
            match operation.get("x-tenant-required") {
                Some(value) => {
                    assert_eq!(value, true);
                    marked.push(format!("{method} {path}"));
                }
                None => assert!(!operation.to_string().contains("tenant-"), "{path}"),
            }
        }
    }
    marked.sort();
    assert_eq!(
        marked,
        [
            "get /profile",
            "get /projects",
            "get /projects/{id}",
            "put /projects/{id}",
            "put /v1/projects/{number}",
        ]
    );
}
