//! The REST side of the chat.

use super::ChatServer;
use bidirectional_chat_api::{RoomEvent, rest::*};
use jiff::Timestamp;
use ras_auth_core::AuthenticatedUser;
use ras_rest_core::{RestError, RestResponse, RestResult};
use tracing::info;

#[async_trait::async_trait]
impl ChatApiTrait for ChatServer {
    async fn get_rooms(&self, _user: &AuthenticatedUser) -> RestResult<ListRoomsResponse> {
        let rooms = self.rooms.list();
        Ok(RestResponse::ok(ListRoomsResponse { rooms }))
    }

    async fn get_profiles_by_username(
        &self,
        _user: &AuthenticatedUser,
        username: String,
    ) -> RestResult<UserProfile> {
        Ok(RestResponse::ok(self.profile(&username).await))
    }

    async fn put_profile(
        &self,
        user: &AuthenticatedUser,
        request: UpdateProfileRequest,
    ) -> RestResult<UserProfile> {
        match self.update_profile(&user.user_id, request).await {
            Ok(profile) => Ok(RestResponse::ok(profile)),
            Err(error) => Err(RestError::with_internal(
                500,
                "Internal server error",
                std::io::Error::other(format!("{error:#}")),
            )),
        }
    }

    async fn post_users_by_username_kick(
        &self,
        user: &AuthenticatedUser,
        username: String,
        request: KickUserRequest,
    ) -> RestResult<()> {
        if !self.rooms.kick(&username, &request.reason) {
            return Err(RestError::not_found("The user is in no room"));
        }
        info!(moderator = %user.user_id, %username, "kicked a user");
        Ok(RestResponse::ok(()))
    }

    async fn post_announcements(
        &self,
        user: &AuthenticatedUser,
        request: AnnouncementRequest,
    ) -> RestResult<()> {
        self.rooms.tell_all(&RoomEvent::Announcement {
            message: request.message,
            level: request.level,
            timestamp: Timestamp::now().to_string(),
        });
        info!(admin = %user.user_id, "sent an announcement");
        Ok(RestResponse::ok(()))
    }
}
