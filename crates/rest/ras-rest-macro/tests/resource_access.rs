//! The access check of `rest_service!` runs before the handler on every route, and nothing but an
//! `Ok` from the service lets a request through.

use axum::{
    body::Body,
    http::{HeaderMap, Request, StatusCode},
};
use ras_auth_core::{AuthError, AuthFuture, AuthProvider, AuthenticatedUser, Caller};
use ras_rest_core::{AccessError, AccessResult, RestResponse, RestResult, VersionMigration};
use ras_rest_macro::rest_service;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::{
    convert::Infallible,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
};
use tower::ServiceExt;

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Edit {
    pub title: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct EditV1 {
    pub name: String,
}

/// The legacy route takes the key from the query, under other names.
pub struct EditMigration;

impl
    VersionMigration<
        BoardPutUsersByUserIdTasksByTaskIdV1Request,
        BoardPutUsersByUserIdTasksByTaskIdV2Request,
    > for EditMigration
{
    type Error = Infallible;

    fn migrate(
        old: BoardPutUsersByUserIdTasksByTaskIdV1Request,
    ) -> Result<BoardPutUsersByUserIdTasksByTaskIdV2Request, Infallible> {
        Ok(BoardPutUsersByUserIdTasksByTaskIdV2Request {
            path: BoardPutUsersByUserIdTasksByTaskIdV2Path {
                user_id: old.query.whose,
                task_id: old.path.number,
            },
            query: BoardPutUsersByUserIdTasksByTaskIdV2Query {},
            body: Edit {
                title: old.body.name,
            },
        })
    }
}

impl VersionMigration<String, String> for EditMigration {
    type Error = Infallible;

    fn migrate(response: String) -> Result<String, Infallible> {
        Ok(response)
    }
}

rest_service!({
    service_name: Board,
    base_path: "/api",
    openapi: true,
    resources: {
        /// A task on the list of one user.
        task(owner: String, id: u32): [read, write],
        note(id: u32): [read],
    },
    endpoints: [
        GET UNAUTHORIZED health() -> String,
        GET WITH_PERMISSIONS(["user"]) users/{user_id: String}/tasks/{task_id: u32}() -> String {
            access: task.read(owner: user_id, id: task_id),
        },
        PUT WITH_PERMISSIONS(["user"]) users/{user_id: String}/tasks/{task_id: u32}(Edit) -> String {
            // The order of the keys does not matter; they are matched by name.
            access: task.write(id: task_id, owner: user_id),
            version: v2,
            versions: [
                v1 {
                    path: v1/tasks/{number: u32},
                    query: [whose: String],
                    body: EditV1,
                    response: String,
                    migration: EditMigration,
                },
            ],
        },
        GET WITH_PERMISSIONS(["user"]) find ? owner: String & id: u32 () -> String {
            access: task.read(owner, id),
            headers: true,
            extensions: true,
        },
        GET OPTIONAL_AUTH notes/{id: u32}() -> String { access: note.read(id) },
        DELETE WITH_PERMISSIONS(["user"]) notes/{id: u32}() -> String { access: note.read(id) },
        POST WITH_PERMISSIONS(["user"]) moves(MoveTask) -> String { access: in_handler },
        DELETE WITH_PERMISSIONS(["admin"]) tasks/{id: u32}() -> String { access: permission_only },
    ]
});

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct MoveTask {
    pub owner: String,
    pub id: u32,
}

/// Task 1 of alice is shared with bob for reading. Task 13 cannot be checked.
pub struct TaskRow(String);

#[derive(Default)]
struct Service {
    /// Handlers that ran, with the resource they received.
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
impl BoardTrait for Service {
    type Task = TaskRow;
    type Note = &'static str;

    async fn authorize_task(
        &self,
        user: &AuthenticatedUser,
        action: BoardTaskAction,
        key: BoardTaskKey<'_>,
    ) -> AccessResult<TaskRow> {
        if *key.id == 13 {
            return Err(AccessError::internal("dsn=postgres://secret"));
        }
        if key.owner != "alice" || *key.id != 1 {
            return Err(AccessError::NotFound);
        }
        match (user.user_id.as_str(), action) {
            ("alice", _) | ("bob", BoardTaskAction::Read) => Ok(TaskRow("alice/1".to_string())),
            ("bob", BoardTaskAction::Write) => Err(AccessError::Forbidden),
            _ => Err(AccessError::NotFound),
        }
    }

    async fn authorize_note(
        &self,
        caller: &Caller,
        action: BoardNoteAction,
        key: BoardNoteKey<'_>,
    ) -> AccessResult<&'static str> {
        let BoardNoteAction::Read = action;
        match (key.id, caller) {
            (1, _) => Ok("public note"),
            (2, Caller::Authenticated(user)) if user.user_id == "alice" => Ok("private note"),
            _ => Err(AccessError::NotFound),
        }
    }

    async fn get_health(&self) -> RestResult<String> {
        self.handled("health")
    }

    async fn get_users_by_user_id_tasks_by_task_id(
        &self,
        _user: &AuthenticatedUser,
        task: TaskRow,
        user_id: String,
        task_id: u32,
    ) -> RestResult<String> {
        assert_eq!(task.0, format!("{user_id}/{task_id}"));
        self.handled(format!("read {}", task.0))
    }

    async fn put_users_by_user_id_tasks_by_task_id(
        &self,
        _user: &AuthenticatedUser,
        task: TaskRow,
        user_id: String,
        task_id: u32,
        edit: Edit,
    ) -> RestResult<String> {
        assert_eq!(task.0, format!("{user_id}/{task_id}"));
        self.handled(format!("write {} {}", task.0, edit.title))
    }

    async fn get_find(
        &self,
        _user: &AuthenticatedUser,
        _headers: HeaderMap,
        _extensions: axum::http::Extensions,
        task: TaskRow,
        _owner: String,
        _id: u32,
    ) -> RestResult<String> {
        self.handled(format!("read {}", task.0))
    }

    async fn get_notes_by_id(
        &self,
        _caller: Caller,
        note: &'static str,
        _id: u32,
    ) -> RestResult<String> {
        self.handled(note)
    }

    async fn delete_notes_by_id(
        &self,
        _user: &AuthenticatedUser,
        note: &'static str,
        _id: u32,
    ) -> RestResult<String> {
        self.handled(note)
    }

    /// The task is named in the body, so the handler asks for access itself.
    async fn post_moves(&self, user: &AuthenticatedUser, request: MoveTask) -> RestResult<String> {
        let key = BoardTaskKey {
            owner: &request.owner,
            id: &request.id,
        };
        let task = self
            .authorize_task(user, BoardTaskAction::Write, key)
            .await?;
        self.handled(format!("moved {}", task.0))
    }

    async fn delete_tasks_by_id(&self, _user: &AuthenticatedUser, id: u32) -> RestResult<String> {
        self.handled(format!("deleted {id}"))
    }
}

/// The token is the user ID. Everybody is a `user`, except `guest`, who has no permission.
struct Tokens;

impl AuthProvider for Tokens {
    fn authenticate(&self, token: String) -> AuthFuture<'_> {
        Box::pin(async move {
            let permission = match token.as_str() {
                "invalid" => return Err(AuthError::InvalidToken),
                "guest" => "none",
                "root" => "admin",
                _ => "user",
            };
            Ok(AuthenticatedUser {
                user_id: token,
                permissions: [permission.to_string()].into(),
                tenant: None,
                metadata: None,
            })
        })
    }
}

struct Outcome {
    status: StatusCode,
    text: String,
    handled: Vec<String>,
    body_read: bool,
}

/// Sends one request to a fresh service.
async fn send(caller: Option<&str>, method: &str, uri: &str, body: &'static str) -> Outcome {
    let service = Service::default();
    let handled = service.handled.clone();
    let app = BoardBuilder::new(service).auth_provider(Tokens).build();

    let read = Arc::new(AtomicBool::new(false));
    let probe = read.clone();
    let body = Body::from_stream(futures::stream::once(async move {
        probe.store(true, SeqCst);
        Ok::<_, Infallible>(body)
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
    let handled = handled.lock().unwrap().clone();
    Outcome {
        status,
        text: String::from_utf8(bytes.to_vec()).unwrap(),
        handled,
        body_read: read.load(SeqCst),
    }
}

/// What the policy above should answer, written out independently of it.
fn expected(caller: Option<&str>, owner: &str, id: u32, write: bool) -> u16 {
    match caller {
        None | Some("invalid") => 401,
        Some("guest") => 403,
        _ if id == 13 => 500,
        _ if (owner, id) != ("alice", 1) => 404,
        Some("alice") => 200,
        Some("bob") if write => 403,
        Some("bob") => 200,
        Some(_) => 404,
    }
}

#[tokio::test]
async fn only_a_grant_reaches_the_handler_on_every_route() {
    let callers = [
        None,
        Some("invalid"),
        Some("guest"),
        Some("alice"),
        Some("bob"),
        Some("eve"),
    ];
    let mut grants = 0;
    for caller in callers {
        for owner in ["alice", "bob", "eve"] {
            for id in [1, 2, 13] {
                let routes = [
                    ("GET", format!("/api/users/{owner}/tasks/{id}"), "", false),
                    // axum answers HEAD through the GET route.
                    ("HEAD", format!("/api/users/{owner}/tasks/{id}"), "", false),
                    ("GET", format!("/api/find?owner={owner}&id={id}"), "", false),
                    (
                        "PUT",
                        format!("/api/users/{owner}/tasks/{id}"),
                        r#"{"title":"t"}"#,
                        true,
                    ),
                    (
                        "PUT",
                        format!("/api/v1/tasks/{id}?whose={owner}"),
                        r#"{"name":"t"}"#,
                        true,
                    ),
                ];
                for (method, uri, body, write) in routes {
                    let context = format!("{caller:?} {method} {uri}");
                    let outcome = send(caller, method, &uri, body).await;
                    let status = expected(caller, owner, id, write);
                    assert_eq!(outcome.status.as_u16(), status, "{context}");
                    let granted = status == 200;
                    assert_eq!(outcome.handled.len(), usize::from(granted), "{context}");
                    grants += usize::from(granted);
                    // The legacy route migrates the body to learn the key, but it reads it for
                    // nobody who fails authentication or the permission check.
                    let rejected_early = matches!(status, 401) || caller == Some("guest");
                    if rejected_early || (!granted && !uri.contains("/v1/")) {
                        assert!(!outcome.body_read, "{context} read the body");
                    }
                }
            }
        }
    }
    // alice on five routes, bob on the three that read.
    assert_eq!(grants, 8);
}

#[tokio::test]
async fn a_hidden_resource_answers_like_a_missing_one() {
    let hidden = send(Some("eve"), "GET", "/api/users/alice/tasks/1", "").await;
    let missing = send(Some("eve"), "GET", "/api/users/alice/tasks/2", "").await;
    assert_eq!(hidden.status, missing.status);
    assert_eq!(hidden.text, missing.text);
    assert_eq!(hidden.text, r#"{"error":"Not found"}"#);
}

#[tokio::test]
async fn a_check_that_fails_denies_without_detail() {
    let outcome = send(Some("alice"), "GET", "/api/users/alice/tasks/13", "").await;
    assert_eq!(outcome.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(outcome.text, r#"{"error":"Internal server error"}"#);
}

#[tokio::test]
async fn an_optional_caller_reaches_the_policy_as_a_caller() {
    let cases = [
        (None, 1, 200),
        (Some("invalid"), 1, 200),
        (Some("alice"), 1, 200),
        (None, 2, 404),
        // A bad credential is an anonymous caller, not the user it claims to be.
        (Some("invalid"), 2, 404),
        (Some("eve"), 2, 404),
        (Some("alice"), 2, 200),
    ];
    for (caller, id, status) in cases {
        let outcome = send(caller, "GET", &format!("/api/notes/{id}"), "").await;
        assert_eq!(outcome.status.as_u16(), status, "{caller:?} note {id}");
        assert_eq!(outcome.handled.len(), usize::from(status == 200));
    }
    // The WITH_PERMISSIONS endpoint on the same resource passes its user as a `Caller` as well.
    for (caller, status) in [(None, 401), (Some("eve"), 404), (Some("alice"), 200)] {
        let outcome = send(caller, "DELETE", "/api/notes/2", "").await;
        assert_eq!(outcome.status.as_u16(), status, "{caller:?}");
    }
}

#[tokio::test]
async fn a_handler_can_ask_for_access_itself() {
    let body = r#"{"owner":"alice","id":1}"#;
    for (caller, status) in [("alice", 200), ("bob", 403), ("eve", 404)] {
        let outcome = send(Some(caller), "POST", "/api/moves", body).await;
        assert_eq!(outcome.status.as_u16(), status, "{caller}");
        assert_eq!(outcome.handled.len(), usize::from(status == 200));
    }
}

#[tokio::test]
async fn permission_only_still_checks_the_permission() {
    let denied = send(Some("alice"), "DELETE", "/api/tasks/1", "").await;
    assert_eq!(denied.status, StatusCode::FORBIDDEN);
    assert!(denied.handled.is_empty());
    let granted = send(Some("root"), "DELETE", "/api/tasks/1", "").await;
    assert_eq!(granted.handled, ["deleted 1"]);
    assert_eq!(send(None, "GET", "/api/health", "").await.status, 200);
}

/// A forged request from the owner's browser stops at the CSRF check, before the resource is asked
/// about: task 13 would answer 500.
#[tokio::test]
async fn a_cookie_without_a_csrf_token_never_reaches_the_check() {
    use ras_auth_core::AuthCookieConfig;
    let cookie = AuthCookieConfig::default();
    let name = cookie.name.clone();
    let service = Service::default();
    let handled = service.handled.clone();
    let app = BoardBuilder::new(service)
        .auth_provider(Tokens)
        .auth_cookie(cookie)
        .build();
    for id in [1, 13] {
        let request = Request::put(format!("/api/users/alice/tasks/{id}"))
            .header("cookie", format!("{name}=alice"))
            .header("content-type", "application/json")
            .body(Body::from(r#"{"title":"t"}"#))
            .unwrap();
        let status = app.clone().oneshot(request).await.unwrap().status();
        assert_eq!(status, StatusCode::FORBIDDEN, "task {id}");
    }
    assert!(handled.lock().unwrap().is_empty());
}

#[tokio::test]
async fn the_duration_tracker_records_a_denial_as_a_failure() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    let app = BoardBuilder::new(Service::default())
        .auth_provider(Tokens)
        .with_method_duration_tracker(move |method, _path, user, _elapsed, success| {
            let user = user.map(|user| user.user_id.clone());
            sink.lock()
                .unwrap()
                .push((method.to_string(), user, success));
            async {}
        })
        .build();
    let request = Request::get("/api/users/alice/tasks/1")
        .header("authorization", "Bearer eve")
        .body(Body::empty())
        .unwrap();
    assert_eq!(app.oneshot(request).await.unwrap().status(), 404);
    assert_eq!(
        *seen.lock().unwrap(),
        [("GET".to_string(), Some("eve".to_string()), false)]
    );
}

/// A reviewed list of the operations the server does not check, as a service can keep in CI.
#[cfg(feature = "permissions")]
#[test]
fn the_manifest_lists_the_operations_without_a_check() {
    use ras_permission_manifest::{AccessInfo, PermissionManifest};
    let manifest = PermissionManifest::from_services([generate_board_permission_manifest()]);
    let unchecked: Vec<_> = manifest
        .unchecked_operations()
        .map(|(_, operation)| (operation.operation_name.as_str(), &operation.access))
        .collect();
    assert_eq!(
        unchecked,
        [
            ("delete_tasks_by_id", &AccessInfo::PermissionOnly),
            ("post_moves", &AccessInfo::InHandler)
        ]
    );

    let checked: Vec<_> = manifest.services[0]
        .operations
        .iter()
        .filter(|operation| {
            operation.access
                == AccessInfo::Checked {
                    resource: "task".to_string(),
                    action: "write".to_string(),
                }
        })
        .collect();
    assert_eq!(checked.len(), 2);
}

#[test]
fn the_openapi_document_names_the_checks_and_their_404() {
    let paths = generate_board_openapi()["paths"].clone();
    let check = serde_json::json!({ "resource": "task", "action": "write" });
    for path in ["/users/{user_id}/tasks/{task_id}", "/v1/tasks/{number}"] {
        assert_eq!(paths[path]["put"]["x-resource-access"], check, "{path}");
        assert!(paths[path]["put"]["responses"]["404"].is_object(), "{path}");
    }
    // An operation without a check is not pointed out in a published document.
    for (path, method) in [
        ("/moves", "post"),
        ("/tasks/{id}", "delete"),
        ("/health", "get"),
    ] {
        let operation = &paths[path][method];
        assert!(operation.is_object(), "{path}");
        assert!(operation["x-resource-access"].is_null(), "{path}");
        assert!(operation["responses"]["404"].is_null(), "{path}");
    }
}
