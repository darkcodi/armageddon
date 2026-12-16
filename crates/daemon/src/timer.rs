//! The daemon's waits: until a time of day (a request's deadline), or for a span of running
//! time (the 60 s between health checks). [`Clock`] tells the time; a [`Timer`] also waits on
//! it, so tests move time by hand with [`ManualTimer`] and every wait that has come due wakes.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use armageddon_core::clock::{Clock, ManualClock};
use jiff::{SignedDuration, Timestamp};
use tokio::sync::oneshot;

/// A wait, to be awaited or dropped.
pub type Sleep = Pin<Box<dyn Future<Output = ()> + Send + 'static>>;

/// The longest a wait for a time of day sleeps before it reads the clock again: a clock set
/// back or forward, or a laptop's sleep, is seen within this.
pub const RECHECK: Duration = Duration::from_secs(60);

/// A clock that can be waited on.
pub trait Timer: Clock {
    /// Waits until the clock reads `at` or later.
    fn sleep_until(&self, at: Timestamp) -> Sleep;

    /// Waits for `period` of the daemon's running time. On the system timer that is tokio's
    /// monotonic time: after a laptop's sleep, the wait goes on for what is left of it.
    fn sleep(&self, period: Duration) -> Sleep;
}

/// The real time.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemTimer;

impl Clock for SystemTimer {
    fn now(&self) -> Timestamp {
        Timestamp::now()
    }
}

impl Timer for SystemTimer {
    fn sleep_until(&self, at: Timestamp) -> Sleep {
        Box::pin(async move {
            loop {
                let left = at.duration_since(Timestamp::now());
                if left <= SignedDuration::ZERO {
                    return;
                }
                let left = Duration::try_from(left).unwrap_or(RECHECK).min(RECHECK);
                tokio::time::sleep(left).await;
            }
        })
    }

    fn sleep(&self, period: Duration) -> Sleep {
        Box::pin(tokio::time::sleep(period))
    }
}

/// A time that moves only when told to, waking every wait that has come due. For tests.
#[derive(Debug)]
pub struct ManualTimer {
    clock: ManualClock,
    /// Each wait's time and its wake-up. The clock is moved under this lock, so a wait that
    /// reads the clock and then registers can't miss a move in between.
    waits: Mutex<Vec<(Timestamp, oneshot::Sender<()>)>>,
}

impl ManualTimer {
    pub fn new(at: Timestamp) -> Self {
        Self {
            clock: ManualClock::new(at),
            waits: Mutex::new(Vec::new()),
        }
    }

    pub fn advance(&self, by: Duration) {
        let mut waits = self.waits();
        self.clock
            .advance(SignedDuration::try_from(by).unwrap_or(SignedDuration::MAX));
        self.wake(&mut waits);
    }

    pub fn set(&self, at: Timestamp) {
        let mut waits = self.waits();
        self.clock.set(at);
        self.wake(&mut waits);
    }

    /// How many waits are pending. A test moves the clock once the waits it expects have
    /// begun: a wait that begins after a move is measured from the new time.
    pub fn sleepers(&self) -> usize {
        let mut waits = self.waits();
        waits.retain(|(_, wake)| !wake.is_closed());
        waits.len()
    }

    fn waits(&self) -> MutexGuard<'_, Vec<(Timestamp, oneshot::Sender<()>)>> {
        self.waits.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wake(&self, waits: &mut Vec<(Timestamp, oneshot::Sender<()>)>) {
        let now = self.clock.now();
        let (due, rest): (Vec<_>, Vec<_>) = std::mem::take(waits)
            .into_iter()
            .partition(|(at, _)| *at <= now);
        *waits = rest;
        for (_, wake) in due {
            let _ = wake.send(());
        }
    }

    fn wait(&self, at: impl FnOnce(Timestamp) -> Timestamp) -> Sleep {
        let mut waits = self.waits();
        let now = self.clock.now();
        let at = at(now);
        if at <= now {
            return Box::pin(std::future::ready(()));
        }
        let (wake, woken) = oneshot::channel();
        waits.push((at, wake));
        Box::pin(async move {
            // A timer dropped never wakes anyone: the wait goes on, as real time would.
            if woken.await.is_err() {
                std::future::pending::<()>().await;
            }
        })
    }
}

impl Clock for ManualTimer {
    fn now(&self) -> Timestamp {
        self.clock.now()
    }
}

impl Timer for ManualTimer {
    fn sleep_until(&self, at: Timestamp) -> Sleep {
        self.wait(|_| at)
    }

    fn sleep(&self, period: Duration) -> Sleep {
        let period = SignedDuration::try_from(period).unwrap_or(SignedDuration::MAX);
        self.wait(|now| now.checked_add(period).unwrap_or(Timestamp::MAX))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;

    fn at(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    /// Spawns `sleep` and gives a flag that turns true when it ends.
    fn watch(sleep: Sleep) -> Arc<AtomicBool> {
        let done = Arc::new(AtomicBool::new(false));
        let flag = done.clone();
        tokio::spawn(async move {
            sleep.await;
            flag.store(true, Ordering::SeqCst);
        });
        done
    }

    async fn settle() {
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test]
    async fn the_system_timer_wakes_at_its_time_not_at_its_recheck() {
        let timer = SystemTimer;
        let start = std::time::Instant::now();
        let at = timer.now().checked_add(Duration::from_millis(100)).unwrap();
        tokio::time::timeout(Duration::from_secs(10), timer.sleep_until(at))
            .await
            .unwrap();
        assert!(timer.now() >= at);
        assert!(start.elapsed() >= Duration::from_millis(100));
        // A time already past is no wait.
        tokio::time::timeout(Duration::from_secs(1), timer.sleep_until(at))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_manual_wait_wakes_once_its_time_has_come() {
        let timer = ManualTimer::new(at("2026-12-15T11:24:00Z"));
        let deadline = watch(timer.sleep_until(at("2026-12-15T11:25:00Z")));
        let period = watch(timer.sleep(Duration::from_secs(30)));
        assert_eq!(timer.sleepers(), 2);

        timer.advance(Duration::from_secs(29));
        settle().await;
        assert!(!deadline.load(Ordering::SeqCst) && !period.load(Ordering::SeqCst));

        timer.advance(Duration::from_secs(1));
        settle().await;
        assert!(!deadline.load(Ordering::SeqCst) && period.load(Ordering::SeqCst));
        assert_eq!(timer.sleepers(), 1);

        timer.set(at("2026-12-15T12:00:00Z"));
        settle().await;
        assert!(deadline.load(Ordering::SeqCst));
        assert_eq!(timer.sleepers(), 0);
    }

    #[tokio::test]
    async fn a_wait_for_a_time_past_ends_at_once() {
        let timer = ManualTimer::new(at("2026-12-15T11:24:00Z"));
        let past = watch(timer.sleep_until(at("2026-12-15T11:00:00Z")));
        let now = watch(timer.sleep(Duration::ZERO));
        settle().await;
        assert!(past.load(Ordering::SeqCst) && now.load(Ordering::SeqCst));
        assert_eq!(timer.sleepers(), 0);
        tokio::time::timeout(
            Duration::from_secs(1),
            SystemTimer.sleep_until(at("2026-12-15T11:00:00Z")),
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn a_dropped_wait_is_no_longer_counted() {
        let timer = ManualTimer::new(at("2026-12-15T11:24:00Z"));
        let sleep = timer.sleep(Duration::from_secs(60));
        assert_eq!(timer.sleepers(), 1);
        drop(sleep);
        assert_eq!(timer.sleepers(), 0);
    }
}
