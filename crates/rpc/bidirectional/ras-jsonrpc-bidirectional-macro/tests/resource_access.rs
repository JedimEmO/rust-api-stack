//! The access check of `jsonrpc_bidirectional_service!` runs before the handler, and nothing but
//! an `Ok` from the service lets a call through.

use async_trait::async_trait;
use ras_auth_core::{AccessError, AccessResult, AuthenticatedUser, Caller};
use ras_jsonrpc_bidirectional_macro::jsonrpc_bidirectional_service;
use ras_jsonrpc_bidirectional_server::{
    DefaultConnectionManager, ServerResult,
    connection::{ChannelMessageSender, ConnectionContext},
    handler::{WebSocketHandler, WebSocketIo, WebSocketIoMessage},
};
use ras_jsonrpc_bidirectional_types::{BidirectionalMessage, ConnectionId, ConnectionManager};
use ras_jsonrpc_types::{JsonRpcError, JsonRpcRequest};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};
use tokio::sync::mpsc;

type HandlerResult = Result<String, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskRef {
    pub owner: String,
    pub id: u32,
}

jsonrpc_bidirectional_service!({
    service_name: Board,
    resources: {
        /// A task on the list of one user.
        task(owner: String, id: u32): [read, write],
        note(id: u32): [read],
    },
    client_to_server: [
        UNAUTHORIZED health(()) -> String,
        WITH_PERMISSIONS(["user"]) get_task(TaskRef) -> String { access: task.read(id, owner) },
        WITH_PERMISSIONS(["user"]) edit_task(TaskRef) -> String { access: task.write(owner, id) },
        WITH_PERMISSIONS(["user"]) move_task(TaskRef) -> String { access: in_handler },
        OPTIONAL_AUTH get_note(u32) -> String { access: note.read(id: self) },
    ],
    server_to_client: [],
    server_to_client_calls: []
});

pub struct TaskRow(String);

/// Task 1 of alice is shared with bob for reading. Task 13 cannot be checked.
#[derive(Default)]
struct Service {
    handled: Arc<Mutex<Vec<String>>>,
}

impl Service {
    fn handled(&self, what: impl Into<String>) -> HandlerResult {
        let what = what.into();
        self.handled.lock().unwrap().push(what.clone());
        Ok(what)
    }
}

#[async_trait]
impl BoardService for Service {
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

    async fn health(&self, _: ConnectionId, _: &dyn ConnectionManager, _: ()) -> HandlerResult {
        self.handled("health")
    }

    async fn get_task(
        &self,
        _client: ConnectionId,
        _connections: &dyn ConnectionManager,
        _user: &AuthenticatedUser,
        task: TaskRow,
        _request: TaskRef,
    ) -> HandlerResult {
        self.handled(format!("read {}", task.0))
    }

    async fn edit_task(
        &self,
        _client: ConnectionId,
        _connections: &dyn ConnectionManager,
        _user: &AuthenticatedUser,
        task: TaskRow,
        _request: TaskRef,
    ) -> HandlerResult {
        self.handled(format!("write {}", task.0))
    }

    async fn move_task(
        &self,
        _client: ConnectionId,
        _connections: &dyn ConnectionManager,
        user: &AuthenticatedUser,
        request: TaskRef,
    ) -> HandlerResult {
        let key = BoardTaskKey {
            owner: &request.owner,
            id: &request.id,
        };
        let task = self
            .authorize_task(user, BoardTaskAction::Write, key)
            .await?;
        self.handled(format!("moved {}", task.0))
    }

    async fn get_note(
        &self,
        _client: ConnectionId,
        _connections: &dyn ConnectionManager,
        _caller: Caller,
        note: &'static str,
        _id: u32,
    ) -> HandlerResult {
        self.handled(note)
    }
}

struct InMemorySocket {
    incoming: VecDeque<WebSocketIoMessage>,
    outgoing: Vec<WebSocketIoMessage>,
}

#[async_trait]
impl WebSocketIo for InMemorySocket {
    async fn send(&mut self, message: WebSocketIoMessage) -> ServerResult<()> {
        self.outgoing.push(message);
        Ok(())
    }

    async fn recv(&mut self) -> Option<ServerResult<WebSocketIoMessage>> {
        self.incoming.pop_front().map(Ok)
    }
}

struct Outcome {
    /// The error of the response; `None` for a success, and for a notification.
    error: Option<JsonRpcError>,
    responses: usize,
    handled: Vec<String>,
}

/// Runs one message of a connection through the server's message loop. `guest` holds no
/// permission.
async fn send(caller: Option<&str>, method: &str, params: Value, id: Option<Value>) -> Outcome {
    let service = Service::default();
    let handled = service.handled.clone();
    let connections = Arc::new(DefaultConnectionManager::new());
    let handler = Arc::new(BoardHandler::new(Arc::new(service), connections));

    let connection_id = ConnectionId::new();
    let (message_tx, message_rx) = mpsc::channel(8);
    let sender = ChannelMessageSender::new(connection_id, message_tx);
    let context = Arc::new(ConnectionContext::new(connection_id, sender));
    if let Some(caller) = caller {
        let permission = if caller == "guest" { "none" } else { "user" };
        let user = AuthenticatedUser {
            user_id: caller.to_string(),
            permissions: [permission.to_string()].into(),
            tenant: None,
            metadata: None,
        };
        context.set_user(user).await;
    }

    let request = JsonRpcRequest::new(method.to_string(), Some(params), id);
    let text = serde_json::to_string(&BidirectionalMessage::Request(request)).unwrap();
    let mut socket = InMemorySocket {
        incoming: VecDeque::from([WebSocketIoMessage::Text(text)]),
        outgoing: Vec::new(),
    };
    WebSocketHandler::new(handler, context, message_rx, 4096)
        .run_with_io(&mut socket)
        .await
        .unwrap();

    let responses: Vec<_> = socket
        .outgoing
        .iter()
        .filter_map(|message| match message {
            WebSocketIoMessage::Text(text) => serde_json::from_str(text).ok(),
            _ => None,
        })
        .filter_map(|message| match message {
            BidirectionalMessage::Response(response) => Some(response),
            _ => None,
        })
        .collect();
    let handled = handled.lock().unwrap().clone();
    Outcome {
        error: responses
            .first()
            .and_then(|response| response.error.clone()),
        responses: responses.len(),
        handled,
    }
}

async fn call(caller: Option<&str>, method: &str, params: Value) -> Outcome {
    let outcome = send(caller, method, params, Some(json!(1))).await;
    assert_eq!(outcome.responses, 1);
    outcome
}

/// The code the policy above should answer with, written out independently of it.
/// `None` is a grant.
fn expected(caller: Option<&str>, owner: &str, id: u32, write: bool) -> Option<i32> {
    match caller {
        None => Some(-32001),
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
    let mut grants = 0;
    for caller in [None, Some("guest"), Some("alice"), Some("bob"), Some("eve")] {
        for owner in ["alice", "bob", "eve"] {
            for id in [1, 2, 13] {
                for (method, write) in [
                    ("get_task", false),
                    ("edit_task", true),
                    ("move_task", true),
                ] {
                    let context = format!("{caller:?} {method} {owner}/{id}");
                    let params = json!({ "owner": owner, "id": id });
                    let outcome = call(caller, method, params.clone()).await;
                    let code = expected(caller, owner, id, write);
                    assert_eq!(outcome.error.map(|error| error.code), code, "{context}");
                    let granted = code.is_none();
                    assert_eq!(outcome.handled.len(), usize::from(granted), "{context}");
                    grants += usize::from(granted);

                    // A notification has no answer, but it must not get further than a call.
                    let outcome = send(caller, method, params, None).await;
                    assert_eq!(outcome.responses, 0, "{context}");
                    assert_eq!(outcome.handled.len(), usize::from(granted), "{context}");
                }
            }
        }
    }
    // alice on three methods, bob on the one that reads.
    assert_eq!(grants, 4);
}

#[tokio::test]
async fn denials_do_not_say_why() {
    let task = |id: u32| json!({ "owner": "alice", "id": id });
    let hidden = call(Some("eve"), "get_task", task(1)).await;
    let missing = call(Some("eve"), "get_task", task(2)).await;
    assert_eq!(hidden.error, missing.error);
    assert_eq!(hidden.error, Some(JsonRpcError::resource_not_found()));

    for method in ["get_task", "move_task"] {
        let failed = call(Some("alice"), method, task(13)).await;
        assert!(!format!("{:?}", failed.error).contains("secret"));
    }
}

#[tokio::test]
async fn an_optional_caller_reaches_the_policy_as_a_caller() {
    let cases = [
        (None, 1, true),
        (None, 2, false),
        (Some("eve"), 2, false),
        (Some("alice"), 2, true),
    ];
    for (caller, id, granted) in cases {
        let outcome = call(caller, "get_note", json!(id)).await;
        assert_eq!(outcome.error.is_none(), granted, "{caller:?} note {id}");
        assert_eq!(outcome.handled.len(), usize::from(granted));
    }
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
    assert_eq!(unchecked, [("move_task", &AccessInfo::InHandler)]);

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
    assert_eq!(checked.len(), 1);
}
