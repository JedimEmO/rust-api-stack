//! The handler's end of a connection.

use ras_auth_core::AccessError;
use thiserror::Error;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// The typed conversation with one client, as a handler sees it.
///
/// Every message from [`recv`](Self::recv) has passed the checks of the service definition.
#[derive(Debug)]
pub struct Channel<In, Out> {
    inbox: mpsc::Receiver<In>,
    sender: ChannelSender<Out>,
}

/// Sends to one client from anywhere: another task, or a list of the members of a room.
///
/// Clones share the connection. Holding one does not keep the connection open.
#[derive(Debug)]
pub struct ChannelSender<Out> {
    queue: mpsc::Sender<Out>,
    /// Cancelled by [`close`](Self::close), and by the runtime when the caller lost access.
    /// Nothing is received or queued after that.
    close: CancellationToken,
}

impl<Out> Clone for ChannelSender<Out> {
    fn clone(&self) -> Self {
        Self {
            queue: self.queue.clone(),
            close: self.close.clone(),
        }
    }
}

/// The connection has ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("the channel is closed")]
pub struct Closed;

/// Why [`ChannelSender::try_send`] did not queue a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum TrySendError<Out> {
    /// The client does not keep up, and its queue is full.
    #[error("the queue of the channel is full")]
    Full(Out),
    /// The connection has ended.
    #[error("the channel is closed")]
    Closed(Out),
}

/// How a handler ends its channel.
pub type ChannelResult = Result<(), ChannelError>;

/// Why a handler gave up.
#[derive(Debug, Error)]
pub enum ChannelError {
    /// The connection ended first. This is an ordinary end, and `send(..).await?` gives it.
    #[error(transparent)]
    Closed(#[from] Closed),
    /// The caller may not go on. The client sees that access was denied.
    #[error(transparent)]
    Access(#[from] AccessError),
    /// A failure of the server. It is logged, and the client sees only that something failed.
    #[error("{0}")]
    Internal(Box<dyn std::error::Error + Send + Sync>),
}

impl ChannelError {
    /// A failure of the server.
    pub fn internal(error: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> Self {
        Self::Internal(error.into())
    }
}

impl<In, Out> Channel<In, Out> {
    pub(super) fn new(inbox: mpsc::Receiver<In>, sender: ChannelSender<Out>) -> Self {
        Self { inbox, sender }
    }

    /// A channel without a connection, and the client's end of it. For tests of a handler.
    ///
    /// ```rust
    /// # use ras_channel_core::{Channel, ChannelResult};
    /// async fn echo(mut channel: Channel<u32, u32>) -> ChannelResult {
    ///     while let Some(number) = channel.recv().await {
    ///         channel.send(number * 2).await?;
    ///     }
    ///     Ok(())
    /// }
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let (channel, mut peer) = Channel::detached(8);
    /// let handler = tokio::spawn(echo(channel));
    /// peer.send(21).await.unwrap();
    /// assert_eq!(peer.recv().await, Some(42));
    /// drop(peer);
    /// assert!(handler.await.unwrap().is_ok());
    /// # }
    /// ```
    pub fn detached(queue: usize) -> (Self, Peer<In, Out>) {
        let (to_handler, inbox) = mpsc::channel(queue.max(1));
        let (to_client, outbox) = mpsc::channel(queue.max(1));
        let sender = ChannelSender::new(to_client);
        let close = sender.close.clone();
        let channel = Self::new(inbox, sender);
        let peer = Peer {
            to_handler,
            outbox,
            close,
        };
        (channel, peer)
    }

    /// The next message, or `None` when the connection has ended.
    ///
    /// Use it freely in `tokio::select!`: a call that is dropped loses no message.
    pub async fn recv(&mut self) -> Option<In> {
        tokio::select! {
            biased;
            () = self.sender.close.cancelled() => None,
            message = self.inbox.recv() => message,
        }
    }

    /// Sends a message. Waits while the queue is full.
    pub async fn send(&self, message: Out) -> Result<(), Closed> {
        self.sender.send(message).await
    }

    /// A sender for this connection that can be stored and cloned.
    pub fn sender(&self) -> ChannelSender<Out> {
        self.sender.clone()
    }
}

impl<Out> ChannelSender<Out> {
    pub(super) fn new(queue: mpsc::Sender<Out>) -> Self {
        Self {
            queue,
            close: CancellationToken::new(),
        }
    }

    pub(super) fn closing(&self) -> CancellationToken {
        self.close.clone()
    }

    /// Sends a message. Waits while the queue is full.
    ///
    /// One slow client makes the caller wait. To reach many clients, use
    /// [`try_send`](Self::try_send), and [`close`](Self::close) the ones that do not keep up.
    pub async fn send(&self, message: Out) -> Result<(), Closed> {
        if self.close.is_cancelled() {
            return Err(Closed);
        }
        self.queue.send(message).await.map_err(|_| Closed)
    }

    /// Queues a message, or gives it back when the client does not keep up.
    pub fn try_send(&self, message: Out) -> Result<(), TrySendError<Out>> {
        if self.close.is_cancelled() {
            return Err(TrySendError::Closed(message));
        }
        self.queue.try_send(message).map_err(|error| match error {
            mpsc::error::TrySendError::Full(message) => TrySendError::Full(message),
            mpsc::error::TrySendError::Closed(message) => TrySendError::Closed(message),
        })
    }

    /// Ends the connection, after the messages that are already queued. The handler's next `recv`
    /// gives `None`.
    pub fn close(&self) {
        self.close.cancel();
    }

    /// Whether the connection has ended, or was asked to.
    pub fn is_closed(&self) -> bool {
        self.close.is_cancelled() || self.queue.is_closed()
    }
}

/// The client's end of a [`Channel::detached`]. Dropping it ends the connection.
#[derive(Debug)]
pub struct Peer<In, Out> {
    to_handler: mpsc::Sender<In>,
    outbox: mpsc::Receiver<Out>,
    close: CancellationToken,
}

impl<In, Out> Peer<In, Out> {
    /// Sends a message to the handler, without the checks of a service definition.
    pub async fn send(&self, message: In) -> Result<(), Closed> {
        self.to_handler.send(message).await.map_err(|_| Closed)
    }

    /// The next message from the server. `None` after the handler dropped the channel, or after
    /// [`ChannelSender::close`] and the messages queued before it.
    pub async fn recv(&mut self) -> Option<Out> {
        tokio::select! {
            biased;
            message = self.outbox.recv() => message,
            () = self.close.cancelled() => self.outbox.try_recv().ok(),
        }
    }
}
