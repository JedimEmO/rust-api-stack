//! Limits and intervals of a channel service.

use std::time::Duration;

/// Limits and intervals of the channels of one service.
///
/// ```rust
/// # use ras_channel_core::ChannelConfig;
/// let mut config = ChannelConfig::default();
/// config.max_message_size = 1024 * 1024;
/// ```
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ChannelConfig {
    /// The largest message a client may send, in bytes. 64 KiB by default.
    pub max_message_size: usize,
    /// How many outgoing messages wait for a slow client before `send` waits and `try_send`
    /// fails. 64 by default.
    pub queue: usize,
    /// How often the session and the access to the channel are checked again. A signed-out user
    /// keeps a connection for at most this long. 30 seconds by default.
    pub recheck_every: Duration,
    /// How often the server pings the client. 30 seconds by default.
    pub ping_every: Duration,
    /// How long a client may be silent; an answer to a ping counts. 90 seconds by default.
    pub idle_timeout: Duration,
    /// How long one message may take to leave. 10 seconds by default.
    pub write_timeout: Duration,
    /// How long a handler may go on after its connection ended, to clean up. It is dropped after
    /// that. 10 seconds by default.
    pub handler_grace: Duration,
    /// Connections of the whole service. 10,000 by default.
    pub max_connections: usize,
    /// Connections of one signed-in user. 32 by default.
    pub max_connections_per_user: usize,
    /// Connections of all anonymous callers together, so that they cannot take every connection
    /// from signed-in users. 5,000 by default.
    pub max_anonymous_connections: usize,
}

impl Default for ChannelConfig {
    fn default() -> Self {
        Self {
            max_message_size: 64 * 1024,
            queue: 64,
            recheck_every: Duration::from_secs(30),
            ping_every: Duration::from_secs(30),
            idle_timeout: Duration::from_secs(90),
            write_timeout: Duration::from_secs(10),
            handler_grace: Duration::from_secs(10),
            max_connections: 10_000,
            max_connections_per_user: 32,
            max_anonymous_connections: 5_000,
        }
    }
}

impl ChannelConfig {
    /// Refuses values that would switch a protection off or close every connection.
    pub fn validate(&self) -> Result<(), &'static str> {
        let durations = [
            (self.recheck_every, "recheck_every is zero"),
            (self.ping_every, "ping_every is zero"),
            (self.write_timeout, "write_timeout is zero"),
        ];
        if let Some((_, problem)) = durations.iter().find(|(value, _)| value.is_zero()) {
            return Err(problem);
        }
        if self.queue == 0 {
            return Err("queue is zero");
        }
        if self.max_message_size == 0 {
            return Err("max_message_size is zero");
        }
        if self.idle_timeout <= self.ping_every {
            return Err("idle_timeout must be longer than ping_every, or quiet clients are closed");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_is_valid_and_each_bad_value_is_refused() {
        assert_eq!(ChannelConfig::default().validate(), Ok(()));
        let bad: [fn(&mut ChannelConfig); 6] = [
            |config| config.recheck_every = Duration::ZERO,
            |config| config.ping_every = Duration::ZERO,
            |config| config.write_timeout = Duration::ZERO,
            |config| config.queue = 0,
            |config| config.max_message_size = 0,
            |config| config.idle_timeout = config.ping_every,
        ];
        for (index, change) in bad.into_iter().enumerate() {
            let mut config = ChannelConfig::default();
            change(&mut config);
            assert!(config.validate().is_err(), "change {index}");
        }
    }
}
