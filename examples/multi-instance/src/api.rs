//! The contract of the board, over REST and a channel, and the service behind both.

use crate::boards::{BoardStore, Note, Role};
use async_trait::async_trait;
use axum::http::{HeaderMap, header::AUTHORIZATION};
use ras_auth_core::{AccessError, AccessResult, AuthenticatedUser};
use ras_channel_core::ChannelResult;
use ras_channel_macro::channel_service;
use ras_identity_session::{SessionError, SessionService};
use ras_rest_core::{RestError, RestResponse, RestResult};
use ras_rest_macro::rest_service;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::Arc;
use tokio::sync::broadcast::error::RecvError;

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
pub struct NewNote {
    pub text: String,
}

/// Something on the board changed. The client loads the notes again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardChanged {}

rest_service!({
    service_name: BoardService,
    base_path: "/api",
    openapi: false,
    resources: {
        /// A board, visible to its members.
        board(board: String): [read, manage],
    },
    endpoints: [
        POST UNAUTHORIZED sessions(Login) -> Session,

        /// A new token for the session of this request.
        POST WITH_PERMISSIONS([]) sessions/current() -> Session {
            access: in_handler,
            headers: true,
        },

        /// Sign out here.
        DELETE WITH_PERMISSIONS([]) sessions/current() -> () { access: in_handler },

        /// Sign out everywhere.
        DELETE WITH_PERMISSIONS([]) sessions() -> () { access: in_handler },

        GET WITH_PERMISSIONS([]) boards/{board: String}/notes() -> Vec<Note> {
            access: board.read(board),
        },
        POST WITH_PERMISSIONS([]) boards/{board: String}/notes(NewNote) -> Note {
            access: board.read(board),
        },
        DELETE WITH_PERMISSIONS([]) boards/{board: String}/members/{user_id: String}() -> () {
            access: board.manage(board),
        },
    ]
});

channel_service!({
    service_name: BoardLive,
    base_path: "/api",
    resources: {
        /// A board, visible to its members.
        board(board: String): [follow],
    },
    channels: [
        /// Says when a board changed.
        WITH_PERMISSIONS([]) changes: boards/{board: String}/changes {
            access: board.follow(board),
            send: BoardChanged,
        },
    ],
});

#[derive(Clone)]
pub struct Boards {
    pub sessions: Arc<SessionService>,
    pub store: Arc<dyn BoardStore>,
}

impl Boards {
    async fn role(&self, board: &str, user: &AuthenticatedUser) -> AccessResult<Role> {
        let role = self.store.role(board, &user.user_id).await;
        role.map_err(AccessError::internal)?
            .ok_or(AccessError::NotFound)
    }
}

#[async_trait]
impl BoardServiceTrait for Boards {
    type Board = ();

    async fn authorize_board(
        &self,
        user: &AuthenticatedUser,
        action: BoardServiceBoardAction,
        key: BoardServiceBoardKey<'_>,
    ) -> AccessResult<()> {
        match (action, self.role(key.board, user).await?) {
            (BoardServiceBoardAction::Read, _) | (_, Role::Owner) => Ok(()),
            (BoardServiceBoardAction::Manage, Role::Member) => Err(AccessError::Forbidden),
        }
    }

    async fn post_sessions(&self, login: Login) -> RestResult<Session> {
        let payload = json!({ "username": login.username, "password": login.password });
        match self.sessions.begin_session("local", payload).await {
            Ok(token) => Ok(RestResponse::created(Session { token })),
            Err(error) => Err(session_error(error)),
        }
    }

    async fn post_sessions_current(
        &self,
        _user: &AuthenticatedUser,
        headers: HeaderMap,
    ) -> RestResult<Session> {
        let token = headers
            .get(AUTHORIZATION)
            .and_then(|value| value.to_str().ok()?.split_once(' '))
            .map(|(_scheme, token)| token.trim())
            .ok_or_else(|| RestError::unauthorized("A bearer token is required"))?;
        match self.sessions.renew_session(token).await {
            Ok(token) => Ok(RestResponse::created(Session { token })),
            Err(error) => Err(session_error(error)),
        }
    }

    async fn delete_sessions_current(&self, user: &AuthenticatedUser) -> RestResult<()> {
        let ended = self.sessions.end_session(user).await;
        ended.map_err(session_error)?;
        Ok(RestResponse::ok(()))
    }

    async fn delete_sessions(&self, user: &AuthenticatedUser) -> RestResult<()> {
        let ended = self.sessions.end_user_sessions(&user.user_id).await;
        ended.map_err(session_error)?;
        Ok(RestResponse::ok(()))
    }

    async fn get_boards_by_board_notes(
        &self,
        _user: &AuthenticatedUser,
        _access: (),
        board: String,
    ) -> RestResult<Vec<Note>> {
        let notes = self.store.notes(&board).await;
        Ok(RestResponse::ok(notes.map_err(AccessError::internal)?))
    }

    async fn post_boards_by_board_notes(
        &self,
        user: &AuthenticatedUser,
        _access: (),
        board: String,
        note: NewNote,
    ) -> RestResult<Note> {
        let added = self.store.add_note(&board, &user.user_id, &note.text).await;
        Ok(RestResponse::created(added.map_err(AccessError::internal)?))
    }

    async fn delete_boards_by_board_members_by_user_id(
        &self,
        _user: &AuthenticatedUser,
        _access: (),
        board: String,
        user_id: String,
    ) -> RestResult<()> {
        let removed = self.store.remove_member(&board, &user_id).await;
        removed.map_err(AccessError::internal)?;
        Ok(RestResponse::ok(()))
    }
}

impl BoardLiveTrait for Boards {
    type Board = ();

    async fn authorize_board(
        &self,
        user: &AuthenticatedUser,
        _action: BoardLiveBoardAction,
        key: BoardLiveBoardKey<'_>,
    ) -> AccessResult<()> {
        self.role(key.board, user).await.map(|_| ())
    }

    async fn changes(
        &self,
        _user: &AuthenticatedUser,
        _access: (),
        board: String,
        mut channel: BoardLiveChangesChannel,
    ) -> ChannelResult {
        let mut changes = self.store.changes();
        loop {
            tokio::select! {
                message = channel.recv() => match message {
                    Some(nothing) => match nothing {},
                    None => return Ok(()),
                },
                change = changes.recv() => match change {
                    Ok(Some(other)) if other != board => {}
                    // Without knowing what was missed, loading the board again is always right.
                    Ok(_) | Err(RecvError::Lagged(_)) => channel.send(BoardChanged {}).await?,
                    Err(RecvError::Closed) => return Ok(()),
                },
            }
        }
    }
}

/// An outage is answered with 503. A client that got 401 would throw a good session away.
fn session_error(error: SessionError) -> RestError {
    if error.is_outage() {
        return RestError::with_internal(503, "Try again later", error);
    }
    RestError::with_internal(401, "Sign in again", error)
}
