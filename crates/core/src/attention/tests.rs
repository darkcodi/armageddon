use super::*;
use BriefingKind::{EndOfDay, Morning};
use armageddon_proto::local_api::attention::{ClockTime, Weekday};
use jiff::civil::date;

static UTC: TimeZone = TimeZone::UTC;

fn ts(s: &str) -> Timestamp {
    s.parse().unwrap()
}

fn due(kind: BriefingKind, s: &str) -> DueBriefing {
    DueBriefing {
        kind,
        at: ts(s).into(),
    }
}

fn clock(time: &str) -> ClockTime {
    ClockTime::parse(time).unwrap()
}

fn sunday(morning: &str, evening: &str) -> Attention {
    let mut a = Attention::default();
    a.working_hours.days = vec![Weekday::Sunday];
    a.briefings.morning.at = clock(morning);
    a.briefings.end_of_day.at = clock(evening);
    a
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
fn windows_start_at_the_slot_and_end_at_the_next_or_midnight() {
    let settings = Attention::default();
    let c = Calendar::new(&settings, &UTC);
    let morning = due(Morning, "2026-12-14T08:45:00Z");
    let end = due(EndOfDay, "2026-12-14T17:30:00Z");
    assert_eq!(c.active(ts("2026-12-14T08:44:59.999999999Z")), None);
    assert_eq!(c.active(morning.at.as_jiff()), Some(morning.clone()));
    assert_eq!(
        c.active(ts("2026-12-14T17:29:59.999999999Z")),
        Some(morning.clone())
    );
    assert_eq!(c.active(end.at.as_jiff()), Some(end.clone()));
    assert_eq!(
        c.active(ts("2026-12-14T23:59:59.999999999Z")),
        Some(end.clone())
    );
    assert_eq!(c.active(ts("2026-12-15T00:00:00Z")), None);
    assert_eq!(c.latest(Morning, end.at.as_jiff()), Some(morning.clone()));
    assert_eq!(c.next_briefing(morning.at.as_jiff()), Some(end));
}

#[test]
fn the_next_wake_is_strictly_later_including_hours_and_local_midnight() {
    let settings = Attention::default();
    let c = Calendar::new(&settings, &UTC);
    let edges = [
        "2026-12-18T00:00:00Z",
        "2026-12-18T08:45:00Z",
        "2026-12-18T09:00:00Z",
        "2026-12-18T17:30:00Z",
        "2026-12-18T18:00:00Z",
        "2026-12-19T00:00:00Z",
        "2026-12-20T00:00:00Z",
        "2026-12-21T00:00:00Z",
    ];
    for [now, next] in edges.array_windows() {
        assert_eq!(c.next_wake(ts(now)), Some(ts(next)), "{now}");
    }
    let saturday = ts("2026-12-19T15:00:00Z");
    assert_eq!(c.active(saturday), None);
    assert_eq!(
        c.latest(EndOfDay, saturday),
        Some(due(EndOfDay, "2026-12-18T17:30:00Z"))
    );
    assert_eq!(
        c.next_briefing(saturday),
        Some(due(Morning, "2026-12-21T08:45:00Z"))
    );
}

#[test]
fn morning_uses_only_an_app_action_strictly_before_its_own_local_day() {
    let settings = Attention::default();
    let zone = TimeZone::posix("<+0545>-5:45").unwrap();
    let c = Calendar::new(&settings, &zone);
    let monday = due(Morning, "2026-12-14T03:00:00Z");
    let midnight = ts("2026-12-13T18:15:00Z");
    let friday = ts("2026-12-11T12:15:00Z");
    assert_eq!(c.start_of_day(date(2026, 12, 14)), Some(midnight));
    assert_eq!(c.since(&monday, None), Some(friday));
    for call in [midnight, monday.at.as_jiff(), ts("2026-12-15T09:00:00Z")] {
        assert_eq!(c.since(&monday, Some(call)), Some(friday));
    }
    for call in [
        ts("2026-12-13T18:14:59.999999999Z"),
        ts("2026-12-08T14:00:00Z"),
    ] {
        assert_eq!(c.since(&monday, Some(call)), Some(call));
    }
}

#[test]
fn switches_affect_the_slots_and_the_start_of_the_evening_period() {
    let mut settings = Attention::default();
    let end = due(EndOfDay, "2026-12-14T17:30:00Z");
    let now = end.at.as_jiff();
    let morning = due(Morning, "2026-12-14T08:45:00Z");
    let call = Some(ts("2026-12-13T18:00:00Z"));
    let c = Calendar::new(&settings, &UTC);
    assert_eq!(c.since(&end, call), Some(morning.at.as_jiff()));

    settings.briefings.morning.on = false;
    settings.briefings.morning.at = clock("23:59");
    let c = Calendar::new(&settings, &UTC);
    assert_eq!(c.active(morning.at.as_jiff()), None);
    assert_eq!(c.next_briefing(morning.at.as_jiff()), Some(end.clone()));
    assert_eq!(c.latest(Morning, now), None);
    assert_eq!(c.since(&end, call), Some(ts("2026-12-14T09:00:00Z")));

    settings.briefings.end_of_day.on = false;
    let c = Calendar::new(&settings, &UTC);
    assert_eq!(c.active(now), None);
    assert_eq!(c.next_briefing(now), None);
    assert_eq!(c.latest(EndOfDay, now), None);
    assert_eq!(c.next_wake(now), Some(ts("2026-12-14T18:00:00Z")));

    settings.briefings.morning.on = true;
    settings.briefings.morning.at = clock("00:00");
    let c = Calendar::new(&settings, &UTC);
    assert_eq!(c.active(now), Some(due(Morning, "2026-12-14T00:00:00Z")));
    let midnight = ts("2026-12-15T00:00:00Z");
    assert_eq!(c.next_wake(ts("2026-12-14T23:59:59Z")), Some(midnight));
    assert_eq!(c.active(midnight).unwrap().at.as_jiff(), midnight);
}

#[test]
fn travel_recomputes_the_local_day_and_slots_at_the_same_instant() {
    let settings = Attention::default();
    let east = TimeZone::posix("<+0545>-5:45").unwrap();
    let west = eastern();
    let now = ts("2026-12-14T03:20:00Z");
    let c = Calendar::new(&settings, &east);
    assert_eq!(c.date(now), date(2026, 12, 14));
    assert!(c.in_working_hours(now));
    assert_eq!(c.active(now), Some(due(Morning, "2026-12-14T03:00:00Z")));
    let c = Calendar::new(&settings, &west);
    assert_eq!(c.date(now), date(2026, 12, 13));
    assert!(!c.in_working_hours(now));
    assert_eq!(c.active(now), None);
    assert_eq!(
        c.next_briefing(now),
        Some(due(Morning, "2026-12-14T13:45:00Z"))
    );
}

#[test]
fn a_gap_coalesces_the_slots_and_leaves_only_the_end_of_day() {
    let zone = eastern();
    let mut settings = sunday("02:10", "02:50");
    settings.working_hours.from = clock("02:15");
    settings.working_hours.to = clock("02:45");
    let c = Calendar::new(&settings, &zone);
    let before = ts("2027-03-14T06:59:59.999999999Z");
    let end = due(EndOfDay, "2027-03-14T07:00:00Z");
    let now = end.at.as_jiff();
    assert_eq!(c.active(before), None);
    assert_eq!(c.next_wake(before), Some(now));
    assert_eq!(c.next_briefing(before), Some(end.clone()));
    assert_eq!(c.active(now), Some(end.clone()));
    assert!(!c.in_working_hours(now));
    assert_eq!(c.since(&end, None), Some(now));
    assert_eq!(c.latest(EndOfDay, now), Some(end));
    assert_eq!(
        c.latest(Morning, now),
        Some(due(Morning, "2027-03-07T07:10:00Z"))
    );
    assert_eq!(c.next_wake(now), Some(ts("2027-03-15T04:00:00Z")));
    assert_eq!(
        c.next_briefing(now),
        Some(due(Morning, "2027-03-21T06:10:00Z"))
    );
    // Two weeks back from before next Sunday's first slot.
    assert_eq!(
        c.latest(Morning, ts("2027-03-21T06:09:59Z")),
        Some(due(Morning, "2027-03-07T07:10:00Z"))
    );
}

#[test]
fn a_half_hour_jump_uses_the_first_real_minute() {
    let zone = TimeZone::posix("STD-10:30DST-11,M10.1.0,M4.1.0").unwrap();
    let mut settings = sunday("02:15", "17:30");
    settings.working_hours.from = clock("02:20");
    let c = Calendar::new(&settings, &zone);
    let first = ts("2027-10-03T02:30:00+11:00");
    assert_eq!(c.next_wake(ts("2027-10-03T01:55:00+10:30")), Some(first));
    assert_eq!(c.active(first).unwrap().at.as_jiff(), first);
    assert!(c.in_working_hours(first));
    assert_eq!(
        c.end_of_day(date(2027, 10, 3)),
        Some(ts("2027-10-04T00:00:00+11:00"))
    );
}

#[test]
fn a_fold_never_reopens_hours_or_repeats_either_briefing() {
    let zone = eastern();
    let mut settings = sunday("01:15", "01:45");
    settings.working_hours.from = clock("01:10");
    settings.working_hours.to = clock("01:50");
    let c = Calendar::new(&settings, &zone);
    let first = ts("2027-11-07T01:20:00-04:00");
    let second = ts("2027-11-07T01:20:00-05:00");
    let morning = due(Morning, "2027-11-07T05:15:00Z");
    let end = due(EndOfDay, "2027-11-07T05:45:00Z");
    assert!(c.in_working_hours(first));
    assert!(!c.in_working_hours(second));
    assert_eq!(c.active(first), Some(morning.clone()));
    assert_eq!(c.active(second), Some(end.clone()));
    assert_eq!(c.latest(Morning, second), Some(morning.clone()));
    assert_eq!(c.since(&end, None), Some(morning.at.as_jiff()));
    assert_eq!(c.next_briefing(first), Some(end));
    assert_eq!(
        c.start_of_day(date(2027, 11, 7)),
        Some(ts("2027-11-07T04:00:00Z"))
    );
    assert_eq!(c.next_wake(second), Some(ts("2027-11-08T05:00:00Z")));
}

#[test]
fn midnight_can_be_missing() {
    let zone = TimeZone::posix("<-03>3<-02>,M9.1.6/24,M4.1.6/24").unwrap();
    let settings = sunday("00:30", "17:30");
    let c = Calendar::new(&settings, &zone);
    let start = ts("2027-09-05T01:00:00-02:00");
    assert_eq!(c.start_of_day(date(2027, 9, 5)), Some(start));
    assert_eq!(c.end_of_day(date(2027, 9, 4)), Some(start));
    assert_eq!(c.next_wake(ts("2027-09-04T23:59:59-03:00")), Some(start));
    let morning = c.active(start).unwrap();
    assert_eq!(morning.at.as_jiff(), start);
    assert_eq!(
        c.since(&morning, Some(start)),
        Some(ts("2027-08-29T18:00:00-03:00"))
    );
}

#[test]
fn a_skipped_friday_has_no_hours_or_slots() {
    // A 24-hour jump from UTC-10 to UTC+14 at the last Friday in December.
    let zone = TimeZone::posix("<-10>10<+14>-14,M12.5.5/0,M6.1.6/0").unwrap();
    let mut settings = Attention::default();
    settings.working_hours.days = vec![Weekday::Friday];
    let c = Calendar::new(&settings, &zone);
    let next_day = ts("2011-12-30T10:00:00Z");
    assert_eq!(c.date(next_day), date(2011, 12, 31));
    assert_eq!(c.start_of_day(date(2011, 12, 30)), None);
    assert_eq!(c.end_of_day(date(2011, 12, 30)), None);
    assert_eq!(c.end_of_day(date(2011, 12, 29)), Some(next_day));
    assert_eq!(
        c.previous_working_day(date(2012, 1, 6)),
        Some(date(2011, 12, 23))
    );
    let next = due(Morning, "2012-01-06T08:45:00+14:00");
    assert_eq!(
        c.next_briefing(ts("2011-12-23T21:00:00-10:00")),
        Some(next.clone())
    );
    assert_eq!(c.since(&next, None), Some(ts("2011-12-23T18:00:00-10:00")));
}

#[test]
fn limits_and_empty_days_stop_without_wrapping() {
    let mut settings = Attention::default();
    let c = Calendar::new(&settings, &UTC);
    assert_eq!(c.previous_working_day(Date::MIN), None);
    assert_eq!(c.end_of_day(Date::MAX), None);
    assert_eq!(c.next_wake(Timestamp::MAX), None);
    assert_eq!(c.next_briefing(Timestamp::MAX), None);
    assert_eq!(c.latest(Morning, Timestamp::MIN), None);
    settings.working_hours.days.clear();
    let c = Calendar::new(&settings, &UTC);
    assert_eq!(c.previous_working_day(date(2026, 12, 14)), None);
    let monday = ts("2026-12-14T10:00:00Z");
    assert!(!c.in_working_hours(monday));
    assert_eq!(c.latest(Morning, monday), None);
    assert_eq!(c.next_briefing(monday), None);
}

#[test]
fn a_gap_across_midnight_ends_work_at_the_day_boundary() {
    // Saturday jumps from 23:30 to Sunday 00:30. No Saturday 23:45 occurs.
    let zone = TimeZone::posix("STD0DST,M3.2.6/23:30,M11.1.0").unwrap();
    let mut settings = sunday("00:05", "23:45");
    settings.working_hours.days.push(Weekday::Saturday);
    settings.working_hours.to = clock("23:45");
    let c = Calendar::new(&settings, &zone);
    let saturday = ts("2027-03-13T23:29:59Z");
    let crossover = ts("2027-03-13T23:30:00Z");
    assert_eq!(c.start_of_day(date(2027, 3, 14)), Some(crossover));
    assert_eq!(c.end_of_day(date(2027, 3, 13)), Some(crossover));
    assert!(c.in_working_hours(saturday));
    assert!(!c.in_working_hours(crossover));
    assert_eq!(c.next_wake(saturday), Some(crossover));
    let next = c.next_briefing(saturday).unwrap();
    assert_eq!(next.kind, Morning);
    assert_eq!(next.at.as_jiff(), crossover);
    assert_eq!(c.since(&next, None), Some(crossover));
}

#[test]
fn a_repeated_midnight_uses_its_first_occurrence() {
    let zone = TimeZone::posix("STD0DST,M3.2.0,M11.1.0/1").unwrap();
    let settings = sunday("00:00", "17:30");
    let c = Calendar::new(&settings, &zone);
    let first = ts("2027-11-06T23:00:00Z");
    let second = ts("2027-11-07T00:00:00Z");
    assert_eq!(c.start_of_day(date(2027, 11, 7)), Some(first));
    assert_eq!(c.end_of_day(date(2027, 11, 6)), Some(first));
    assert_eq!(c.active(second).unwrap().at.as_jiff(), first);
    assert_eq!(c.next_wake(first), Some(ts("2027-11-07T09:00:00Z")));
}

#[test]
fn a_fold_back_into_saturday_wakes_at_both_date_changes() {
    let zone = TimeZone::posix("STD0DST,M3.2.0/0,M11.1.0/0:30").unwrap();
    let mut settings = sunday("00:15", "01:45");
    settings.working_hours.days.push(Weekday::Saturday);
    settings.working_hours.from = clock("00:45");
    settings.working_hours.to = clock("01:55");
    let c = Calendar::new(&settings, &zone);
    let rollback = ts("2027-11-06T23:30:00Z");
    let second_midnight = ts("2027-11-07T00:00:00Z");
    let morning = due(Morning, "2027-11-06T23:15:00Z");
    let end = due(EndOfDay, "2027-11-07T01:45:00Z");

    assert_eq!(c.next_wake(ts("2027-11-06T23:29:00Z")), Some(rollback));
    assert_eq!(c.date(rollback), date(2027, 11, 6));
    assert_eq!(
        c.active(rollback),
        None,
        "Saturday ended at the first midnight"
    );
    assert_eq!(c.next_wake(rollback), Some(second_midnight));
    assert_eq!(c.latest(Morning, rollback), Some(morning.clone()));
    assert_eq!(c.next_briefing(rollback), Some(end));
    assert_eq!(c.active(second_midnight), Some(morning));
    assert_eq!(
        c.next_wake(second_midnight),
        Some(ts("2027-11-07T00:45:00Z"))
    );
}
