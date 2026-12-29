//! What the chat offers over REST: the room list, profiles, and the work of moderators and admins.

use ras_rest_macro::rest_service;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct UserProfile {
    pub username: String,
    pub display_name: Option<String>,
    pub avatar: CatAvatar,
    pub created_at: String,
    pub last_seen: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct CatAvatar {
    pub breed: CatBreed,
    pub color: CatColor,
    pub expression: CatExpression,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CatBreed {
    Tabby,
    Siamese,
    Persian,
    MaineCoon,
    BritishShorthair,
    Ragdoll,
    Sphynx,
    ScottishFold,
    Calico,
    Tuxedo,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CatColor {
    Orange,
    Black,
    White,
    Gray,
    Brown,
    Cream,
    Blue,
    Lilac,
    Cinnamon,
    Fawn,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CatExpression {
    Happy,
    Sleepy,
    Curious,
    Playful,
    Content,
    Alert,
    Grumpy,
    Loving,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct UpdateProfileRequest {
    pub display_name: Option<String>,
    pub avatar: Option<CatAvatar>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RoomInfo {
    pub room_id: String,
    pub room_name: String,
    /// The users in the room. A user with two connections counts once.
    pub user_count: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ListRoomsResponse {
    pub rooms: Vec<RoomInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct KickUserRequest {
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct AnnouncementRequest {
    pub message: String,
    pub level: AnnouncementLevel,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum AnnouncementLevel {
    Info,
    Warning,
    Error,
}

rest_service!({
    service_name: ChatApi,
    base_path: "/",
    openapi: true,
    feature_gated: true,
    serve_docs: false,
    endpoints: [
        GET WITH_PERMISSIONS(["user"]) rooms() -> ListRoomsResponse,
        GET WITH_PERMISSIONS(["user"]) profiles/{username: String}() -> UserProfile,
        /// Changes the profile of the caller.
        PUT WITH_PERMISSIONS(["user"]) profile(UpdateProfileRequest) -> UserProfile,
        /// Closes every connection of a user. They can come back.
        POST WITH_PERMISSIONS(["moderator"]) users/{username: String}/kick(KickUserRequest) -> (),
        /// Tells everybody in every room.
        POST WITH_PERMISSIONS(["admin"]) announcements(AnnouncementRequest) -> (),
    ]
});

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn cat_avatar_serializes_with_snake_case_wire_values() {
        let avatar = CatAvatar {
            breed: CatBreed::MaineCoon,
            color: CatColor::Blue,
            expression: CatExpression::Playful,
        };

        assert_eq!(
            serde_json::to_value(avatar).unwrap(),
            json!({
                "breed": "maine_coon",
                "color": "blue",
                "expression": "playful"
            })
        );
    }

    #[test]
    fn announcement_level_serializes_with_lowercase_wire_values() {
        let request = AnnouncementRequest {
            message: "maintenance window".to_string(),
            level: AnnouncementLevel::Warning,
        };

        assert_eq!(
            serde_json::to_value(request).unwrap(),
            json!({
                "message": "maintenance window",
                "level": "warning"
            })
        );
    }

    #[test]
    fn user_profile_serializes_optional_display_name_and_avatar() {
        let profile = UserProfile {
            username: "alice".to_string(),
            display_name: None,
            avatar: CatAvatar {
                breed: CatBreed::Tuxedo,
                color: CatColor::Black,
                expression: CatExpression::Curious,
            },
            created_at: "2026-05-23T12:00:00Z".to_string(),
            last_seen: "2026-05-23T12:30:00Z".to_string(),
        };

        assert_eq!(
            serde_json::to_value(profile).unwrap(),
            json!({
                "username": "alice",
                "display_name": null,
                "avatar": {
                    "breed": "tuxedo",
                    "color": "black",
                    "expression": "curious"
                },
                "created_at": "2026-05-23T12:00:00Z",
                "last_seen": "2026-05-23T12:30:00Z"
            })
        );
    }
}
