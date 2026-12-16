//! A scope's coverage timeline as the page draws it (frames `bridge-overview`,
//! `bridge-coverage`): where each stretch sits along the bar, and where the axis's marks go. Pure
//! geometry: times in, fractions and pixels out.

use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp, ToSpan as _};

/// What a stretch of the bar shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    /// Before the bridge was registered: an empty track.
    Before,
    /// No report covers it: the dashed outline.
    NoData,
    Failed,
    Partial,
    Complete,
}

/// A report's status, as the timeline ranks them: complete over partial over failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Complete,
    Partial,
    Failed,
}

impl From<Status> for Kind {
    fn from(status: Status) -> Self {
        match status {
            Status::Complete => Kind::Complete,
            Status::Partial => Kind::Partial,
            Status::Failed => Kind::Failed,
        }
    }
}

/// A stretch of the bar: `[from, to)`, at `[x0, x1)` of its width.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Piece {
    pub kind: Kind,
    pub from: Timestamp,
    pub to: Timestamp,
    pub x0: f32,
    pub x1: f32,
}

/// The bar for `[from, to)`, `to` being now: each report's stretch clipped to the range, the
/// best status winning where reports overlap, no data where none reaches, and the empty track
/// before `registered_at`. A stretch of no data at the end no longer than `interval` is the
/// scan running now: the last stretch carries on to the end.
pub fn track(
    from: Timestamp,
    to: Timestamp,
    registered_at: Timestamp,
    interval: Option<u32>,
    reports: &[(Timestamp, Timestamp, Status)],
) -> Vec<Piece> {
    if to <= from {
        return Vec::new();
    }
    let start = registered_at.clamp(from, to);
    // Every edge inside the range, then the best kind over each stretch between two.
    let mut edges = vec![from, start, to];
    for (a, b, _) in reports {
        edges.extend([(*a).clamp(from, to), (*b).clamp(from, to)]);
    }
    edges.sort();
    edges.dedup();
    let mut stretches: Vec<(Timestamp, Timestamp, Kind)> = Vec::new();
    for pair in edges.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        let kind = if b <= start {
            Kind::Before
        } else {
            reports
                .iter()
                .filter(|(f, t, _)| *f <= a && *t >= b)
                .map(|(.., s)| Kind::from(*s))
                .max()
                .unwrap_or(Kind::NoData)
        };
        match stretches.last_mut() {
            Some(last) if last.2 == kind => last.1 = b,
            _ => stretches.push((a, b, kind)),
        }
    }
    // The scan under way: a short last gap belongs to the stretch before it.
    if let (Some(interval), [.., before, last]) = (interval, stretches.as_slice())
        && last.2 == Kind::NoData
        && before.2 != Kind::Before
        && last.1.duration_since(last.0) <= SignedDuration::from_secs(i64::from(interval))
    {
        let end = last.1;
        stretches.pop();
        if let Some(before) = stretches.last_mut() {
            before.1 = end;
        }
    }
    let span = to.duration_since(from).as_secs_f64();
    let x = |at: Timestamp| (at.duration_since(from).as_secs_f64() / span) as f32;
    stretches
        .into_iter()
        .map(|(a, b, kind)| Piece {
            kind,
            from: a,
            to: b,
            x0: x(a),
            x1: x(b),
        })
        .collect()
}

/// A mark on the axis: its words, and where its middle is, in pixels from the bar's start.
#[derive(Clone, Debug, PartialEq)]
pub struct Mark {
    pub words: String,
    pub x: f32,
}

/// Every 6 hours of the day, by the clock in `tz`.
const EVERY_HOURS: i8 = 6;
/// A mark's middle keeps this far from the bar's start.
pub const CLEAR_START: f32 = 32.;
/// …and this far from its end, where "Now" is.
pub const CLEAR_END: f32 = 48.;

/// The axis's marks for `[from, to)` on a bar `width` pixels wide: local 00:00, 06:00, 12:00
/// and 18:00, so a clock change makes one stretch 5 or 7 hours; a mark too near either end,
/// where it would crowd the edge or "Now", is left out.
pub fn marks(from: Timestamp, to: Timestamp, tz: &TimeZone, width: f32) -> Vec<Mark> {
    let span = to.duration_since(from).as_secs_f64();
    if span <= 0. {
        return Vec::new();
    }
    let local = from.to_zoned_datetime(tz.clone());
    let Ok(day) = local.start_of_day() else {
        return Vec::new();
    };
    let mut marks = Vec::new();
    // Each day from the range's first, each of its quarter hours, while before `to`.
    let mut date = day.date();
    loop {
        let mut past = false;
        for hour in (0..24).step_by(EVERY_HOURS as usize) {
            let Ok(at) = date.at(hour, 0, 0, 0).to_zoned_datetime(tz.clone()) else {
                continue;
            };
            let at = at.timestamp();
            if at >= to {
                past = true;
                break;
            }
            if at <= from {
                continue;
            }
            let x = (at.duration_since(from).as_secs_f64() / span) as f32 * width;
            if x >= CLEAR_START && x <= width - CLEAR_END {
                marks.push(Mark {
                    words: format!("{hour:02}:00"),
                    x,
                });
            }
        }
        if past {
            break;
        }
        match date.checked_add(1.day()) {
            Ok(next) => date = next,
            Err(_) => break,
        }
    }
    marks
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    /// The bar as `kind from–to` in UTC hours and minutes.
    fn show(pieces: &[Piece]) -> Vec<String> {
        pieces
            .iter()
            .map(|p| {
                let hm = |t: Timestamp| t.strftime("%H:%M").to_string();
                format!("{:?} {}–{}", p.kind, hm(p.from), hm(p.to))
            })
            .collect()
    }

    const FROM: &str = "2026-12-14T11:24:00Z";
    const TO: &str = "2026-12-15T11:24:00Z";
    use Status::*;

    #[test]
    fn a_gap_is_no_data_and_the_fractions_follow_the_times() {
        let pieces = track(
            at(FROM),
            at(TO),
            at("2026-12-01T00:00:00Z"),
            Some(300),
            &[
                (at(FROM), at("2026-12-15T02:10:00Z"), Complete),
                (at("2026-12-15T02:50:00Z"), at(TO), Complete),
            ],
        );
        assert_eq!(
            show(&pieces),
            [
                "Complete 11:24–02:10",
                "NoData 02:10–02:50",
                "Complete 02:50–11:24"
            ]
        );
        // 14 h 46 min of 24 h: the mock's 61.53 %.
        assert!((pieces[1].x0 - 0.6153).abs() < 0.0001, "{}", pieces[1].x0);
        assert!((pieces[1].x1 - pieces[1].x0 - 0.0278).abs() < 0.0001);
        assert_eq!((pieces[0].x0, pieces[2].x1), (0., 1.));
    }

    #[test]
    fn where_reports_overlap_the_best_status_wins() {
        let pieces = track(
            at(FROM),
            at(TO),
            at("2026-12-01T00:00:00Z"),
            Some(300),
            &[
                (at(FROM), at("2026-12-15T08:00:00Z"), Failed),
                (at("2026-12-15T07:00:00Z"), at(TO), Partial),
                (
                    at("2026-12-15T09:00:00Z"),
                    at("2026-12-15T10:00:00Z"),
                    Complete,
                ),
                (
                    at("2026-12-15T09:30:00Z"),
                    at("2026-12-15T10:30:00Z"),
                    Failed,
                ),
            ],
        );
        assert_eq!(
            show(&pieces),
            [
                "Failed 11:24–07:00",
                "Partial 07:00–09:00",
                "Complete 09:00–10:00",
                "Partial 10:00–11:24",
            ]
        );
    }

    #[test]
    fn a_scan_running_now_carries_the_last_stretch_to_the_end() {
        let complete = [(at(FROM), at("2026-12-15T11:23:00Z"), Complete)];
        let long_ago = at("2026-12-01T00:00:00Z");
        let pieces = track(at(FROM), at(TO), long_ago, Some(60), &complete);
        assert_eq!(show(&pieces), ["Complete 11:24–11:24"]);
        assert_eq!(pieces[0].x1, 1.);
        // Longer than the interval, it is a gap.
        let pieces = track(at(FROM), at(TO), long_ago, Some(30), &complete);
        assert_eq!(
            show(&pieces),
            ["Complete 11:24–11:23", "NoData 11:23–11:24"]
        );
        // On events only, there is no scan to wait for.
        let pieces = track(at(FROM), at(TO), long_ago, None, &complete);
        assert_eq!(
            show(&pieces),
            ["Complete 11:24–11:23", "NoData 11:23–11:24"]
        );
    }

    #[test]
    fn reports_are_clipped_to_the_range() {
        let pieces = track(
            at(FROM),
            at(TO),
            at("2026-12-01T00:00:00Z"),
            Some(300),
            &[
                (
                    at("2026-12-13T00:00:00Z"),
                    at("2026-12-14T20:00:00Z"),
                    Partial,
                ),
                (
                    at("2026-12-14T20:00:00Z"),
                    at("2026-12-16T00:00:00Z"),
                    Complete,
                ),
            ],
        );
        assert_eq!(
            show(&pieces),
            ["Partial 11:24–20:00", "Complete 20:00–11:24"]
        );
        assert_eq!((pieces[0].x0, pieces[1].x1), (0., 1.));
    }

    #[test]
    fn before_the_bridge_was_registered_the_track_is_empty() {
        let pieces = track(
            at(FROM),
            at(TO),
            at("2026-12-15T06:00:00Z"),
            Some(300),
            &[(at("2026-12-15T06:05:00Z"), at(TO), Complete)],
        );
        assert_eq!(
            show(&pieces),
            [
                "Before 11:24–06:00",
                "NoData 06:00–06:05",
                "Complete 06:05–11:24"
            ]
        );
        // Registered with nothing yet: empty, then no data, never "running" from before.
        let pieces = track(at(FROM), at(TO), at("2026-12-15T11:23:00Z"), Some(300), &[]);
        assert_eq!(show(&pieces), ["Before 11:24–11:23", "NoData 11:23–11:24"]);
    }

    #[test]
    fn the_marks_are_every_six_hours_and_none_crowds_an_end() {
        let marks = marks(at(FROM), at(TO), &TimeZone::UTC, 648.);
        let words: Vec<_> = marks.iter().map(|m| m.words.as_str()).collect();
        // 12:00 yesterday is 16 px in: too near the start.
        assert_eq!(words, ["18:00", "00:00", "06:00"]);
        // As the mock places them: 27.5 %, 52.5 %, 77.5 %.
        for (mark, at) in marks.iter().zip([0.275, 0.525, 0.775]) {
            assert!((mark.x - at * 648.).abs() < 0.01, "{mark:?}");
        }
        // 06:00 sits 30 min before the end of a range ending 06:30: too near "Now".
        let near = marks_words(at("2026-12-14T06:30:00Z"), at("2026-12-15T06:30:00Z"));
        assert_eq!(near, ["12:00", "18:00", "00:00"]);
    }

    fn marks_words(from: Timestamp, to: Timestamp) -> Vec<String> {
        marks(from, to, &TimeZone::UTC, 648.)
            .into_iter()
            .map(|m| m.words)
            .collect()
    }

    /// London's clocks go back an hour at 02:00 on 25 Oct 2026: the marks are the local clock's,
    /// 6 hours apart, then 7.
    #[test]
    fn across_a_clock_change_the_marks_keep_to_the_local_clock() {
        let london = TimeZone::get("Europe/London").unwrap();
        let (from, to) = (at("2026-10-24T12:00:00Z"), at("2026-10-25T12:00:00Z"));
        let marks = marks(from, to, &london, 648.);
        let words: Vec<_> = marks.iter().map(|m| m.words.as_str()).collect();
        assert_eq!(words, ["18:00", "00:00", "06:00"]);
        let hour = 648. / 24.;
        assert!((marks[1].x - marks[0].x - 6. * hour).abs() < 0.01);
        assert!((marks[2].x - marks[1].x - 7. * hour).abs() < 0.01);
    }
}
