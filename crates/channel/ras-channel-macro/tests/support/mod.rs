//! A service with every kind of guard, on a real socket.
#![allow(dead_code)]

use ras_auth_core::{
    AccessError, AccessResult, AuthError, AuthFuture, AuthProvider, AuthenticatedUser, Caller,
    TenantId, TenantOwned,
};
use ras_channel_core::{ChannelResult, Refusal, RefusalReason};
use ras_channel_macro::channel_service;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::net::TcpListener;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Move {
    pub card: String,
    pub from_board: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    /// The first message: what the handler was called with.
    Opened {
        with: String,
    },
    /// A message that reached the handler.
    Got {
        message: String,
    },
    Refused {
        refusal: Refusal,
    },
}

impl From<Refusal> for Event {
    fn from(refusal: Refusal) -> Self {
        Self::Refused { refusal }
    }
}

channel_service!({
    service_name: Live,
    base_path: "/api",
    tenancy: required,
    resources: {
        /// A board of a tenant.
        board(board_id: String): [read, write],
    },
    channels: [
        /// The live view of a board.
        WITH_PERMISSIONS(["board:read"]) board: boards/{board_id: String}/live/{view: u32} {
            access: board.read(board_id),
            receive: [
                /// Moves a card.
                WITH_PERMISSIONS(["board:write"] | ["admin"]) Move(Move) {
                    access: board.write(board_id),
                },
                WITH_PERMISSIONS([]) TakeFrom(Move) {
                    access: board.write(board_id: message.from_board),
                },
                WITH_PERMISSIONS([]) Touch(String) { access: board.write(board_id: message) },
                WITH_PERMISSIONS([]) Cursor(u32) { access: channel },
                WITH_PERMISSIONS(["admin"]) Clear { access: permission_only },
                #[serde(rename = "hi")]
                WITH_PERMISSIONS([]) Hello { access: in_handler },
            ],
            send: Event,
        },
        WITH_PERMISSIONS([]) profile: profile {
            access: in_handler,
            tenant: none,
            receive: [WITH_PERMISSIONS(["support"]) Audit { access: channel }],
            send: Event,
        },
        OPTIONAL_AUTH lobby: lobby/{state: String} {
            access: in_handler,
            tenant: none,
            receive: [
                OPTIONAL_AUTH Wave { access: in_handler },
                WITH_PERMISSIONS(["board:read"]) Speak(String) { access: in_handler },
            ],
            send: Event,
        },
        UNAUTHORIZED clock: clock { send: Event },
        UNAUTHORIZED echo: echo { receive: [UNAUTHORIZED Say(String)], send: Event },
    ],
});

/// The boards and sessions of the test, which it changes while channels are open.
#[derive(Default)]
pub struct World {
    /// Token to user. Removing one signs the user out.
    pub sessions: Mutex<HashMap<String, AuthenticatedUser>>,
    pub provider_down: Mutex<bool>,
    /// `(user, board, action)` that the policy allows.
    pub grants: Mutex<Vec<(String, String, LiveBoardAction)>>,
    pub policy_down: Mutex<bool>,
    /// Board to tenant.
    pub boards: Mutex<HashMap<String, String>>,
}

pub struct Provider(pub Arc<World>);

impl AuthProvider for Provider {
    fn authenticate(&self, token: String) -> AuthFuture<'_> {
        Box::pin(async move {
            if *self.0.provider_down.lock().unwrap() {
                return Err(AuthError::Internal("session store down".into()));
            }
            let sessions = self.0.sessions.lock().unwrap();
            sessions.get(&token).cloned().ok_or(AuthError::InvalidToken)
        })
    }
}

pub struct Service(pub Arc<World>);

pub struct Board {
    id: String,
    tenant: TenantId,
}

impl TenantOwned for Board {
    fn tenant_id(&self) -> std::borrow::Cow<'_, str> {
        self.tenant.as_str().into()
    }
}

async fn report<In: std::fmt::Debug>(
    with: String,
    mut channel: ras_channel_core::Channel<In, Event>,
) -> ChannelResult {
    channel.send(Event::Opened { with }).await?;
    while let Some(message) = channel.recv().await {
        let message = format!("{message:?}");
        channel.send(Event::Got { message }).await?;
    }
    Ok(())
}

impl LiveTrait for Service {
    type Board = Board;

    async fn authorize_board(
        &self,
        user: &AuthenticatedUser,
        tenant: &TenantId,
        action: LiveBoardAction,
        key: LiveBoardKey<'_>,
    ) -> AccessResult<Board> {
        if *self.0.policy_down.lock().unwrap() {
            return Err(AccessError::internal("database down"));
        }
        let boards = self.0.boards.lock().unwrap();
        let owner = boards.get(key.board_id).ok_or(AccessError::NotFound)?;
        let grant = (user.user_id.clone(), key.board_id.clone(), action);
        // Only for a board of the caller's tenant. Any other must look like a missing one.
        if owner == tenant.as_str() && !self.0.grants.lock().unwrap().contains(&grant) {
            return Err(AccessError::Forbidden);
        }
        Ok(Board {
            id: key.board_id.clone(),
            tenant: TenantId::new(owner).unwrap(),
        })
    }

    async fn board(
        &self,
        user: &AuthenticatedUser,
        tenant: &TenantId,
        resource: Board,
        board_id: String,
        view: u32,
        channel: LiveBoardChannel,
    ) -> ChannelResult {
        assert_eq!(resource.id, board_id);
        let with = format!("{} {tenant} {board_id} {view}", user.user_id);
        report(with, channel).await
    }

    async fn profile(
        &self,
        user: &AuthenticatedUser,
        channel: LiveProfileChannel,
    ) -> ChannelResult {
        report(user.user_id.clone(), channel).await
    }

    async fn lobby(
        &self,
        caller: Caller,
        state: String,
        channel: LiveLobbyChannel,
    ) -> ChannelResult {
        let user = caller.authenticated().map(|user| user.user_id.as_str());
        report(format!("{} {state}", user.unwrap_or("anonymous")), channel).await
    }

    async fn clock(&self, channel: LiveClockChannel) -> ChannelResult {
        report("clock".to_string(), channel).await
    }

    async fn echo(&self, channel: LiveEchoChannel) -> ChannelResult {
        report("echo".to_string(), channel).await
    }
}

pub const RECHECK: Duration = Duration::from_millis(100);

pub struct App {
    pub world: Arc<World>,
    pub address: std::net::SocketAddr,
}

impl App {
    /// Alice may read and write board `one` of tenant `acme`. Her token is `alice`.
    pub async fn start() -> Self {
        Self::start_with(|builder| builder).await
    }

    pub async fn start_with(
        change: impl FnOnce(LiveBuilder<Service>) -> LiveBuilder<Service>,
    ) -> Self {
        let world = Arc::new(World::default());
        let mut config = ras_channel_core::ChannelConfig::default();
        config.recheck_every = RECHECK;
        let builder = LiveBuilder::new(Service(world.clone()))
            .auth_provider(Provider(world.clone()))
            .config(config);
        let router = change(builder).build();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let app = Self { world, address };
        for (board, tenant) in [("one", "acme"), ("two", "acme"), ("other", "globex")] {
            let mut boards = app.world.boards.lock().unwrap();
            boards.insert(board.to_string(), tenant.to_string());
        }
        app.sign_in("alice", alice(&["board:read", "board:write"]));
        app.grant("one", LiveBoardAction::Read);
        app.grant("one", LiveBoardAction::Write);
        app
    }

    pub fn sign_in(&self, token: &str, user: AuthenticatedUser) {
        let mut sessions = self.world.sessions.lock().unwrap();
        sessions.insert(token.to_string(), user);
    }

    pub fn grant(&self, board: &str, action: LiveBoardAction) {
        let mut grants = self.world.grants.lock().unwrap();
        grants.push(("alice".to_string(), board.to_string(), action));
    }

    pub fn revoke(&self, board: &str, action: LiveBoardAction) {
        let mut grants = self.world.grants.lock().unwrap();
        grants.retain(|(_, on, granted)| on != board || *granted != action);
    }

    pub fn client(&self, token: Option<&str>) -> LiveClient {
        let mut client = LiveClient::new(format!("http://{}", self.address));
        client.set_bearer_token(token);
        client
    }
}

/// Alice in the tenant `acme`.
pub fn alice(permissions: &[&str]) -> AuthenticatedUser {
    without_tenant(permissions).with_tenant(TenantId::new("acme").unwrap())
}

pub fn without_tenant(permissions: &[&str]) -> AuthenticatedUser {
    AuthenticatedUser::new("alice").with_permissions(permissions.iter().copied())
}

pub fn refused(message: Option<&str>, reason: RefusalReason) -> Event {
    Event::Refused {
        refusal: Refusal::new(message, reason),
    }
}

pub fn got(message: &str) -> Event {
    Event::Got {
        message: message.to_string(),
    }
}

pub fn opened(with: &str) -> Event {
    Event::Opened {
        with: with.to_string(),
    }
}
