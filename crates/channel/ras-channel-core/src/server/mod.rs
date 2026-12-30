//! Serving channels from an axum router.
//!
//! A handler works with [`Channel`]. The other items are what the generated server is made of.

mod channel;
mod config;
mod driver;
mod handshake;
mod pace;
mod shutdown;
mod slots;
mod spread;

pub use channel::{
    Channel, ChannelError, ChannelResult, ChannelSender, Closed, Peer, TrySendError,
};
pub use config::ChannelConfig;
pub use driver::{Guard, run};
pub use handshake::{ChannelServer, Handshake, Requirement, Session};
pub use shutdown::Shutdown;

/// What the generated server names, so that an API crate needs no axum of its own.
#[doc(hidden)]
pub mod __private {
    pub use axum::{Router, extract::Request, extract::State, response::Response, routing::any};
    pub use tracing;
}
