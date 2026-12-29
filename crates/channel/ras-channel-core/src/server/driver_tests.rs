//! A connection over an in-memory socket, with paused time.

use super::*;
use crate::Json;
use futures::channel::mpsc as pipe;
use ras_auth_core::{AccessError, AuthenticatedUser};
use serde::Deserialize;
use std::{
    pin::Pin,
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    task::{Context, Poll},
};
use tokio::{sync::oneshot, task::JoinHandle};

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
enum In {
    Say(String),
    Forbidden,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
enum Out {
    Said(String),
    Refused(Refusal),
    /// Does not encode.
    Broken(#[serde(serialize_with = "fail")] String),
}

fn fail<S: serde::Serializer>(_: &str, _: S) -> Result<S::Ok, S::Error> {
    Err(serde::ser::Error::custom("does not encode"))
}

type Rechecks = Arc<Mutex<Vec<Result<&'static str, CloseReason>>>>;

/// Admits everything but `Forbidden`. Each recheck takes the next answer of a script, and keeps
/// the user when the script is empty. `hang` never answers.
#[derive(Default)]
struct FakeGuard {
    rechecks: Rechecks,
    hang: bool,
    users_seen: Arc<Mutex<Vec<String>>>,
}

impl Guard for FakeGuard {
    type Incoming = In;
    type Outgoing = Out;
    type Codec = Json;
    const OPERATION: &'static str = "CHANNEL /test";

    fn name(message: &In) -> &'static str {
        match message {
            In::Say(_) => "Say",
            In::Forbidden => "Forbidden",
        }
    }

    async fn admit(&self, caller: &Caller, message: &In) -> Result<(), RefusalReason> {
        let user = caller.authenticated().unwrap().user_id.clone();
        self.users_seen.lock().unwrap().push(user);
        match message {
            In::Say(_) => Ok(()),
            In::Forbidden => Err(RefusalReason::Forbidden),
        }
    }

    fn refuse(refusal: Refusal) -> Option<Out> {
        Some(Out::Refused(refusal))
    }

    async fn recheck(&self, caller: &Caller) -> Result<Caller, CloseReason> {
        if self.hang {
            std::future::pending::<()>().await;
        }
        let mut script = self.rechecks.lock().unwrap();
        match (!script.is_empty()).then(|| script.remove(0)) {
            None => Ok(caller.clone()),
            Some(answer) => answer.map(user),
        }
    }
}

/// The guard of a channel without `receive`, as the macro generates it.
struct PushOnly;

#[derive(Debug, Serialize, Deserialize)]
enum Nothing {}

impl Guard for PushOnly {
    type Incoming = Nothing;
    type Outgoing = Out;
    type Codec = Json;
    const OPERATION: &'static str = "CHANNEL /push";

    fn name(message: &Nothing) -> &'static str {
        match *message {}
    }
    async fn admit(&self, _: &Caller, message: &Nothing) -> Result<(), RefusalReason> {
        match *message {}
    }
    fn refuse(_: Refusal) -> Option<Out> {
        None
    }
    async fn recheck(&self, caller: &Caller) -> Result<Caller, CloseReason> {
        Ok(caller.clone())
    }
}

fn user(name: &str) -> Caller {
    Caller::Authenticated(AuthenticatedUser::new(name))
}

/// The server's end of the socket. `write` fails or stalls when the client's end says so.
struct Socket {
    read: pipe::UnboundedReceiver<Result<Message, String>>,
    write: pipe::Sender<Message>,
}

impl Stream for Socket {
    type Item = Result<Message, String>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.read.poll_next_unpin(cx)
    }
}

impl Sink<Message> for Socket {
    type Error = String;
    fn poll_ready(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), String>> {
        self.write.poll_ready(cx).map_err(|error| error.to_string())
    }
    fn start_send(mut self: Pin<&mut Self>, message: Message) -> Result<(), String> {
        self.write
            .start_send(message)
            .map_err(|error| error.to_string())
    }
    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), String>> {
        Poll::Ready(Ok(()))
    }
    fn poll_close(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), String>> {
        Poll::Ready(Ok(()))
    }
}

/// The client's end, and the task of the connection.
struct Client {
    write: Option<pipe::UnboundedSender<Result<Message, String>>>,
    read: pipe::Receiver<Message>,
    connection: JoinHandle<()>,
}

impl Client {
    fn connect<G, H, F>(guard: G, config: ChannelConfig, handler: H) -> Self
    where
        G: Guard<Outgoing = Out>,
        H: FnOnce(Channel<G::Incoming, Out>) -> F + Send + 'static,
        F: Future<Output = ChannelResult> + Send + 'static,
    {
        let (write, server_read) = pipe::unbounded();
        let (server_write, read) = pipe::channel(0);
        let socket = Socket {
            read: server_read,
            write: server_write,
        };
        let connection = tokio::spawn(async move {
            run(socket, guard, user("alice"), &config, handler).await;
        });
        Self {
            write: Some(write),
            read,
            connection,
        }
    }

    fn send_raw(&self, message: Result<Message, String>) {
        self.write
            .as_ref()
            .unwrap()
            .unbounded_send(message)
            .unwrap();
    }

    fn send(&self, message: &In) {
        self.send_raw(Ok(Message::Text(
            serde_json::to_string(message).unwrap().into(),
        )));
    }

    fn say(&self, text: &str) {
        self.send(&In::Say(text.to_string()));
    }

    /// The next message or close reason, answering pings like a client does.
    async fn next(&mut self) -> Result<Out, CloseReason> {
        loop {
            match self.read.next().await {
                Some(Message::Text(text)) => return Ok(serde_json::from_str(&text).unwrap()),
                Some(Message::Ping(payload)) => {
                    if let Some(write) = &self.write {
                        let _ = write.unbounded_send(Ok(Message::Pong(payload)));
                    }
                }
                Some(Message::Close(Some(frame))) => {
                    return Err(CloseReason::from_code(frame.code));
                }
                None => return Err(CloseReason::Lost),
                Some(other) => panic!("unexpected {other:?}"),
            }
        }
    }
}

fn said(text: &str) -> Result<Out, CloseReason> {
    Ok(Out::Said(text.to_string()))
}

async fn echo(mut channel: Channel<In, Out>) -> ChannelResult {
    while let Some(message) = channel.recv().await {
        if let In::Say(text) = message {
            channel.send(Out::Said(text)).await?;
        }
    }
    Ok(())
}

/// Waits for the end of the connection, and tells how the handler saw it.
async fn until_closed(
    mut channel: Channel<In, Out>,
    ended: oneshot::Sender<&'static str>,
) -> ChannelResult {
    while channel.recv().await.is_some() {}
    let _ = ended.send(match channel.send(Out::Said("late".into())).await {
        Ok(()) => "could still send",
        Err(Closed) => "closed",
    });
    Ok(())
}

use super::super::Closed;

#[tokio::test(start_paused = true)]
async fn messages_reach_the_handler_in_order_and_answers_come_back() {
    let mut client = Client::connect(FakeGuard::default(), ChannelConfig::default(), echo);
    for text in ["one", "two", "three"] {
        client.say(text);
    }
    for text in ["one", "two", "three"] {
        assert_eq!(client.next().await, said(text));
    }
}

#[tokio::test(start_paused = true)]
async fn a_refused_message_is_answered_and_the_handler_never_sees_it() {
    let seen = Arc::new(AtomicUsize::new(0));
    let count = seen.clone();
    let mut client = Client::connect(
        FakeGuard::default(),
        ChannelConfig::default(),
        move |mut channel: Channel<In, Out>| async move {
            while channel.recv().await.is_some() {
                count.fetch_add(1, Ordering::SeqCst);
                channel.send(Out::Said("seen".into())).await?;
            }
            Ok(())
        },
    );
    client.send(&In::Forbidden);
    let refusal = |message, reason| Ok(Out::Refused(Refusal::new(message, reason)));
    assert_eq!(
        client.next().await,
        refusal(Some("Forbidden"), RefusalReason::Forbidden)
    );
    for unreadable in [r#"{"type":"unknown"}"#, "not json", ""] {
        client.send_raw(Ok(Message::Text(unreadable.into())));
        assert_eq!(
            client.next().await,
            refusal(None, RefusalReason::Unreadable),
            "{unreadable:?}"
        );
    }
    assert_eq!(seen.load(Ordering::SeqCst), 0);
    client.say("hello");
    assert_eq!(client.next().await, said("seen"));
}

#[tokio::test(start_paused = true)]
async fn a_push_only_channel_closes_when_the_client_sends() {
    let mut client = Client::connect(
        PushOnly,
        ChannelConfig::default(),
        |mut channel: Channel<Nothing, Out>| async move {
            channel.recv().await;
            Ok(())
        },
    );
    client.say("hello");
    assert_eq!(client.next().await, Err(CloseReason::NothingAccepted));
}

#[tokio::test(start_paused = true)]
async fn the_result_of_the_handler_decides_the_close_reason() {
    let cases: [(fn() -> ChannelResult, CloseReason); 6] = [
        (|| Ok(()), CloseReason::Finished),
        (|| Err(Closed.into()), CloseReason::Finished),
        (|| Err(AccessError::Forbidden.into()), CloseReason::Denied),
        (|| Err(AccessError::NotFound.into()), CloseReason::Denied),
        (
            || Err(AccessError::internal("database down").into()),
            CloseReason::Failed,
        ),
        (
            || Err(ChannelError::internal("secret detail")),
            CloseReason::Failed,
        ),
    ];
    for (result, reason) in cases {
        let mut client = Client::connect(
            FakeGuard::default(),
            ChannelConfig::default(),
            move |channel: Channel<In, Out>| async move {
                channel.send(Out::Said("last".into())).await?;
                result()
            },
        );
        assert_eq!(client.next().await, said("last"), "{reason:?}");
        assert_eq!(client.next().await, Err(reason));
        client.connection.await.unwrap();
    }
}

#[tokio::test(start_paused = true)]
async fn close_delivers_what_was_queued_and_ends_recv() {
    let (ended, end) = oneshot::channel();
    let mut client = Client::connect(
        FakeGuard::default(),
        ChannelConfig::default(),
        |channel: Channel<In, Out>| async move {
            let sender = channel.sender();
            sender.try_send(Out::Said("one".into())).unwrap();
            sender.try_send(Out::Said("two".into())).unwrap();
            sender.close();
            assert!(sender.is_closed());
            assert!(sender.try_send(Out::Said("three".into())).is_err());
            until_closed(channel, ended).await
        },
    );
    assert_eq!(client.next().await, said("one"));
    assert_eq!(client.next().await, said("two"));
    assert_eq!(client.next().await, Err(CloseReason::Finished));
    assert_eq!(end.await, Ok("closed"));
}

#[tokio::test(start_paused = true)]
async fn a_failed_recheck_closes_at_once_and_nothing_more_goes_in_or_out() {
    for reason in [
        CloseReason::SessionEnded,
        CloseReason::Denied,
        CloseReason::Unavailable,
    ] {
        let guard = FakeGuard {
            rechecks: Arc::new(Mutex::new(vec![Err(reason)])),
            ..Default::default()
        };
        let (received, mut inbox) = mpsc::channel::<Option<In>>(4);
        let config = ChannelConfig::default();
        let recheck_every = config.recheck_every;
        let mut client = Client::connect(guard, config, move |mut channel: Channel<In, Out>| {
            async move {
                // Busy until the revocation, with a message waiting and answers queued.
                sleep(recheck_every - Duration::from_secs(1)).await;
                for _ in 0..8 {
                    let _ = channel.sender().try_send(Out::Said("queued".into()));
                }
                sleep(Duration::from_secs(2)).await;
                received.send(channel.recv().await).await.unwrap();
                assert!(channel.send(Out::Said("late".into())).await.is_err());
                Ok(())
            }
        });
        client.say("waiting");
        // Nobody reads the socket, so the answers stay queued.
        assert_eq!(inbox.recv().await, Some(None), "{reason:?}");
        let mut delivered = 0;
        let end = loop {
            match client.next().await {
                Ok(_) => delivered += 1,
                Err(reason) => break reason,
            }
        };
        assert_eq!(end, reason);
        assert!(delivered <= 2, "{delivered} queued messages after the end");
    }
}

#[tokio::test(start_paused = true)]
async fn a_recheck_that_hangs_closes_the_connection() {
    let guard = FakeGuard {
        hang: true,
        ..Default::default()
    };
    let mut client = Client::connect(guard, ChannelConfig::default(), echo);
    assert_eq!(client.next().await, Err(CloseReason::Unavailable));
}

#[tokio::test(start_paused = true)]
async fn messages_are_admitted_with_the_caller_of_the_last_recheck() {
    let users_seen = Arc::new(Mutex::new(Vec::new()));
    let guard = FakeGuard {
        rechecks: Arc::new(Mutex::new(vec![Ok("alice with other permissions")])),
        users_seen: users_seen.clone(),
        ..Default::default()
    };
    let mut client = Client::connect(guard, ChannelConfig::default(), echo);
    client.say("before");
    assert_eq!(client.next().await, said("before"));
    sleep(Duration::from_secs(31)).await;
    client.say("after");
    assert_eq!(client.next().await, said("after"));
    assert_eq!(
        *users_seen.lock().unwrap(),
        ["alice", "alice with other permissions"]
    );
}

#[tokio::test(start_paused = true)]
async fn a_silent_client_is_closed_and_one_that_answers_pings_is_not() {
    let start = Instant::now();
    let mut silent = Client::connect(FakeGuard::default(), ChannelConfig::default(), echo);
    // Reads, but answers nothing.
    let end = loop {
        match silent.read.next().await.unwrap() {
            Message::Ping(_) => {}
            Message::Close(Some(frame)) => break CloseReason::from_code(frame.code),
            other => panic!("unexpected {other:?}"),
        }
    };
    assert_eq!(end, CloseReason::Idle);
    assert_eq!(start.elapsed().as_secs(), 90);

    let mut quiet = Client::connect(FakeGuard::default(), ChannelConfig::default(), echo);
    assert!(
        timeout(Duration::from_secs(3600), quiet.next())
            .await
            .is_err()
    );
    quiet.say("still here");
    assert_eq!(quiet.next().await, said("still here"));
}

#[tokio::test(start_paused = true)]
async fn a_busy_handler_does_not_stop_pings_and_rechecks() {
    let guard = FakeGuard {
        rechecks: Arc::new(Mutex::new(vec![Ok("alice"); 9])),
        ..Default::default()
    };
    let rechecks = guard.rechecks.clone();
    let mut client = Client::connect(
        guard,
        ChannelConfig::default(),
        |mut channel: Channel<In, Out>| async move {
            sleep(Duration::from_secs(300)).await;
            while let Some(In::Say(text)) = channel.recv().await {
                channel.send(Out::Said(text)).await?;
            }
            Ok(())
        },
    );
    // More than the inbox holds: the server stops reading, and the client is not called silent.
    for text in ["one", "two", "three"] {
        client.say(text);
    }
    for text in ["one", "two", "three"] {
        assert_eq!(client.next().await, said(text));
    }
    assert_eq!(rechecks.lock().unwrap().len(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_client_that_stops_reading_is_disconnected() {
    let (ended, end) = oneshot::channel();
    let start = Instant::now();
    let client = Client::connect(
        FakeGuard::default(),
        ChannelConfig::default(),
        |channel: Channel<In, Out>| async move {
            let result = loop {
                if let Err(error) = channel.send(Out::Said("more".into())).await {
                    break error;
                }
            };
            ended.send(result).unwrap();
            Err(result.into())
        },
    );
    assert_eq!(end.await, Ok(Closed));
    assert_eq!(start.elapsed().as_secs(), 10);
    client.connection.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn the_handler_gets_the_last_message_after_the_client_left() {
    for goodbye in [true, false] {
        let (received, mut inbox) = mpsc::channel::<Option<In>>(4);
        let mut client = Client::connect(
            FakeGuard::default(),
            ChannelConfig::default(),
            move |mut channel: Channel<In, Out>| async move {
                loop {
                    let message = channel.recv().await;
                    let done = message.is_none();
                    received.send(message).await.unwrap();
                    if done {
                        return Ok(());
                    }
                }
            },
        );
        client.say("last");
        if goodbye {
            client.send_raw(Ok(Message::Close(None)));
        }
        client.write = None;
        assert_eq!(inbox.recv().await, Some(Some(In::Say("last".into()))));
        assert_eq!(inbox.recv().await, Some(None));
        client.read.close();
        client.connection.await.unwrap();
    }
}

#[tokio::test(start_paused = true)]
async fn an_unreadable_frame_closes_the_connection() {
    let mut client = Client::connect(FakeGuard::default(), ChannelConfig::default(), echo);
    client.send_raw(Err("message too long".to_string()));
    assert_eq!(client.next().await, Err(CloseReason::Unreadable));
}

#[tokio::test(start_paused = true)]
async fn a_message_that_does_not_encode_closes_the_connection() {
    let mut client = Client::connect(
        FakeGuard::default(),
        ChannelConfig::default(),
        |channel: Channel<In, Out>| async move {
            channel.send(Out::Broken(String::new())).await?;
            echo(channel).await
        },
    );
    assert_eq!(client.next().await, Err(CloseReason::Failed));
}

#[tokio::test(start_paused = true)]
async fn a_handler_that_goes_on_is_dropped_after_its_grace() {
    struct OnDrop(Option<oneshot::Sender<Instant>>);
    impl Drop for OnDrop {
        fn drop(&mut self) {
            let _ = self.0.take().unwrap().send(Instant::now());
        }
    }
    let (dropped, drop_time) = oneshot::channel();
    let start = Instant::now();
    let mut client = Client::connect(
        FakeGuard::default(),
        ChannelConfig::default(),
        |_channel: Channel<In, Out>| async move {
            let _guard = OnDrop(Some(dropped));
            std::future::pending::<ChannelResult>().await
        },
    );
    client.send_raw(Ok(Message::Close(None)));
    assert_eq!(client.next().await, Err(CloseReason::Finished));
    assert_eq!((drop_time.await.unwrap() - start).as_secs(), 10);
    client.connection.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn recv_in_a_select_loses_no_message() {
    let mut client = Client::connect(
        FakeGuard::default(),
        ChannelConfig::default(),
        |mut channel: Channel<In, Out>| async move {
            let mut ticks = tokio::time::interval(Duration::from_millis(1));
            loop {
                tokio::select! {
                    biased;
                    _ = ticks.tick() => {}
                    message = channel.recv() => match message {
                        Some(In::Say(text)) => channel.send(Out::Said(text)).await?,
                        _ => return Ok(()),
                    },
                }
            }
        },
    );
    for number in 0..100 {
        client.say(&number.to_string());
        if number % 7 == 0 {
            sleep(Duration::from_millis(3)).await;
        }
    }
    for number in 0..100 {
        assert_eq!(client.next().await, said(&number.to_string()));
    }
}

#[tokio::test(start_paused = true)]
async fn messages_are_not_checked_long_before_the_handler_takes_them() {
    let guard = FakeGuard::default();
    let checked = guard.users_seen.clone();
    let mut client = Client::connect(
        guard,
        ChannelConfig::default(),
        |mut channel: Channel<In, Out>| async move {
            sleep(Duration::from_secs(20)).await;
            while channel.recv().await.is_some() {
                channel.send(Out::Said("seen".into())).await?;
            }
            Ok(())
        },
    );
    for text in ["one", "two", "three"] {
        client.say(text);
    }
    sleep(Duration::from_secs(10)).await;
    assert_eq!(checked.lock().unwrap().len(), 1, "the handler is busy");
    for _ in 0..3 {
        assert_eq!(client.next().await, said("seen"));
    }
    assert_eq!(checked.lock().unwrap().len(), 3);
}
