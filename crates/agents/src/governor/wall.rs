//! The wall clock the governor reads and waits on, and the person's time zone.

use std::time::Duration;

use jiff::Timestamp;
use jiff::tz::TimeZone;

use crate::runtime::BoxFuture;

/// The longest a wait for a time of day sleeps before it reads the clock again: a clock set
/// back or forward, or a laptop's sleep, is seen within this.
pub const RECHECK: Duration = Duration::from_secs(60);

/// What time it is, where the person is, and a way to wait for a time.
pub trait Wall: Send + Sync {
    fn now(&self) -> Timestamp;
    /// Read for every decision, so a person who moves zones gets their new midnight.
    fn tz(&self) -> TimeZone;
    /// Waits until the clock reads `at` or later.
    fn sleep_until(&self, at: Timestamp) -> BoxFuture<'static, ()>;
}

/// The system's clock, in a time zone the daemon gives.
#[derive(Debug, Clone)]
pub struct SystemWall {
    tz: TimeZone,
}

impl SystemWall {
    pub fn new(tz: TimeZone) -> Self {
        Self { tz }
    }
}

impl Wall for SystemWall {
    fn now(&self) -> Timestamp {
        Timestamp::now()
    }

    fn tz(&self) -> TimeZone {
        self.tz.clone()
    }

    fn sleep_until(&self, at: Timestamp) -> BoxFuture<'static, ()> {
        Box::pin(async move {
            loop {
                let left = at.duration_since(Timestamp::now());
                if !left.is_positive() {
                    return;
                }
                let left = Duration::try_from(left).unwrap_or(RECHECK);
                tokio::time::sleep(left.min(RECHECK)).await;
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_system_wall_waits_until_the_time_and_no_longer() {
        let wall = SystemWall::new(TimeZone::UTC);
        let t0 = std::time::Instant::now();
        wall.sleep_until(wall.now() - jiff::SignedDuration::from_secs(5))
            .await;
        assert!(t0.elapsed() < Duration::from_millis(100));
        let at = wall.now() + jiff::SignedDuration::from_millis(30);
        tokio::time::timeout(Duration::from_secs(5), wall.sleep_until(at))
            .await
            .unwrap();
        assert!(wall.now() >= at);
    }
}
