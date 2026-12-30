//! Tries to get from one tenant into the other on every route.

use axum_test::{TestResponse, TestServer};
use multi_tenant_example::{
    api::{Session, generate_trackerservice_permission_manifest},
    app,
    memory::MemoryStore,
    projects::Project,
};
use ras_permission_manifest::{PermissionManifest, TenantInfo, WireTarget};
use serde_json::{Value, json};
use std::{collections::BTreeSet, sync::Arc};

const SIGNING_KEY: &str = "3f9c1e7a5b8d2046e1c7a9f3b5d80264c8e0a2f4";

async fn server() -> TestServer {
    let store = Arc::new(MemoryStore::demo());
    let app = app(store, SIGNING_KEY.to_string()).await.unwrap();
    TestServer::new(app).unwrap()
}

/// Signs in without picking a tenant.
async fn sign_in(server: &TestServer, name: &str) -> String {
    let login = json!({ "username": name, "password": format!("{name}-demo-password") });
    let response = server.post("/api/sessions").json(&login).await;
    response.json::<Session>().token
}

async fn switch(server: &TestServer, token: &str, tenant: &str) -> TestResponse {
    server
        .post(&format!("/api/tenants/{tenant}/session"))
        .authorization_bearer(token)
        .await
}

async fn sign_in_to(server: &TestServer, name: &str, tenant: &str) -> String {
    let token = sign_in(server, name).await;
    let response = switch(server, &token, tenant).await;
    response.json::<Session>().token
}

/// A request to every operation that needs a tenant, aimed at something acme owns.
const REQUESTS: [(&str, &str, Option<&str>); 5] = [
    ("GET", "/api/projects", None),
    ("POST", "/api/projects", Some("Stolen")),
    ("GET", "/api/projects/1", None),
    ("PUT", "/api/projects/1", Some("Stolen")),
    ("DELETE", "/api/members/local:bob", None),
];

async fn send(
    server: &TestServer,
    token: &str,
    (method, path, name): (&str, &str, Option<&str>),
) -> TestResponse {
    let request = server
        .method(method.parse().unwrap(), path)
        .authorization_bearer(token);
    match name {
        Some(name) => request.json(&json!({ "name": name })).await,
        None => request.await,
    }
}

/// Everything acme can see of itself.
async fn acme_state(server: &TestServer) -> (Vec<Project>, u16) {
    let alice = sign_in_to(server, "alice", "acme").await;
    let projects = send(server, &alice, REQUESTS[0]).await.json();
    let bob = sign_in(server, "bob").await;
    let bob_can_enter = switch(server, &bob, "acme").await.status_code().as_u16();
    (projects, bob_can_enter)
}

#[test]
fn the_requests_cover_every_operation_that_needs_a_tenant() {
    let manifest =
        PermissionManifest::from_services([generate_trackerservice_permission_manifest()]);
    let required: BTreeSet<_> = manifest.services[0]
        .operations
        .iter()
        .filter(|operation| operation.tenant == TenantInfo::Required)
        .map(|operation| match &operation.wire {
            WireTarget::Rest { method, path, .. } => format!("{method} {path}"),
            other => panic!("a REST service has no {other:?}"),
        })
        .collect();
    let covered: BTreeSet<_> = REQUESTS
        .iter()
        .map(|(method, path, _)| {
            let path = path
                .replace("/1", "/{id}")
                .replace("local:bob", "{user_id}");
            format!("{method} {path}")
        })
        .collect();
    assert_eq!(covered, required);

    let exempt: Vec<_> = manifest
        .tenant_exempt_operations()
        .map(|(_, operation)| &*operation.operation_name)
        .collect();
    let expected = [
        "delete_sessions_current",
        "get_tenants",
        "post_tenants_by_name_session",
    ];
    assert_eq!(exempt, expected);
}

#[tokio::test]
async fn the_owner_of_globex_changes_and_sees_nothing_of_acme() {
    let server = server().await;
    let before = acme_state(&server).await;
    assert_eq!(before.0.len(), 2);
    assert_eq!(before.1, 201);

    let eve = sign_in_to(&server, "eve", "globex").await;
    for request in REQUESTS {
        let response = send(&server, &eve, request).await;
        let body = response.text();
        for name in ["Anvil", "Rocket skates"] {
            assert!(!body.contains(name), "{request:?}: {body}");
        }
        let expected = match request {
            // Without an ID in the request, the operation runs in globex.
            ("GET", "/api/projects", _) => 200,
            ("POST", ..) => 201,
            _ => 404,
        };
        assert_eq!(response.status_code(), expected, "{request:?}");
    }
    assert_eq!(acme_state(&server).await, before);
}

#[tokio::test]
async fn a_session_without_a_tenant_is_refused_on_every_request() {
    let server = server().await;
    let alice = sign_in(&server, "alice").await;
    for request in REQUESTS {
        let response = send(&server, &alice, request).await;
        assert_eq!(response.status_code(), 403, "{request:?}");
    }
}

#[tokio::test]
async fn a_permission_in_one_tenant_does_not_follow_into_another() {
    let server = server().await;
    let token = sign_in_to(&server, "alice", "acme").await;
    let response = switch(&server, &token, "globex").await;
    let globex = response.json::<Session>().token;

    let read = send(&server, &globex, ("GET", "/api/projects/2", None)).await;
    read.assert_status_ok();
    let write = send(&server, &globex, ("PUT", "/api/projects/2", Some("Mine"))).await;
    assert_eq!(write.status_code(), 403);

    // The switch replaced the session in acme.
    let old = send(&server, &token, REQUESTS[0]).await;
    assert_eq!(old.status_code(), 401);
}

#[tokio::test]
async fn a_tenant_cannot_be_entered_without_a_membership() {
    let server = server().await;
    let eve = sign_in(&server, "eve").await;
    let foreign = switch(&server, &eve, "acme").await;
    let unknown = switch(&server, &eve, "initech").await;
    assert_eq!(foreign.status_code(), 404);
    assert_eq!(foreign.status_code(), unknown.status_code());
    assert_eq!(foreign.text(), unknown.text());

    let tenants = server
        .get("/api/tenants")
        .authorization_bearer(&eve)
        .await
        .json::<Value>();
    assert_eq!(tenants, json!(["globex"]));
}

#[tokio::test]
async fn a_removed_member_is_out_at_once() {
    let server = server().await;
    let bob = sign_in_to(&server, "bob", "acme").await;
    send(&server, &bob, REQUESTS[2]).await.assert_status_ok();

    let alice = sign_in_to(&server, "alice", "acme").await;
    let removed = send(&server, &alice, REQUESTS[4]).await;
    removed.assert_status_ok();

    let response = send(&server, &bob, REQUESTS[2]).await;
    assert_eq!(response.status_code(), 401);
    let bob = sign_in(&server, "bob").await;
    assert_eq!(switch(&server, &bob, "acme").await.status_code(), 404);
}

#[tokio::test]
async fn signing_out_ends_this_session_and_no_other() {
    let server = server().await;
    let [here, elsewhere] = [
        sign_in_to(&server, "alice", "acme").await,
        sign_in_to(&server, "alice", "acme").await,
    ];
    let sign_out = ("DELETE", "/api/sessions/current", None);
    send(&server, &here, sign_out).await.assert_status_ok();

    let projects = async |token: &str| send(&server, token, REQUESTS[0]).await.status_code();
    assert_eq!(projects(&here).await, 401);
    assert_eq!(projects(&elsewhere).await, 200);
}
