//! The time retries and expiries run on (SPEC §17), injected so tests run in virtual time.

use std::future::Future;
use std::time::Duration;

/// How a sequence of retries waits, and how long it has been running.
pub trait Pacer: Send + Sync {
    /// Time since the sequence began.
    fn elapsed(&self) -> Duration;
    /// Waits for `duration`.
    fn sleep(&self, duration: Duration) -> impl Future<Output = ()> + Send;
}

/// The real time, from when it was made: make one for each action or request sent.
#[derive(Clone, Copy, Debug)]
pub struct TokioPacer {
    start: tokio::time::Instant,
}

impl TokioPacer {
    pub fn start() -> Self {
        Self {
            start: tokio::time::Instant::now(),
        }
    }
}

impl Pacer for TokioPacer {
    fn elapsed(&self) -> Duration {
        self.start.elapsed()
    }

    fn sleep(&self, duration: Duration) -> impl Future<Output = ()> + Send {
        tokio::time::sleep(duration)
    }
}
