//! A clock for playing a story at its own time in a process of its own (`--now`).

use std::future::Future;
use std::time::Duration;

use armageddon_bridge::sdk::Clock;
use armageddon_bridge::{Pacer, TokioPacer};
use armageddon_proto::Timestamp;

/// The real clock's pace, from a start of the caller's choosing: started at the story's now,
/// the mock plays the story at its own times.
#[derive(Clone, Copy, Debug)]
pub struct StoryClock {
    start: jiff::Timestamp,
    pacer: TokioPacer,
}

impl StoryClock {
    pub fn starting_at(at: Timestamp) -> Self {
        Self {
            start: at.as_jiff(),
            pacer: TokioPacer::start(),
        }
    }
}

impl Pacer for StoryClock {
    fn elapsed(&self) -> Duration {
        self.pacer.elapsed()
    }

    fn sleep(&self, duration: Duration) -> impl Future<Output = ()> + Send {
        self.pacer.sleep(duration)
    }
}

impl Clock for StoryClock {
    fn now(&self) -> Timestamp {
        let elapsed = jiff::SignedDuration::try_from(self.elapsed()).unwrap_or_default();
        Timestamp::from(self.start.saturating_add(elapsed).unwrap_or(self.start))
    }
}
