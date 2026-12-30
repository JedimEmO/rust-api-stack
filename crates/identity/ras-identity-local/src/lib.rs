//! A username and password identity provider with Argon2id password hashes.
//!
//! [`LocalUserProvider`] implements `ras_identity_core::IdentityProvider` under the provider
//! ID `"local"`. Register it with `ras-identity-session` to turn a correct password into a
//! JWT session.
//!
//! The users come from a [`LocalUserStore`]. [`LocalUserProvider::new`] holds them in memory,
//! which suits demos, tests and services that seed users at startup.
//! [`LocalUserProvider::with_store`] takes one over your own user table.
//!
//! Every failed login returns `IdentityError::InvalidCredentials`, and an unknown user is
//! checked against a fixed Argon2 hash so it costs about as much as a wrong password.
//! Passwords over [`MAX_PASSWORD_BYTES`] are refused before hashing, and at most five
//! Argon2 hashes, from logins and [`LocalUserProvider::hash_password`] together, run at once.
//! There is no rate limit, lockout or password policy.
//!
//! The `timing-tests` Cargo feature enables timing-sensitive tests for this crate's own
//! test suite. See the
//! [README](https://github.com/JedimEmO/rust-api-stack/blob/master/crates/identity/ras-identity-local/README.md)
//! for usage and the hashing parameters.

use argon2::{
    Argon2,
    password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString},
};
use async_trait::async_trait;
use rand_core::OsRng;
use ras_identity_core::{IdentityError, IdentityProvider, IdentityResult, VerifiedIdentity};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, hash_map::Entry};
use std::error::Error;
use std::fmt;
use std::sync::Arc;
use tokio::sync::RwLock;

/// Maximum accepted password length in bytes. Longer inputs are rejected before
/// hashing so a client cannot make the server burn Argon2 time on multi-megabyte inputs.
pub const MAX_PASSWORD_BYTES: usize = 1024;

/// How many Argon2 hashes, from logins and [`LocalUserProvider::hash_password`] together,
/// run at once.
const HASHING_CONCURRENCY: usize = 5;

#[derive(Clone, Serialize, Deserialize)]
pub struct LocalUser {
    pub username: String,
    /// Argon2 PHC string. Never serialized; still required on deserialize.
    #[serde(skip_serializing)]
    pub password_hash: String,
    pub email: Option<String>,
    pub display_name: Option<String>,
    pub metadata: Option<serde_json::Value>,
}

/// Redacting `Debug` so the Argon2 `password_hash` never lands in logs.
impl fmt::Debug for LocalUser {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocalUser")
            .field("username", &self.username)
            .field("password_hash", &"[REDACTED]")
            .field("email", &self.email)
            .field("display_name", &self.display_name)
            .field("metadata", &self.metadata)
            .finish()
    }
}

#[derive(Deserialize)]
pub struct LocalAuthPayload {
    pub username: String,
    pub password: String,
}

/// Redacting `Debug` so the plaintext password never lands in logs.
impl fmt::Debug for LocalAuthPayload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocalAuthPayload")
            .field("username", &self.username)
            .field("password", &"[REDACTED]")
            .finish()
    }
}

/// Errors returned when managing local users.
#[derive(Debug)]
pub enum LocalUserError {
    /// A user with the requested username already exists.
    UserAlreadyExists { username: String },
    /// Password hashing failed while creating the user.
    PasswordHash(argon2::password_hash::Error),
    /// The password exceeds [`MAX_PASSWORD_BYTES`].
    PasswordTooLong { max_bytes: usize },
    /// The blocking hashing task could not start, was cancelled or panicked.
    HashTaskFailed,
}

impl fmt::Display for LocalUserError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UserAlreadyExists { username } => {
                write!(f, "user '{username}' already exists")
            }
            Self::PasswordHash(error) => write!(f, "failed to hash password: {error}"),
            Self::PasswordTooLong { max_bytes } => {
                write!(f, "password exceeds maximum length of {max_bytes} bytes")
            }
            Self::HashTaskFailed => write!(f, "password hashing task failed"),
        }
    }
}

impl Error for LocalUserError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::PasswordHash(error) => Some(error),
            Self::UserAlreadyExists { .. }
            | Self::PasswordTooLong { .. }
            | Self::HashTaskFailed => None,
        }
    }
}

impl From<argon2::password_hash::Error> for LocalUserError {
    fn from(error: argon2::password_hash::Error) -> Self {
        Self::PasswordHash(error)
    }
}

/// Where a [`LocalUserProvider`] finds its users.
///
/// Implement it over the table your service keeps its users in. Registration and password changes
/// stay with your service; [`LocalUserProvider::hash_password`] makes the hash to store.
#[async_trait]
pub trait LocalUserStore: Send + Sync {
    /// The user who signs in as `username`, or `None` when there is none or the account may not
    /// be used. Both are answered like a wrong password.
    ///
    /// `username` is what the client sent. The `username` of the answer becomes the subject of the
    /// user ID, so return something stable there when people sign in with a name they can change,
    /// such as an email address.
    async fn find_user(&self, username: &str) -> IdentityResult<Option<LocalUser>>;
}

/// A [`LocalUserStore`] in process memory. [`LocalUserProvider::add_user`] fills it.
#[derive(Debug, Default)]
pub struct InMemoryUserStore(RwLock<HashMap<String, LocalUser>>);

#[async_trait]
impl LocalUserStore for InMemoryUserStore {
    async fn find_user(&self, username: &str) -> IdentityResult<Option<LocalUser>> {
        Ok(self.0.read().await.get(username).cloned())
    }
}

/// Checks usernames and passwords against the users of a [`LocalUserStore`].
pub struct LocalUserProvider<S: ?Sized = InMemoryUserStore> {
    semaphore: Arc<tokio::sync::Semaphore>,
    users: Arc<S>,
}

impl<S: ?Sized> Clone for LocalUserProvider<S> {
    fn clone(&self) -> Self {
        Self {
            semaphore: self.semaphore.clone(),
            users: self.users.clone(),
        }
    }
}

impl LocalUserProvider {
    /// A provider without users, which it holds in memory.
    pub fn new() -> Self {
        Self::with_store(Arc::default())
    }

    /// Adds a user to the memory of this provider.
    pub async fn add_user(
        &self,
        username: String,
        password: String,
        email: Option<String>,
        display_name: Option<String>,
    ) -> Result<(), LocalUserError> {
        if self.users.0.read().await.contains_key(&username) {
            return Err(LocalUserError::UserAlreadyExists { username });
        }

        let user = LocalUser {
            username: username.clone(),
            password_hash: self.hash_password(password).await?,
            email,
            display_name,
            metadata: None,
        };

        match self.users.0.write().await.entry(username) {
            Entry::Occupied(taken) => Err(LocalUserError::UserAlreadyExists {
                username: taken.key().clone(),
            }),
            Entry::Vacant(free) => {
                free.insert(user);
                Ok(())
            }
        }
    }

    /// Removes a user from the memory of this provider.
    pub async fn remove_user(&self, username: &str) -> Option<LocalUser> {
        self.users.0.write().await.remove(username)
    }
}

impl<S: LocalUserStore + ?Sized> LocalUserProvider<S> {
    /// A provider for the users of `store`.
    pub fn with_store(store: Arc<S>) -> Self {
        Self {
            semaphore: Arc::new(tokio::sync::Semaphore::new(HASHING_CONCURRENCY)),
            users: store,
        }
    }

    /// Hashes a password, for [`LocalUser::password_hash`].
    pub async fn hash_password(&self, password: String) -> Result<String, LocalUserError> {
        if password.len() > MAX_PASSWORD_BYTES {
            return Err(LocalUserError::PasswordTooLong {
                max_bytes: MAX_PASSWORD_BYTES,
            });
        }

        let permit = self
            .semaphore
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| LocalUserError::HashTaskFailed)?;

        // Argon2 is CPU-bound; keep it off the async executor (I4). The permit moves
        // into the closure: a blocking task outlives a cancelled caller, and it must
        // count against the limit until the hash is done.
        let hash = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let salt = SaltString::generate(&mut OsRng);
            Argon2::default()
                .hash_password(password.as_bytes(), &salt)
                .map(|hash| hash.to_string())
        })
        .await
        .map_err(|_| LocalUserError::HashTaskFailed)??;
        Ok(hash)
    }

    async fn verify_user(&self, username: &str, password: &str) -> IdentityResult<LocalUser> {
        // Reject oversized passwords before spending Argon2 time on them (I4). Same error
        // as a wrong password so nothing is leaked about the account.
        if password.len() > MAX_PASSWORD_BYTES {
            return Err(IdentityError::InvalidCredentials);
        }

        // Verify missing users against a fixed sentinel hash to keep timing consistent.
        const SENTINEL_HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$9QsJRKgzJkKaOUvlp7gl2Q$qmE3qIFBNJ6nZYbLYXEI2uo0zZc7T0Q8LU1ZsqsZ3QE";

        // Looked up before waiting for a permit, so that a slow store holds up no other login.
        let user = self.users.find_user(username).await?;
        let password_hash = match &user {
            Some(user) => user.password_hash.clone(),
            None => SENTINEL_HASH.to_string(),
        };

        let permit =
            self.semaphore.clone().acquire_owned().await.map_err(|_| {
                IdentityError::ProviderError("local auth limiter closed".to_string())
            })?;

        // Argon2 is CPU-bound; run it on the blocking pool (I4). The permit moves into
        // the closure so a cancelled login still counts until its hash finishes.
        let password = password.to_string();
        let password_valid = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let matches = |hash: &str| {
                let hash = PasswordHash::new(hash)?;
                Argon2::default().verify_password(password.as_bytes(), &hash)
            };
            match matches(&password_hash) {
                Ok(()) => true,
                Err(argon2::password_hash::Error::Password) => false,
                Err(error) => {
                    // To the client this looks like any other failed login, also in the time it
                    // takes. An answer of its own would tell that the account exists.
                    tracing::error!(%error, "a stored password hash cannot be used");
                    let _ = matches(SENTINEL_HASH);
                    false
                }
            }
        })
        .await
        .map_err(|_| {
            IdentityError::ProviderError("password verification task failed".to_string())
        })?;

        // Only succeed if both user exists AND password is valid.
        if password_valid {
            user.ok_or(IdentityError::InvalidCredentials)
        } else {
            // Always return the same error regardless of whether user exists or password is wrong
            Err(IdentityError::InvalidCredentials)
        }
    }
}

impl Default for LocalUserProvider {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl<S: LocalUserStore + ?Sized> IdentityProvider for LocalUserProvider<S> {
    fn provider_id(&self) -> &str {
        "local"
    }

    async fn verify(&self, auth_payload: serde_json::Value) -> IdentityResult<VerifiedIdentity> {
        let payload: LocalAuthPayload =
            serde_json::from_value(auth_payload).map_err(|_| IdentityError::InvalidPayload)?;

        let user = self
            .verify_user(&payload.username, &payload.password)
            .await?;

        Ok(VerifiedIdentity {
            provider_id: self.provider_id().to_string(),
            subject: user.username,
            email: user.email,
            display_name: user.display_name,
            metadata: user.metadata,
        })
    }

    /// The stored hash. It has a salt, so it changes even when the new password is the old one.
    async fn credential_version(
        &self,
        auth_payload: &serde_json::Value,
    ) -> IdentityResult<Option<String>> {
        let payload = LocalAuthPayload::deserialize(auth_payload)
            .map_err(|_| IdentityError::InvalidPayload)?;
        let user = self.users.find_user(&payload.username).await?;
        Ok(user.map(|user| user.password_hash))
    }
}

#[cfg(test)]
mod tests;
