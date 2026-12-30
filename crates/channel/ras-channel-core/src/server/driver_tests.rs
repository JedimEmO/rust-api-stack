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
/// the user when the script is empty. In an outage it fails, or never answers when `hang` is set.
#[derive(Default)]
struct FakeGuard {
    rechecks: Rechecks,
    outage_ends: Option<Instant>,
    hang: bool,
    users_seen: Arc<Mutex<Vec<String>>>,
    /// When the rechecks began.
    checked: Arc<Mutex<Vec<Instant>>>,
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
        self.checked.lock().unwrap().push(Instant::now());
        if self.outage_ends.is_some_and(|end| Instant::now() < end) {
            if self.hang {
                std::future::pending::<()>().await;
            }
            return Err(CloseReason::Unavailable);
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
    read: pipe::UnboundedReceiver<Result<Message, tungstenite::Error>>,
    write: pipe::Sender<Message>,
}

impl Stream for Socket {
    type Item = Result<Message, tungstenite::Error>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.read.poll_next_unpin(cx)
    }
}

impl Sink<Message> for Socket {
    type Error = tungstenite::Error;
    fn poll_ready(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Result<(), tungstenite::Error>> {
        self.write
            .poll_ready(cx)
            .map_err(|_| tungstenite::Error::ConnectionClosed)
    }
    fn start_send(mut self: Pin<&mut Self>, message: Message) -> Result<(), tungstenite::Error> {
        self.write
            .start_send(message)
            .map_err(|_| tungstenite::Error::ConnectionClosed)
    }
    fn poll_flush(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<Result<(), tungstenite::Error>> {
        Poll::Ready(Ok(()))
    }
    fn poll_close(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<Result<(), tungstenite::Error>> {
        Poll::Ready(Ok(()))
    }
}

/// The client's end, and the task of the connection.
struct Client {
    write: Option<pipe::UnboundedSender<Result<Message, tungstenite::Error>>>,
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
        Self::connect_until(Shutdown::new(), guard, config, handler)
    }

    fn connect_until<G, H, F>(
        shutdown: Shutdown,
        guard: G,
        config: ChannelConfig,
        handler: H,
    ) -> Self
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
        let open = shutdown.enter().expect("the server stops");
        let connection = tokio::spawn(async move {
            let _open = open;
            let now = Instant::now();
            run(
                socket,
                guard,
                user("alice"),
                now,
                &config,
                &shutdown,
                handler,
            )
            .await;
        });
        Self {
            write: Some(write),
            read,
            connection,
        }
    }

    fn send_raw(&self, message: Result<Message, tungstenite::Error>) {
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
    for reason in [CloseReason::SessionEnded, CloseReason::Denied] {
        let guard = FakeGuard {
            rechecks: Arc::new(Mutex::new(vec![Err(reason)])),
            ..Default::default()
        };
        let (received, mut inbox) = mpsc::channel::<Option<In>>(4);
        // The handler and the client take longer than usual to notice the end.
        let config = ChannelConfig {
            write_timeout: Duration::from_secs(60),
            handler_grace: Duration::from_secs(60),
            ..Default::default()
        };
        let recheck_every = config.recheck_every;
        let mut client = Client::connect(guard, config, move |mut channel: Channel<In, Out>| {
            async move {
                // Busy until after the revocation, with a message waiting and answers queued.
                for _ in 0..8 {
                    let _ = channel.sender().try_send(Out::Said("queued".into()));
                }
                sleep(recheck_every).await;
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

/// How long a channel stays open whose checks cannot be made for this long.
async fn open_for(outage: u64, grace: u64, hang: bool) -> Option<Duration> {
    let start = Instant::now();
    let guard = FakeGuard {
        outage_ends: Some(start + Duration::from_secs(outage)),
        hang,
        ..Default::default()
    };
    let config = ChannelConfig {
        outage_grace: Duration::from_secs(grace),
        ..Default::default()
    };
    let mut client = Client::connect(guard, config, echo);
    match timeout(Duration::from_secs(3600), client.next()).await {
        Ok(end) => {
            assert_eq!(end, Err(CloseReason::Unavailable));
            Some(start.elapsed())
        }
        Err(_) => None,
    }
}

#[tokio::test(start_paused = true)]
async fn an_outage_closes_a_channel_when_no_check_succeeded_in_time() {
    for hang in [false, true] {
        for (grace, limit) in [(0, 30), (60, 90)] {
            let limit = Duration::from_secs(limit);
            assert_eq!(
                open_for(3000, grace, hang).await,
                Some(limit),
                "hang: {hang}"
            );
        }
        assert_eq!(open_for(80, 60, hang).await, None, "it was over before");
        assert_eq!(open_for(20, 0, hang).await, None, "it was over before");
    }
}

/// A session that ended during the outage is found out as soon as it is over.
#[tokio::test(start_paused = true)]
async fn a_check_that_fails_is_repeated_long_before_the_grace_is_over() {
    let start = Instant::now();
    let guard = FakeGuard {
        outage_ends: Some(start + Duration::from_secs(40)),
        rechecks: Arc::new(Mutex::new(vec![Err(CloseReason::SessionEnded)])),
        ..Default::default()
    };
    let checked = guard.checked.clone();
    let config = ChannelConfig {
        outage_grace: Duration::from_secs(600),
        ..Default::default()
    };
    let mut client = Client::connect(guard, config, echo);
    assert_eq!(client.next().await, Err(CloseReason::SessionEnded));
    assert!(
        start.elapsed() <= Duration::from_secs(55),
        "{:?}",
        start.elapsed()
    );
    let checks = checked.lock().unwrap().len();
    assert!(checks < 12, "{checks} checks against a store that is down");
}

/// They were opened together, as after a restart, and must not hit the session store together.
#[tokio::test(start_paused = true)]
async fn the_checks_of_many_channels_are_spread_and_none_is_late() {
    let start = Instant::now();
    let mut first = std::collections::HashSet::new();
    let mut clients = Vec::new();
    for _ in 0..50 {
        let guard = FakeGuard::default();
        clients.push((
            guard.checked.clone(),
            Client::connect(guard, ChannelConfig::default(), echo),
        ));
    }
    for (_, client) in &mut clients {
        let _ = timeout(Duration::from_millis(1), client.next()).await;
    }
    sleep(Duration::from_secs(85)).await;
    for (checked, _) in &clients {
        let checked = checked.lock().unwrap();
        first.insert((checked[0] - start).as_millis());
        let mut previous = start;
        for at in checked.iter() {
            let gap = (*at - previous).as_secs_f64();
            assert!(
                (14.9..=22.6).contains(&gap),
                "{gap} seconds between two checks"
            );
            previous = *at;
        }
    }
    assert!(first.len() > 25, "{} different moments", first.len());
}

#[tokio::test(start_paused = true)]
async fn a_shutdown_ends_every_channel_in_order_and_waits_for_the_handlers() {
    let shutdown = Shutdown::new();
    let (cleaned_up, mut done) = mpsc::unbounded_channel();
    let mut clients = Vec::new();
    for _ in 0..20 {
        let cleaned_up = cleaned_up.clone();
        let handler = move |mut channel: Channel<In, Out>| async move {
            channel.send(Out::Said("welcome".into())).await?;
            sleep(Duration::from_secs(1)).await;
            channel.send(Out::Said("queued".into())).await?;
            // Received before the end, so it is still delivered.
            assert_eq!(channel.recv().await, Some(In::Say("last".into())));
            assert_eq!(channel.recv().await, None);
            assert!(channel.send(Out::Said("late".into())).await.is_err());
            sleep(Duration::from_secs(3)).await;
            cleaned_up.send(()).unwrap();
            Ok(())
        };
        clients.push(Client::connect_until(
            shutdown.clone(),
            FakeGuard::default(),
            ChannelConfig::default(),
            handler,
        ));
    }
    for client in &mut clients {
        assert_eq!(client.next().await, said("welcome"));
        client.say("last");
    }
    sleep(Duration::from_millis(1100)).await;

    let start = Instant::now();
    let closing = tokio::spawn({
        let shutdown = shutdown.clone();
        async move {
            shutdown.close_channels(Duration::from_secs(10)).await;
            start.elapsed()
        }
    });
    let ends = futures::future::join_all(clients.iter_mut().map(|client| async move {
        assert_eq!(client.next().await, said("queued"));
        assert_eq!(client.next().await, Err(CloseReason::GoingAway));
        start.elapsed().as_millis()
    }))
    .await;
    assert!(ends.iter().all(|end| *end <= 10_000), "{ends:?}");
    let different: std::collections::HashSet<_> = ends.iter().collect();
    assert!(
        different.len() > 10,
        "the clients come back spread out: {ends:?}"
    );
    assert!(shutdown.enter().is_none(), "no channel opens any more");

    let took = closing.await.unwrap();
    assert!(
        took >= Duration::from_secs(3) && took <= Duration::from_secs(14),
        "{took:?}"
    );
    let mut finished = 0;
    while done.try_recv().is_ok() {
        finished += 1;
    }
    assert_eq!(finished, 20, "no handler was dropped");
    // With nothing open there is nothing to wait for.
    shutdown.close_channels(Duration::from_secs(10)).await;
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
        // At least one each 22.5 seconds.
        rechecks: Arc::new(Mutex::new(vec![Ok("alice"); 13])),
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
    let lost = tungstenite::Error::from(ProtocolError::ResetWithoutClosingHandshake);
    for ending in [Some(Ok(Message::Close(None))), Some(Err(lost)), None] {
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
        if let Some(ending) = ending {
            client.send_raw(ending);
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
    client.send_raw(Err(ProtocolError::InvalidOpcode(3).into()));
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

#[tokio::test(start_paused = true)]
async fn a_client_that_sends_too_fast_is_slowed_down_and_loses_nothing() {
    for refused in [false, true] {
        let config = ChannelConfig {
            messages_per_second: 10,
            message_burst: 5,
            ..Default::default()
        };
        let mut client = Client::connect(FakeGuard::default(), config, echo);

        // In seconds after the start of each round.
        for (round, expected) in [(0, 2.0), (1, 2.0)] {
            let start = Instant::now();
            for number in 0..25 {
                match refused {
                    true => client.send_raw(Ok(Message::Text("not a message".into()))),
                    false => client.say(&number.to_string()),
                }
            }
            for number in 0..25 {
                let answer = client.next().await;
                if !refused {
                    assert_eq!(answer, said(&number.to_string()));
                }
                if number == 4 {
                    let took = start.elapsed().as_secs_f64();
                    assert!(took < 0.05, "round {round}: the burst took {took}");
                }
            }
            let took = start.elapsed().as_secs_f64();
            assert!((took - expected).abs() < 0.11, "round {round} took {took}");
            // Long enough to earn the whole burst again, and no more than that.
            sleep(Duration::from_secs(5)).await;
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_client_that_waits_for_its_turn_is_still_checked() {
    let config = ChannelConfig {
        messages_per_second: 1,
        message_burst: 1,
        idle_timeout: Duration::from_secs(31),
        ..Default::default()
    };
    let guard = FakeGuard {
        rechecks: Arc::new(Mutex::new(vec![
            Ok("alice"),
            Ok("alice"),
            Err(CloseReason::SessionEnded),
        ])),
        ..Default::default()
    };
    let start = Instant::now();
    let mut client = Client::connect(guard, config, echo);
    for _ in 0..1_000 {
        client.say("again");
    }
    let mut answers = 0;
    let end = loop {
        match client.next().await {
            Ok(_) => answers += 1,
            Err(reason) => break reason,
        }
    };
    assert_eq!(end, CloseReason::SessionEnded);
    let took = start.elapsed().as_secs();
    assert!((45..=68).contains(&took), "{took} s, for three checks");
    assert!(
        (took - 1..=took + 1).contains(&answers),
        "{answers} answers"
    );
}
