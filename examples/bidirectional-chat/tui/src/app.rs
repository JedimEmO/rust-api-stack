use crate::avatar::AvatarManager;
use anyhow::{Context, Result};
use bidirectional_chat_api::{
    ChatClient, ChatRoomConnection, ChatRoomIncoming, RoomEvent,
    auth::{ChatAuthServiceClient, ChatAuthServiceClientBuilder},
    rest::{ChatApiClient, ChatApiClientBuilder, RoomInfo},
};
use jiff::{Timestamp, ZonedDateTime, tz::TimeZone};
use ras_channel_core::{ClientError, CloseReason};
use tokio::sync::mpsc;

#[derive(Debug, Clone)]
pub struct Message {
    pub username: String,
    pub text: String,
    pub timestamp: ZonedDateTime,
    pub room_id: String,
}

#[derive(Debug, Clone)]
pub enum AppEvent {
    MessageReceived(Message),
    UserJoined {
        username: String,
        room_id: String,
    },
    UserLeft {
        username: String,
        room_id: String,
    },
    UserStartedTyping {
        username: String,
        room_id: String,
    },
    UserStoppedTyping {
        username: String,
        room_id: String,
    },
    SystemAnnouncement {
        message: String,
    },
    /// The server closed the room.
    RoomClosed {
        room_id: String,
        reason: String,
    },
    Connected,
    Disconnected,
}

#[derive(Debug, Clone, PartialEq)]
pub enum AppScreen {
    Login,
    Register,
    RoomList,
    Chat { room_id: String, room_name: String },
}

pub struct AppState {
    pub screen: AppScreen,
    pub messages: Vec<Message>,
    pub rooms: Vec<RoomInfo>,
    pub current_room: Option<(String, String)>, // (room_id, room_name)
    pub username: Option<String>,
    pub error_message: Option<String>,
    pub input_buffer: String,
    pub auth_username_input: String,
    pub auth_password_input: String,
    pub auth_field_focus: AuthField,
    pub connected: bool,
    pub avatar_manager: AvatarManager,
    pub room_users: std::collections::HashMap<String, Vec<String>>, // room_id -> list of users
    pub typing_users: std::collections::HashMap<String, std::collections::HashSet<String>>, // room_id -> set of typing users
    pub last_typing_time: Option<std::time::Instant>,
    pub is_typing: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum AuthField {
    Username,
    Password,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            screen: AppScreen::Login,
            messages: Vec::new(),
            rooms: Vec::new(),
            current_room: None,
            username: None,
            error_message: None,
            input_buffer: String::new(),
            auth_username_input: String::new(),
            auth_password_input: String::new(),
            auth_field_focus: AuthField::Username,
            connected: false,
            avatar_manager: AvatarManager::new(),
            room_users: std::collections::HashMap::new(),
            typing_users: std::collections::HashMap::new(),
            last_typing_time: None,
            is_typing: false,
        }
    }
}

impl AppState {
    pub fn enter_room(&mut self, room_id: String, room_name: String, existing_users: Vec<String>) {
        self.current_room = Some((room_id.clone(), room_name.clone()));
        self.screen = AppScreen::Chat { room_id, room_name };
        self.messages.clear();

        let Some((room_id, _)) = &self.current_room else {
            return;
        };

        let mut users = Vec::new();
        for user in existing_users {
            if !users.contains(&user) {
                users.push(user);
            }
        }

        if let Some(username) = &self.username
            && !users.contains(username)
        {
            users.push(username.clone());
        }

        self.room_users.insert(room_id.clone(), users);
    }

    pub fn leave_room(&mut self, room_id: &str) {
        self.screen = AppScreen::RoomList;
        self.current_room = None;
        self.input_buffer.clear();
        self.room_users.remove(room_id);
        self.typing_users.remove(room_id);
    }

    pub fn apply_event(&mut self, event: AppEvent) {
        match event {
            AppEvent::MessageReceived(message) => {
                self.messages.push(message);
            }
            AppEvent::UserJoined { username, room_id } => {
                let users = self.room_users.entry(room_id.clone()).or_default();
                if !users.contains(&username) {
                    users.push(username.clone());
                }

                self.push_system_message(format!("{} joined the room", username), room_id);
            }
            AppEvent::UserLeft { username, room_id } => {
                if let Some(users) = self.room_users.get_mut(&room_id) {
                    users.retain(|user| user != &username);
                }

                self.push_system_message(format!("{} left the room", username), room_id);
            }
            AppEvent::SystemAnnouncement { message } => {
                if let Some((room_id, _)) = &self.current_room {
                    self.push_system_message(message, room_id.clone());
                }
            }
            AppEvent::RoomClosed { room_id, reason } => {
                let in_room = self.current_room.as_ref();
                if in_room.is_some_and(|(current, _)| *current == room_id) {
                    self.leave_room(&room_id);
                    self.error_message = Some(reason);
                }
            }
            AppEvent::Connected => {
                self.connected = true;
            }
            AppEvent::Disconnected => {
                self.connected = false;
                self.screen = AppScreen::Login;
                self.error_message = Some("Disconnected from server".to_string());
            }
            AppEvent::UserStartedTyping { username, room_id } => {
                self.typing_users
                    .entry(room_id)
                    .or_default()
                    .insert(username);
            }
            AppEvent::UserStoppedTyping { username, room_id } => {
                if let Some(typing_users) = self.typing_users.get_mut(&room_id) {
                    typing_users.remove(&username);
                    if typing_users.is_empty() {
                        self.typing_users.remove(&room_id);
                    }
                }
            }
        }
    }

    fn push_system_message(&mut self, text: String, room_id: String) {
        self.messages.push(Message {
            username: "System".to_string(),
            text,
            timestamp: ZonedDateTime::now(),
            room_id,
        });
    }
}

/// The room list index a key selects: `1` is the first room, and `0` or any
/// other key selects nothing.
pub fn room_index_for_key(key: char) -> Option<usize> {
    key.to_digit(10)?.checked_sub(1).map(|index| index as usize)
}

/// The signed-in user's side of the chat: REST calls, and one channel for the room they are in.
pub struct ChatSession {
    clients: Option<(ChatApiClient, ChatClient)>,
    /// Ends the session.
    auth: Option<ChatAuthServiceClient>,
    /// Messages for the room. Dropping the sender closes the channel, which leaves the room.
    room: Option<mpsc::UnboundedSender<ChatRoomIncoming>>,
    event_tx: mpsc::UnboundedSender<AppEvent>,
}

impl ChatSession {
    pub fn new(event_tx: mpsc::UnboundedSender<AppEvent>) -> Self {
        Self {
            clients: None,
            auth: None,
            room: None,
            event_tx,
        }
    }

    pub fn sign_in(&mut self, server_url: &str, token: String) -> Result<()> {
        let mut api = ChatApiClientBuilder::new(server_url)
            .build()
            .map_err(|error| anyhow::anyhow!(error))?;
        api.set_bearer_token(Some(token.clone()));
        let mut auth = ChatAuthServiceClientBuilder::new(server_url)
            .build()
            .map_err(|error| anyhow::anyhow!(error))?;
        auth.set_bearer_token(Some(token.clone()));
        self.auth = Some(auth);
        let mut rooms = ChatClient::new(server_url);
        rooms.set_bearer_token(Some(token));
        self.clients = Some((api, rooms));
        self.event_tx.send(AppEvent::Connected)?;
        Ok(())
    }

    /// Ends the session on the server too, so that a copy of the token is of no use.
    pub async fn sign_out(&mut self) {
        self.room = None;
        if let Some(auth) = self.auth.take()
            && let Err(error) = auth.post_auth_logout().await
        {
            tracing::warn!(%error, "the session was not ended");
        }
        if self.clients.take().is_some() {
            let _ = self.event_tx.send(AppEvent::Disconnected);
        }
    }

    pub async fn list_rooms(&self) -> Result<Vec<RoomInfo>> {
        let (api, _) = self.clients.as_ref().context("Not signed in")?;
        Ok(api.get_rooms().await?.rooms)
    }

    /// Enters a room, and gives the users that are there.
    pub async fn join_room(&mut self, room_id: String) -> Result<Vec<String>> {
        let (_, rooms) = self.clients.as_ref().context("Not signed in")?;
        let mut connection = rooms.room(room_id.clone()).await?;
        let users = match connection.recv().await? {
            RoomEvent::Joined { existing_users, .. } => existing_users,
            RoomEvent::Rejected { reason } => anyhow::bail!(reason),
            other => anyhow::bail!("Unexpected answer: {other:?}"),
        };
        let (room, messages) = mpsc::unbounded_channel();
        self.room = Some(room);
        let events = self.event_tx.clone();
        tokio::spawn(converse(connection, room_id, messages, events));
        Ok(users)
    }

    pub fn leave_room(&mut self) {
        self.room = None;
    }

    pub fn send(&self, message: ChatRoomIncoming) -> Result<()> {
        let room = self.room.as_ref().context("Not in a room")?;
        room.send(message).context("The room is closed")
    }
}

/// Runs the channel of a room until one side closes it.
async fn converse(
    mut connection: ChatRoomConnection,
    room_id: String,
    mut messages: mpsc::UnboundedReceiver<ChatRoomIncoming>,
    events: mpsc::UnboundedSender<AppEvent>,
) {
    let mut kicked = None;
    let reason = loop {
        tokio::select! {
            biased;
            message = messages.recv() => match message {
                Some(message) => {
                    // When this fails, `recv` has the reason.
                    let _ = connection.send(message).await;
                }
                None => return connection.close().await,
            },
            event = connection.recv() => match event {
                Ok(RoomEvent::Kicked { reason }) => kicked = Some(reason),
                Ok(event) => {
                    if let Some(event) = app_event(&room_id, event) {
                        let _ = events.send(event);
                    }
                }
                Err(ClientError::Closed(reason)) => break reason,
                Err(error) => tracing::warn!("ignored an event: {error}"),
            },
        }
    };
    let event = match (kicked, reason) {
        (Some(reason), _) => AppEvent::RoomClosed {
            room_id,
            reason: format!("You were kicked: {reason}"),
        },
        (None, CloseReason::SessionEnded) => AppEvent::Disconnected,
        (None, reason) => AppEvent::RoomClosed {
            room_id,
            reason: format!("The room closed: {reason}"),
        },
    };
    let _ = events.send(event);
}

/// What an event in a room means for the app.
fn app_event(room_id: &str, event: RoomEvent) -> Option<AppEvent> {
    let room_id = room_id.to_string();
    Some(match event {
        RoomEvent::Message {
            username,
            text,
            timestamp,
            ..
        } => AppEvent::MessageReceived(Message {
            username,
            text,
            timestamp: timestamp.parse::<Timestamp>().map_or_else(
                |_| ZonedDateTime::now(),
                |at| at.to_zoned_datetime(TimeZone::system()),
            ),
            room_id,
        }),
        RoomEvent::UserJoined { username, .. } => AppEvent::UserJoined { username, room_id },
        RoomEvent::UserLeft { username, .. } => AppEvent::UserLeft { username, room_id },
        RoomEvent::TypingStarted { username } => AppEvent::UserStartedTyping { username, room_id },
        RoomEvent::TypingStopped { username } => AppEvent::UserStoppedTyping { username, room_id },
        RoomEvent::Announcement { message, .. } | RoomEvent::Rejected { reason: message } => {
            AppEvent::SystemAnnouncement { message }
        }
        RoomEvent::Refused(refusal) => AppEvent::SystemAnnouncement {
            message: format!("The server refused a message: {:?}", refusal.reason),
        },
        RoomEvent::Joined { .. } | RoomEvent::Kicked { .. } => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn room_keys_are_one_based_and_zero_selects_nothing() {
        assert_eq!(room_index_for_key('1'), Some(0));
        assert_eq!(room_index_for_key('9'), Some(8));
        assert_eq!(room_index_for_key('0'), None);
        assert_eq!(room_index_for_key('x'), None);
    }

    fn message(room_id: &str, text: &str) -> Message {
        Message {
            username: "alice".to_string(),
            text: text.to_string(),
            timestamp: ZonedDateTime::now(),
            room_id: room_id.to_string(),
        }
    }

    #[test]
    fn default_state_starts_on_login_screen() {
        let app = AppState::default();

        assert_eq!(app.screen, AppScreen::Login);
        assert!(!app.connected);
        assert!(app.messages.is_empty());
        assert_eq!(app.auth_field_focus, AuthField::Username);
    }

    #[test]
    fn enter_room_tracks_current_room_and_deduplicates_users() {
        let mut app = AppState {
            username: Some("alice".to_string()),
            messages: vec![message("lobby", "stale")],
            ..AppState::default()
        };

        app.enter_room(
            "room-1".to_string(),
            "General".to_string(),
            vec!["bob".to_string(), "bob".to_string(), "alice".to_string()],
        );

        assert_eq!(
            app.screen,
            AppScreen::Chat {
                room_id: "room-1".to_string(),
                room_name: "General".to_string(),
            }
        );
        assert_eq!(
            app.current_room,
            Some(("room-1".to_string(), "General".to_string()))
        );
        assert!(app.messages.is_empty());
        assert_eq!(
            app.room_users.get("room-1").expect("room users"),
            &vec!["bob".to_string(), "alice".to_string()]
        );
    }

    #[test]
    fn leave_room_clears_chat_state_for_that_room() {
        let mut app = AppState {
            current_room: Some(("room-1".to_string(), "General".to_string())),
            screen: AppScreen::Chat {
                room_id: "room-1".to_string(),
                room_name: "General".to_string(),
            },
            input_buffer: "draft".to_string(),
            ..AppState::default()
        };
        app.room_users
            .insert("room-1".to_string(), vec!["alice".to_string()]);

        app.leave_room("room-1");

        assert_eq!(app.screen, AppScreen::RoomList);
        assert_eq!(app.current_room, None);
        assert!(app.input_buffer.is_empty());
        assert!(!app.room_users.contains_key("room-1"));
    }

    #[test]
    fn apply_message_and_system_announcement_append_room_messages() {
        let mut app = AppState {
            current_room: Some(("room-1".to_string(), "General".to_string())),
            ..AppState::default()
        };

        app.apply_event(AppEvent::MessageReceived(message("room-1", "hello")));
        app.apply_event(AppEvent::SystemAnnouncement {
            message: "maintenance soon".to_string(),
        });

        assert_eq!(app.messages.len(), 2);
        assert_eq!(app.messages[0].text, "hello");
        assert_eq!(app.messages[1].username, "System");
        assert_eq!(app.messages[1].text, "maintenance soon");
        assert_eq!(app.messages[1].room_id, "room-1");
    }

    #[test]
    fn apply_user_joined_deduplicates_user_and_records_notice() {
        let mut app = AppState::default();
        app.room_users
            .insert("room-1".to_string(), vec!["alice".to_string()]);

        app.apply_event(AppEvent::UserJoined {
            username: "alice".to_string(),
            room_id: "room-1".to_string(),
        });

        assert_eq!(
            app.room_users.get("room-1").expect("room users"),
            &vec!["alice".to_string()]
        );
        assert_eq!(app.messages[0].text, "alice joined the room");
    }

    #[test]
    fn apply_user_left_removes_user_and_records_notice() {
        let mut app = AppState::default();
        app.room_users.insert(
            "room-1".to_string(),
            vec!["alice".to_string(), "bob".to_string()],
        );

        app.apply_event(AppEvent::UserLeft {
            username: "alice".to_string(),
            room_id: "room-1".to_string(),
        });

        assert_eq!(
            app.room_users.get("room-1").expect("room users"),
            &vec!["bob".to_string()]
        );
        assert_eq!(app.messages[0].text, "alice left the room");
    }

    #[test]
    fn typing_events_remove_empty_room_sets() {
        let mut app = AppState::default();

        app.apply_event(AppEvent::UserStartedTyping {
            username: "alice".to_string(),
            room_id: "room-1".to_string(),
        });
        assert!(
            app.typing_users
                .get("room-1")
                .expect("typing users")
                .contains("alice")
        );

        app.apply_event(AppEvent::UserStoppedTyping {
            username: "alice".to_string(),
            room_id: "room-1".to_string(),
        });
        assert!(!app.typing_users.contains_key("room-1"));
    }

    #[test]
    fn disconnected_event_returns_to_login_with_error() {
        let mut app = AppState {
            connected: true,
            screen: AppScreen::RoomList,
            ..AppState::default()
        };

        app.apply_event(AppEvent::Disconnected);

        assert!(!app.connected);
        assert_eq!(app.screen, AppScreen::Login);
        assert_eq!(
            app.error_message.as_deref(),
            Some("Disconnected from server")
        );
    }

    #[test]
    fn a_room_that_the_server_closes_returns_to_the_room_list() {
        let mut app = AppState::default();
        app.enter_room("room-1".to_string(), "General".to_string(), Vec::new());
        let closed = |room_id: &str| AppEvent::RoomClosed {
            room_id: room_id.to_string(),
            reason: "You were kicked: spam".to_string(),
        };

        // A late event of a room that was left does not end the next one.
        app.apply_event(closed("room-0"));
        assert!(app.current_room.is_some());

        app.apply_event(closed("room-1"));
        assert_eq!(app.screen, AppScreen::RoomList);
        assert_eq!(app.current_room, None);
        assert_eq!(app.error_message.as_deref(), Some("You were kicked: spam"));
    }

    #[test]
    fn events_of_a_room_become_events_of_the_app() {
        let username = "bob".to_string();
        let started = RoomEvent::TypingStarted { username };
        assert!(matches!(
            app_event("room-1", started),
            Some(AppEvent::UserStartedTyping { username, room_id })
                if username == "bob" && room_id == "room-1"
        ));
        let reason = "A message has at most 5 characters".to_string();
        assert!(matches!(
            app_event("room-1", RoomEvent::Rejected { reason }),
            Some(AppEvent::SystemAnnouncement { message }) if message.contains("at most 5")
        ));
    }

    /// A room that repeats what it hears, until somebody says "bad".
    struct EchoRoom;

    impl bidirectional_chat_api::ChatTrait for EchoRoom {
        async fn room(
            &self,
            user: &ras_auth_core::AuthenticatedUser,
            room_id: String,
            mut channel: bidirectional_chat_api::ChatRoomChannel,
        ) -> ras_channel_core::ChannelResult {
            let joined = RoomEvent::Joined {
                room_name: room_id,
                existing_users: vec!["bob".to_string()],
            };
            channel.send(joined).await?;
            while let Some(message) = channel.recv().await {
                let ChatRoomIncoming::Say(text) = message else {
                    continue;
                };
                if text == "bad" {
                    let reason = "language".to_string();
                    channel.send(RoomEvent::Kicked { reason }).await?;
                    return Ok(());
                }
                let echo = RoomEvent::Message {
                    message_id: 1,
                    username: user.user_id.clone(),
                    text,
                    timestamp: String::new(),
                };
                channel.send(echo).await?;
            }
            Ok(())
        }
    }

    /// Takes the token for the name of the user.
    struct AnyToken;

    impl ras_auth_core::AuthProvider for AnyToken {
        fn authenticate(&self, token: String) -> ras_auth_core::AuthFuture<'_> {
            let user = ras_auth_core::AuthenticatedUser::new(token).with_permissions(["user"]);
            Box::pin(async move { Ok(user) })
        }
    }

    #[tokio::test]
    async fn a_session_talks_in_a_room_and_learns_why_it_closed() {
        let rooms = bidirectional_chat_api::ChatBuilder::new(EchoRoom)
            .auth_provider(AnyToken)
            .build();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, rooms).await.unwrap() });

        let (event_tx, mut events) = mpsc::unbounded_channel();
        let mut session = ChatSession::new(event_tx);
        assert!(session.join_room("general".to_string()).await.is_err());
        session.sign_in(&url, "alice".to_string()).unwrap();
        assert!(matches!(events.recv().await, Some(AppEvent::Connected)));

        let users = session.join_room("general".to_string()).await.unwrap();
        assert_eq!(users, ["bob"]);
        let say = |text: &str| ChatRoomIncoming::Say(text.to_string());
        session.send(say("hello")).unwrap();
        match events.recv().await {
            Some(AppEvent::MessageReceived(message)) => {
                assert_eq!(
                    (message.username.as_str(), message.text.as_str()),
                    ("alice", "hello")
                );
                assert_eq!(message.room_id, "general");
            }
            other => panic!("unexpected {other:?}"),
        }
        session.send(say("bad")).unwrap();
        match events.recv().await {
            Some(AppEvent::RoomClosed { room_id, reason }) => {
                assert_eq!(room_id, "general");
                assert_eq!(reason, "You were kicked: language");
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(session.send(say("too late")).is_err());
    }
}
