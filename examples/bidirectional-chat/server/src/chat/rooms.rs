//! Who is in which room, and what they hear.
//!
//! Nothing here waits: a change and the events about it happen under one lock, so everybody in a
//! room sees the same order. A member who does not keep up is disconnected.

use bidirectional_chat_api::{RoomEvent, rest::RoomInfo};
use jiff::Timestamp;
use ras_channel_core::{ChannelSender, TrySendError};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};
use tracing::warn;

pub(super) type Connection = ChannelSender<RoomEvent>;

pub(super) struct Rooms(Mutex<State>);

struct State {
    rooms: BTreeMap<String, Room>,
    next_member: u64,
    next_message: u64,
}

struct Room {
    name: String,
    members: Vec<Member>,
}

/// One connection. A user can have several in the same room.
struct Member {
    id: u64,
    username: String,
    typing: bool,
    connection: Connection,
}

/// A place in a room. Dropping it leaves the room, however the connection ended.
pub(super) struct Membership {
    rooms: Arc<Rooms>,
    room_id: String,
    member: u64,
    username: String,
}

/// A message as the room saw it.
pub(super) struct Posted {
    pub(super) id: u64,
    pub(super) at: Timestamp,
}

/// The room has its maximum of users.
#[derive(Debug)]
pub(super) struct RoomIsFull;

impl Rooms {
    pub(super) fn new(
        rooms: impl IntoIterator<Item = (String, String)>,
        next_message: u64,
    ) -> Self {
        let empty = |(id, name)| {
            let members = Vec::new();
            (id, Room { name, members })
        };
        Self(Mutex::new(State {
            rooms: rooms.into_iter().map(empty).collect(),
            next_member: 0,
            next_message,
        }))
    }

    pub(super) fn list(&self) -> Vec<RoomInfo> {
        let state = self.lock();
        let info = |(id, room): (&String, &Room)| RoomInfo {
            room_id: id.clone(),
            room_name: room.name.clone(),
            user_count: room.user_count(),
        };
        state.rooms.iter().map(info).collect()
    }

    /// Enters a room, and creates it if needed. At most `max_users` users fit; `0` is no limit.
    pub(super) fn join(
        self: &Arc<Self>,
        room_id: &str,
        username: &str,
        max_users: usize,
        connection: Connection,
    ) -> Result<Membership, RoomIsFull> {
        let mut state = self.lock();
        let member = state.next_member;
        state.next_member += 1;
        let room = state
            .rooms
            .entry(room_id.to_string())
            .or_insert_with(|| Room {
                name: room_id.to_string(),
                members: Vec::new(),
            });

        let users = room.users();
        let is_new = !users.contains(username);
        if is_new && max_users > 0 && users.len() >= max_users {
            return Err(RoomIsFull);
        }
        let joined = RoomEvent::Joined {
            room_name: room.name.clone(),
            existing_users: users.into_iter().map(str::to_string).collect(),
        };
        deliver(&connection, joined);
        room.members.push(Member {
            id: member,
            username: username.to_string(),
            typing: false,
            connection,
        });
        if is_new {
            let event = RoomEvent::UserJoined {
                username: username.to_string(),
                user_count: room.user_count(),
            };
            room.tell_others(username, &event);
        }
        Ok(Membership {
            rooms: Arc::clone(self),
            room_id: room_id.to_string(),
            member,
            username: username.to_string(),
        })
    }

    /// Closes every connection of a user. `false` when there is none.
    pub(super) fn kick(&self, username: &str, reason: &str) -> bool {
        let state = self.lock();
        let members = state.rooms.values().flat_map(|room| &room.members);
        let mut found = false;
        for member in members.filter(|member| member.username == username) {
            let reason = reason.to_string();
            deliver(&member.connection, RoomEvent::Kicked { reason });
            member.connection.close();
            found = true;
        }
        found
    }

    /// Tells everybody in every room.
    pub(super) fn tell_all(&self, event: &RoomEvent) {
        for room in self.lock().rooms.values() {
            room.tell(event);
        }
    }

    /// The state stays consistent if a holder of the lock panics, so the lock stays usable.
    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Membership {
    pub(super) fn room_id(&self) -> &str {
        &self.room_id
    }

    pub(super) fn username(&self) -> &str {
        &self.username
    }

    /// Sends a message to everybody in the room, the author included.
    pub(super) fn say(&self, text: &str) -> Posted {
        self.set_typing(false);
        let mut state = self.rooms.lock();
        let id = state.next_message;
        state.next_message += 1;
        let at = Timestamp::now();
        if let Some(room) = state.rooms.get(&self.room_id) {
            room.tell(&RoomEvent::Message {
                message_id: id,
                username: self.username.clone(),
                text: text.to_string(),
                timestamp: at.to_string(),
            });
        }
        Posted { id, at }
    }

    /// Tells the others when the user starts or stops typing.
    pub(super) fn set_typing(&self, typing: bool) {
        let mut state = self.rooms.lock();
        let Some(room) = state.rooms.get_mut(&self.room_id) else {
            return;
        };
        let mut members = room.members.iter_mut();
        let Some(member) = members.find(|member| member.id == self.member) else {
            return;
        };
        if std::mem::replace(&mut member.typing, typing) != typing {
            let username = self.username.clone();
            let event = if typing {
                RoomEvent::TypingStarted { username }
            } else {
                RoomEvent::TypingStopped { username }
            };
            room.tell_others(&self.username, &event);
        }
    }
}

impl Drop for Membership {
    fn drop(&mut self) {
        self.set_typing(false);
        let mut state = self.rooms.lock();
        let Some(room) = state.rooms.get_mut(&self.room_id) else {
            return;
        };
        room.members.retain(|member| member.id != self.member);
        if !room.users().contains(self.username.as_str()) {
            room.tell(&RoomEvent::UserLeft {
                username: self.username.clone(),
                user_count: room.user_count(),
            });
        }
    }
}

impl Room {
    fn users(&self) -> BTreeSet<&str> {
        let names = self.members.iter().map(|member| member.username.as_str());
        names.collect()
    }

    fn user_count(&self) -> u32 {
        self.users().len() as u32
    }

    fn tell(&self, event: &RoomEvent) {
        for member in &self.members {
            deliver(&member.connection, event.clone());
        }
    }

    fn tell_others(&self, username: &str, event: &RoomEvent) {
        for member in &self.members {
            if member.username != username {
                deliver(&member.connection, event.clone());
            }
        }
    }
}

/// Queues an event. One slow client must not hold up the room, so it is disconnected instead.
fn deliver(connection: &Connection, event: RoomEvent) {
    if let Err(TrySendError::Full(_)) = connection.try_send(event) {
        warn!("disconnected a chat client that does not keep up");
        connection.close();
    }
}
