//! The runtime behind the `channel_service!` macro: typed messages over a WebSocket, with the
//! authentication and access checks of the other Rust API Stack services.
//!
//! A service definition names the messages of a channel and who may send each of them. The
//! generated server admits a connection the way a REST endpoint admits a request, and checks each
//! message before the handler gets it. The handler owns the conversation: it receives a
//! [`Channel`] and runs until it returns.
//!
//! ```rust,ignore
//! async fn board(
//!     &self,
//!     user: &AuthenticatedUser,
//!     board: Board,
//!     board_id: BoardId,
//!     mut channel: LiveBoardChannel,
//! ) -> ChannelResult {
//!     let mut changes = self.changes(board_id).subscribe();
//!     loop {
//!         tokio::select! {
//!             message = channel.recv() => match message {
//!                 Some(LiveBoardIncoming::Move(card)) => self.move_card(user, card).await?,
//!                 None => return Ok(()),
//!             },
//!             Ok(change) = changes.recv() => channel.send(change).await?,
//!         }
//!     }
//! }
//! ```
//!
//! # What the runtime does while a handler runs
//!
//! - It authenticates the caller again at an interval, and repeats the access check of the
//!   channel. A connection that would not be admitted again is closed.
//! - It limits message sizes, queued messages, and connections per caller.
//! - It pings the client, and closes a connection that stays silent.
//!
//! # Features
//!
//! - `server`: [`server`], for axum.
//! - `client`: [`client`], native and in the browser.
//! - `rustls`, `rustls-no-provider`: `wss://` in the native client, with and without the ring
//!   crypto provider.

#![warn(missing_docs)]

#[cfg(feature = "client")]
pub mod client;
mod close;
mod refusal;
#[cfg(all(feature = "server", not(target_arch = "wasm32")))]
pub mod server;
mod wire;

pub use close::CloseReason;
pub use refusal::{Refusal, RefusalReason};
pub use wire::{Codec, Frame, Json, SUBPROTOCOL, TOKEN_SUBPROTOCOL_PREFIX};

#[cfg(feature = "client")]
pub use client::{ChannelClient, ClientError, Connection};
#[cfg(all(feature = "server", not(target_arch = "wasm32")))]
pub use server::{
    Channel, ChannelConfig, ChannelError, ChannelResult, ChannelSender, Closed, Peer, Shutdown,
    TrySendError,
};

/// The authentication types, as the generated code names them.
pub use ras_auth_core as auth;
