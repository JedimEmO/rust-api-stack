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
    /// How many messages, pings included, a client may send per second, over time. 100 by default.
    ///
    /// The server reads no faster than this from one connection. So nothing is lost: what the
    /// client sends above the limit waits in the network, and then at the client. The limit
    /// counts for each connection; a user has up to `max_connections_per_user` of them.
    pub messages_per_second: u32,
    /// How many messages a client that was quiet may send at once, before `messages_per_second`
    /// holds. 200 by default.
    pub message_burst: u32,
    /// How many outgoing messages wait for a slow client before `send` waits and `try_send`
    /// fails. 64 by default.
    pub queue: usize,
    /// The longest time between two checks of the session and of the access to the channel. A
    /// signed-out user keeps a connection for at most this long. 30 seconds by default.
    ///
    /// Each check comes at a random moment between half and three quarters of this time after the
    /// one before, so that channels that were opened together are not checked together.
    pub recheck_every: Duration,
    /// How much longer a channel stays open when the checks cannot be made, for instance because
    /// the session store is down. Zero by default: the channel closes when no check succeeded for
    /// `recheck_every`.
    ///
    /// The checks are tried again until then. With enough time for a failover, a short outage does
    /// not disconnect everybody; a user who signs out during the outage stays connected as long.
    pub outage_grace: Duration,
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
            messages_per_second: 100,
            message_burst: 200,
            queue: 64,
            recheck_every: Duration::from_secs(30),
            outage_grace: Duration::ZERO,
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
        const YEAR: Duration = Duration::from_secs(365 * 24 * 3600);
        if self.recheck_every.max(self.outage_grace) > YEAR {
            return Err("recheck_every or outage_grace is longer than a year");
        }
        if self.queue == 0 {
            return Err("queue is zero");
        }
        if self.messages_per_second == 0 || self.message_burst == 0 {
            return Err("messages_per_second or message_burst is zero");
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
        let bad: [fn(&mut ChannelConfig); 9] = [
            |config| config.outage_grace = Duration::MAX,
            |config| config.recheck_every = Duration::ZERO,
            |config| config.ping_every = Duration::ZERO,
            |config| config.write_timeout = Duration::ZERO,
            |config| config.queue = 0,
            |config| config.max_message_size = 0,
            |config| config.messages_per_second = 0,
            |config| config.message_burst = 0,
            |config| config.idle_timeout = config.ping_every,
        ];
        for (index, change) in bad.into_iter().enumerate() {
            let mut config = ChannelConfig::default();
            change(&mut config);
            assert!(config.validate().is_err(), "change {index}");
        }
    }
}
