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

/// The parts of `range` that `merged` doesn't cover, in order.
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

/// Whether a scope's scans can be trusted now (SPEC §11.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Health {
    Fresh,
    /// No `complete` report reaches within 3 × `interval_seconds` of now, since `since`.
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
    /// When its bridge first declared it: a scope with no `complete` report counts from here.
    pub declared_at: i64,
    pub now: i64,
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
        let base = input.complete_until.unwrap_or(input.declared_at);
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
            now,
        })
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
