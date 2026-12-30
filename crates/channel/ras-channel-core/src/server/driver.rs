//! Runs one connection: the socket, the checks that repeat, and the handler.

use super::{
    ChannelConfig, ChannelError, ChannelResult, ChannelSender, Shutdown, channel::Channel,
    pace::Pace, spread::between,
};
use crate::{CloseReason, Codec, Frame, Refusal, RefusalReason};
use axum::extract::ws::{CloseFrame, Message};
use futures_util::{Sink, SinkExt, Stream, StreamExt};
use ras_auth_core::{Caller, sanitize_log_detail};
use serde::{Serialize, de::DeserializeOwned};
use std::{error::Error, future::Future, pin::pin, sync::Arc, time::Duration};
use tokio::{
    sync::{RwLock, mpsc},
    time::{Instant, MissedTickBehavior, interval_at, sleep, sleep_until, timeout, timeout_at},
};
use tokio_tungstenite::tungstenite::{self, error::ProtocolError};

/// How long a client gets to answer the close frame. Closing the socket before that could reset
/// the connection, and the client would not learn the reason.
const LINGER: Duration = Duration::from_secs(1);

/// The checks of one connection, as the generated server implements them.
pub trait Guard: Send + Sync + 'static {
    /// The messages the client sends.
    type Incoming: DeserializeOwned + Send + Sync + 'static;
    /// The messages the server sends.
    type Outgoing: Serialize + Send + 'static;
    /// How both are encoded.
    type Codec: Codec;

    /// The name of the channel in logs.
    const OPERATION: &'static str;

    /// The name of a message in the service definition.
    fn name(message: &Self::Incoming) -> &'static str;

    /// Whether the caller may send this message now.
    fn admit(
        &self,
        caller: &Caller,
        message: &Self::Incoming,
    ) -> impl Future<Output = Result<(), RefusalReason>> + Send;

    /// Tells the client about a refused message. `None` for a channel that receives nothing,
    /// which closes when the client sends something anyway.
    fn refuse(refusal: Refusal) -> Option<Self::Outgoing>;

    /// Repeats the checks the connection was opened with, and gives the caller as it is by now.
    /// [`CloseReason::Unavailable`] means that they could not be made; they are tried again.
    fn recheck(&self, caller: &Caller) -> impl Future<Output = Result<Caller, CloseReason>> + Send;
}

/// Why the parts of a connection stopped running together.
enum Stop {
    /// The handler returned.
    Handler(ChannelResult),
    /// [`ChannelSender::close`] was called.
    Requested,
    /// The client closed the connection.
    ClosedByClient,
    /// The server stops.
    Shutdown,
    /// The connection must close, with nothing more sent or received.
    Cut(CloseReason),
    /// The connection is unusable.
    Lost,
}

/// Runs a connection until its handler is finished, or until the time to clean up is over.
///
/// The handler runs next to the socket and never blocks it: pings, rechecks and outgoing messages
/// go on while it waits for something. All of it is one task, so dropping this future drops the
/// handler too.
///
/// `checked_at` is when the caller was identified. The first recheck counts from there.
pub async fn run<G, S, E, H, F>(
    socket: S,
    guard: G,
    caller: Caller,
    checked_at: Instant,
    config: &ChannelConfig,
    shutdown: &Shutdown,
    handler: H,
) where
    G: Guard,
    S: Stream<Item = Result<Message, E>> + Sink<Message, Error = E> + Send,
    E: Error + Send + 'static,
    H: FnOnce(Channel<G::Incoming, G::Outgoing>) -> F,
    F: Future<Output = ChannelResult> + Send,
{
    let started = Instant::now();
    let user = caller
        .authenticated()
        .map(|user| sanitize_log_detail(&user.user_id));
    let user = user.as_deref().unwrap_or("anonymous");
    let operation = G::OPERATION;
    tracing::info!(operation, user, "channel opened");

    let (mut sink, mut stream) = socket.split();
    // One message at a time, so at most one is checked while the handler is still busy.
    let (to_handler, inbox) = mpsc::channel(1);
    let (queue, mut outbox) = mpsc::channel(config.queue);
    let (refusals, mut refused) = mpsc::channel(1);
    let (pinged, mut pongs) = mpsc::channel(1);
    let sender = ChannelSender::new(queue);
    let closing = sender.closing();
    let caller = RwLock::new(Arc::new(caller));
    let mut handler = pin!(handler(Channel::new(inbox, sender)));

    let stop = {
        let recheck = recheck(&guard, &caller, checked_at, config);
        let answers = Answers { refusals, pinged };
        let read = read(&guard, &caller, &mut stream, to_handler, answers, config);
        let write = write::<G, _>(&mut sink, &mut outbox, &mut refused, &mut pongs, config);
        tokio::select! {
            // A connection that lost its access closes before anything else happens on it.
            biased;
            reason = recheck => Stop::Cut(reason),
            () = closing.cancelled() => Stop::Requested,
            () = shutdown.reached() => Stop::Shutdown,
            result = &mut handler => Stop::Handler(result),
            stop = read => stop,
            stop = write => stop,
        }
    };

    let reason = match &stop {
        Stop::Handler(result) => reason_for(operation, user, result),
        Stop::Requested | Stop::ClosedByClient => CloseReason::Finished,
        Stop::Shutdown => CloseReason::GoingAway,
        Stop::Cut(reason) => *reason,
        Stop::Lost => CloseReason::Lost,
    };
    // Nothing more is queued. What is queued already is delivered only after an orderly end.
    outbox.close();
    if let Stop::Cut(_) = stop {
        closing.cancel();
    }
    let drain = matches!(stop, Stop::Handler(_) | Stop::Requested | Stop::Shutdown);
    // Takes both halves, so the socket is gone when this is done, and not when the handler is.
    let hang_up = async move {
        let (mut sink, mut stream) = (sink, stream);
        if reason == CloseReason::Lost {
            return;
        }
        let goodbye = async {
            while drain && let Some(message) = outbox.recv().await {
                match encode::<G>(&message) {
                    Some(message) => sink.send(message).await?,
                    None => break,
                }
            }
            let frame = CloseFrame {
                code: reason.code(),
                reason: reason.to_string().into(),
            };
            sink.send(Message::Close(Some(frame))).await?;
            sink.close().await
        };
        if let Ok(Ok(())) = timeout(config.write_timeout, goodbye).await {
            let answer = async { while let Some(Ok(_)) = stream.next().await {} };
            let _ = timeout(LINGER, answer).await;
        }
    };
    let clean_up = async {
        if let Stop::Handler(_) = stop {
            return;
        }
        match timeout(config.handler_grace, handler).await {
            Ok(result) => {
                reason_for(operation, user, &result);
            }
            Err(_) => tracing::warn!(
                operation,
                user,
                "dropped a channel handler that went on after its connection ended"
            ),
        }
    };
    tokio::join!(hang_up, clean_up);
    tracing::info!(operation, user, %reason, seconds = started.elapsed().as_secs(), "channel closed");
}

/// The close reason for what a handler returned. Logs what the client does not get to see.
fn reason_for(operation: &str, user: &str, result: &ChannelResult) -> CloseReason {
    use ras_auth_core::AccessError;
    match result {
        Ok(()) | Err(ChannelError::Closed(_)) => CloseReason::Finished,
        Err(ChannelError::Access(error @ (AccessError::NotFound | AccessError::Forbidden))) => {
            tracing::warn!(operation, user, reason = %error, "channel handler denied access");
            CloseReason::Denied
        }
        Err(error) => {
            tracing::error!(operation, user, error = %sanitize_log_detail(&error.to_string()), "channel handler failed");
            CloseReason::Failed
        }
    }
}

/// Repeats the checks of the connection until one fails, or until none could be made for too long.
async fn recheck<G: Guard>(
    guard: &G,
    caller: &RwLock<Arc<Caller>>,
    // What is known about the session is as old as the start of the check that told it.
    mut checked_at: Instant,
    config: &ChannelConfig,
) -> CloseReason {
    let every = config.recheck_every;
    loop {
        sleep_until(checked_at + between(every / 2, every * 3 / 4)).await;
        let deadline = checked_at + every + config.outage_grace;
        let mut pause = every / 8;
        checked_at = loop {
            let started = Instant::now();
            let current = caller.read().await.clone();
            // A provider that hangs must not keep a revoked session connected.
            let answer = timeout_at(deadline.min(started + every / 4), guard.recheck(&current));
            match answer.await {
                Ok(Ok(checked)) => {
                    *caller.write().await = Arc::new(checked);
                    break started;
                }
                Ok(Err(reason)) if reason != CloseReason::Unavailable => return reason,
                _ => {}
            }
            let now = Instant::now();
            if now >= deadline {
                tracing::error!(
                    operation = G::OPERATION,
                    "closed a channel whose session could not be checked for too long"
                );
                return CloseReason::Unavailable;
            }
            sleep_until(deadline.min(now + between(pause / 2, pause))).await;
            pause = (pause * 2).min(every / 2);
        };
    }
}

/// Whether a read failed because the connection is gone, and not because of what the client sent.
fn is_lost(error: &(dyn Error + 'static)) -> bool {
    use tungstenite::Error::{AlreadyClosed, ConnectionClosed, Io, Protocol};
    match error.downcast_ref() {
        Some(
            Io(_)
            | ConnectionClosed
            | AlreadyClosed
            | Protocol(ProtocolError::ResetWithoutClosingHandshake),
        ) => true,
        Some(_) => false,
        // axum wraps the error of the library.
        None => error.source().is_some_and(is_lost),
    }
}

/// What the reader asks the writer to send.
struct Answers<M> {
    refusals: mpsc::Sender<M>,
    /// The library queued the answer to a ping, and it has to leave.
    pinged: mpsc::Sender<()>,
}

/// Reads messages, checks each, and passes it to the handler.
async fn read<G, S, E>(
    guard: &G,
    caller: &RwLock<Arc<Caller>>,
    stream: &mut S,
    to_handler: mpsc::Sender<G::Incoming>,
    answers: Answers<G::Outgoing>,
    config: &ChannelConfig,
) -> Stop
where
    G: Guard,
    S: Stream<Item = Result<Message, E>> + Unpin,
    E: Error + 'static,
{
    let mut pace = Pace::new(config);
    loop {
        pace.wait().await;
        // The clock runs only while the server listens. A handler that is slow to take a message
        // does not make the client look silent.
        let frame = match timeout(config.idle_timeout, stream.next()).await {
            Err(_) => return Stop::Cut(CloseReason::Idle),
            Ok(None) => return Stop::Lost,
            Ok(Some(Err(error))) if is_lost(&error) => return Stop::Lost,
            Ok(Some(Err(error))) => {
                tracing::warn!(
                    operation = G::OPERATION,
                    detail = %sanitize_log_detail(&error.to_string()),
                    "could not read from a channel"
                );
                return Stop::Cut(CloseReason::Unreadable);
            }
            Ok(Some(Ok(Message::Pong(_)))) => continue,
            Ok(Some(Ok(Message::Ping(_)))) => {
                // The library queues an answer to every ping it reads, without a limit. So nothing
                // more is read until the answer is out: a client that sends pings and does not read
                // would fill the memory.
                let _ = answers.pinged.send(()).await;
                continue;
            }
            Ok(Some(Ok(Message::Close(_)))) => return Stop::ClosedByClient,
            Ok(Some(Ok(Message::Text(text)))) => Frame::Text(text.as_str().to_owned()),
            Ok(Some(Ok(Message::Binary(bytes)))) => Frame::Binary(bytes),
        };

        let refusal = match G::Codec::decode::<G::Incoming>(&frame) {
            Err(error) => {
                tracing::warn!(
                    operation = G::OPERATION,
                    detail = %sanitize_log_detail(&error.to_string()),
                    "refused a channel message that does not decode"
                );
                Refusal::new(None, RefusalReason::Unreadable)
            }
            Ok(message) => {
                // The handler may have dropped the channel and still be running.
                let Ok(place) = to_handler.reserve().await else {
                    continue;
                };
                let current = caller.read().await.clone();
                match guard.admit(&current, &message).await {
                    Ok(()) => {
                        place.send(message);
                        continue;
                    }
                    Err(reason) => Refusal::new(Some(G::name(&message)), reason),
                }
            }
        };
        match G::refuse(refusal) {
            Some(message) => {
                // The writer keeps the receiver for as long as this runs.
                let _ = answers.refusals.send(message).await;
            }
            None => return Stop::Cut(CloseReason::NothingAccepted),
        }
    }
}

/// Writes queued messages, refusals, pings and the answers to pings.
async fn write<G, S>(
    sink: &mut S,
    outbox: &mut mpsc::Receiver<G::Outgoing>,
    refused: &mut mpsc::Receiver<G::Outgoing>,
    pongs: &mut mpsc::Receiver<()>,
    config: &ChannelConfig,
) -> Stop
where
    G: Guard,
    S: Sink<Message> + Unpin,
{
    let mut pings = interval_at(Instant::now() + config.ping_every, config.ping_every);
    pings.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        let message = tokio::select! {
            Some(message) = outbox.recv() => encode::<G>(&message),
            Some(message) = refused.recv() => encode::<G>(&message),
            _ = pings.tick() => Some(Message::Ping(Default::default())),
            Some(()) = pongs.recv() => {
                match timeout(config.write_timeout, sink.flush()).await {
                    Ok(Ok(())) => continue,
                    Ok(Err(_)) => return given_up().await,
                    Err(_) => return stopped_reading::<G>(),
                }
            }
        };
        let Some(message) = message else {
            return Stop::Cut(CloseReason::Failed);
        };
        match timeout(config.write_timeout, sink.send(message)).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => return given_up().await,
            Err(_) => return stopped_reading::<G>(),
        }
    }
}

/// Writing fails as soon as the client closed. The reader knows whether it said goodbye, and gets
/// a moment to say so.
async fn given_up() -> Stop {
    sleep(Duration::from_secs(1)).await;
    Stop::Lost
}

fn stopped_reading<G: Guard>() -> Stop {
    tracing::warn!(operation = G::OPERATION, "a channel client stopped reading");
    Stop::Lost
}

fn encode<G: Guard>(message: &G::Outgoing) -> Option<Message> {
    match G::Codec::encode(message) {
        Ok(Frame::Text(text)) => Some(Message::Text(text.into())),
        Ok(Frame::Binary(bytes)) => Some(Message::Binary(bytes)),
        Err(error) => {
            tracing::error!(
                operation = G::OPERATION,
                error = %sanitize_log_detail(&error.to_string()),
                "could not encode a channel message"
            );
            None
        }
    }
}

#[cfg(test)]
#[path = "driver_tests.rs"]
mod tests;
