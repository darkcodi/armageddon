use super::*;
use armageddon_proto::local_api::attention::Weekday;
use jiff::civil::date;

static UTC: TimeZone = TimeZone::UTC;

fn ts(s: &str) -> Timestamp {
    s.parse().unwrap()
}

fn eastern() -> TimeZone {
    TimeZone::posix("EST5EDT,M3.2.0,M11.1.0").unwrap()
}

#[test]
fn working_hours_are_half_open_on_working_days_only() {
    let settings = Attention::default();
    let c = Calendar::new(&settings, &UTC);
    for (now, inside) in [
        ("2026-12-14T08:59:59.999999999Z", false),
        ("2026-12-14T09:00:00Z", true),
        ("2026-12-14T17:59:59.999999999Z", true),
        ("2026-12-14T18:00:00Z", false),
        ("2026-12-13T12:00:00Z", false),
    ] {
        assert_eq!(c.in_working_hours(ts(now)), inside, "{now}");
    }
    assert_eq!(
        c.previous_working_day(date(2026, 12, 14)),
        Some(date(2026, 12, 11))
    );
}

#[test]
fn the_next_wake_is_strictly_later_including_hours_and_local_midnight() {
    let settings = Attention::default();
    let c = Calendar::new(&settings, &UTC);
    let edges = [
        "2026-12-18T00:00:00Z",
        "2026-12-18T09:00:00Z",
        "2026-12-18T18:00:00Z",
        "2026-12-19T00:00:00Z",
        "2026-12-20T00:00:00Z",
        "2026-12-21T00:00:00Z",
    ];
    for [now, next] in edges.array_windows() {
        assert_eq!(c.next_wake(ts(now)), Some(ts(next)), "{now}");
    }
}

#[test]
fn working_hours_respect_configured_days_and_dst_zones() {
    let mut settings = Attention::default();
    settings.working_hours.days = vec![Weekday::Sunday];
    let zone = eastern();
    let c = Calendar::new(&settings, &zone);
    // Sunday 2026-03-08 is US spring-forward day (EST -05:00 -> EDT -04:00 at 02:00).
    assert!(!c.in_working_hours(ts("2026-03-08T12:59:59Z"))); // 08:59:59 EDT
    assert!(c.in_working_hours(ts("2026-03-08T13:00:00Z"))); // 09:00:00 EDT
    assert!(c.in_working_hours(ts("2026-03-08T21:59:59Z"))); // 17:59:59 EDT
    assert!(!c.in_working_hours(ts("2026-03-08T22:00:00Z"))); // 18:00:00 EDT
    assert_eq!(
        c.next_wake(ts("2026-03-08T06:00:00Z")),
        Some(ts("2026-03-08T13:00:00Z"))
    );
    assert_eq!(
        c.start_of_day(date(2026, 3, 8)),
        Some(ts("2026-03-08T05:00:00Z"))
    );
    assert_eq!(
        c.end_of_day(date(2026, 3, 8)),
        Some(ts("2026-03-09T04:00:00Z"))
    );
}
