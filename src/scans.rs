//! Durable, per-watch scan scheduling. Adapted from the old bridge SDK's
//! scans and core coverage algorithms, using Unix seconds and the local store.
use crate::domain::{Connection, Coverage, Delivery, Source, Time};
use serde::{Deserialize, Serialize};

const DAY: Time = 86_400;
const OVERLAP: Time = 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Window {
    pub from: Time,
    pub to: Time, // exclusive
}

#[cfg(test)]
impl Window {
    pub fn contains(self, at: Time) -> bool {
        self.from <= at && at < self.to
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Health {
    Fresh,
    Stale,
    Broken,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Watch {
    start: Time,
    // Events from before this are history and skip the Sorting Hat.
    watched_since: Time,
    // A resumed watch gets a fresh grace period before it counts as behind.
    #[serde(default)]
    resumed: Time,
    pub covered: Vec<Window>,
    pub next_due: Time,
    failures: u8,
    // Updated objects can contain activity from earlier split windows.
    // Keep the original lower bound until the full catch-up finishes.
    backfill_from: Option<Time>,
    // A split can start *inside* previously covered time (the indexing
    // overlap). Walk from the exact failed start until we cross that edge.
    retry: Option<Window>,
    step: Time,
    streak: u8,
    grow_after: u8,
    probing: bool,
}

/// Adds a window to a union of complete, nonempty half-open ones.
pub fn cover(covered: &mut Vec<Window>, mut w: Window) {
    if w.from >= w.to {
        return;
    }
    let first = covered.partition_point(|x| x.to < w.from);
    let end = covered.partition_point(|x| x.from <= w.to);
    if first < end {
        w.from = w.from.min(covered[first].from);
        w.to = w.to.max(covered[end - 1].to);
    }
    covered.splice(first..end, [w]);
}

impl Watch {
    fn new(c: &Connection, scope: &str, at: Time) -> Self {
        let mut history = c.coverage.iter().filter(|r| r.scope == scope).peekable();
        let first = history.peek().map_or(at, |r| r.at);
        let bridge = c.wire.is_some();
        // Anchor the initial lookback once. A late poll must still cover
        // everything since the watch was declared, even after a restart.
        // Protocol bridges choose their own initial lookback, so only time
        // since the watch was declared counts before the first report arrives.
        let start = history.peek().and_then(|r| r.window).map_or_else(
            || {
                if bridge {
                    first
                } else {
                    (first - i64::from(c.interval.clamp(1, 60)) * 60).max(0)
                }
            },
            |window| window.from,
        );
        let mut watch = Self {
            start,
            watched_since: first,
            resumed: 0,
            covered: vec![],
            next_due: 0,
            failures: 0,
            backfill_from: None,
            retry: None,
            step: DAY,
            streak: 0,
            grow_after: 2,
            probing: false,
        };
        let interval = c.scope_interval(scope);
        // Older profiles kept only the scan time. The first retained
        // success is a checkpoint, not evidence of a whole day of coverage.
        // Between known checkpoints the previous 24 h clamp can leave holes.
        let mut checkpoint: Option<Time> = None;
        for r in history {
            if r.window.is_some() {
                if bridge {
                    watch.record_bridge(r, interval);
                } else {
                    watch.record(r, interval);
                }
                continue;
            }
            if r.error.is_some() {
                watch.failures = watch.failures.saturating_add(1);
                continue;
            }
            watch.failures = 0;
            if let Some(end) = checkpoint {
                let from = (end - OVERLAP).max(r.at - DAY).max(0);
                watch.cover(Window { from, to: r.at });
            } else if r.at == first {
                watch.start = (first - OVERLAP).max(0);
            } else {
                watch.cover(Window {
                    from: (r.at - DAY).max(0),
                    to: r.at,
                });
            }
            checkpoint = Some(r.at);
        }
        watch
    }

    pub fn failed(&self) -> bool {
        self.failures != 0
    }

    pub fn incomplete(&self) -> bool {
        self.retry.is_some() || self.backfill_from.is_some()
    }

    pub fn health(&self, interval: u32, at: Time) -> Health {
        let base = self
            .covered
            .last()
            .map_or(self.watched_since, |w| w.to.max(self.watched_since))
            .max(self.resumed);
        if self.failures >= 3 {
            Health::Broken
        } else if at > base.saturating_add(i64::from(interval) * 180) {
            Health::Stale
        } else {
            Health::Fresh
        }
    }

    /// Events from before this are history and skip the Sorting Hat.
    pub fn watched_since(&self) -> Time {
        self.watched_since
    }

    // The audit history may expire independently, even in the middle of a long outage.
    fn cover(&mut self, w: Window) {
        cover(&mut self.covered, w);
    }

    pub fn gaps(&self, until: Time) -> Vec<Window> {
        let mut cursor = self.start;
        let mut gaps = vec![];
        for w in &self.covered {
            if cursor >= until {
                break;
            }
            if cursor < w.from {
                gaps.push(Window {
                    from: cursor,
                    to: w.from.min(until),
                });
            }
            cursor = cursor.max(w.to);
        }
        if cursor < until {
            gaps.push(Window {
                from: cursor,
                to: until,
            });
        }
        gaps
    }

    fn window(&self, at: Time) -> Window {
        if let Some(w) = self.retry {
            return w;
        }
        let mut gap = self
            .gaps(at)
            .first()
            .copied()
            .unwrap_or(Window { from: at, to: at });
        // Apply overlap only at the live edge. During recovery the next
        // window starts exactly at the previous end, even at a 1 s step.
        if gap.to == at
            && self.covered.last().is_some_and(|w| w.to == gap.from)
            && self.backfill_from.is_none()
        {
            gap.from = (gap.from - OVERLAP.min(self.step / 2)).max(0);
        }
        gap.to = gap.to.min(gap.from.saturating_add(self.step));
        gap
    }

    fn record(&mut self, r: &Coverage, interval: u32) {
        let Some(w) = r.window else { return };
        self.next_due = r.at + i64::from(interval) * 60;
        if r.partial {
            self.failures = 0;
            self.streak = 0;
            if self.probing {
                self.grow_after = (self.grow_after * 2).min(32);
                self.probing = false;
            }
            let width = w.to - w.from;
            self.step = (width / 2).max(1);
            self.retry = Some(Window {
                from: w.from,
                to: w.from + self.step,
            });
            if width > 1 {
                self.backfill_from.get_or_insert(w.from);
                self.next_due = r.at;
            }
            return;
        }
        if r.error.is_some() {
            self.failures = self.failures.saturating_add(1);
            self.retry = Some(w);
            return;
        }
        self.failures = 0;
        self.retry = None;
        let replay = self
            .covered
            .last()
            .is_some_and(|c| c.from < w.to && w.to < c.to);
        self.cover(w);
        if self.step < DAY {
            if self.probing {
                self.probing = false;
                self.grow_after = 2;
            }
            self.streak += 1;
            if self.streak >= self.grow_after {
                self.step = self.step.saturating_mul(2).min(DAY);
                self.streak = 0;
                self.probing = true;
            }
        }
        if replay && w.to < r.at {
            // A narrowed replay may still be inside the previous overlap.
            self.retry = Some(Window {
                from: w.to,
                to: w.to.saturating_add(self.step).min(r.at),
            });
        }
        if self.retry.is_some() || !self.gaps(r.at).is_empty() {
            self.backfill_from.get_or_insert(w.from);
            self.next_due = r.at;
        } else {
            self.backfill_from = None;
        }
    }

    fn repair_bridge(&mut self, last_status: Option<armageddon_proto::ScanStatus>) {
        match self.covered.first() {
            Some(first) if self.start < first.from => {
                self.start = self.start.max(first.from.min(self.watched_since));
            }
            None if self.start < self.watched_since => {
                self.start = self.watched_since;
            }
            _ => {}
        }
        if last_status == Some(armageddon_proto::ScanStatus::Complete) && self.failures == 0 {
            self.retry = None;
        }
        if self.retry.is_none()
            && let Some(last) = self.covered.last()
            && self.gaps(last.to).is_empty()
        {
            self.backfill_from = None;
        }
    }

    // Protocol bridges choose their own scan windows and retry cadence; the
    // daemon only tracks covered ranges, failures and real gaps up to the
    // covered edge (not the few seconds a scan took to reach the daemon).
    fn record_bridge(&mut self, r: &Coverage, interval: u32) {
        let Some(w) = r.window else { return };
        self.next_due = r.at + i64::from(interval) * 60;
        if r.partial {
            self.failures = 0;
            self.retry = Some(w);
            self.backfill_from.get_or_insert(w.from);
            return;
        }
        if r.error.is_some() {
            self.failures = self.failures.saturating_add(1);
            self.retry = Some(w);
            return;
        }
        self.failures = 0;
        self.retry = None;
        self.cover(w);
        let end = self.covered.last().map_or(w.to, |c| c.to);
        if !self.gaps(end).is_empty() {
            self.backfill_from.get_or_insert(w.from);
        } else {
            self.backfill_from = None;
        }
        if self.health(interval, r.at) != Health::Fresh {
            // Still catching up behind schedule: the bridge steps back-to-back.
            self.next_due = r.at;
        }
    }
}

impl Connection {
    pub fn is_history(&self, delivery: &Delivery) -> bool {
        self.watches
            .get(&delivery.scope)
            .is_some_and(|watch| delivery.at < watch.watched_since)
    }

    fn scan_scopes(&self) -> Vec<&str> {
        let mut scopes = match self.source {
            Source::GitLab => vec!["@mine", "@review"],
            Source::Jira => vec!["@assigned", "@watching"],
            Source::Sentry => vec!["@assigned"],
            _ => vec![],
        };
        if self.source == Source::Slack {
            if self.mentions {
                scopes.push("@mentions");
            }
            if self.dms {
                scopes.push("@dms");
            }
        }
        scopes.extend(self.scopes.iter().map(|s| s.trim()));
        scopes
    }

    pub fn prepare_scans(&mut self, at: Time, resumed: bool) {
        let mut previous = std::mem::take(&mut self.watches);
        self.watches = self
            .scan_scopes()
            .into_iter()
            .map(|scope| {
                let mut watch = previous
                    .remove(scope)
                    .unwrap_or_else(|| Watch::new(self, scope, at));
                if self.wire.is_some() {
                    let last = self
                        .wire
                        .as_ref()
                        .and_then(|w| w.reports.get(scope))
                        .map(|r| r.status);
                    watch.repair_bridge(last);
                }
                if resumed {
                    if watch.covered.is_empty() && !watch.incomplete() && !watch.failed() {
                        // Never scanned: whatever the first scan finds is history.
                        watch = Watch::new(self, scope, at);
                        watch.watched_since = at;
                    }
                    // Otherwise the cutoff stays: everything the bridge catches up on from the
                    // paused gap, however long, is sorted like normal intake.
                    watch.resumed = at;
                }
                (scope.to_owned(), watch)
            })
            .collect();
        // If a place is watched again later, an import needn't fetch what is here already.
        for (scope, watch) in previous {
            if !watch.covered.is_empty() {
                let past = self.history.scopes.entry(scope).or_default();
                past.keep(&watch.covered);
            }
        }
        self.coverage
            .retain(|r| self.watches.contains_key(&r.scope));
    }

    fn scope_interval(&self, scope: &str) -> u32 {
        self.wire
            .as_ref()
            .and_then(|w| w.hello.as_ref())
            .and_then(|h| h.scopes.iter().find(|d| d.id.as_str() == scope))
            .and_then(|d| d.interval_seconds)
            .map_or(self.interval, |seconds| seconds.div_ceil(60).max(1))
    }

    pub fn watch_health(&self, scope: &str, watch: &Watch, at: Time) -> Health {
        if let Some(decl) = self
            .wire
            .as_ref()
            .and_then(|w| w.hello.as_ref())
            .and_then(|h| h.scopes.iter().find(|d| d.id.as_str() == scope))
        {
            let Some(seconds) = decl.interval_seconds else {
                return Health::Fresh;
            };
            return watch.health(seconds.div_ceil(60).max(1), at);
        }
        watch.health(self.interval, at)
    }

    /// The bridge began a scan of `scope` by itself, and its report is recorded. The next one
    /// begins an interval after this one began, or at once while it catches up.
    pub fn scan_began(&mut self, scope: &str, began: Time, at: Time) {
        let catching_up = self.watches.get(scope).is_some_and(|w| w.next_due <= at);
        let Some(wire) = &mut self.wire else { return };
        let interval = wire
            .hello
            .as_ref()
            .and_then(|h| h.scopes.iter().find(|d| d.id.as_str() == scope))
            .and_then(|d| d.interval_seconds);
        if let Some(seconds) = interval {
            let next = if catching_up {
                at
            } else {
                // The bridge's clock may be wrong.
                began.min(at).saturating_add(i64::from(seconds))
            };
            wire.next.insert(scope.to_owned(), next);
        }
    }

    /// When the next scheduled scan begins, as far as anybody can tell. In the past, it is due.
    pub fn next_scan(&self) -> Option<Time> {
        use armageddon_proto::BridgeState;
        if !self.enabled {
            return None;
        }
        let Some(wire) = &self.wire else {
            return (self.last_scan != 0).then(|| self.last_scan + i64::from(self.interval) * 60);
        };
        let hello = wire.hello.as_ref()?;
        if !wire.online || !matches!(hello.state, BridgeState::Ok | BridgeState::Degraded) {
            return None;
        }
        hello
            .scopes
            .iter()
            .filter(|d| d.interval_seconds.is_some())
            .filter_map(|d| wire.next.get(d.id.as_str()).copied())
            .min()
    }

    pub fn scan_due(&self, at: Time) -> bool {
        if self.wire.is_some() {
            return false;
        }
        self.enabled
            && (self.last_scan == 0
                || self.watches.values().any(|w| w.next_due <= at)
                || (self.watches.is_empty()
                    && at >= self.last_scan + i64::from(self.interval) * 60))
    }

    pub fn scan_windows(&self, at: Time) -> Vec<(&str, Window)> {
        let mut due: Vec<_> = self
            .watches
            .iter()
            .filter(|(_, w)| self.last_scan == 0 || w.next_due <= at)
            .collect();
        due.sort_by_key(|(_, w)| w.next_due);
        due.into_iter()
            .map(|(scope, w)| (scope.as_str(), w.window(at)))
            .collect()
    }

    pub fn record_scans(&mut self, reports: Vec<Coverage>, at: Time) {
        if self.last_scan == 0 && self.wire.is_none() {
            // A forced scan may need several passes to fit the delivery cap.
            for watch in self.watches.values_mut() {
                watch.next_due = 0;
            }
        }
        self.last_scan = at;
        let bridge = self.wire.is_some();
        for report in reports {
            let interval = self.scope_interval(&report.scope);
            if let Some(w) = self.watches.get_mut(&report.scope) {
                if bridge {
                    w.record_bridge(&report, interval);
                } else {
                    w.record(&report, interval);
                }
            }
            self.coverage.push(report);
        }
        // Keep display history bounded even during a burst of tiny windows.
        self.coverage.retain(|r| r.at >= at - DAY);
        let excess = self.coverage.len().saturating_sub(4096);
        self.coverage.drain(..excess);
    }
}

#[cfg(test)]
mod tests;
