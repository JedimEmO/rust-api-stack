//! Runs one connection: the socket, the checks that repeat, and the handler.

use super::{
    ChannelConfig, ChannelError, ChannelResult, ChannelSender, Shutdown, channel::Channel,
    spread::between,
};
use crate::{CloseReason, Codec, Frame, Refusal, RefusalReason};
use axum::extract::ws::{CloseFrame, Message};
use futures_util::{Sink, SinkExt, Stream, StreamExt};
use ras_auth_core::{Caller, sanitize_log_detail};
use serde::{Serialize, de::DeserializeOwned};
use std::{fmt::Display, future::Future, pin::pin, sync::Arc, time::Duration};
use tokio::{
    sync::{RwLock, mpsc},
    time::{Instant, MissedTickBehavior, interval_at, sleep, sleep_until, timeout, timeout_at},
};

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
pub async fn run<G, S, E, H, F>(
    socket: S,
    guard: G,
    caller: Caller,
    config: &ChannelConfig,
    shutdown: &Shutdown,
    handler: H,
) where
    G: Guard,
    S: Stream<Item = Result<Message, E>> + Sink<Message, Error = E> + Send,
    E: Display + Send,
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
    // One message at a time: it is checked right before the handler can take it, not while the
    // handler is still busy with many others.
    let (to_handler, inbox) = mpsc::channel(1);
    let (queue, mut outbox) = mpsc::channel(config.queue);
    let (refusals, mut refused) = mpsc::channel(1);
    let sender = ChannelSender::new(queue);
    let closing = sender.closing();
    let caller = RwLock::new(Arc::new(caller));
    let mut handler = pin!(handler(Channel::new(inbox, sender)));

    let stop = {
        let recheck = recheck(&guard, &caller, config);
        let read = read(&guard, &caller, &mut stream, to_handler, refusals, config);
        let write = write::<G, _>(&mut sink, &mut outbox, &mut refused, config);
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
    let hang_up = async {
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
        // Either way the socket is dropped after this.
        let _ = timeout(config.write_timeout, goodbye).await;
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
    config: &ChannelConfig,
) -> CloseReason {
    let every = config.recheck_every;
    // What is known about the session is as old as the start of the check that told it.
    let mut checked_at = Instant::now();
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

/// Reads messages, checks each, and passes it to the handler.
async fn read<G, S, E>(
    guard: &G,
    caller: &RwLock<Arc<Caller>>,
    stream: &mut S,
    to_handler: mpsc::Sender<G::Incoming>,
    refusals: mpsc::Sender<G::Outgoing>,
    config: &ChannelConfig,
) -> Stop
where
    G: Guard,
    S: Stream<Item = Result<Message, E>> + Unpin,
    E: Display,
{
    loop {
        // The clock runs only while the server listens. A handler that is slow to take a message
        // does not make the client look silent.
        let frame = match timeout(config.idle_timeout, stream.next()).await {
            Err(_) => return Stop::Cut(CloseReason::Idle),
            Ok(None) => return Stop::Lost,
            Ok(Some(Err(error))) => {
                tracing::warn!(
                    operation = G::OPERATION,
                    detail = %sanitize_log_detail(&error.to_string()),
                    "could not read from a channel"
                );
                return Stop::Cut(CloseReason::Unreadable);
            }
            Ok(Some(Ok(Message::Ping(_) | Message::Pong(_)))) => continue,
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
                let _ = refusals.send(message).await;
            }
            None => return Stop::Cut(CloseReason::NothingAccepted),
        }
    }
}

/// Writes queued messages, refusals and pings.
async fn write<G, S>(
    sink: &mut S,
    outbox: &mut mpsc::Receiver<G::Outgoing>,
    refused: &mut mpsc::Receiver<G::Outgoing>,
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
        };
        let Some(message) = message else {
            return Stop::Cut(CloseReason::Failed);
        };
        match timeout(config.write_timeout, sink.send(message)).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => {
                // Writing fails as soon as the client closed. The reader knows whether it said
                // goodbye, and gets a moment to say so.
                sleep(Duration::from_secs(1)).await;
                return Stop::Lost;
            }
            Err(_) => {
                tracing::warn!(operation = G::OPERATION, "a channel client stopped reading");
                return Stop::Lost;
            }
        }
    }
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
