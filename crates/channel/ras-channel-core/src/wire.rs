//! How messages become WebSocket frames.

use bytes::Bytes;
use serde::{Serialize, de::DeserializeOwned};
use std::error::Error;

/// The WebSocket subprotocol the server selects. A browser refuses a connection when it offered
/// protocols and the server selects none of them.
pub const SUBPROTOCOL: &str = "ras-channel";

/// Prefix of the subprotocol that carries a bearer token.
///
/// A browser cannot set headers on a WebSocket, so a page offers `ras-channel` and
/// `bearer.<token>`. The server never sends the token back.
pub const TOKEN_SUBPROTOCOL_PREFIX: &str = "bearer.";

/// The payload of one WebSocket message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame {
    /// A text message.
    Text(String),
    /// A binary message.
    Binary(Bytes),
}

/// The encoding of a service's messages. [`Json`] unless the service definition names another.
///
/// A codec that is not self-describing, such as one that leaves out field names, makes every
/// change to a message type a breaking change for the other side.
pub trait Codec: Send + Sync + 'static {
    /// Encodes one message.
    fn encode<T: Serialize>(message: &T) -> Result<Frame, Box<dyn Error + Send + Sync>>;

    /// Decodes one message. The error text is logged, and never sent.
    fn decode<T: DeserializeOwned>(frame: &Frame) -> Result<T, Box<dyn Error + Send + Sync>>;
}

/// JSON in text frames. JSON in a binary frame is accepted as well.
#[derive(Debug, Clone, Copy)]
pub struct Json;

impl Codec for Json {
    fn encode<T: Serialize>(message: &T) -> Result<Frame, Box<dyn Error + Send + Sync>> {
        Ok(Frame::Text(serde_json::to_string(message)?))
    }

    fn decode<T: DeserializeOwned>(frame: &Frame) -> Result<T, Box<dyn Error + Send + Sync>> {
        Ok(match frame {
            Frame::Text(text) => serde_json::from_str(text)?,
            Frame::Binary(bytes) => serde_json::from_slice(bytes)?,
        })
    }
}
