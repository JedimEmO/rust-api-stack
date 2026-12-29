//! Opening channels, natively and in a browser.

#[cfg_attr(target_arch = "wasm32", path = "browser.rs")]
#[cfg_attr(not(target_arch = "wasm32"), path = "native.rs")]
mod socket;

pub use ras_transport_core::encode_path_segment;

use crate::{CloseReason, Codec};
use ras_transport_core::TransportError;
use serde::{Serialize, de::DeserializeOwned};
use socket::Socket;
use std::{fmt, marker::PhantomData};
use thiserror::Error;

/// The largest message a client accepts: 16 MiB.
const MAX_MESSAGE_SIZE: usize = 16 * 1024 * 1024;

/// Where a service is, and who is calling. The generated clients wrap one.
#[derive(Clone)]
pub struct ChannelClient {
    base_url: String,
    token: Option<String>,
}

/// Why a client operation failed.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum ClientError {
    /// The base URL or a path parameter cannot be used.
    #[error("invalid URL: {0}")]
    InvalidUrl(String),
    /// The bearer token has characters that cannot be sent.
    #[error("the bearer token cannot be sent")]
    InvalidToken,
    /// The server answered the request to open the channel with an HTTP error. A browser does
    /// not tell the page about it, and gives [`Connection`](Self::Connection) instead.
    #[error("the server refused the channel with status {status}: {message}")]
    Refused {
        /// The HTTP status.
        status: u16,
        /// The error message in the response.
        message: String,
    },
    /// The server could not be reached.
    #[error("could not connect: {0}")]
    Connection(String),
    /// The channel ended.
    #[error("the channel closed: {0}")]
    Closed(CloseReason),
    /// A message could not be encoded or decoded. The channel is still open.
    #[error("could not encode or decode a message: {0}")]
    Codec(Box<dyn std::error::Error + Send + Sync>),
}

impl From<TransportError> for ClientError {
    fn from(error: TransportError) -> Self {
        Self::InvalidUrl(error.to_string())
    }
}

impl fmt::Debug for ChannelClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChannelClient")
            .field("base_url", &self.base_url)
            .field("token", &self.token.as_ref().map(|_| "[REDACTED]"))
            .finish()
    }
}

impl ChannelClient {
    /// A client for the server at this URL, such as `https://api.example.com`.
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into(),
            token: None,
        }
    }

    /// Sets or removes the bearer token of the channels opened from here on.
    pub fn set_bearer_token(&mut self, token: Option<String>) {
        self.token = token;
    }

    /// Opens the channel at this path.
    pub async fn open<In, Out, C>(&self, path: &str) -> Result<Connection<In, Out, C>, ClientError>
    where
        In: Serialize,
        Out: DeserializeOwned,
        C: Codec,
    {
        let base = self.base_url.trim_end_matches('/');
        // An HTTP URL and its WebSocket URL differ in the scheme only.
        let base = match base.split_once("://") {
            Some(("http" | "ws", rest)) => format!("ws://{rest}"),
            Some(("https" | "wss", rest)) => format!("wss://{rest}"),
            _ => return Err(ClientError::InvalidUrl(self.base_url.clone())),
        };
        let url = format!("{base}{path}");
        Ok(Connection {
            socket: Socket::open(&url, self.token.as_deref()).await?,
            closed: None,
            types: PhantomData,
        })
    }
}

/// An open channel, as a client sees it: it sends the messages the service receives.
///
/// Keep calling [`recv`](Self::recv), also when you only send. That is what answers the pings of
/// the server in a native client, and the server closes a client that stays silent.
///
/// The connection is not opened again when it breaks. What a client has to do then, such as
/// loading what it missed, depends on the protocol.
pub struct Connection<In, Out, C> {
    socket: Socket,
    closed: Option<CloseReason>,
    types: PhantomData<fn(In, C) -> Out>,
}

impl<In, Out, C> Connection<In, Out, C>
where
    In: Serialize,
    Out: DeserializeOwned,
    C: Codec,
{
    /// Sends a message.
    pub async fn send(&mut self, message: In) -> Result<(), ClientError> {
        if let Some(reason) = self.closed {
            return Err(ClientError::Closed(reason));
        }
        let frame = C::encode(&message).map_err(ClientError::Codec)?;
        self.socket.send(frame).await
    }

    /// The next message from the server, or [`ClientError::Closed`] when the channel ended.
    ///
    /// Use it freely in `tokio::select!`: a call that is dropped loses no message.
    pub async fn recv(&mut self) -> Result<Out, ClientError> {
        if let Some(reason) = self.closed {
            return Err(ClientError::Closed(reason));
        }
        match self.socket.next().await {
            Ok(frame) => C::decode(&frame).map_err(ClientError::Codec),
            Err(reason) => {
                self.closed = Some(reason);
                Err(ClientError::Closed(reason))
            }
        }
    }

    /// Ends the channel. Messages that were sent before still arrive.
    pub async fn close(self) {
        self.socket.close().await;
    }
}

impl<In, Out, C> fmt::Debug for Connection<In, Out, C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Connection")
            .field("closed", &self.closed)
            .finish_non_exhaustive()
    }
}
