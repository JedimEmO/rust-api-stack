//! Runs three server processes on one database, and stops, kills and disconnects them.
//!
//! The tests need a Postgres in which they may create databases, so they are ignored by default:
//!
//! ```bash
//! docker run --rm -d --name boards -e POSTGRES_HOST_AUTH_METHOD=trust -p 127.0.0.1:5432:5432 postgres:18
//! DATABASE_URL=postgres://postgres@127.0.0.1:5432/postgres \
//!   cargo test -p multi-instance-example --locked -- --ignored
//! docker stop boards
//! ```

use multi_instance_example::{
    api::{BoardChanged, BoardLiveClient, NewNote, Session},
    boards::Note,
    postgres::Postgres,
};
use ras_channel_core::{ClientError, CloseReason};
use ras_identity_session::{ActiveSession, SessionStore, session_store_contract};
use reqwest::{Method, StatusCode};
use serde_json::json;
use sqlx::{AssertSqlSafe, Connection, PgConnection};
use std::{
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};

const NOTES: &str = "/boards/plans/notes";

/// A database of its own for one test.
struct Database {
    server: String,
    name: String,
}

impl Database {
    async fn create() -> Self {
        let server = std::env::var("DATABASE_URL").expect("DATABASE_URL is set");
        let name = format!("boards_{}", uuid::Uuid::new_v4().simple());
        let database = Self { server, name };
        database
            .run(format!("CREATE DATABASE {}", database.name))
            .await;
        database
    }

    fn url(&self) -> String {
        let (server, _) = self.server.rsplit_once('/').unwrap();
        format!("{server}/{}", self.name)
    }

    async fn run(&self, statement: String) {
        let mut connection = PgConnection::connect(&self.server).await.unwrap();
        sqlx::query(AssertSqlSafe(statement))
            .execute(&mut connection)
            .await
            .unwrap();
    }

    /// Cuts every connection, and refuses new ones until `online`.
    async fn offline(&self) {
        let name = &self.name;
        self.run(format!("ALTER DATABASE {name} ALLOW_CONNECTIONS false"))
            .await;
        self.run(format!(
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = '{name}'"
        ))
        .await;
    }

    async fn online(&self) {
        let name = &self.name;
        self.run(format!("ALTER DATABASE {name} ALLOW_CONNECTIONS true"))
            .await;
    }

    async fn drop(self) {
        let name = &self.name;
        self.run(format!("DROP DATABASE {name} WITH (FORCE)")).await;
    }
}

/// A server process.
struct Instance {
    process: Child,
    url: String,
    http: reqwest::Client,
}

impl Drop for Instance {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

impl Instance {
    fn start(database: &Database) -> Child {
        Command::new(env!("CARGO_BIN_EXE_multi-instance-example"))
            .env("DATABASE_URL", database.url())
            .env("SESSION_KEY", "3f9c1e7a5b8d2046e1c7a9f3b5d80264c8e0a2f4")
            .env("LISTEN", "127.0.0.1:0")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap()
    }

    /// Three instances that start at the same moment, on an empty database.
    fn three(database: &Database) -> [Self; 3] {
        [(); 3].map(|()| Self::start(database)).map(|mut process| {
            let mut url = String::new();
            BufReader::new(process.stdout.take().unwrap())
                .read_line(&mut url)
                .unwrap();
            assert!(!url.is_empty(), "the instance did not start");
            Self {
                process,
                url: url.trim().to_string(),
                http: reqwest::Client::new(),
            }
        })
    }

    async fn sign_in(&self, name: &str) -> Result<String, StatusCode> {
        let login = json!({ "username": name, "password": format!("{name}-demo-password") });
        let request = self
            .http
            .post(format!("{}/sessions", self.url))
            .json(&login);
        let response = request.send().await.unwrap();
        match response.status() {
            StatusCode::CREATED => Ok(response.json::<Session>().await.unwrap().token),
            refused => Err(refused),
        }
    }

    async fn status(&self, method: Method, path: &str, token: &str) -> StatusCode {
        let request = self.http.request(method, format!("{}{path}", self.url));
        request.bearer_auth(token).send().await.unwrap().status()
    }

    async fn renew(&self, token: &str) -> Result<String, StatusCode> {
        let request = self.http.post(format!("{}/sessions/current", self.url));
        let response = request.bearer_auth(token).send().await.unwrap();
        match response.status() {
            StatusCode::CREATED => Ok(response.json::<Session>().await.unwrap().token),
            refused => Err(refused),
        }
    }

    async fn post_note(&self, token: &str, text: &str) -> StatusCode {
        let request = self
            .http
            .post(format!("{}{NOTES}", self.url))
            .bearer_auth(token);
        let note = NewNote {
            text: text.to_string(),
        };
        request.json(&note).send().await.unwrap().status()
    }

    async fn follow(&self, token: &str) -> Following {
        let server = self.url.strip_suffix("/api").unwrap();
        let mut client = BoardLiveClient::new(server);
        client.set_bearer_token(Some(token.to_string()));
        client.changes("plans".to_string()).await.unwrap()
    }

    fn signal(&self, name: &str) {
        let pid = self.process.id().to_string();
        let sent = Command::new("kill").args([name, &pid]).status().unwrap();
        assert!(sent.success());
    }
}

type Following = multi_instance_example::api::BoardLiveChangesConnection;

async fn next(channel: &mut Following, within: u64) -> Result<BoardChanged, ClientError> {
    tokio::time::timeout(Duration::from_secs(within), channel.recv())
        .await
        .expect("nothing arrived in time")
}

async fn closed(channel: &mut Following, within: u64) -> CloseReason {
    loop {
        match next(channel, within).await {
            Ok(BoardChanged {}) => {}
            Err(ClientError::Closed(reason)) => return reason,
            Err(error) => panic!("{error:?}"),
        }
    }
}

#[tokio::test]
#[ignore = "needs Postgres; see the module documentation"]
async fn the_session_store_holds_to_its_contract() {
    let database = Database::create().await;
    let store = Postgres::connect(&database.url()).await.unwrap();
    session_store_contract(Arc::new(store)).await;
    database.drop().await;
}

/// A tenant switch records the new session before it removes the old one. A `DELETE` that began in
/// between sees neither, so the two must not overlap.
#[tokio::test]
#[ignore = "needs Postgres; see the module documentation"]
async fn no_session_is_recorded_while_those_of_its_user_end() {
    let database = Database::create().await;
    let store = Postgres::connect(&database.url()).await.unwrap();
    let mut other = PgConnection::connect(&database.url()).await.unwrap();
    for by_tenant in [false, true] {
        let user = "local:ada".to_string();
        let session = |id: &str| ActiveSession::new(id, &user, 0, i64::MAX).with_tenant("acme");
        store.insert(session("old"), None).await.unwrap();

        // Holds the row, so that the end of all sessions takes a while.
        let mut held = other.begin().await.unwrap();
        sqlx::query("SELECT 1 FROM sessions WHERE user_id = $1 FOR UPDATE")
            .bind(&user)
            .execute(&mut *held)
            .await
            .unwrap();
        let end = tokio::spawn({
            let (store, user) = (store.clone(), user.clone());
            async move {
                match by_tenant {
                    true => store.remove_tenant(&user, "acme").await,
                    false => store.remove_user(&user).await,
                }
            }
        });
        tokio::time::sleep(Duration::from_millis(300)).await;
        let insert = store.insert(session("new"), None);
        let early = tokio::time::timeout(Duration::from_millis(300), insert).await;
        assert!(early.is_err(), "recorded while the others end");

        held.commit().await.unwrap();
        assert_eq!(end.await.unwrap().unwrap(), 1);
        store.remove_user(&user).await.unwrap();
    }
    other.close().await.unwrap();
    database.drop().await;
}

#[tokio::test]
#[ignore = "needs Postgres; see the module documentation"]
async fn a_session_works_and_ends_on_every_instance() {
    let database = Database::create().await;
    let instances = Instance::three(&database);
    let [first, second, third] = &instances;

    let here = first.sign_in("alice").await.unwrap();
    let there = second.sign_in("alice").await.unwrap();
    for instance in &instances {
        assert_eq!(instance.status(Method::GET, NOTES, &here).await, 200);
    }

    let sign_out = third.status(Method::DELETE, "/sessions/current", &here);
    assert_eq!(sign_out.await, 200);
    for instance in &instances {
        assert_eq!(instance.status(Method::GET, NOTES, &here).await, 401);
        assert_eq!(instance.status(Method::GET, NOTES, &there).await, 200);
    }

    let everywhere = first.status(Method::DELETE, "/sessions", &there);
    assert_eq!(everywhere.await, 200);
    assert_eq!(second.status(Method::GET, NOTES, &there).await, 401);
    drop(instances);
    database.drop().await;
}

/// The contract cannot see the expiry, which decides when the record is deleted.
#[tokio::test]
#[ignore = "needs Postgres; see the module documentation"]
async fn a_renewal_moves_the_expiry_unless_the_session_ends_first() {
    let database = Database::create().await;
    let store = Postgres::connect(&database.url()).await.unwrap();
    let mut other = PgConnection::connect(&database.url()).await.unwrap();
    let user = "local:ada";
    // Far in the future: the store deletes what expired as soon as it is connected.
    let expiry = |later: i64| i64::from(u32::MAX) + later;
    let session = ActiveSession::new("one", user, 0, expiry(0));
    store.insert(session, None).await.unwrap();
    for (expires_at, expected) in [(expiry(20), expiry(20)), (expiry(10), expiry(20))] {
        assert!(store.extend(user, "one", expires_at).await.unwrap());
        let stored: i64 = sqlx::query_scalar("SELECT expires_at FROM sessions")
            .fetch_one(&mut other)
            .await
            .unwrap();
        assert_eq!(stored, expected);
    }

    // The session ends while a renewal is waiting for the row.
    let mut ending = other.begin().await.unwrap();
    sqlx::query("DELETE FROM sessions")
        .execute(&mut *ending)
        .await
        .unwrap();
    let extend = tokio::spawn({
        let store = store.clone();
        async move { store.extend("local:ada", "one", expiry(30)).await }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!extend.is_finished());
    ending.commit().await.unwrap();
    assert!(!extend.await.unwrap().unwrap());
    assert!(!store.is_active(user, "one").await.unwrap());
    other.close().await.unwrap();
    database.drop().await;
}

#[tokio::test]
#[ignore = "needs Postgres; see the module documentation"]
async fn a_session_is_renewed_at_any_instance_and_channels_stay_open() {
    let database = Database::create().await;
    let instances = Instance::three(&database);
    let [first, second, third] = &instances;
    let old = first.sign_in("alice").await.unwrap();
    let mut channel = first.follow(&old).await;

    let new = second.renew(&old).await.unwrap();
    assert_eq!(third.status(Method::GET, NOTES, &new).await, 200);
    // Longer than the time between two checks of the channel.
    tokio::time::sleep(Duration::from_secs(6)).await;
    assert_eq!(third.post_note(&new, "still here").await, 201);
    next(&mut channel, 5).await.unwrap();

    // The tokens share a session, so signing out with one ends both.
    let sign_out = third.status(Method::DELETE, "/sessions/current", &new);
    assert_eq!(sign_out.await, 200);
    assert_eq!(first.renew(&old).await, Err(StatusCode::UNAUTHORIZED));
    assert_eq!(second.status(Method::GET, NOTES, &old).await, 401);
    assert_eq!(closed(&mut channel, 6).await, CloseReason::SessionEnded);
    drop(instances);
    database.drop().await;
}

#[tokio::test]
#[ignore = "needs Postgres; see the module documentation"]
async fn a_channel_hears_from_other_instances_and_closes_when_they_take_access_away() {
    let database = Database::create().await;
    let instances = Instance::three(&database);
    let [first, second, third] = &instances;
    let alice = first.sign_in("alice").await.unwrap();
    let bob = second.sign_in("bob").await.unwrap();

    let mut of_alice = first.follow(&alice).await;
    let mut of_bob = first.follow(&bob).await;
    assert_eq!(second.post_note(&alice, "from the second").await, 201);
    next(&mut of_alice, 5).await.unwrap();
    next(&mut of_bob, 5).await.unwrap();
    let notes = third
        .http
        .get(format!("{}{NOTES}", third.url))
        .bearer_auth(&bob);
    let notes: Vec<Note> = notes.send().await.unwrap().json().await.unwrap();
    assert_eq!(notes[0].text, "from the second");

    let remove_bob = "/boards/plans/members/local:bob";
    assert_eq!(second.status(Method::DELETE, remove_bob, &bob).await, 403);
    assert_eq!(second.status(Method::DELETE, remove_bob, &alice).await, 200);
    assert_eq!(third.status(Method::GET, NOTES, &bob).await, 404);
    assert_eq!(closed(&mut of_bob, 6).await, CloseReason::Denied);

    assert_eq!(third.status(Method::DELETE, "/sessions", &alice).await, 200);
    assert_eq!(closed(&mut of_alice, 6).await, CloseReason::SessionEnded);
    drop(instances);
    database.drop().await;
}

#[tokio::test]
#[ignore = "needs Postgres; see the module documentation"]
async fn users_stay_signed_in_when_instances_stop_or_crash() {
    let database = Database::create().await;
    let mut instances = Instance::three(&database);
    let token = instances[0].sign_in("alice").await.unwrap();

    let mut channel = instances[0].follow(&token).await;
    instances[0].signal("-TERM");
    assert_eq!(closed(&mut channel, 5).await, CloseReason::GoingAway);
    let stopping = Instant::now();
    while instances[0].process.try_wait().unwrap().is_none() {
        assert!(
            stopping.elapsed() < Duration::from_secs(10),
            "it does not stop"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(instances[0].process.wait().unwrap().success());

    let mut channel = instances[1].follow(&token).await;
    instances[1].signal("-KILL");
    let broken = next(&mut channel, 5).await.unwrap_err();
    assert!(!matches!(
        broken,
        ClientError::Closed(CloseReason::SessionEnded)
    ));

    let mut channel = instances[2].follow(&token).await;
    assert_eq!(instances[2].post_note(&token, "still here").await, 201);
    next(&mut channel, 5).await.unwrap();
    drop(instances);
    database.drop().await;
}

#[tokio::test]
#[ignore = "needs Postgres; see the module documentation"]
async fn an_outage_of_the_database_signs_nobody_out() {
    let database = Database::create().await;
    let instances = Instance::three(&database);
    let [first, second, _] = &instances;
    let token = first.sign_in("alice").await.unwrap();
    let mut channel = first.follow(&token).await;

    database.offline().await;
    // Longer than the channel may go without a check, were it not for `outage_grace`.
    let outage = Instant::now();
    while outage.elapsed() < Duration::from_secs(8) {
        for instance in &instances {
            assert_eq!(instance.status(Method::GET, NOTES, &token).await, 503);
        }
        assert_eq!(
            second.sign_in("alice").await,
            Err(StatusCode::SERVICE_UNAVAILABLE)
        );
    }

    database.online().await;
    // The channel is still open, and says that it may have missed something.
    next(&mut channel, 10).await.unwrap();
    assert_eq!(second.status(Method::GET, NOTES, &token).await, 200);
    assert_eq!(second.post_note(&token, "back again").await, 201);
    next(&mut channel, 5).await.unwrap();
    drop(instances);
    database.drop().await;
}
