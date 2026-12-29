//! `tenancy: required` keeps every call, topic and message of `jsonrpc_bidirectional_service!`
//! inside the tenant of the connection. All tests run over a real socket, with the connections of
//! two tenants on one server.

use async_trait::async_trait;
use axum::{Router, routing::get};
use futures::{SinkExt, StreamExt};
use ras_auth_core::{
    AccessError, AccessResult, AuthError, AuthFuture, AuthProvider, AuthenticatedUser, Caller,
    TenantId, TenantOwned,
};
use ras_jsonrpc_bidirectional_macro::jsonrpc_bidirectional_service;
use ras_jsonrpc_bidirectional_server::{
    DefaultConnectionManager,
    service::{BuiltWebSocketService, websocket_handler},
};
use ras_jsonrpc_bidirectional_types::{
    BidirectionalMessage, BroadcastMessage, ConnectionId, ConnectionManager, ServerNotification,
    TenantConnectionManager,
};
use ras_jsonrpc_types::{JsonRpcRequest, JsonRpcResponse};
use serde_json::{Value, json};
use std::{
    borrow::Cow,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::net::TcpStream;
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream,
    tungstenite::{Message, client::IntoClientRequest},
};

type HandlerResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

jsonrpc_bidirectional_service!({
    service_name: Space,
    tenancy: required,
    resources: {
        project(id: u32): [read],
    },
    client_to_server: [
        UNAUTHORIZED health(()) -> String,
        WITH_PERMISSIONS(["member"]) get_project(u32) -> String { access: project.read(id: self) },
        // Broadcasts to the topic, and says how many connections it reached.
        WITH_PERMISSIONS(["member"]) say(String) -> usize { access: in_handler },
        // Sends to every connection the handler can find.
        WITH_PERMISSIONS([]) poke(String) -> bool { access: in_handler },
        WITH_PERMISSIONS([]) count(()) -> usize { access: in_handler },
        OPTIONAL_AUTH banner(()) -> String { access: in_handler, tenant: none },
        WITH_PERMISSIONS(["member"]) clear_caches(()) -> String {
            access: permission_only,
            tenant: none,
        },
        WITH_PERMISSIONS([]) count_outside(()) -> usize { access: in_handler, tenant: none },
    ],
    server_to_client: [],
    server_to_client_calls: []
});

// The same kinds of methods in a service that knows nothing of tenants.
jsonrpc_bidirectional_service!({
    service_name: Plain,
    client_to_server: [
        WITH_PERMISSIONS(["member"]) report(()) -> String,
        WITH_PERMISSIONS([]) whoami(()) -> String,
    ],
    server_to_client: [],
    server_to_client_calls: []
});

/// Project 1 is acme's, 2 is globex's, and 3 has no tenant filled in. The query below never
/// filters on the tenant, so only the server keeps them apart.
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

fn broadcast(topic: &str, params: Value) -> BidirectionalMessage {
    BidirectionalMessage::Broadcast(BroadcastMessage {
        topic: topic.to_string(),
        method: "said".to_string(),
        params,
        metadata: None,
    })
}

/// What the connection callbacks saw: the callback, and how many connections were in reach.
type Seen = Arc<Mutex<Vec<(&'static str, usize)>>>;

#[derive(Default)]
struct Service {
    seen: Seen,
}

#[async_trait]
impl SpaceService for Service {
    type Project = Project;

    async fn authorize_project(
        &self,
        _user: &AuthenticatedUser,
        _tenant: &TenantId,
        _action: SpaceProjectAction,
        key: SpaceProjectKey<'_>,
    ) -> AccessResult<Project> {
        PROJECTS
            .into_iter()
            .find(|project| project.id == *key.id)
            .ok_or(AccessError::NotFound)
    }

    /// Everyone with a tenant may follow `room`.
    async fn authorize_subscribe(
        &self,
        _client: ConnectionId,
        _connections: &dyn ConnectionManager,
        user: &AuthenticatedUser,
        tenant: &TenantId,
        topic: &str,
    ) -> HandlerResult<bool> {
        assert_eq!(user.tenant.as_ref(), Some(tenant));
        Ok(topic == "room")
    }

    async fn on_client_authenticated(
        &self,
        client: ConnectionId,
        connections: &dyn ConnectionManager,
        _user: &AuthenticatedUser,
    ) -> HandlerResult<()> {
        assert!(connections.connection_exists(client).await?);
        let count = connections.active_connection_count().await?;
        self.seen.lock().unwrap().push(("authenticated", count));
        Ok(())
    }

    async fn on_client_disconnected(
        &self,
        _client: ConnectionId,
        connections: &dyn ConnectionManager,
    ) -> HandlerResult<()> {
        let count = connections.active_connection_count().await?;
        self.seen.lock().unwrap().push(("disconnected", count));
        Ok(())
    }

    async fn health(
        &self,
        _: ConnectionId,
        connections: &dyn ConnectionManager,
        _: (),
    ) -> HandlerResult<String> {
        Ok(format!("{}", connections.active_connection_count().await?))
    }

    async fn get_project(
        &self,
        _: ConnectionId,
        _: &dyn ConnectionManager,
        _: &AuthenticatedUser,
        tenant: &TenantId,
        project: Project,
        _: u32,
    ) -> HandlerResult<String> {
        Ok(format!("{}/{} in {tenant}", project.tenant, project.id))
    }

    async fn say(
        &self,
        _: ConnectionId,
        connections: &dyn ConnectionManager,
        _: &AuthenticatedUser,
        tenant: &TenantId,
        topic: String,
    ) -> HandlerResult<usize> {
        let message = broadcast(&topic, json!(tenant.as_str()));
        Ok(connections.broadcast_to_topic(&topic, message).await?)
    }

    async fn poke(
        &self,
        _: ConnectionId,
        connections: &dyn ConnectionManager,
        _: &AuthenticatedUser,
        _: &TenantId,
        target: String,
    ) -> HandlerResult<bool> {
        let target = ConnectionId::from_uuid(target.parse()?);
        let poke = BidirectionalMessage::ServerNotification(ServerNotification {
            method: "poked".to_string(),
            params: Value::Null,
            metadata: None,
        });
        Ok(connections.send_to_connection(target, poke).await.is_ok())
    }

    async fn count(
        &self,
        _: ConnectionId,
        connections: &dyn ConnectionManager,
        _: &AuthenticatedUser,
        _: &TenantId,
        _: (),
    ) -> HandlerResult<usize> {
        Ok(connections.active_connection_count().await?)
    }

    async fn banner(
        &self,
        _: ConnectionId,
        _: &dyn ConnectionManager,
        _: Caller,
        _: (),
    ) -> HandlerResult<String> {
        Ok("banner".to_string())
    }

    async fn clear_caches(
        &self,
        _: ConnectionId,
        _: &dyn ConnectionManager,
        _: &AuthenticatedUser,
        _: (),
    ) -> HandlerResult<String> {
        Ok("cleared".to_string())
    }

    async fn count_outside(
        &self,
        _: ConnectionId,
        connections: &dyn ConnectionManager,
        _: &AuthenticatedUser,
        _: (),
    ) -> HandlerResult<usize> {
        Ok(connections.active_connection_count().await?)
    }
}

#[async_trait]
impl PlainService for Service {
    async fn report(
        &self,
        _: ConnectionId,
        _: &dyn ConnectionManager,
        _: &AuthenticatedUser,
        _: (),
    ) -> HandlerResult<String> {
        Ok("report".to_string())
    }

    async fn whoami(
        &self,
        _: ConnectionId,
        _: &dyn ConnectionManager,
        _: &AuthenticatedUser,
        _: (),
    ) -> HandlerResult<String> {
        Ok("whoami".to_string())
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

struct Server {
    url: String,
    connections: Arc<DefaultConnectionManager>,
    seen: Seen,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Server {
    async fn start() -> Self {
        let service = Service::default();
        let seen = service.seen.clone();
        let connections = Arc::new(DefaultConnectionManager::new());
        let space = SpaceBuilder::new(service, Tokens)
            .require_auth(false)
            .build_with_manager(connections.clone());
        let plain = PlainBuilder::new(Service::default(), Tokens).build();
        type Built<H> = BuiltWebSocketService<H, Tokens, DefaultConnectionManager>;
        type Space = Built<SpaceHandler<Service, DefaultConnectionManager>>;
        type Plain = Built<PlainHandler<Service, DefaultConnectionManager>>;
        let app = Router::new()
            .route("/space", get(websocket_handler::<Space>).with_state(space))
            .route("/plain", get(websocket_handler::<Plain>).with_state(plain));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            url,
            connections,
            seen,
            task,
        }
    }

    async fn connect(&self, path: &str, caller: Option<&str>) -> Client {
        let mut request = format!("{}{path}", self.url).into_client_request().unwrap();
        if let Some(caller) = caller {
            let bearer = format!("Bearer {caller}").parse().unwrap();
            request.headers_mut().insert("authorization", bearer);
        }
        let (socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
        let mut client = Client {
            socket,
            id: String::new(),
            pushed: Vec::new(),
        };
        let BidirectionalMessage::ConnectionEstablished { connection_id } = client.next().await
        else {
            panic!("the first message greets the client")
        };
        client.id = connection_id.to_string();
        client
    }
}

struct Client {
    socket: WebSocketStream<MaybeTlsStream<TcpStream>>,
    id: String,
    /// Messages that arrived while waiting for a response.
    pushed: Vec<BidirectionalMessage>,
}

impl Client {
    async fn next(&mut self) -> BidirectionalMessage {
        let next = async {
            loop {
                if let Message::Text(text) = self.socket.next().await.unwrap().unwrap() {
                    return serde_json::from_str(&text).unwrap();
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(5), next)
            .await
            .expect("a message arrives")
    }

    async fn send(&mut self, message: &BidirectionalMessage) {
        let text = serde_json::to_string(message).unwrap();
        self.socket.send(Message::Text(text.into())).await.unwrap();
    }

    async fn call(&mut self, method: &str, params: Value) -> JsonRpcResponse {
        let request = JsonRpcRequest::new(method.to_string(), Some(params), Some(json!(1)));
        self.send(&BidirectionalMessage::Request(request)).await;
        loop {
            match self.next().await {
                BidirectionalMessage::Response(response) => return response,
                other => self.pushed.push(other),
            }
        }
    }

    /// `Ok` with the result, or the error code.
    async fn try_call(&mut self, method: &str, params: Value) -> Result<Value, i32> {
        let response = self.call(method, params).await;
        match response.error {
            Some(error) => Err(error.code),
            None => Ok(response.result.unwrap_or_default()),
        }
    }

    async fn subscribe(&mut self, topics: &[&str]) {
        let topics = topics.iter().map(|topic| topic.to_string()).collect();
        self.send(&BidirectionalMessage::Subscribe { topics }).await;
        // Messages are handled in order, so the subscription is in place after a call.
        self.call("health", Value::Null).await;
    }

    async fn unsubscribe(&mut self, topic: &str) {
        let topics = vec![topic.to_string()];
        self.send(&BidirectionalMessage::Unsubscribe { topics })
            .await;
        self.call("health", Value::Null).await;
    }
}

#[tokio::test]
async fn a_call_reaches_only_the_projects_of_its_tenant() {
    let server = Server::start().await;
    for (caller, codes) in [
        (None, [Some(-32001); 4]),
        (Some("guest@acme"), [Some(-32002); 4]),
        (Some("alice"), [Some(-32002); 4]),
        (
            Some("alice@acme"),
            [None, Some(-32005), Some(-32005), Some(-32005)],
        ),
        (
            Some("alice@globex"),
            [Some(-32005), None, Some(-32005), Some(-32005)],
        ),
    ] {
        let mut client = server.connect("/space", caller).await;
        let missing = client.call("get_project", json!(4)).await;
        for (id, code) in (1..).zip(codes) {
            let response = client.call("get_project", json!(id)).await;
            assert_eq!(
                response.error.as_ref().map(|error| error.code),
                code,
                "{caller:?} {id}"
            );
            if code == Some(-32005) {
                assert_eq!(
                    serde_json::to_string(&response).unwrap(),
                    serde_json::to_string(&missing).unwrap()
                );
            }
        }
    }
}

#[tokio::test]
async fn every_other_method_needs_a_tenant_unless_it_is_exempt() {
    let server = Server::start().await;
    const LOGIN: Option<i32> = Some(-32001);
    const DENIED: Option<i32> = Some(-32002);
    // Codes for: anonymous, a member without a tenant, a member of acme.
    let methods = [
        ("health", [None, None, None]),
        ("count", [LOGIN, DENIED, None]),
        ("banner", [None, None, None]),
        // A permission held in a tenant does not count outside it.
        ("clear_caches", [LOGIN, None, DENIED]),
        ("count_outside", [LOGIN, None, None]),
    ];
    for (index, caller) in [None, Some("alice"), Some("alice@acme")]
        .into_iter()
        .enumerate()
    {
        let mut client = server.connect("/space", caller).await;
        for (method, codes) in methods {
            let result = client.try_call(method, Value::Null).await;
            assert_eq!(result.err(), codes[index], "{caller:?} {method}");
        }
    }

    for (caller, code) in [("alice", None), ("alice@acme", DENIED)] {
        let mut client = server.connect("/plain", Some(caller)).await;
        let report = client.try_call("report", Value::Null).await;
        assert_eq!(report.err(), code, "{caller}");
        assert!(client.try_call("whoami", Value::Null).await.is_ok());
    }
}

#[tokio::test]
async fn a_session_without_a_tenant_learns_nothing_about_the_params() {
    let server = Server::start().await;
    let mut client = server.connect("/space", Some("alice")).await;
    let response = client.call("get_project", json!("no such shape")).await;
    assert_eq!(response.error.unwrap().code, -32002);
}

#[tokio::test]
async fn a_topic_of_one_tenant_is_not_the_topic_of_another() {
    let server = Server::start().await;
    let mut acme = server.connect("/space", Some("alice@acme")).await;
    let mut globex = server.connect("/space", Some("alice@globex")).await;
    let mut outside = server.connect("/space", Some("alice")).await;
    let mut anonymous = server.connect("/space", None).await;

    // Everything a client could try to name globex's `room` with.
    let attempts = [
        "room",
        "tenant:6:globex:room",
        "globex:room",
        "tenant:0::room",
    ];
    acme.subscribe(&attempts).await;
    outside.subscribe(&attempts).await;
    anonymous.subscribe(&attempts).await;
    assert_eq!(
        server.connections.total_subscription_count().await.unwrap(),
        1
    );

    assert_eq!(globex.try_call("say", json!("room")).await, Ok(json!(0)));
    globex.subscribe(&["room"]).await;
    assert_eq!(globex.try_call("say", json!("room")).await, Ok(json!(1)));
    globex.call("health", Value::Null).await;
    let BidirectionalMessage::Broadcast(broadcast) = globex.pushed.remove(0) else {
        panic!("a broadcast")
    };
    // The client sees the topic under the name it knows.
    assert_eq!(broadcast.topic, "room");
    assert_eq!(broadcast.params, json!("globex"));

    // A handler that names another tenant's topic reaches nobody either.
    let foreign = json!("tenant:6:globex:room");
    assert_eq!(acme.try_call("say", foreign).await, Ok(json!(0)));

    globex.unsubscribe("room").await;
    assert_eq!(globex.try_call("say", json!("room")).await, Ok(json!(0)));

    for client in [&mut acme, &mut outside, &mut anonymous] {
        client.call("health", Value::Null).await;
        assert!(client.pushed.is_empty(), "{:?}", client.pushed);
    }
}

#[tokio::test]
async fn a_handler_reaches_only_the_connections_of_its_tenant() {
    let server = Server::start().await;
    let mut acme = server.connect("/space", Some("alice@acme")).await;
    let mut colleague = server.connect("/space", Some("bob@acme")).await;
    let globex = server.connect("/space", Some("alice@globex")).await;
    let mut outside = server.connect("/space", Some("alice")).await;
    let mut anonymous = server.connect("/space", None).await;

    assert_eq!(acme.try_call("count", Value::Null).await, Ok(json!(2)));
    let reached = [
        (&colleague.id, true),
        (&globex.id, false),
        (&outside.id, false),
        (&anonymous.id, false),
    ];
    for (target, expected) in reached {
        let poked = acme.try_call("poke", json!(target)).await;
        assert_eq!(poked, Ok(json!(expected)));
    }
    let BidirectionalMessage::ServerNotification(poke) = colleague.next().await else {
        panic!("a notification")
    };
    assert_eq!(poke.method, "poked");

    // The handlers of public and exempt methods are held to the connection's tenant as well, and
    // without one to the connections that have none.
    assert_eq!(acme.try_call("health", Value::Null).await, Ok(json!("2")));
    let exempt = acme.try_call("count_outside", Value::Null).await;
    assert_eq!(exempt, Ok(json!(2)));
    let exempt = outside.try_call("count_outside", Value::Null).await;
    assert_eq!(exempt, Ok(json!(2)));
    let public = anonymous.try_call("health", Value::Null).await;
    assert_eq!(public, Ok(json!("2")));
}

#[tokio::test]
async fn the_connection_callbacks_see_one_tenant() {
    let server = Server::start().await;
    let _globex = server.connect("/space", Some("alice@globex")).await;
    let _outside = server.connect("/space", Some("alice")).await;
    let acme = server.connect("/space", Some("alice@acme")).await;
    assert_eq!(*server.seen.lock().unwrap(), [("authenticated", 1); 3]);

    drop(acme);
    tokio::time::timeout(Duration::from_secs(5), async {
        while server.seen.lock().unwrap().len() < 4 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .unwrap();
    // At most its own connection, which may still be registered at that point.
    let (callback, count) = server.seen.lock().unwrap()[3];
    assert_eq!(callback, "disconnected");
    assert!(count <= 1);
}

/// The callbacks can also be reached through the handler, without a socket.
#[tokio::test]
async fn the_handler_scopes_the_callbacks_it_forwards() {
    let connections = Arc::new(DefaultConnectionManager::new());
    let service = Arc::new(Service::default());
    let mut ids = Vec::new();
    for tenant in ["acme", "globex"] {
        let mut info = ras_jsonrpc_bidirectional_types::ConnectionInfo::new(ConnectionId::new());
        info.set_user(Tokens.authenticate(format!("a@{tenant}")).await.unwrap());
        ids.push((info.id, info.user.clone().unwrap()));
        connections.add_connection(info).await.unwrap();
    }
    let handler = SpaceHandler::new(service.clone(), connections);
    let (id, user) = &ids[0];
    handler.on_client_connected(*id).await.unwrap();
    handler.on_client_authenticated(*id, user).await.unwrap();
    handler.on_client_disconnected(*id).await.unwrap();
    assert_eq!(
        *service.seen.lock().unwrap(),
        [("authenticated", 1), ("disconnected", 1)]
    );
}

#[tokio::test]
async fn a_background_job_sends_through_the_connections_of_one_tenant() {
    let server = Server::start().await;
    let mut acme = server.connect("/space", Some("alice@acme")).await;
    let mut globex = server.connect("/space", Some("alice@globex")).await;
    acme.subscribe(&["room"]).await;
    globex.subscribe(&["room"]).await;

    let tenant = TenantId::new("acme").unwrap();
    let connections = TenantConnectionManager::new(&*server.connections, Some(&tenant));
    let sent = connections
        .broadcast_to_topic("room", broadcast("room", Value::Null))
        .await
        .unwrap();
    assert_eq!(sent, 1);
    assert!(matches!(
        acme.next().await,
        BidirectionalMessage::Broadcast(_)
    ));
    // The plain name on the server's own manager is nobody's topic.
    let sent = server
        .connections
        .broadcast_to_topic("room", broadcast("room", Value::Null))
        .await
        .unwrap();
    assert_eq!(sent, 0);
}
