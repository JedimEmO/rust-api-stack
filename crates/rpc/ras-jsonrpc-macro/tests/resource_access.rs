//! The access check of `jsonrpc_service!` runs before the handler for every method, and nothing
//! but an `Ok` from the service lets a call through.

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use ras_jsonrpc_core::{
    AccessError, AccessResult, AuthError, AuthFuture, AuthProvider, AuthenticatedUser, Caller,
    VersionMigration,
};
use ras_jsonrpc_macro::jsonrpc_service;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    convert::Infallible,
    sync::{Arc, Mutex},
};
use tower::ServiceExt;

type HandlerResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskRef {
    pub owner: String,
    pub id: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Edit {
    pub task: TaskRef,
    pub title: String,
}

/// The legacy request names the key differently.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct EditV1 {
    pub whose: String,
    pub number: u32,
}

pub struct EditMigration;

impl VersionMigration<EditV1, Edit> for EditMigration {
    type Error = Infallible;

    fn migrate(old: EditV1) -> Result<Edit, Infallible> {
        Ok(Edit {
            task: TaskRef {
                owner: old.whose,
                id: old.number,
            },
            title: "old".to_string(),
        })
    }
}

impl VersionMigration<String, String> for EditMigration {
    type Error = Infallible;

    fn migrate(response: String) -> Result<String, Infallible> {
        Ok(response)
    }
}

jsonrpc_service!({
    service_name: Board,
    openrpc: true,
    resources: {
        /// A task on the list of one user.
        task(owner: String, id: u32): [read, write],
        note(id: u32): [read],
    },
    methods: [
        UNAUTHORIZED health(()) -> String,
        WITH_PERMISSIONS(["user"]) get_task(TaskRef) -> String {
            access: task.read(id, owner),
        },
        WITH_PERMISSIONS(["user"]) edit_task(Edit) -> String {
            access: task.write(owner: task.owner, id: task.id),
            version: v2,
            wire: "edit_task.v2",
            versions: [
                v1 {
                    wire: "edit_task.v1",
                    request: EditV1,
                    response: String,
                    migration: EditMigration,
                },
            ],
        },
        OPTIONAL_AUTH get_note(u32) -> String { access: note.read(id: self) },
        WITH_PERMISSIONS(["user"]) move_task(TaskRef) -> String { access: in_handler },
        WITH_PERMISSIONS(["admin"]) purge(()) -> String { access: permission_only },
    ]
});

pub struct TaskRow(String);

/// Task 1 of alice is shared with bob for reading. Task 13 cannot be checked.
#[derive(Clone, Default)]
struct Service {
    handled: Arc<Mutex<Vec<String>>>,
}

impl Service {
    fn handled(&self, what: impl Into<String>) -> HandlerResult<String> {
        let what = what.into();
        self.handled.lock().unwrap().push(what.clone());
        Ok(what)
    }
}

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

    async fn health(&self, _: ()) -> HandlerResult<String> {
        self.handled("health")
    }

    async fn get_task(
        &self,
        _user: &AuthenticatedUser,
        task: TaskRow,
        _request: TaskRef,
    ) -> HandlerResult<String> {
        self.handled(format!("read {}", task.0))
    }

    async fn edit_task(
        &self,
        _user: &AuthenticatedUser,
        task: TaskRow,
        _request: Edit,
    ) -> HandlerResult<String> {
        self.handled(format!("write {}", task.0))
    }

    async fn get_note(
        &self,
        _caller: Caller,
        note: &'static str,
        _id: u32,
    ) -> HandlerResult<String> {
        self.handled(note)
    }

    async fn move_task(&self, user: &AuthenticatedUser, request: TaskRef) -> HandlerResult<String> {
        let key = BoardTaskKey {
            owner: &request.owner,
            id: &request.id,
        };
        let task = self
            .authorize_task(user, BoardTaskAction::Write, key)
            .await?;
        self.handled(format!("moved {}", task.0))
    }

    async fn purge(&self, _user: &AuthenticatedUser, _: ()) -> HandlerResult<String> {
        self.handled("purged")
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
}

impl Outcome {
    fn error(&self) -> Value {
        serde_json::from_str::<Value>(&self.text).unwrap()["error"].clone()
    }
}

/// Sends one message to a fresh service.
async fn send(caller: Option<&str>, message: Value) -> Outcome {
    let service = Service::default();
    let handled = service.handled.clone();
    let app = BoardBuilder::new(service)
        .base_url("/rpc")
        .auth_provider(Tokens)
        .build()
        .expect("router builds");
    let mut request = Request::post("/rpc").header("content-type", "application/json");
    if let Some(caller) = caller {
        request = request.header("authorization", format!("Bearer {caller}"));
    }
    let request = request.body(Body::from(message.to_string())).unwrap();
    let response = app.oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let handled = handled.lock().unwrap().clone();
    Outcome {
        status,
        text: String::from_utf8(bytes.to_vec()).unwrap(),
        handled,
    }
}

async fn call(caller: Option<&str>, method: &str, params: Value) -> Outcome {
    let message = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
    send(caller, message).await
}

/// The code the policy above should answer with, written out independently of it.
/// `None` is a grant.
fn expected(caller: Option<&str>, owner: &str, id: u32, write: bool) -> Option<i64> {
    match caller {
        None | Some("invalid") => Some(-32001),
        Some("guest") => Some(-32002),
        _ if id == 13 => Some(-32603),
        _ if (owner, id) != ("alice", 1) => Some(-32005),
        Some("alice") => None,
        Some("bob") => write.then_some(-32002),
        Some(_) => Some(-32005),
    }
}

#[tokio::test]
async fn only_a_grant_reaches_the_handler_on_every_method() {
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
                let task = json!({ "owner": owner, "id": id });
                let calls = [
                    ("get_task", task.clone(), false),
                    ("edit_task.v2", json!({ "task": task, "title": "t" }), true),
                    (
                        "edit_task.v1",
                        json!({ "whose": owner, "number": id }),
                        true,
                    ),
                    ("move_task", task.clone(), true),
                ];
                for (method, params, write) in calls {
                    let context = format!("{caller:?} {method} {params}");
                    let outcome = call(caller, method, params.clone()).await;
                    let code = expected(caller, owner, id, write);
                    assert_eq!(outcome.error()["code"].as_i64(), code, "{context}");
                    let granted = code.is_none();
                    assert_eq!(outcome.handled.len(), usize::from(granted), "{context}");
                    grants += usize::from(granted);

                    // A notification has no answer, but it must not get further than a call.
                    let notification =
                        json!({ "jsonrpc": "2.0", "method": method, "params": params });
                    let outcome = send(caller, notification).await;
                    assert_eq!(outcome.handled.len(), usize::from(granted), "{context}");
                }
            }
        }
    }
    // alice on four methods, bob on the one that reads.
    assert_eq!(grants, 5);
}

#[tokio::test]
async fn a_hidden_resource_answers_like_a_missing_one() {
    let hidden = call(
        Some("eve"),
        "get_task",
        json!({ "owner": "alice", "id": 1 }),
    )
    .await;
    let missing = call(
        Some("eve"),
        "get_task",
        json!({ "owner": "alice", "id": 2 }),
    )
    .await;
    assert_eq!(hidden.status, missing.status);
    assert_eq!(hidden.text, missing.text);
    assert_eq!(
        hidden.error(),
        json!({ "code": -32005, "message": "Resource not found" })
    );
}

#[tokio::test]
async fn a_forbidden_action_answers_with_403_and_no_detail() {
    let task = json!({ "owner": "alice", "id": 1 });
    let params = json!({ "task": task, "title": "t" });
    let outcome = call(Some("bob"), "edit_task.v2", params).await;
    assert_eq!(outcome.status, StatusCode::FORBIDDEN);
    assert_eq!(
        outcome.error(),
        json!({ "code": -32002, "message": "Insufficient permissions" })
    );
}

#[tokio::test]
async fn a_check_that_fails_denies_without_detail() {
    for method in ["get_task", "move_task"] {
        let outcome = call(Some("alice"), method, json!({ "owner": "alice", "id": 13 })).await;
        assert_eq!(outcome.error()["code"], -32603);
        assert!(!outcome.text.contains("secret"), "{}", outcome.text);
    }
}

#[tokio::test]
async fn an_optional_caller_reaches_the_policy_as_a_caller() {
    let cases = [
        (None, 1, true),
        (Some("invalid"), 1, true),
        (None, 2, false),
        // A bad credential is an anonymous caller, not the user it claims to be.
        (Some("invalid"), 2, false),
        (Some("eve"), 2, false),
        (Some("alice"), 2, true),
    ];
    for (caller, id, granted) in cases {
        let outcome = call(caller, "get_note", json!(id)).await;
        assert_eq!(outcome.error().is_null(), granted, "{caller:?} note {id}");
        assert_eq!(outcome.handled.len(), usize::from(granted));
    }
}

#[tokio::test]
async fn permission_only_still_checks_the_permission() {
    let denied = call(Some("alice"), "purge", json!(null)).await;
    assert_eq!(denied.error()["code"], -32002);
    assert!(denied.handled.is_empty());
    let granted = call(Some("root"), "purge", json!(null)).await;
    assert_eq!(granted.handled, ["purged"]);
    assert_eq!(call(None, "health", json!(null)).await.handled, ["health"]);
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
            ("move_task", &AccessInfo::InHandler),
            ("purge", &AccessInfo::PermissionOnly)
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
fn the_openrpc_document_names_the_checks_and_their_errors() {
    let document = generate_board_openrpc();
    let method = |name: &str| {
        let methods = document["methods"].as_array().unwrap();
        methods
            .iter()
            .find(|method| method["name"] == name)
            .unwrap()
            .clone()
    };
    let not_found = json!({ "code": -32005, "message": "Resource not found" });
    let forbidden = json!({ "$ref": "#/components/errors/InsufficientPermissions" });
    assert!(document["components"]["errors"]["InsufficientPermissions"].is_object());

    for name in ["edit_task.v2", "edit_task.v1", "get_note"] {
        let method = method(name);
        assert!(method["x-resource-access"].is_object(), "{name}");
        let errors = method["errors"].as_array().unwrap();
        assert!(errors.contains(&not_found), "{name}");
        let listed = errors.iter().filter(|error| **error == forbidden).count();
        assert_eq!(listed, 1, "{name}");
    }
    for name in ["move_task", "purge", "health"] {
        let method = method(name);
        assert!(method["x-resource-access"].is_null(), "{name}");
        assert!(
            !method["errors"].as_array().unwrap().contains(&not_found),
            "{name}"
        );
    }
}
