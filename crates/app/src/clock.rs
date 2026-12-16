//! The time the app treats as now. Injected, so a fixture draws the same tomorrow as today.

use gpui::{App, Global};
use jiff::Timestamp;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Clock {
    /// The system's clock.
    System,
    /// A fixed instant: a fixture's "now".
    Fixed(Timestamp),
}

impl Global for Clock {}

impl Clock {
    pub fn now(self) -> Timestamp {
        match self {
            Clock::System => Timestamp::now(),
            Clock::Fixed(at) => at,
        }
    }

    /// Now, by the app's clock (the system's until one is set).
    pub fn current(cx: &App) -> Timestamp {
        cx.try_global::<Clock>()
            .copied()
            .unwrap_or(Clock::System)
            .now()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fixed_clock_stands_still() {
        let at: Timestamp = "2026-12-15T11:24:00Z".parse().unwrap();
        let clock = Clock::Fixed(at);
        assert_eq!(clock.now(), at);
        assert_eq!(clock.now(), clock.now());
    }

    #[gpui::test]
    fn the_app_reads_the_clock_it_is_given(cx: &mut gpui::TestAppContext) {
        let at: Timestamp = "2026-12-15T11:24:00Z".parse().unwrap();
        cx.update(|cx| {
            assert_ne!(Clock::current(cx), at);
            cx.set_global(Clock::Fixed(at));
            assert_eq!(Clock::current(cx), at);
        });
    }
}
