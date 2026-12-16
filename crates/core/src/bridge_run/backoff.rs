//! How long to wait before restarting a command-mode bridge (SPEC §7.2): 1 s, 2 s,
//! 4 s, … up to 5 min, back to the start after 10 min of running.

use std::time::Duration;

/// The schedule, with its state: how many restarts in a row so far.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backoff {
    base: Duration,
    cap: Duration,
    reset_after: Duration,
    failures: u32,
}

impl Default for Backoff {
    /// SPEC §7.2's values.
    fn default() -> Self {
        Self::new(
            Duration::from_secs(1),
            Duration::from_secs(5 * 60),
            Duration::from_secs(10 * 60),
        )
    }
}

impl Backoff {
    /// `base` doubles after each exit up to `cap`; a run of `reset_after` or longer
    /// starts the sequence again.
    pub fn new(base: Duration, cap: Duration, reset_after: Duration) -> Self {
        Self {
            base,
            cap,
            reset_after,
            failures: 0,
        }
    }

    /// The wait before the next start, after a run that lasted `ran_for`.
    pub fn after_exit(&mut self, ran_for: Duration) -> Duration {
        if ran_for >= self.reset_after {
            self.failures = 0;
        }
        // 2^n overflows past n = 31 in u32; the cap binds long before that.
        let factor = 1u32.checked_shl(self.failures.min(31)).unwrap_or(u32::MAX);
        let delay = self
            .base
            .checked_mul(factor)
            .map_or(self.cap, |d| d.min(self.cap));
        self.failures = self.failures.saturating_add(1);
        delay
    }

    /// Forget past failures: the bridge was started on purpose.
    pub fn reset(&mut self) {
        self.failures = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const QUICK: Duration = Duration::ZERO;

    #[test]
    fn the_sequence_doubles_to_the_cap_and_stays() {
        let mut b = Backoff::default();
        let secs: Vec<u64> = (0..12).map(|_| b.after_exit(QUICK).as_secs()).collect();
        assert_eq!(secs, [1, 2, 4, 8, 16, 32, 64, 128, 256, 300, 300, 300]);
    }

    #[test]
    fn it_never_overflows() {
        let mut b = Backoff::default();
        for _ in 0..1000 {
            assert!(b.after_exit(QUICK) <= Duration::from_secs(300));
        }
    }

    #[test]
    fn ten_minutes_of_running_resets_it() {
        let mut b = Backoff::default();
        for _ in 0..5 {
            b.after_exit(QUICK);
        }
        assert_eq!(
            b.after_exit(Duration::from_secs(600)),
            Duration::from_secs(1)
        );
        assert_eq!(b.after_exit(QUICK), Duration::from_secs(2));
    }

    #[test]
    fn just_under_ten_minutes_does_not() {
        let mut b = Backoff::default();
        for _ in 0..5 {
            b.after_exit(QUICK);
        }
        assert_eq!(
            b.after_exit(Duration::from_millis(599_999)),
            Duration::from_secs(32)
        );
    }

    #[test]
    fn reset_starts_again() {
        let mut b = Backoff::default();
        b.after_exit(QUICK);
        b.after_exit(QUICK);
        b.reset();
        assert_eq!(b.after_exit(QUICK), Duration::from_secs(1));
    }
}
