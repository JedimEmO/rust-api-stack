//! Who may open a channel, who may send each message, and what a changed right does to an open
//! connection. Everything runs over a socket, with the generated client.

mod support;

use ras_channel_core::{ClientError, CloseReason, RefusalReason, Shutdown};
use std::time::Duration;
use support::*;

/// The HTTP status of a refused channel, or `None` when it opened.
fn status<T>(result: Result<T, ClientError>) -> Option<u16> {
    match result {
        Ok(_) => None,
        Err(ClientError::Refused { status, .. }) => Some(status),
        Err(other) => panic!("unexpected {other:?}"),
    }
}

async fn open_board(app: &App, token: Option<&str>, board: &str) -> Option<u16> {
    let client = app.client(token);
    status(client.board(board.to_string(), 7).await)
}

fn card(from_board: &str) -> Move {
    Move {
        card: "card".to_string(),
        from_board: from_board.to_string(),
    }
}

async fn board(app: &App) -> LiveBoardConnection {
    let client = app.client(Some("alice"));
    let mut channel = client.board("one".to_string(), 7).await.unwrap();
    assert_eq!(channel.recv().await.unwrap(), opened("alice acme one 7"));
    channel
}

/// The reason a connection closes with, after whatever is still on its way.
async fn closed<T: std::fmt::Debug>(
    mut next: impl AsyncFnMut() -> Result<T, ClientError>,
) -> CloseReason {
    let end = async {
        loop {
            match next().await {
                Err(ClientError::Closed(reason)) => return reason,
                other => assert!(other.is_ok(), "{other:?}"),
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(5), end)
        .await
        .expect("the connection stayed open")
}

#[tokio::test]
async fn a_channel_opens_only_for_a_caller_who_passes_every_check() {
    let app = App::start().await;
    assert_eq!(open_board(&app, Some("alice"), "one").await, None);

    // Before anything is said about the board, or even the path.
    assert_eq!(open_board(&app, None, "one").await, Some(401));
    assert_eq!(open_board(&app, None, "missing").await, Some(401));
    assert_eq!(open_board(&app, Some("nobody"), "one").await, Some(401));
    app.sign_in("no permission", alice(&["board:write"]));
    assert_eq!(
        open_board(&app, Some("no permission"), "one").await,
        Some(403)
    );
    app.sign_in("no tenant", without_tenant(&["board:read"]));
    assert_eq!(open_board(&app, Some("no tenant"), "one").await, Some(403));

    // The policy of the service.
    assert_eq!(open_board(&app, Some("alice"), "two").await, Some(403));
    assert_eq!(open_board(&app, Some("alice"), "missing").await, Some(404));
    // A policy that forgets the tenant does not open another tenant's board.
    app.grant("other", LiveBoardAction::Read);
    assert_eq!(open_board(&app, Some("alice"), "other").await, Some(404));

    *app.world.policy_down.lock().unwrap() = true;
    assert_eq!(open_board(&app, Some("alice"), "one").await, Some(500));
    *app.world.provider_down.lock().unwrap() = true;
    assert_eq!(open_board(&app, Some("alice"), "one").await, Some(503));
}

#[tokio::test]
async fn each_message_needs_its_own_permission_and_access() {
    let app = App::start().await;
    let mut channel = board(&app).await;
    let mut say = async |message: LiveBoardIncoming| {
        channel.send(message).await.unwrap();
        channel.recv().await.unwrap()
    };
    let moved = got(&format!("Move({:?})", card("two")));

    assert_eq!(say(LiveBoardIncoming::Move(card("two"))).await, moved);
    assert_eq!(say(LiveBoardIncoming::Cursor(3)).await, got("Cursor(3)"));
    assert_eq!(say(LiveBoardIncoming::Hello).await, got("Hello"));

    // The key comes from the message: a field of it, or all of it.
    let from_two = say(LiveBoardIncoming::TakeFrom(card("two"))).await;
    assert_eq!(
        from_two,
        refused(Some("TakeFrom"), RefusalReason::Forbidden)
    );
    let from_missing = say(LiveBoardIncoming::TakeFrom(card("missing"))).await;
    assert_eq!(
        from_missing,
        refused(Some("TakeFrom"), RefusalReason::NotFound)
    );
    app.grant("other", LiveBoardAction::Write);
    let from_other = say(LiveBoardIncoming::TakeFrom(card("other"))).await;
    assert_eq!(
        from_other,
        refused(Some("TakeFrom"), RefusalReason::NotFound)
    );
    let from_one = say(LiveBoardIncoming::TakeFrom(card("one"))).await;
    assert_eq!(from_one, got(&format!("TakeFrom({:?})", card("one"))));
    let touched = say(LiveBoardIncoming::Touch("one".to_string())).await;
    assert_eq!(touched, got("Touch(\"one\")"));
    let touched = say(LiveBoardIncoming::Touch("two".to_string())).await;
    assert_eq!(touched, refused(Some("Touch"), RefusalReason::Forbidden));

    let clear = say(LiveBoardIncoming::Clear).await;
    assert_eq!(clear, refused(Some("Clear"), RefusalReason::Forbidden));

    // The access check runs for every message, not once.
    app.revoke("one", LiveBoardAction::Write);
    let moved = say(LiveBoardIncoming::Move(card("two"))).await;
    assert_eq!(moved, refused(Some("Move"), RefusalReason::Forbidden));
    *app.world.policy_down.lock().unwrap() = true;
    let moved = say(LiveBoardIncoming::Move(card("two"))).await;
    assert_eq!(moved, refused(Some("Move"), RefusalReason::Unavailable));
}

#[tokio::test]
async fn a_reader_may_listen_but_not_write_and_a_group_is_an_alternative() {
    let app = App::start().await;
    app.sign_in("alice", alice(&["board:read"]));
    let mut channel = board(&app).await;
    channel
        .send(LiveBoardIncoming::Move(card("one")))
        .await
        .unwrap();
    let refusal = refused(Some("Move"), RefusalReason::Forbidden);
    assert_eq!(channel.recv().await.unwrap(), refusal);
    channel.send(LiveBoardIncoming::Cursor(1)).await.unwrap();
    assert_eq!(channel.recv().await.unwrap(), got("Cursor(1)"));

    app.sign_in("alice", alice(&["board:read", "admin"]));
    let mut channel = board(&app).await;
    channel
        .send(LiveBoardIncoming::Move(card("one")))
        .await
        .unwrap();
    assert!(matches!(channel.recv().await.unwrap(), Event::Got { .. }));
    channel.send(LiveBoardIncoming::Clear).await.unwrap();
    assert_eq!(channel.recv().await.unwrap(), got("Clear"));
}

#[tokio::test]
async fn a_right_that_is_lost_closes_the_open_channel() {
    type Change = fn(&App);
    let cases: [(&str, Change, CloseReason); 8] = [
        (
            "signed out",
            |app| app.world.sessions.lock().unwrap().clear(),
            CloseReason::SessionEnded,
        ),
        (
            "permission removed",
            |app| app.sign_in("alice", alice(&["board:write"])),
            CloseReason::Denied,
        ),
        (
            "access removed",
            |app| app.revoke("one", LiveBoardAction::Read),
            CloseReason::Denied,
        ),
        (
            "board deleted",
            |app| app.world.boards.lock().unwrap().clear(),
            CloseReason::Denied,
        ),
        (
            "board moved to another tenant",
            |app| {
                let mut boards = app.world.boards.lock().unwrap();
                boards.insert("one".to_string(), "globex".to_string());
            },
            CloseReason::Denied,
        ),
        (
            "token of another tenant",
            |app| {
                let globex = ras_auth_core::TenantId::new("globex").unwrap();
                app.sign_in("alice", alice(&["board:read"]).with_tenant(globex));
            },
            CloseReason::SessionEnded,
        ),
        (
            "token of another user",
            |app| {
                let mut bob = alice(&["board:read"]);
                bob.user_id = "bob".to_string();
                app.sign_in("alice", bob);
            },
            CloseReason::SessionEnded,
        ),
        (
            "session store down",
            |app| *app.world.provider_down.lock().unwrap() = true,
            CloseReason::Unavailable,
        ),
    ];
    for (name, change, reason) in cases {
        let app = App::start().await;
        let mut channel = board(&app).await;
        tokio::time::sleep(RECHECK * 3).await;
        channel.send(LiveBoardIncoming::Hello).await.unwrap();
        assert_eq!(channel.recv().await.unwrap(), got("Hello"), "{name}");
        change(&app);
        assert_eq!(
            closed(async || channel.recv().await).await,
            reason,
            "{name}"
        );
        // And it says so again, instead of waiting for ever.
        assert!(matches!(
            channel.recv().await,
            Err(ClientError::Closed(again)) if again == reason
        ));
    }

    let app = App::start().await;
    let mut channel = board(&app).await;
    *app.world.policy_down.lock().unwrap() = true;
    let reason = closed(async || channel.recv().await).await;
    assert_eq!(reason, CloseReason::Unavailable, "policy down");
}

#[tokio::test]
async fn a_permission_that_is_gained_or_lost_counts_in_an_open_channel() {
    let app = App::start().await;
    app.sign_in("alice", alice(&["board:read"]));
    let mut channel = board(&app).await;
    let mut clear = async || {
        channel.send(LiveBoardIncoming::Clear).await.unwrap();
        channel.recv().await.unwrap()
    };
    let refusal = refused(Some("Clear"), RefusalReason::Forbidden);
    assert_eq!(clear().await, refusal);
    app.sign_in("alice", alice(&["board:read", "admin"]));
    tokio::time::sleep(RECHECK * 3).await;
    assert_eq!(clear().await, got("Clear"));
    app.sign_in("alice", alice(&["board:read"]));
    tokio::time::sleep(RECHECK * 3).await;
    assert_eq!(clear().await, refusal);
}

#[tokio::test]
async fn a_message_with_a_permission_refuses_a_tenant_where_the_channel_has_none() {
    let app = App::start().await;
    for (user, answer) in [
        (without_tenant(&["support"]), got("Audit")),
        (
            alice(&["support"]),
            refused(Some("Audit"), RefusalReason::Forbidden),
        ),
        (
            without_tenant(&[]),
            refused(Some("Audit"), RefusalReason::Forbidden),
        ),
    ] {
        app.sign_in("alice", user);
        let mut channel = app.client(Some("alice")).profile().await.unwrap();
        assert_eq!(channel.recv().await.unwrap(), opened("alice"));
        channel.send(LiveProfileIncoming::Audit).await.unwrap();
        assert_eq!(channel.recv().await.unwrap(), answer);
    }
}

#[tokio::test]
async fn an_optional_channel_takes_anyone_and_still_checks_its_messages() {
    let app = App::start().await;
    app.sign_in("alice", without_tenant(&["board:read"]));
    let speak = || LiveLobbyIncoming::Speak("hi".to_string());
    for (token, name, answer) in [
        (Some("alice"), "alice", got("Speak(\"hi\")")),
        (
            None,
            "anonymous",
            refused(Some("Speak"), RefusalReason::Forbidden),
        ),
        (
            Some("nobody"),
            "anonymous",
            refused(Some("Speak"), RefusalReason::Forbidden),
        ),
    ] {
        let mut channel = app.client(token).lobby("a/b ü".into()).await.unwrap();
        let first = channel.recv().await.unwrap();
        assert_eq!(first, opened(&format!("{name} a/b ü")));
        channel.send(LiveLobbyIncoming::Wave).await.unwrap();
        assert_eq!(channel.recv().await.unwrap(), got("Wave"));
        channel.send(speak()).await.unwrap();
        assert_eq!(channel.recv().await.unwrap(), answer);
    }

    // In an outage nobody knows whether alice is signed in. She is asked to come back, and is not
    // anonymous for as long as the channel stays open. Those without a session are.
    *app.world.provider_down.lock().unwrap() = true;
    let refused = app.client(Some("alice")).lobby("x".into()).await;
    assert_eq!(status(refused), Some(503));
    app.client(None).lobby("x".into()).await.unwrap();
    *app.world.provider_down.lock().unwrap() = false;

    // A session that ends does not turn into an anonymous one.
    let mut channel = app.client(Some("alice")).lobby("x".into()).await.unwrap();
    app.world.sessions.lock().unwrap().clear();
    let reason = closed(async || channel.recv().await).await;
    assert_eq!(reason, CloseReason::SessionEnded);
}

#[tokio::test]
async fn an_unauthorized_channel_reads_no_credential() {
    let app = App::start().await;
    *app.world.provider_down.lock().unwrap() = true;
    let mut channel = app.client(Some("alice")).echo().await.unwrap();
    assert_eq!(channel.recv().await.unwrap(), opened("echo"));
    channel
        .send(LiveEchoIncoming::Say("hi".into()))
        .await
        .unwrap();
    assert_eq!(channel.recv().await.unwrap(), got("Say(\"hi\")"));

    let mut clock = app.client(None).clock().await.unwrap();
    assert_eq!(clock.recv().await.unwrap(), opened("clock"));
}

/// As a rolling deployment does it: the old server closes its channels, and the clients come back.
#[tokio::test]
async fn a_server_that_stops_says_so_and_takes_no_new_channels() {
    let shutdown = Shutdown::new();
    let app = App::start_with(|builder| builder.shutdown(shutdown.clone())).await;
    let mut channel = board(&app).await;
    let mut clock = app.client(None).clock().await.unwrap();
    assert_eq!(clock.recv().await.unwrap(), opened("clock"));

    let closing = tokio::spawn({
        let shutdown = shutdown.clone();
        async move { shutdown.close_channels(Duration::from_millis(200)).await }
    });
    let ends = [
        channel.recv().await.map(drop).unwrap_err(),
        clock.recv().await.map(drop).unwrap_err(),
    ];
    for end in ends {
        assert!(matches!(end, ClientError::Closed(CloseReason::GoingAway)));
    }
    tokio::time::timeout(Duration::from_secs(5), closing)
        .await
        .expect("a handler that is done is not waited for")
        .unwrap();
    assert_eq!(open_board(&app, Some("alice"), "one").await, Some(503));
}
