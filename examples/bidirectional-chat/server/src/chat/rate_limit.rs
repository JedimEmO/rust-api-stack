//! How many messages a user may send in a minute, over all of their connections.

use crate::config::RateLimitConfig;
use std::{
    collections::HashMap,
    sync::{Mutex, PoisonError},
    time::Duration,
};
use tokio::time::Instant;

const WINDOW: Duration = Duration::from_secs(60);

pub(super) struct RateLimit {
    config: RateLimitConfig,
    /// The start of the window of each user, and the messages in it.
    windows: Mutex<HashMap<String, (Instant, u32)>>,
}

impl RateLimit {
    pub(super) fn new(config: RateLimitConfig) -> Self {
        Self {
            config,
            windows: Mutex::default(),
        }
    }

    /// Counts a message. The error is the limit that it exceeds.
    pub(super) fn count(&self, username: &str) -> Result<(), u32> {
        if !self.config.enabled {
            return Ok(());
        }
        let now = Instant::now();
        let mut windows = self.windows.lock().unwrap_or_else(PoisonError::into_inner);
        // A user who leaves keeps the window: coming back must not reset it.
        windows.retain(|_, (start, _)| now.duration_since(*start) < WINDOW);
        let (_, sent) = windows.entry(username.to_string()).or_insert((now, 0));
        if *sent >= self.config.messages_per_minute {
            return Err(self.config.messages_per_minute);
        }
        *sent += 1;
        Ok(())
    }
}
