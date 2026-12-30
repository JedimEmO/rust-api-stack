//! The contract of the chat example: the messages in a room, and the REST endpoints around it.

pub mod auth;
pub mod rest;

use ras_channel_core::Refusal;
use ras_channel_macro::channel_service;
use rest::AnnouncementLevel;
use serde::{Deserialize, Serialize};

/// What the server sends in a room.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RoomEvent {
    /// The first event: you are in the room, with these other users.
    Joined {
        room_name: String,
        existing_users: Vec<String>,
    },
    /// Somebody wrote a message, possibly you.
    Message {
        message_id: u64,
        username: String,
        text: String,
        timestamp: String,
    },
    UserJoined {
        username: String,
        user_count: u32,
    },
    UserLeft {
        username: String,
        user_count: u32,
    },
    TypingStarted {
        username: String,
    },
    TypingStopped {
        username: String,
    },
    /// An admin has something to say to everybody.
    Announcement {
        message: String,
        level: AnnouncementLevel,
        timestamp: String,
    },
    /// A moderator closed your connections. The channel closes after this.
    Kicked {
        reason: String,
    },
    /// Your message or your entry broke a rule of the chat, such as a length limit. The channel
    /// closes after this if you were not in the room yet.
    Rejected {
        reason: String,
    },
    /// The server did not accept a message: it cannot read it, or you may not send it.
    Refused(Refusal),
}

impl From<Refusal> for RoomEvent {
    fn from(refusal: Refusal) -> Self {
        Self::Refused(refusal)
    }
}

channel_service!({
    service_name: Chat,
    base_path: "/",
    feature_gated: true,
    channels: [
        /// The conversation in a room. Opening the channel joins the room, and creates it if
        /// needed. Closing it leaves the room.
        WITH_PERMISSIONS(["user"]) room: rooms/{room_id: String}/live {
            receive: [
                /// Writes a message to everybody in the room.
                WITH_PERMISSIONS(["user"]) Say(String),
                /// You started typing. It holds for five seconds.
                WITH_PERMISSIONS(["user"]) StartTyping,
                WITH_PERMISSIONS(["user"]) StopTyping,
            ],
            send: RoomEvent,
        },
    ],
});

#[cfg(test)]
mod tests {
    use super::*;
    use ras_channel_core::RefusalReason;
    use serde_json::json;

    #[test]
    fn messages_have_a_type_and_their_data() {
        assert_eq!(
            serde_json::to_value(ChatRoomIncoming::Say("hello".to_string())).unwrap(),
            json!({ "type": "say", "data": "hello" })
        );
        assert_eq!(
            serde_json::to_value(ChatRoomIncoming::StartTyping).unwrap(),
            json!({ "type": "start_typing" })
        );
    }

    #[test]
    fn events_have_a_type_next_to_their_fields() {
        let event = RoomEvent::UserJoined {
            username: "alice".to_string(),
            user_count: 2,
        };
        assert_eq!(
            serde_json::to_value(event).unwrap(),
            json!({ "type": "user_joined", "username": "alice", "user_count": 2 })
        );
        let refusal = Refusal::new(Some("Say"), RefusalReason::Forbidden);
        assert_eq!(
            serde_json::to_value(RoomEvent::from(refusal)).unwrap(),
            json!({ "type": "refused", "message": "Say", "reason": "forbidden" })
        );
    }
}

#[cfg(test)]
mod permission_manifest_tests {
    use super::rest::{chatapi_permissions, generate_chatapi_permission_manifest};
    use super::*;
    use ras_permission_manifest::{
        AuthRequirementInfo, OperationKind, PermissionSet, TransportKind, WireTarget,
    };

    #[test]
    fn the_manifest_of_the_channel_lists_its_messages() {
        let manifest = generate_chat_permission_manifest();
        assert_eq!(manifest.transport, TransportKind::Channel);
        assert_eq!(manifest.operations.len(), 4);
        let say = &manifest.operations[1];
        assert_eq!(say.operation_id, "Chat.room.Say");
        assert_eq!(say.kind, OperationKind::ChannelMessage);
        assert_eq!(
            say.wire,
            WireTarget::Channel {
                path: "/rooms/{room_id}/live".to_string(),
                message: Some("Say".to_string()),
            }
        );
    }

    #[test]
    fn a_kick_needs_a_moderator() {
        let manifest = generate_chatapi_permission_manifest();
        let kick = manifest
            .operations
            .iter()
            .find(|operation| operation.operation_name == "post_users_by_username_kick")
            .expect("kick operation");
        assert_eq!(
            kick.auth,
            AuthRequirementInfo::Permissions {
                any_of: vec![ras_permission_manifest::PermissionGroupInfo {
                    all_of: vec!["moderator".to_string()],
                }],
            }
        );
    }

    #[test]
    fn the_constants_can_feed_token_permissions() {
        let permissions = PermissionSet::new()
            .with(chatapi_permissions::MODERATOR)
            .into_hash_set();
        let kick = chatapi_permissions::operations::POST_USERS_BY_USERNAME_KICK;
        assert!(kick.is_satisfied_by(&permissions));
        assert!(!chat_permissions::operations::ROOM_SAY.is_satisfied_by(&permissions));
    }
}
