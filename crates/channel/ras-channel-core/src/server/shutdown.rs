//! Closing the channels of a server that stops.

use super::spread::between;
use std::{
    sync::{Arc, OnceLock},
    time::Duration,
};
use tokio::{sync::watch, time::sleep};
use tokio_util::sync::CancellationToken;

/// Closes the channels of a server before it stops, for instance when a new version is deployed.
///
/// A WebSocket outlives the request that opened it, so the graceful shutdown of `axum::serve` does
/// not wait for it. Without this, the process ends in the middle of a handler, and the client sees
/// a connection that broke.
///
/// ```rust,ignore
/// let shutdown = Shutdown::new();
/// let app = LiveBuilder::new(service).shutdown(shutdown.clone()).build();
/// axum::serve(listener, app).with_graceful_shutdown(terminated()).await?;
/// shutdown.close_channels(Duration::from_secs(10)).await;
/// ```
///
/// Clones share the state, so one `Shutdown` can serve the builders of several services.
#[derive(Clone, Debug, Default)]
pub struct Shutdown(Arc<State>);

#[derive(Debug, Default)]
struct State {
    begun: CancellationToken,
    /// The time over which the channels close. Set before `begun` is cancelled.
    over: OnceLock<Duration>,
    /// How many channels are open. Only a caller that waits for zero subscribes, so opening a
    /// channel wakes nobody up.
    open: watch::Sender<usize>,
}

/// One open channel. Dropping it says that its handler is done.
pub(super) struct Open(Shutdown);

impl Drop for Open {
    fn drop(&mut self) {
        self.0.0.open.send_modify(|open| *open -= 1);
    }
}

impl Shutdown {
    /// A shutdown that has not begun.
    pub fn new() -> Self {
        Self::default()
    }

    /// Closes every channel with [`CloseReason::GoingAway`](crate::CloseReason::GoingAway), and
    /// waits until the handlers are done. New channels are refused with 503 from now on.
    ///
    /// Each channel closes at a random moment within `over`. Its client opens a new one at once,
    /// and the other instances get the clients spread over that time instead of all together.
    /// After that a handler has `handler_grace` to clean up, so allow for `over` and that much
    /// more before the process is killed.
    pub async fn close_channels(&self, over: Duration) {
        // A second call waits as well, and does not change the time.
        let _ = self.0.over.set(over);
        self.0.begun.cancel();
        // The sender is right here, so waiting cannot fail.
        let _ = self.0.open.subscribe().wait_for(|open| *open == 0).await;
    }

    /// Counts a channel in, unless the shutdown has begun.
    pub(super) fn enter(&self) -> Option<Open> {
        self.0.open.send_modify(|open| *open += 1);
        // Counted first: `close_channels` either waits for this channel or was seen here.
        let open = Open(self.clone());
        (!self.0.begun.is_cancelled()).then_some(open)
    }

    /// Waits until a channel has to close.
    pub(super) async fn reached(&self) {
        self.0.begun.cancelled().await;
        let over = self.0.over.get().copied().unwrap_or_default();
        sleep(between(Duration::ZERO, over)).await;
    }
}
