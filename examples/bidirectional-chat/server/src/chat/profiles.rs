use super::{ChatServer, conversions::*};
use crate::persistence::{PersistedCatAvatar, PersistedUserProfile};
use anyhow::Result;
use bidirectional_chat_api::rest::{UpdateProfileRequest, UserProfile};
use jiff::Timestamp;

/// The profile of a user who has not saved one.
fn default_profile(username: &str) -> PersistedUserProfile {
    PersistedUserProfile {
        username: username.to_string(),
        display_name: None,
        avatar: PersistedCatAvatar {
            breed: "tabby".to_string(),
            color: "orange".to_string(),
            expression: "happy".to_string(),
        },
        created_at: Timestamp::now(),
        last_seen: Timestamp::now(),
    }
}

impl ChatServer {
    pub(super) async fn profile(&self, username: &str) -> UserProfile {
        let saved = self.saved.lock().await;
        match saved.user_profiles.get(username) {
            Some(profile) => user_profile_from_persisted(profile),
            None => user_profile_from_persisted(&default_profile(username)),
        }
    }

    pub(super) async fn update_profile(
        &self,
        username: &str,
        request: UpdateProfileRequest,
    ) -> Result<UserProfile> {
        let mut saved = self.saved.lock().await;
        let mut profile = saved
            .user_profiles
            .get(username)
            .cloned()
            .unwrap_or_else(|| default_profile(username));
        if let Some(display_name) = request.display_name {
            profile.display_name = Some(display_name);
        }
        if let Some(avatar) = request.avatar {
            profile.avatar = PersistedCatAvatar {
                breed: persisted_cat_breed(avatar.breed).to_string(),
                color: persisted_cat_color(avatar.color).to_string(),
                expression: persisted_cat_expression(avatar.expression).to_string(),
            };
        }
        profile.last_seen = Timestamp::now();

        let mut changed = saved.clone();
        changed
            .user_profiles
            .insert(username.to_string(), profile.clone());
        self.persistence.save_state(&changed).await?;
        *saved = changed;
        Ok(user_profile_from_persisted(&profile))
    }
}
