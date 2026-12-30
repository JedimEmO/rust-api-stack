//! Everything the instances share, in one Postgres database.

use crate::boards::{BoardStore, Changed, Note, Role};
use async_trait::async_trait;
use ras_identity_core::{IdentityError, IdentityResult};
use ras_identity_local::{LocalUser, LocalUserStore};
use ras_identity_session::{ActiveSession, SessionError, SessionStore};
use sqlx::{
    PgPool, Row,
    postgres::{PgListener, PgPoolOptions},
};
use std::time::Duration;
use tokio::sync::broadcast;

const SCHEMA: &str = include_str!("schema.sql");

/// Runs before the schema, so that instances that start together do not
/// create the tables at the same time. The number is any that nothing else in the database uses.
const SCHEMA_LOCK: &str = "SELECT pg_advisory_xact_lock(4711)";

#[derive(Clone)]
pub struct Postgres {
    pool: PgPool,
    changes: broadcast::Sender<Changed>,
}

impl Postgres {
    /// Connects, creates the tables, and starts to listen for the changes of all instances.
    pub async fn connect(url: &str) -> sqlx::Result<Self> {
        let pool = PgPoolOptions::new()
            .max_connections(10)
            // Every request asks for the session. When the database is down, they have to fail
            // soon instead of piling up.
            .acquire_timeout(Duration::from_secs(2))
            .connect(url)
            .await?;

        let mut setup = pool.begin().await?;
        sqlx::query(SCHEMA_LOCK).execute(&mut *setup).await?;
        sqlx::raw_sql(SCHEMA).execute(&mut *setup).await?;
        setup.commit().await?;

        let (changes, _) = broadcast::channel(1024);
        tokio::spawn(relay(pool.clone(), changes.clone()));
        tokio::spawn(delete_expired(pool.clone()));
        Ok(Self { pool, changes })
    }

    /// Adds a user with a role on a board, unless the user exists.
    pub async fn add_user(
        &self,
        username: &str,
        password_hash: &str,
        board: &str,
        role: Role,
    ) -> sqlx::Result<()> {
        sqlx::query(
            "WITH added AS (
                 INSERT INTO users (username, password_hash) VALUES ($1, $2)
                 ON CONFLICT DO NOTHING RETURNING username
             )
             INSERT INTO members (board, user_id, owner)
             SELECT $3, 'local:' || username, $4 FROM added",
        )
        .bind(username)
        .bind(password_hash)
        .bind(board)
        .bind(role == Role::Owner)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

#[async_trait]
impl LocalUserStore for Postgres {
    async fn find_user(&self, username: &str) -> IdentityResult<Option<LocalUser>> {
        let row = sqlx::query("SELECT password_hash FROM users WHERE username = $1")
            .bind(username)
            .fetch_optional(&self.pool)
            .await
            .map_err(|error| IdentityError::ProviderError(error.to_string()))?;
        Ok(row.map(|row| LocalUser {
            username: username.to_string(),
            password_hash: row.get(0),
            email: None,
            display_name: None,
            metadata: None,
        }))
    }
}

#[async_trait]
impl SessionStore for Postgres {
    async fn insert(
        &self,
        session: ActiveSession,
        limit: Option<usize>,
    ) -> Result<(), SessionError> {
        let mut transaction = self.lock_sessions(&session.user_id).await?;
        sqlx::query(
            "INSERT INTO sessions (user_id, id, tenant, issued_at, expires_at)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(&session.user_id)
        .bind(&session.id)
        .bind(&session.tenant)
        .bind(session.issued_at)
        .bind(session.expires_at)
        .execute(&mut *transaction)
        .await
        .map_err(SessionError::unavailable)?;
        if let Some(limit) = limit {
            sqlx::query(
                "DELETE FROM sessions WHERE user_id = $1 AND id IN (
                     SELECT id FROM sessions WHERE user_id = $1 AND id <> $2
                     ORDER BY issued_at DESC, id OFFSET $3
                 )",
            )
            .bind(&session.user_id)
            .bind(&session.id)
            .bind(i64::try_from(limit.saturating_sub(1)).unwrap_or(i64::MAX))
            .execute(&mut *transaction)
            .await
            .map_err(SessionError::unavailable)?;
        }
        transaction
            .commit()
            .await
            .map_err(SessionError::unavailable)
    }

    async fn is_active(&self, user_id: &str, session_id: &str) -> Result<bool, SessionError> {
        sqlx::query("SELECT 1 FROM sessions WHERE user_id = $1 AND id = $2")
            .bind(user_id)
            .bind(session_id)
            .fetch_optional(&self.pool)
            .await
            .map(|row| row.is_some())
            .map_err(SessionError::unavailable)
    }

    /// Needs no lock: when the session ends at the same moment, one of the two waits for the other.
    async fn extend(
        &self,
        user_id: &str,
        session_id: &str,
        expires_at: i64,
    ) -> Result<bool, SessionError> {
        sqlx::query(
            "UPDATE sessions SET expires_at = greatest(expires_at, $3)
             WHERE user_id = $1 AND id = $2",
        )
        .bind(user_id)
        .bind(session_id)
        .bind(expires_at)
        .execute(&self.pool)
        .await
        .map(|updated| updated.rows_affected() == 1)
        .map_err(SessionError::unavailable)
    }

    async fn remove(&self, user_id: &str, session_id: &str) -> Result<bool, SessionError> {
        sqlx::query("DELETE FROM sessions WHERE user_id = $1 AND id = $2")
            .bind(user_id)
            .bind(session_id)
            .execute(&self.pool)
            .await
            .map(|deleted| deleted.rows_affected() == 1)
            .map_err(SessionError::unavailable)
    }

    async fn remove_user(&self, user_id: &str) -> Result<usize, SessionError> {
        let delete = sqlx::query("DELETE FROM sessions WHERE user_id = $1").bind(user_id);
        self.end_sessions(user_id, delete).await
    }

    async fn remove_tenant(&self, user_id: &str, tenant: &str) -> Result<usize, SessionError> {
        let delete = sqlx::query("DELETE FROM sessions WHERE user_id = $1 AND tenant = $2")
            .bind(user_id)
            .bind(tenant);
        self.end_sessions(user_id, delete).await
    }
}

type Query<'q> = sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments>;

impl Postgres {
    /// Starts a transaction that has the sessions of a user for itself.
    ///
    /// A `DELETE` does not see a row that another transaction commits while it runs. Without the
    /// lock, a session that is just being recorded would survive the end of all others.
    async fn lock_sessions(
        &self,
        user_id: &str,
    ) -> Result<sqlx::Transaction<'static, sqlx::Postgres>, SessionError> {
        let mut transaction = self.pool.begin().await.map_err(SessionError::unavailable)?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(user_id)
            .execute(&mut *transaction)
            .await
            .map_err(SessionError::unavailable)?;
        Ok(transaction)
    }

    async fn end_sessions(&self, user_id: &str, delete: Query<'_>) -> Result<usize, SessionError> {
        let mut transaction = self.lock_sessions(user_id).await?;
        let deleted = delete.execute(&mut *transaction).await;
        let deleted = deleted.map_err(SessionError::unavailable)?;
        transaction
            .commit()
            .await
            .map_err(SessionError::unavailable)?;
        Ok(deleted.rows_affected() as usize)
    }
}

#[async_trait]
impl BoardStore for Postgres {
    async fn role(&self, board: &str, user_id: &str) -> anyhow::Result<Option<Role>> {
        let row = sqlx::query("SELECT owner FROM members WHERE board = $1 AND user_id = $2")
            .bind(board)
            .bind(user_id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.map(|row| {
            if row.get(0) {
                Role::Owner
            } else {
                Role::Member
            }
        }))
    }

    async fn notes(&self, board: &str) -> anyhow::Result<Vec<Note>> {
        let rows = sqlx::query("SELECT id, author, text FROM notes WHERE board = $1 ORDER BY id")
            .bind(board)
            .fetch_all(&self.pool)
            .await?;
        let note = |row: sqlx::postgres::PgRow| Note {
            id: row.get(0),
            author: row.get(1),
            text: row.get(2),
        };
        Ok(rows.into_iter().map(note).collect())
    }

    /// The notification is part of the statement, so it is sent if and only if the note is stored.
    async fn add_note(&self, board: &str, author: &str, text: &str) -> anyhow::Result<Note> {
        let row = sqlx::query(
            "WITH added AS (
                 INSERT INTO notes (board, author, text) VALUES ($1, $2, $3) RETURNING id, board
             )
             SELECT id, pg_notify('board_changed', board) FROM added",
        )
        .bind(board)
        .bind(author)
        .bind(text)
        .fetch_one(&self.pool)
        .await?;
        Ok(Note {
            id: row.get(0),
            author: author.to_string(),
            text: text.to_string(),
        })
    }

    async fn remove_member(&self, board: &str, user_id: &str) -> anyhow::Result<()> {
        sqlx::query("DELETE FROM members WHERE board = $1 AND user_id = $2")
            .bind(board)
            .bind(user_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    fn changes(&self) -> broadcast::Receiver<Changed> {
        self.changes.subscribe()
    }
}

/// Passes the notifications of the database on to this instance's channels.
async fn relay(pool: PgPool, changes: broadcast::Sender<Changed>) {
    loop {
        if let Err(error) = listen(&pool, &changes).await {
            tracing::warn!(%error, "no notifications from the database");
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

async fn listen(pool: &PgPool, changes: &broadcast::Sender<Changed>) -> sqlx::Result<()> {
    let mut listener = PgListener::connect_with(pool).await?;
    listener.listen("board_changed").await?;
    // Postgres does not keep notifications for a listener that was away.
    let _ = changes.send(None);
    while let Some(notification) = listener.try_recv().await? {
        let _ = changes.send(Some(notification.payload().to_string()));
    }
    Ok(())
}

async fn delete_expired(pool: PgPool) {
    let mut every_hour = tokio::time::interval(Duration::from_secs(3600));
    loop {
        every_hour.tick().await;
        let deleted =
            sqlx::query("DELETE FROM sessions WHERE expires_at < extract(epoch FROM now())")
                .execute(&pool)
                .await;
        if let Err(error) = deleted {
            tracing::warn!(%error, "expired sessions were not deleted");
        }
    }
}
