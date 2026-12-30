use super::*;
use crate::config::RoomConfig;
use bidirectional_chat_api::rest::*;
use ras_channel_core::{Channel, Peer};
use tempfile::TempDir;
use tokio::task::JoinHandle;

struct Chat {
    server: ChatServer,
    _data: TempDir,
}

/// A user in a room, without a socket.
struct Guest {
    peer: Peer<ChatRoomIncoming, RoomEvent>,
    handler: JoinHandle<ChannelResult>,
}

impl Chat {
    async fn start() -> Self {
        Self::start_with(|_, _| {}).await
    }

    async fn start_with(change: impl FnOnce(&mut ChatConfig, &mut RateLimitConfig)) -> Self {
        let data = TempDir::new().unwrap();
        let mut config = ChatConfig {
            data_dir: data.path().join("chat_data"),
            default_rooms: vec![RoomConfig {
                id: "general".to_string(),
                name: "General".to_string(),
                description: None,
            }],
            ..Default::default()
        };
        let mut rate_limit = RateLimitConfig::default();
        change(&mut config, &mut rate_limit);
        let server = ChatServer::new(config, rate_limit).await.unwrap();
        Self {
            server,
            _data: data,
        }
    }

    fn connect(&self, username: &str, room: &str) -> Guest {
        let (channel, peer) = Channel::detached(16);
        let (server, room) = (self.server.clone(), room.to_string());
        let user = user(username);
        let handler = tokio::spawn(async move { server.room(&user, room, channel).await });
        Guest { peer, handler }
    }

    /// Enters a room, and gives the users that were there.
    async fn join(&self, username: &str, room: &str) -> (Guest, Vec<String>) {
        let mut guest = self.connect(username, room);
        match guest.next().await {
            RoomEvent::Joined { existing_users, .. } => (guest, existing_users),
            other => panic!("{username} did not join: {other:?}"),
        }
    }

    fn user_count(&self, room: &str) -> Option<u32> {
        let rooms = self.server.rooms.list();
        let mut rooms = rooms.into_iter();
        Some(rooms.find(|info| info.room_id == room)?.user_count)
    }
}

impl Guest {
    async fn send(&self, message: ChatRoomIncoming) {
        self.peer.send(message).await.unwrap();
    }

    async fn say(&self, text: &str) {
        self.send(ChatRoomIncoming::Say(text.to_string())).await;
    }

    async fn next(&mut self) -> RoomEvent {
        self.peer.recv().await.expect("the channel is open")
    }

    /// The text of the next message.
    async fn hears(&mut self) -> String {
        match self.next().await {
            RoomEvent::Message { text, .. } => text,
            other => panic!("expected a message, not {other:?}"),
        }
    }

    async fn rejection(&mut self) -> String {
        match self.next().await {
            RoomEvent::Rejected { reason } => reason,
            other => panic!("expected a rejection, not {other:?}"),
        }
    }

    async fn leave(self) {
        drop(self.peer);
        self.handler.await.unwrap().unwrap();
    }
}

fn user(username: &str) -> AuthenticatedUser {
    AuthenticatedUser::new(username).with_permissions(["user"])
}

fn joined(username: &str, user_count: u32) -> RoomEvent {
    RoomEvent::UserJoined {
        username: username.to_string(),
        user_count,
    }
}

fn left(username: &str, user_count: u32) -> RoomEvent {
    RoomEvent::UserLeft {
        username: username.to_string(),
        user_count,
    }
}

fn typing(username: &str, started: bool) -> RoomEvent {
    let username = username.to_string();
    if started {
        RoomEvent::TypingStarted { username }
    } else {
        RoomEvent::TypingStopped { username }
    }
}

#[tokio::test]
async fn a_message_reaches_everybody_in_the_room_and_nobody_else() {
    let chat = Chat::start().await;
    let (mut alice, there) = chat.join("alice", "general").await;
    assert!(there.is_empty());
    let (mut bob, there) = chat.join("bob", "general").await;
    assert_eq!(there, ["alice"]);
    assert_eq!(alice.next().await, joined("bob", 2));
    let (mut carol, _) = chat.join("carol", "kitchen").await;

    alice.say("hello bob").await;
    for guest in [&mut alice, &mut bob] {
        match guest.next().await {
            RoomEvent::Message {
                message_id,
                username,
                text,
                ..
            } => {
                assert_eq!((message_id, username.as_str()), (1, "alice"));
                assert_eq!(text, "hello bob");
            }
            other => panic!("unexpected {other:?}"),
        }
    }
    carol.say("anyone?").await;
    assert_eq!(carol.hears().await, "anyone?");

    // The message is saved after the room has seen it.
    alice.leave().await;
    let saved = chat.server.persistence.load_room_messages("general", None);
    let saved = saved.await.unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].text, "hello bob");
}

#[tokio::test]
async fn leaving_updates_the_room_however_the_connection_ends() {
    let chat = Chat::start().await;
    let (mut alice, _) = chat.join("alice", "general").await;
    let (bob, _) = chat.join("bob", "general").await;
    assert_eq!(alice.next().await, joined("bob", 2));
    assert_eq!(chat.user_count("general"), Some(2));
    bob.send(ChatRoomIncoming::StartTyping).await;
    assert_eq!(alice.next().await, typing("bob", true));
    bob.leave().await;
    assert_eq!(alice.next().await, typing("bob", false));
    assert_eq!(alice.next().await, left("bob", 1));

    let (bob, _) = chat.join("bob", "general").await;
    assert_eq!(alice.next().await, joined("bob", 2));
    // As the runtime does with a handler that goes on for too long.
    bob.handler.abort();
    assert_eq!(alice.next().await, left("bob", 1));
    assert_eq!(chat.user_count("general"), Some(1));
}

#[tokio::test]
async fn a_user_with_two_connections_is_in_the_room_once() {
    let chat = Chat::start_with(|config, _| config.max_users_per_room = 2).await;
    let (mut alice, _) = chat.join("alice", "general").await;
    let (first, _) = chat.join("bob", "general").await;
    assert_eq!(alice.next().await, joined("bob", 2));
    let (mut second, there) = chat.join("bob", "general").await;
    assert_eq!(there, ["alice", "bob"]);
    assert_eq!(chat.user_count("general"), Some(2));

    first.leave().await;
    second.say("still here").await;
    assert_eq!(alice.hears().await, "still here");
    assert_eq!(second.hears().await, "still here");
    second.leave().await;
    assert_eq!(alice.next().await, left("bob", 1));
}

#[tokio::test]
async fn a_room_is_created_by_the_first_visit_and_survives_a_restart() {
    let chat = Chat::start().await;
    assert_eq!(chat.user_count("tea room"), None);
    let (guest, _) = chat.join("alice", "tea room").await;
    assert_eq!(chat.user_count("tea room"), Some(1));
    guest.leave().await;

    let config = (*chat.server.config).clone();
    let restarted = ChatServer::new(config, RateLimitConfig::default());
    let rooms = restarted.await.unwrap().rooms.list();
    let names: Vec<_> = rooms.iter().map(|room| room.room_name.as_str()).collect();
    assert_eq!(names, ["General", "tea room"]);
    assert!(rooms.iter().all(|room| room.user_count == 0));
}

#[tokio::test]
async fn message_ids_go_on_after_a_restart() {
    let chat = Chat::start().await;
    let (mut alice, _) = chat.join("alice", "general").await;
    let (mut bob, _) = chat.join("bob", "tea room").await;
    for guest in [&mut alice, &mut bob] {
        guest.say("hello").await;
        assert_eq!(guest.hears().await, "hello");
    }
    alice.leave().await;
    bob.leave().await;

    let config = (*chat.server.config).clone();
    let server = ChatServer::new(config, RateLimitConfig::default())
        .await
        .unwrap();
    let restarted = Chat { server, ..chat };
    let (mut alice, _) = restarted.join("alice", "general").await;
    alice.say("again").await;
    match alice.next().await {
        RoomEvent::Message { message_id, .. } => assert_eq!(message_id, 3),
        other => panic!("{other:?}"),
    }
}

/// A client goes away while its change is being written.
#[tokio::test]
async fn a_change_is_saved_whole_when_its_caller_leaves() {
    let chat = Chat::start().await;
    let rename = |name: String| UpdateProfileRequest {
        display_name: Some(name),
        avatar: None,
    };
    for i in 0..50 {
        let update = chat.server.update_profile("alice", rename(format!("a{i}")));
        let _ = tokio::time::timeout(Duration::from_micros(i * 10), update).await;
    }
    chat.server
        .update_profile("bob", rename("Bob".into()))
        .await
        .unwrap();
    let saved = chat.server.persistence.load_state().await.unwrap();
    let known = chat.server.saved.lock().await;
    let names = |state: &PersistedState| {
        ["alice", "bob"].map(|name| state.user_profiles.get(name)?.display_name.clone())
    };
    assert_eq!(names(&saved), names(&known));
    assert_eq!(names(&saved)[1].as_deref(), Some("Bob"));
}

#[tokio::test]
async fn the_rules_for_a_room_keep_others_out() {
    let chat = Chat::start_with(|config, _| {
        config.max_users_per_room = 1;
        config.max_room_name_length = 10;
    })
    .await;
    for name in [
        "../secret",
        "a/b",
        "..",
        "dot.dot",
        "nul\0",
        "this is too long",
    ] {
        let mut guest = chat.connect("alice", name);
        assert!(guest.rejection().await.starts_with("A room name"), "{name}");
        assert_eq!(guest.peer.recv().await, None);
    }
    let (_alice, _) = chat.join("alice", "general").await;
    let mut bob = chat.connect("bob", "general");
    assert_eq!(bob.rejection().await, "The room is full, with 1 users");
    assert_eq!(chat.server.rooms.list().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn typing_ends_with_a_message_a_stop_or_five_seconds() {
    let chat = Chat::start().await;
    let (mut alice, _) = chat.join("alice", "general").await;
    let (bob, _) = chat.join("bob", "general").await;
    assert_eq!(alice.next().await, joined("bob", 2));

    bob.send(ChatRoomIncoming::StartTyping).await;
    assert_eq!(alice.next().await, typing("bob", true));
    bob.send(ChatRoomIncoming::StopTyping).await;
    assert_eq!(alice.next().await, typing("bob", false));
    tokio::time::sleep(TYPING_PAUSE).await;

    bob.send(ChatRoomIncoming::StartTyping).await;
    assert_eq!(alice.next().await, typing("bob", true));
    bob.say("done").await;
    assert_eq!(alice.next().await, typing("bob", false));
    assert_eq!(alice.hears().await, "done");

    // Also when the message is refused.
    tokio::time::sleep(TYPING_PAUSE).await;
    bob.send(ChatRoomIncoming::StartTyping).await;
    assert_eq!(alice.next().await, typing("bob", true));
    bob.say(&"x".repeat(100_000)).await;
    assert_eq!(alice.next().await, typing("bob", false));

    // Nobody has to hear a thousand starts and stops.
    tokio::time::sleep(TYPING_PAUSE).await;
    for _ in 0..1000 {
        bob.send(ChatRoomIncoming::StartTyping).await;
        bob.send(ChatRoomIncoming::StopTyping).await;
    }
    bob.say("still here").await;
    assert_eq!(alice.next().await, typing("bob", true));
    assert_eq!(alice.next().await, typing("bob", false));
    assert_eq!(alice.hears().await, "still here");
    tokio::time::sleep(TYPING_PAUSE).await;

    // A repeated start is not news, and prolongs the first one.
    bob.send(ChatRoomIncoming::StartTyping).await;
    assert_eq!(alice.next().await, typing("bob", true));
    let start = Instant::now();
    tokio::time::sleep(Duration::from_secs(4)).await;
    bob.send(ChatRoomIncoming::StartTyping).await;
    assert_eq!(alice.next().await, typing("bob", false));
    assert_eq!(start.elapsed().as_secs(), 9);
}

#[tokio::test(start_paused = true)]
async fn the_message_limit_holds_after_coming_back_and_ends_after_a_minute() {
    let chat = Chat::start_with(|config, limit| {
        config.max_message_length = 5;
        limit.enabled = true;
        limit.messages_per_minute = 1;
    })
    .await;
    let (mut alice, _) = chat.join("alice", "general").await;
    alice.say("too long").await;
    assert_eq!(
        alice.rejection().await,
        "A message has at most 5 characters"
    );
    alice.say("one").await;
    assert_eq!(alice.hears().await, "one");
    alice.say("two").await;
    assert_eq!(
        alice.rejection().await,
        "You can send 1 messages in a minute"
    );
    alice.leave().await;

    let (mut alice, _) = chat.join("alice", "kitchen").await;
    alice.say("two").await;
    assert_eq!(
        alice.rejection().await,
        "You can send 1 messages in a minute"
    );
    tokio::time::sleep(Duration::from_secs(60)).await;
    alice.say("three").await;
    assert_eq!(alice.hears().await, "three");
}

#[tokio::test]
async fn a_kick_closes_every_connection_of_the_user() {
    let chat = Chat::start().await;
    let (mut alice, _) = chat.join("alice", "general").await;
    let (first, _) = chat.join("bob", "general").await;
    let (second, _) = chat.join("bob", "kitchen").await;
    assert_eq!(alice.next().await, joined("bob", 2));

    let kick = async |username: &str| {
        let request = KickUserRequest {
            reason: "spam".to_string(),
        };
        let moderator = user("moderator");
        let kicked =
            chat.server
                .post_users_by_username_kick(&moderator, username.to_string(), request);
        kicked.await.map_err(|error| error.status)
    };
    assert_eq!(kick("nobody").await.err(), Some(404));
    assert!(kick("bob").await.is_ok());
    for mut connection in [first, second] {
        let reason = "spam".to_string();
        assert_eq!(connection.next().await, RoomEvent::Kicked { reason });
        assert_eq!(connection.peer.recv().await, None);
        connection.handler.await.unwrap().unwrap();
    }
    assert_eq!(alice.next().await, left("bob", 1));
    assert_eq!(chat.user_count("kitchen"), Some(0));
}

#[tokio::test]
async fn an_announcement_reaches_every_room() {
    let chat = Chat::start().await;
    let (alice, _) = chat.join("alice", "general").await;
    let (bob, _) = chat.join("bob", "kitchen").await;
    let request = AnnouncementRequest {
        message: "maintenance soon".to_string(),
        level: AnnouncementLevel::Warning,
    };
    let admin = user("admin");
    let sent = chat.server.post_announcements(&admin, request).await;
    assert!(sent.is_ok());
    for mut guest in [alice, bob] {
        match guest.next().await {
            RoomEvent::Announcement { message, level, .. } => {
                assert_eq!(message, "maintenance soon");
                assert_eq!(level, AnnouncementLevel::Warning);
            }
            other => panic!("unexpected {other:?}"),
        }
    }
}

#[tokio::test]
async fn a_guest_who_does_not_keep_up_is_disconnected_and_the_room_goes_on() {
    let chat = Chat::start().await;
    let (mut alice, _) = chat.join("alice", "general").await;
    let (slow, _) = chat.join("bob", "general").await;
    assert_eq!(alice.next().await, joined("bob", 2));
    for number in 0..40 {
        alice.say(&number.to_string()).await;
        loop {
            match alice.next().await {
                RoomEvent::Message { text, .. } => break assert_eq!(text, number.to_string()),
                event => assert_eq!(event, left("bob", 1)),
            }
        }
    }
    slow.handler.await.unwrap().unwrap();
    assert_eq!(chat.user_count("general"), Some(1));
}

#[tokio::test]
async fn a_profile_keeps_what_the_update_leaves_out() {
    let chat = Chat::start().await;
    let alice = user("alice");
    let profile = async || {
        let profile = chat
            .server
            .get_profiles_by_username(&alice, "alice".to_string());
        serde_json::to_value(profile.await.ok().unwrap().body).unwrap()
    };
    assert_eq!(profile().await["avatar"]["breed"], "tabby");

    let update = async |request: UpdateProfileRequest| {
        assert!(chat.server.put_profile(&alice, request).await.is_ok());
    };
    update(UpdateProfileRequest {
        display_name: Some("Captain Alice".to_string()),
        avatar: None,
    })
    .await;
    update(UpdateProfileRequest {
        display_name: None,
        avatar: Some(CatAvatar {
            breed: CatBreed::MaineCoon,
            color: CatColor::Lilac,
            expression: CatExpression::Curious,
        }),
    })
    .await;
    let saved = profile().await;
    assert_eq!(saved["display_name"], "Captain Alice");
    assert_eq!(saved["avatar"]["breed"], "maine_coon");
    assert_eq!(saved["avatar"]["color"], "lilac");

    // Two changes at once do not overwrite each other.
    let ((guest, _), ()) = tokio::join!(
        chat.join("alice", "a new room"),
        update(UpdateProfileRequest {
            display_name: Some("Alice".to_string()),
            avatar: None,
        })
    );
    guest.leave().await;
    let state = chat.server.persistence.load_state().await.unwrap();
    assert!(state.rooms.contains_key("a new room"));
    let name = state.user_profiles["alice"].display_name.as_deref();
    assert_eq!(name, Some("Alice"));
}
