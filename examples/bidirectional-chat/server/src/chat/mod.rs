//! The chat: a channel for each room, and REST for the rest.

use crate::{
    config::{ChatConfig, RateLimitConfig},
    persistence::{PersistedMessage, PersistedRoom, PersistedState, PersistenceManager},
};
use anyhow::Result;
use bidirectional_chat_api::{ChatRoomChannel, ChatRoomIncoming, ChatTrait, RoomEvent};
use jiff::Timestamp;
use ras_auth_core::AuthenticatedUser;
use ras_channel_core::{ChannelError, ChannelResult};
use rate_limit::RateLimit;
use rooms::{Membership, RoomIsFull, Rooms};
use std::{collections::HashSet, future::pending, sync::Arc, time::Duration};
use tokio::{
    sync::Mutex,
    time::{Instant, sleep_until},
};
use tracing::{debug, error, info};

mod conversions;
mod profiles;
mod rate_limit;
mod rest;
mod rooms;

/// How long a user counts as typing after the last sign of it.
const TYPING_FOR: Duration = Duration::from_secs(5);

/// Clones share the rooms.
#[derive(Clone)]
pub(crate) struct ChatServer {
    rooms: Arc<Rooms>,
    /// What is on disk. The lock keeps two changes from overwriting each other.
    saved: Arc<Mutex<PersistedState>>,
    persistence: Arc<PersistenceManager>,
    rate_limit: Arc<RateLimit>,
    config: Arc<ChatConfig>,
}

impl ChatServer {
    pub(crate) async fn new(config: ChatConfig, rate_limit: RateLimitConfig) -> Result<Self> {
        let persistence = PersistenceManager::new(&config.data_dir);
        persistence.init().await?;
        let mut saved = persistence.load_state().await?;

        if saved.rooms.is_empty() && !config.default_rooms.is_empty() {
            for room in &config.default_rooms {
                let room = new_room(&room.id, &room.name);
                saved.rooms.insert(room.id.clone(), room);
            }
            persistence.save_state(&saved).await?;
        }
        info!(rooms = saved.rooms.len(), "chat server ready");

        let rooms = saved.rooms.values();
        let rooms = rooms.map(|room| (room.id.clone(), room.name.clone()));
        Ok(Self {
            rooms: Arc::new(Rooms::new(rooms, saved.next_message_id)),
            saved: Arc::new(Mutex::new(saved)),
            persistence: Arc::new(persistence),
            rate_limit: Arc::new(RateLimit::new(rate_limit)),
            config: Arc::new(config),
        })
    }

    /// Enters a room. The inner error is for the user.
    async fn join(
        &self,
        user: &AuthenticatedUser,
        room_id: &str,
        channel: &ChatRoomChannel,
    ) -> Result<Result<Membership, String>, ChannelError> {
        let max = self.config.max_room_name_length;
        if room_id.chars().count() > max {
            return Ok(Err(format!("A room name has at most {max} characters")));
        }
        // The name becomes a file name.
        if !room_id
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_'))
        {
            let rule = "A room name has letters, digits, spaces, dashes and underscores";
            return Ok(Err(rule.to_string()));
        }

        let max = self.config.max_users_per_room;
        let joined = self
            .rooms
            .join(room_id, &user.user_id, max, channel.sender());
        let membership = match joined {
            Ok(membership) => membership,
            Err(RoomIsFull) => return Ok(Err(format!("The room is full, with {max} users"))),
        };

        let mut saved = self.saved.lock().await;
        if !saved.rooms.contains_key(room_id) {
            let mut changed = saved.clone();
            let room = new_room(room_id, room_id);
            changed.rooms.insert(room.id.clone(), room);
            let result = self.persistence.save_state(&changed).await;
            result.map_err(ChannelError::internal)?;
            *saved = changed;
        }
        Ok(Ok(membership))
    }

    /// Sends a message to the room. The error is for the user.
    async fn say(&self, membership: &Membership, text: String) -> Result<(), String> {
        let max = self.config.max_message_length;
        if text.chars().count() > max {
            return Err(format!("A message has at most {max} characters"));
        }
        if let Err(limit) = self.rate_limit.count(membership.username()) {
            return Err(format!("You can send {limit} messages in a minute"));
        }
        let posted = membership.say(&text);
        let message = PersistedMessage {
            id: posted.id,
            room_id: membership.room_id().to_string(),
            username: membership.username().to_string(),
            text,
            timestamp: posted.at,
        };
        // The room has seen the message, so there is nothing to tell the user.
        if let Err(error) = self
            .persistence
            .append_message(membership.room_id(), &message)
            .await
        {
            error!(
                message_id = message.id,
                "could not save a message: {error:#}"
            );
        }
        Ok(())
    }
}

impl ChatTrait for ChatServer {
    async fn room(
        &self,
        user: &AuthenticatedUser,
        room_id: String,
        mut channel: ChatRoomChannel,
    ) -> ChannelResult {
        // Dropping it leaves the room.
        let membership = match self.join(user, &room_id, &channel).await? {
            Ok(membership) => membership,
            Err(reason) => {
                debug!(user = %user.user_id, reason, "did not enter a room");
                channel.send(RoomEvent::Rejected { reason }).await?;
                return Ok(());
            }
        };

        let mut typing_until = None;
        loop {
            tokio::select! {
                message = channel.recv() => match message {
                    Some(ChatRoomIncoming::Say(text)) => {
                        typing_until = None;
                        if let Err(reason) = self.say(&membership, text).await {
                            channel.send(RoomEvent::Rejected { reason }).await?;
                        }
                    }
                    Some(ChatRoomIncoming::StartTyping) => {
                        typing_until = Some(Instant::now() + TYPING_FOR);
                        membership.set_typing(true);
                    }
                    Some(ChatRoomIncoming::StopTyping) => {
                        typing_until = None;
                        membership.set_typing(false);
                    }
                    None => return Ok(()),
                },
                () = until(typing_until) => {
                    typing_until = None;
                    membership.set_typing(false);
                }
            }
        }
    }
}

/// Waits for a moment, or for ever.
async fn until(moment: Option<Instant>) {
    match moment {
        Some(moment) => sleep_until(moment).await,
        None => pending().await,
    }
}

fn new_room(id: &str, name: &str) -> PersistedRoom {
    PersistedRoom {
        id: id.to_string(),
        name: name.to_string(),
        created_at: Timestamp::now(),
        users: HashSet::new(),
    }
}

#[cfg(test)]
mod tests;
