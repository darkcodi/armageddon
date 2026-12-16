//! The SDK's clock: [`Pacer`] for every wait, and the wall clock for the times it writes, so
//! tests replace both and run backoff and expiries in virtual time.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use armageddon_proto::Timestamp;

use crate::{Pacer, TokioPacer};

/// The time the SDK runs on: every wait goes through [`Pacer::sleep`], and every time it writes
/// comes from [`Clock::now`].
pub trait Clock: Pacer + 'static {
    /// The wall clock, for the times the bridge reports.
    fn now(&self) -> Timestamp;
}

/// The real clocks.
#[derive(Clone, Copy, Debug)]
pub struct SystemClock(TokioPacer);

impl SystemClock {
    pub fn new() -> Self {
        Self(TokioPacer::start())
    }
}

impl Default for SystemClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Pacer for SystemClock {
    fn elapsed(&self) -> Duration {
        self.0.elapsed()
    }

    fn sleep(&self, duration: Duration) -> impl Future<Output = ()> + Send {
        self.0.sleep(duration)
    }
}

impl Clock for SystemClock {
    fn now(&self) -> Timestamp {
        Timestamp::from(jiff::Timestamp::now())
    }
}

/// [`Clock`] behind an `Arc`, so the SDK's tasks share one without being generic over it.
trait ErasedClock: Send + Sync {
    fn now(&self) -> Timestamp;
    fn elapsed(&self) -> Duration;
    fn sleep(&self, duration: Duration) -> Pin<Box<dyn Future<Output = ()> + Send + '_>>;
}

impl<C: Clock> ErasedClock for C {
    fn now(&self) -> Timestamp {
        Clock::now(self)
    }

    fn elapsed(&self) -> Duration {
        Pacer::elapsed(self)
    }

    fn sleep(&self, duration: Duration) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(Pacer::sleep(self, duration))
    }
}

#[derive(Clone)]
pub(crate) struct SharedClock(Arc<dyn ErasedClock>);

impl SharedClock {
    pub(crate) fn new(clock: impl Clock) -> Self {
        Self(Arc::new(clock))
    }

    pub(crate) fn now(&self) -> Timestamp {
        self.0.now()
    }
}

impl Pacer for SharedClock {
    fn elapsed(&self) -> Duration {
        self.0.elapsed()
    }

    fn sleep(&self, duration: Duration) -> impl Future<Output = ()> + Send {
        self.0.sleep(duration)
    }
}

impl std::fmt::Debug for SharedClock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SharedClock")
    }
}
