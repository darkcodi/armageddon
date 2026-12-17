//! Coverage maths (SPEC §11.3), with no database: the union of `complete` windows as sorted,
//! disjoint half-open intervals, the gaps between them, and a scope's health.
//!
//! Times are nanoseconds since 1970 here, as the store keeps them ([`crate::store`]).

use armageddon_proto::{ScanStatus, Timestamp};

use crate::store::time::{from_ns, seconds};

/// A half-open interval `[from, to)` of nanoseconds. Empty when `from >= to`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Interval {
    pub from: i64,
    pub to: i64,
}

impl Interval {
    pub fn new(from: i64, to: i64) -> Self {
        Self { from, to }
    }

    pub fn is_empty(&self) -> bool {
        self.from >= self.to
    }
}

/// A half-open span of time `[from, to)`, as coverage answers it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Span {
    pub from: Timestamp,
    pub to: Timestamp,
}

impl From<Interval> for Span {
    fn from(interval: Interval) -> Self {
        Self {
            from: from_ns(interval.from),
            to: from_ns(interval.to),
        }
    }
}

/// The union of `windows`: sorted by `from`, never empty, and never overlapping or touching, so
/// `[a, b)` and `[b, c)` become `[a, c)`.
pub fn merge(mut windows: Vec<Interval>) -> Vec<Interval> {
    windows.retain(|w| !w.is_empty());
    windows.sort_unstable_by_key(|w| w.from);
    let mut merged: Vec<Interval> = Vec::with_capacity(windows.len());
    for window in windows {
        if let Some(last) = merged.last_mut()
            && window.from <= last.to
        {
            last.to = last.to.max(window.to);
            continue;
        }
        merged.push(window);
    }
    merged
}

/// Whether `at` is inside the union `merged` (as [`merge`] gives it).
pub fn covers(merged: &[Interval], at: i64) -> bool {
    let after = merged.partition_point(|w| w.from <= at);
    after
        .checked_sub(1)
        .and_then(|i| merged.get(i))
        .is_some_and(|w| at < w.to)
}

/// The parts of `merged` inside `range`.
pub fn clip(merged: &[Interval], range: Interval) -> Vec<Interval> {
    merged
        .iter()
        .map(|w| Interval::new(w.from.max(range.from), w.to.min(range.to)))
        .filter(|w| !w.is_empty())
        .collect()
}

/// The parts of `range` that `merged` doesn't cover, in order: intervals alone. A scope's gaps
/// are [`scope_gaps`], which knows what isn't a gap yet.
pub fn gaps(merged: &[Interval], range: Interval) -> Vec<Interval> {
    let mut gaps = Vec::new();
    let mut cursor = range.from;
    for covered in clip(merged, range) {
        if covered.from > cursor {
            gaps.push(Interval::new(cursor, covered.from));
        }
        cursor = covered.to;
    }
    if cursor < range.to {
        gaps.push(Interval::new(cursor, range.to));
    }
    gaps
}

/// The parts of `merged` that `taken` doesn't cover, both as [`merge`] gives them: sorted,
/// disjoint and never touching, as the result is.
pub fn subtract(merged: &[Interval], taken: &[Interval]) -> Vec<Interval> {
    let mut out = Vec::new();
    let mut t = 0;
    for w in merged {
        let mut from = w.from;
        while let Some(cut) = taken.get(t) {
            if cut.to <= from {
                t += 1;
                continue;
            }
            if cut.from >= w.to {
                break;
            }
            if cut.from > from {
                out.push(Interval::new(from, cut.from));
            }
            from = from.max(cut.to);
            if cut.to >= w.to {
                break;
            }
            t += 1;
        }
        if from < w.to {
            out.push(Interval::new(from, w.to));
        }
    }
    out
}

/// Whether a scope's scans can be trusted now (SPEC §11.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Health {
    Fresh,
    /// 3 × `interval_seconds` past the latest of its complete coverage, its declaration and its
    /// bridge's turn-on, since `since`, that deadline (SPEC §11.3).
    Stale {
        since: Timestamp,
    },
    /// The last 3 reports all `failed`.
    Broken,
}

/// What [`health`] reads about one scope.
#[derive(Clone, Copy, Debug)]
pub struct HealthInput<'a> {
    /// The statuses of its latest reports, newest first; [`health`] reads 3.
    pub latest: &'a [ScanStatus],
    /// From the bridge's current hello. `None`: scanned on events only, never stale.
    pub interval_seconds: Option<u32>,
    /// The largest `window.to` among its `complete` reports.
    pub complete_until: Option<i64>,
    /// When its bridge first declared it.
    pub declared_at: i64,
    /// When the person last turned its bridge on (its registration at first). A daemon restart
    /// is no turn-on.
    pub watched_since: i64,
    pub now: i64,
}

/// What a scope's grace counts from: the latest of its last `complete` report's `to`, its
/// declaration, and its bridge's turn-on (SPEC §11.3). So a scope is never stale before it is
/// watched: a new bridge whose history ends long ago, or one turned on after days off, has its
/// 3 × interval from then.
fn base(input: &HealthInput<'_>) -> i64 {
    let watched = input.declared_at.max(input.watched_since);
    input
        .complete_until
        .map_or(watched, |until| until.max(watched))
}

/// A scope's gaps over `range`: what `merged` (its `complete` coverage, or every window) doesn't
/// cover. While the scope is `fresh` ([`health`]), the stretch after its last `complete` report
/// is no gap yet: its bridge has 3 × interval to report it (SPEC §11.3). Gaps end at
/// `complete_until` then, and with no `complete` report there are none. A scope that isn't
/// fresh (stale, broken, or archived) keeps every gap, the one to the range's end included.
pub fn scope_gaps(
    merged: &[Interval],
    range: Interval,
    fresh: bool,
    complete_until: Option<i64>,
) -> Vec<Interval> {
    let range = if fresh {
        let end = complete_until.map_or(range.from, |until| until.min(range.to));
        Interval::new(range.from, end)
    } else {
        range
    };
    gaps(merged, range)
}

/// When a scope that is fresh now goes stale by time alone: `None` when it can't (no interval,
/// or not fresh now: broken waits for a report).
pub fn stale_at(input: HealthInput<'_>) -> Option<i64> {
    if health(input) != Health::Fresh {
        return None;
    }
    let interval = input.interval_seconds?;
    let base = base(&input);
    // A nanosecond after the deadline, as `health` says.
    Some(
        base.saturating_add(seconds(u64::from(interval).saturating_mul(3)))
            .saturating_add(1),
    )
}

/// Broken first, then stale, else fresh. At exactly 3 × `interval_seconds` a scope is still
/// fresh; a nanosecond later it is stale.
pub fn health(input: HealthInput<'_>) -> Health {
    if input.latest.len() >= 3
        && input
            .latest
            .iter()
            .take(3)
            .all(|s| *s == ScanStatus::Failed)
    {
        return Health::Broken;
    }
    if let Some(interval) = input.interval_seconds {
        let base = base(&input);
        let deadline = base.saturating_add(seconds(u64::from(interval).saturating_mul(3)));
        if input.now > deadline {
            return Health::Stale {
                since: from_ns(deadline),
            };
        }
    }
    Health::Fresh
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    const MIN: i64 = 60 * 1_000_000_000;

    fn interval() -> impl Strategy<Value = Interval> {
        (0i64..60, 0i64..20).prop_map(|(from, len)| Interval::new(from, from + len))
    }

    proptest! {
        #[test]
        fn merge_covers_exactly_the_union_sorted_and_disjoint(
            windows in prop::collection::vec(interval(), 0..12)
        ) {
            let merged = merge(windows.clone());
            for pair in merged.windows(2) {
                // Sorted, and a gap between neighbours: touching ones would have merged.
                prop_assert!(pair[0].to < pair[1].from, "{merged:?}");
            }
            for w in &merged {
                prop_assert!(!w.is_empty());
            }
            // Every instant, including every edge, is covered exactly when some window has it.
            for at in -1..=81 {
                let in_union = windows.iter().any(|w| w.from <= at && at < w.to);
                let in_merged = merged.iter().filter(|w| w.from <= at && at < w.to).count();
                prop_assert_eq!(in_merged, usize::from(in_union), "at {}", at);
                prop_assert_eq!(covers(&merged, at), in_union, "at {}", at);
            }
        }

        #[test]
        fn subtract_covers_exactly_what_one_has_and_the_other_not(
            a in prop::collection::vec(interval(), 0..12),
            b in prop::collection::vec(interval(), 0..12),
        ) {
            let (a, b) = (merge(a), merge(b));
            let left = subtract(&a, &b);
            for at in -1..=81 {
                let want = covers(&a, at) && !covers(&b, at);
                let n = left.iter().filter(|w| w.from <= at && at < w.to).count();
                prop_assert_eq!(n, usize::from(want), "at {}", at);
            }
            for pair in left.windows(2) {
                prop_assert!(pair[0].to < pair[1].from);
            }
            prop_assert!(left.iter().all(|w| !w.is_empty()));
        }

        #[test]
        fn gaps_and_coverage_partition_the_range(
            windows in prop::collection::vec(interval(), 0..12),
            range in interval(),
        ) {
            let merged = merge(windows);
            let covered = clip(&merged, range);
            let holes = gaps(&merged, range);
            for at in -1..=81 {
                let in_range = range.from <= at && at < range.to;
                let c = covered.iter().filter(|w| w.from <= at && at < w.to).count();
                let g = holes.iter().filter(|w| w.from <= at && at < w.to).count();
                prop_assert_eq!(c + g, usize::from(in_range), "at {}", at);
                prop_assert_eq!(c == 1, in_range && covers(&merged, at), "at {}", at);
            }
            for pair in holes.windows(2) {
                prop_assert!(pair[0].to < pair[1].from);
            }
        }
    }

    #[test]
    fn subtract_leaves_what_isn_t_taken() {
        let iv = |pairs: &[(i64, i64)]| -> Vec<Interval> {
            pairs.iter().map(|&(a, b)| Interval::new(a, b)).collect()
        };
        let merged = iv(&[(0, 10), (20, 30), (40, 50)]);
        assert_eq!(subtract(&merged, &[]), merged);
        assert_eq!(
            subtract(&merged, &iv(&[(5, 25), (28, 29), (45, 60)])),
            iv(&[(0, 5), (25, 28), (29, 30), (40, 45)])
        );
        assert_eq!(subtract(&merged, &iv(&[(-5, 100)])), iv(&[]));
        assert_eq!(subtract(&merged, &iv(&[(10, 20), (30, 40)])), merged);
        assert_eq!(
            subtract(&iv(&[(0, 10)]), &iv(&[(2, 3), (4, 5)])),
            iv(&[(0, 2), (3, 4), (5, 10)])
        );
    }

    #[test]
    fn a_fresh_scope_goes_stale_a_nanosecond_after_three_intervals() {
        let s = seconds(1);
        let at = |now: i64| HealthInput {
            latest: &[ScanStatus::Complete],
            interval_seconds: Some(10),
            complete_until: Some(100 * s),
            declared_at: 0,
            watched_since: 0,
            now,
        };
        let when = stale_at(at(100 * s)).unwrap();
        assert_eq!(when, 130 * s + 1);
        assert_eq!(health(at(when - 1)), Health::Fresh);
        assert!(matches!(health(at(when)), Health::Stale { .. }));
        assert_eq!(stale_at(at(when)), None);
        let events_only = HealthInput {
            interval_seconds: None,
            ..at(0)
        };
        assert_eq!(stale_at(events_only), None);
    }

    #[test]
    fn touching_windows_merge_and_empty_ones_vanish() {
        let merged = merge(vec![
            Interval::new(10, 20),
            Interval::new(5, 5),
            Interval::new(0, 10),
            Interval::new(30, 40),
        ]);
        assert_eq!(merged, [Interval::new(0, 20), Interval::new(30, 40)]);
    }

    fn input(latest: &[ScanStatus], interval: Option<u32>, until: Option<i64>, now: i64) -> Health {
        health(HealthInput {
            latest,
            interval_seconds: interval,
            complete_until: until,
            declared_at: 0,
            watched_since: 0,
            now,
        })
    }

    /// QA 22b0674/01: a scope whose history ends long before it was watched counts its grace
    /// from the latest of its complete coverage, its declaration and its bridge's turn-on.
    #[test]
    fn grace_counts_from_when_the_scope_was_watched() {
        use ScanStatus::Complete;
        let at = |until: Option<i64>, declared: i64, on: i64, now: i64| HealthInput {
            latest: &[Complete],
            interval_seconds: Some(300),
            complete_until: until,
            declared_at: declared,
            watched_since: on,
            now,
        };
        // History until 22 h before the declaration at 1000 min: fresh until 1015 min.
        let qa = at(Some(1000 * MIN - 22 * 60 * MIN), 1000 * MIN, 0, 1015 * MIN);
        assert_eq!(health(qa), Health::Fresh);
        assert_eq!(stale_at(qa), Some(1015 * MIN + 1));
        assert_eq!(
            health(HealthInput {
                now: 1015 * MIN + 1,
                ..qa
            }),
            Health::Stale {
                since: from_ns(1015 * MIN)
            }
        );
        // Turned on at 5000 min after days off: fresh until 5015 min.
        let back = at(Some(1000 * MIN), 900 * MIN, 5000 * MIN, 5015 * MIN);
        assert_eq!(health(back), Health::Fresh);
        assert_eq!(stale_at(back), Some(5015 * MIN + 1));
        // Coverage past both counts from itself.
        let ahead = at(Some(6000 * MIN), 900 * MIN, 5000 * MIN, 6015 * MIN);
        assert_eq!(stale_at(ahead), Some(6015 * MIN + 1));
        // No complete report: the later of the declaration and the turn-on.
        let none = at(None, 900 * MIN, 5000 * MIN, 5016 * MIN);
        assert_eq!(
            health(none),
            Health::Stale {
                since: from_ns(5015 * MIN)
            }
        );
        let none = at(None, 6000 * MIN, 5000 * MIN, 6016 * MIN);
        assert_eq!(
            health(none),
            Health::Stale {
                since: from_ns(6015 * MIN)
            }
        );
    }

    /// M2-url-token (QA 17bf59c): the stretch since the last complete report is a gap only once
    /// the scope isn't fresh.
    #[test]
    fn a_fresh_scope_has_no_gap_at_its_end_and_a_stale_one_has_its_own() {
        let merged = [Interval::new(10, 20), Interval::new(30, 40)];
        let range = Interval::new(0, 100);
        assert_eq!(
            scope_gaps(&merged, range, true, Some(40)),
            [Interval::new(0, 10), Interval::new(20, 30)]
        );
        assert_eq!(
            scope_gaps(&merged, range, false, Some(40)),
            [
                Interval::new(0, 10),
                Interval::new(20, 30),
                Interval::new(40, 100)
            ]
        );
        // The range ends before or begins after the coverage's end.
        assert_eq!(
            scope_gaps(&merged, Interval::new(0, 25), true, Some(40)),
            [Interval::new(0, 10), Interval::new(20, 25)]
        );
        assert_eq!(
            scope_gaps(&merged, Interval::new(50, 60), true, Some(40)),
            []
        );
        // No complete report yet: fresh, nothing is a gap; stale, everything.
        assert_eq!(scope_gaps(&[], range, true, None), []);
        assert_eq!(scope_gaps(&[], range, false, None), [range]);
    }

    #[test]
    fn a_reversed_range_is_empty_even_while_fresh() {
        assert!(scope_gaps(&[], Interval::new(10, 5), true, Some(7)).is_empty());
    }

    #[test]
    fn stale_after_exactly_three_intervals_not_at_them() {
        use ScanStatus::Complete;
        let until = Some(100 * MIN);
        assert_eq!(
            input(&[Complete], Some(300), until, 115 * MIN),
            Health::Fresh
        );
        assert_eq!(
            input(&[Complete], Some(300), until, 115 * MIN + 1),
            Health::Stale {
                since: from_ns(115 * MIN)
            }
        );
        // Never stale without an interval.
        assert_eq!(input(&[Complete], None, until, i64::MAX), Health::Fresh);
    }

    #[test]
    fn a_scope_with_no_complete_report_counts_from_its_declaration() {
        assert_eq!(input(&[], Some(60), None, 3 * MIN), Health::Fresh);
        assert_eq!(
            input(&[], Some(60), None, 3 * MIN + 1),
            Health::Stale {
                since: from_ns(3 * MIN)
            }
        );
    }

    #[test]
    fn broken_takes_the_last_three_failed() {
        use ScanStatus::{Complete, Failed, Partial};
        let until = Some(0);
        assert_eq!(input(&[Failed, Failed], None, until, 0), Health::Fresh);
        assert_eq!(
            input(&[Failed, Failed, Failed], None, until, 0),
            Health::Broken
        );
        assert_eq!(
            input(&[Failed, Failed, Failed, Complete], None, until, 0),
            Health::Broken
        );
        assert_eq!(
            input(&[Failed, Complete, Failed], None, until, 0),
            Health::Fresh
        );
        assert_eq!(
            input(&[Failed, Failed, Partial], None, until, 0),
            Health::Fresh
        );
        // Broken outranks stale.
        assert_eq!(
            input(&[Failed, Failed, Failed], Some(1), until, i64::MAX),
            Health::Broken
        );
    }
}
