//! The example of the `channel_service!` guide, as it is printed there.

use ras_channel_core::{
    Channel, ChannelError, ChannelResult, Refusal,
    auth::{AccessError, AccessResult, AuthFuture, AuthProvider, AuthenticatedUser},
};
use ras_channel_macro::channel_service;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use tokio::sync::broadcast;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MoveCard {
    pub card_id: String,
    pub column: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BoardEvent {
    CardMoved { user_id: String, card: MoveCard },
    CursorMoved { user_id: String, x: i32, y: i32 },
    Refused(Refusal),
}

impl From<Refusal> for BoardEvent {
    fn from(refusal: Refusal) -> Self {
        Self::Refused(refusal)
    }
}

channel_service!({
    service_name: Live,
    base_path: "/api",
    resources: {
        /// A board, visible to its members.
        board(board_id: String): [read, write],
    },
    channels: [
        /// The live view of a board.
        WITH_PERMISSIONS(["board:read"]) board: boards/{board_id: String}/live {
            access: board.read(board_id),
            receive: [
                /// Moves a card to another column.
                WITH_PERMISSIONS(["board:write"]) MoveCard(MoveCard) {
                    access: board.write(board_id),
                },
                /// Shows the others where you are.
                WITH_PERMISSIONS([]) Cursor((i32, i32)) { access: channel },
            ],
            send: BoardEvent,
        },
    ],
});

pub struct Boards {
    boards: HashMap<String, Board>,
}

#[derive(Clone)]
pub struct Board {
    members: Vec<String>,
    editors: Vec<String>,
    events: broadcast::Sender<BoardEvent>,
}

impl LiveTrait for Boards {
    type Board = Board;

    async fn authorize_board(
        &self,
        user: &AuthenticatedUser,
        action: LiveBoardAction,
        key: LiveBoardKey<'_>,
    ) -> AccessResult<Board> {
        let board = self.boards.get(key.board_id).ok_or(AccessError::NotFound)?;
        if !board.members.contains(&user.user_id) {
            return Err(AccessError::NotFound);
        }
        match action {
            LiveBoardAction::Read => Ok(board.clone()),
            LiveBoardAction::Write if board.editors.contains(&user.user_id) => Ok(board.clone()),
            LiveBoardAction::Write => Err(AccessError::Forbidden),
        }
    }

    async fn board(
        &self,
        user: &AuthenticatedUser,
        board: Board,
        _board_id: String,
        channel: LiveBoardChannel,
    ) -> ChannelResult {
        follow(user.user_id.clone(), board, channel).await
    }
}

async fn follow(
    user_id: String,
    board: Board,
    mut channel: Channel<LiveBoardIncoming, BoardEvent>,
) -> ChannelResult {
    let mut events = board.events.subscribe();
    loop {
        tokio::select! {
            message = channel.recv() => {
                let user_id = user_id.clone();
                let event = match message {
                    Some(LiveBoardIncoming::MoveCard(card)) => BoardEvent::CardMoved { user_id, card },
                    Some(LiveBoardIncoming::Cursor((x, y))) => BoardEvent::CursorMoved { user_id, x, y },
                    None => return Ok(()),
                };
                let _ = board.events.send(event);
            }
            event = events.recv() => {
                // An error means that this client missed events. It has to load the board again.
                channel.send(event.map_err(ChannelError::internal)?).await?;
            }
        }
    }
}

struct Tokens;

impl AuthProvider for Tokens {
    fn authenticate(&self, token: String) -> AuthFuture<'_> {
        let user = AuthenticatedUser::new(token).with_permissions(["board:read", "board:write"]);
        Box::pin(async move { Ok(user) })
    }
}

fn board() -> Board {
    Board {
        members: vec!["alice".to_string(), "bob".to_string()],
        editors: vec!["alice".to_string()],
        events: broadcast::channel(64).0,
    }
}

fn card() -> MoveCard {
    MoveCard {
        card_id: "card-1".to_string(),
        column: 2,
    }
}

#[tokio::test]
async fn a_move_reaches_everybody_on_the_board() {
    let board = board();
    let (alice, alice_peer) = Channel::detached(8);
    let (bob, mut bob_peer) = Channel::detached(8);
    tokio::spawn(follow("alice".to_string(), board.clone(), alice));
    tokio::spawn(follow("bob".to_string(), board.clone(), bob));
    while board.events.receiver_count() < 2 {
        tokio::task::yield_now().await;
    }

    let card = card();
    let message = LiveBoardIncoming::MoveCard(card.clone());
    alice_peer.send(message).await.unwrap();

    let user_id = "alice".to_string();
    let moved = BoardEvent::CardMoved { user_id, card };
    assert_eq!(bob_peer.recv().await, Some(moved));
}

#[tokio::test]
async fn the_generated_client_talks_to_the_generated_router() {
    let boards = HashMap::from([("board-1".to_string(), board())]);
    let app = LiveBuilder::new(Boards { boards })
        .auth_provider(Tokens)
        .build();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let mut client = LiveClient::new(url);
    client.set_bearer_token(Some("bob"));
    let mut board = client.board("board-1".to_string()).await.unwrap();

    board.send(LiveBoardIncoming::Cursor((3, 4))).await.unwrap();
    let user_id = "bob".to_string();
    assert_eq!(
        board.recv().await.unwrap(),
        BoardEvent::CursorMoved {
            user_id,
            x: 3,
            y: 4
        }
    );
    // Bob is a member, not an editor.
    board
        .send(LiveBoardIncoming::MoveCard(card()))
        .await
        .unwrap();
    assert!(matches!(
        board.recv().await.unwrap(),
        BoardEvent::Refused(refusal) if refusal.message.as_deref() == Some("MoveCard")
    ));
    assert!(client.board("board-2".to_string()).await.is_err());
}
