//! The time the app treats as now. Injected, so a fixture draws the same tomorrow as today.

use gpui::{App, Global};
use jiff::Timestamp;
use jiff::tz::TimeZone;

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

/// `at` as the app says a time: on `now`'s day "11:40", on another day "14 Dec, 10:58", in
/// another year "3 Nov 2025, 10:58" (DESIGN, Offline; Bridge states' "until").
pub fn when(at: Timestamp, now: Timestamp, tz: &TimeZone) -> String {
    let at = at.to_zoned_datetime(tz.clone());
    let today = now.to_zoned_datetime(tz.clone()).date();
    let format = if at.date() == today {
        "%H:%M"
    } else if at.year() == today.year() {
        "%-d %b, %H:%M"
    } else {
        "%-d %b %Y, %H:%M"
    };
    at.strftime(format).to_string()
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

    fn at(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    #[test]
    fn a_time_today_is_its_time() {
        let now = at("2026-12-15T11:24:00Z");
        assert_eq!(
            when(at("2026-12-15T11:40:00Z"), now, &TimeZone::UTC),
            "11:40"
        );
    }

    #[test]
    fn a_time_on_another_day_has_its_day() {
        let now = at("2026-12-15T11:24:00Z");
        assert_eq!(
            when(at("2026-12-14T10:58:00Z"), now, &TimeZone::UTC),
            "14 Dec, 10:58"
        );
    }

    #[test]
    fn a_time_in_another_year_has_its_year() {
        let now = at("2026-12-15T11:24:00Z");
        assert_eq!(
            when(at("2025-11-03T10:58:00Z"), now, &TimeZone::UTC),
            "3 Nov 2025, 10:58"
        );
        // New Year's Eve, seen on New Year's Day.
        assert_eq!(
            when(
                at("2026-12-31T23:30:00Z"),
                at("2027-01-01T09:00:00Z"),
                &TimeZone::UTC
            ),
            "31 Dec 2026, 23:30"
        );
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
