//! How fast one client may send.

use super::ChannelConfig;
use std::time::Duration;
use tokio::time::{Instant, sleep_until};

/// Lets `message_burst` frames pass at once, and `messages_per_second` over time.
pub(super) struct Pace {
    /// The share of a second that one frame uses up.
    each: Duration,
    burst: Duration,
    /// When everything that was let through is paid for.
    paid_at: Instant,
}

impl Pace {
    pub(super) fn new(config: &ChannelConfig) -> Self {
        let each = Duration::from_secs(1) / config.messages_per_second;
        Self {
            each,
            burst: each * (config.message_burst - 1),
            paid_at: Instant::now(),
        }
    }

    /// Waits until the client may send one more frame.
    pub(super) async fn wait(&mut self) {
        let now = Instant::now();
        let ahead = self.paid_at.saturating_duration_since(now);
        self.paid_at = now + ahead + self.each;
        if ahead > self.burst {
            sleep_until(now + (ahead - self.burst)).await;
        }
    }
}
