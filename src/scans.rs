//! Durable, per-watch scan scheduling. Adapted from the old bridge SDK's
//! scans and core coverage algorithms, using Unix seconds and the local store.
use crate::domain::{Connection, Coverage, Delivery, Source, Time};
use serde::{Deserialize, Serialize};

const DAY: Time = 86_400;
const OVERLAP: Time = 60;
// Bridges read this much of their last scan again, for what a source shows late.
const REREAD: Time = 5 * 60;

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
    watched_since: Time,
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

impl Watch {
    fn new(c: &Connection, scope: &str, at: Time) -> Self {
        let mut history = c.coverage.iter().filter(|r| r.scope == scope).peekable();
        let first = history.peek().map_or(at, |r| r.at);
        // Anchor the initial lookback once. A late poll must still cover
        // everything since the watch was declared, even after a restart.
        let start = history.peek().and_then(|r| r.window).map_or_else(
            || (first - i64::from(c.interval.clamp(1, 60)) * 60).max(0),
            |window| window.from,
        );
        let mut watch = Self {
            start,
            watched_since: first,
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
        // Older profiles kept only the scan time. The first retained
        // success is a checkpoint, not evidence of a whole day of coverage.
        // Between known checkpoints the previous 24 h clamp can leave holes.
        let mut checkpoint: Option<Time> = None;
        for r in history {
            if r.window.is_some() {
                watch.record(r, c.interval);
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
            .map_or(self.watched_since, |w| w.to.max(self.watched_since));
        if self.failures >= 3 {
            Health::Broken
        } else if at > base.saturating_add(i64::from(interval) * 180) {
            Health::Stale
        } else {
            Health::Fresh
        }
    }

    // Union of complete, nonempty half-open intervals. The audit history
    // may expire independently, even in the middle of a long outage.
    fn cover(&mut self, mut w: Window) {
        if w.from >= w.to {
            return;
        }
        let first = self.covered.partition_point(|x| x.to < w.from);
        let end = self.covered.partition_point(|x| x.from <= w.to);
        if first < end {
            w.from = w.from.min(self.covered[first].from);
            w.to = w.to.max(self.covered[end - 1].to);
        }
        self.covered.splice(first..end, [w]);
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

    /// When v0.3.0 last had everything from a place, if it was watching.
    fn seen_by_v03(&self, scope: &str) -> Option<Time> {
        let w = self.wire.as_ref()?;
        let watching = w.v03.as_ref().is_some_and(|v03| !v03.paused);
        let until = w.complete.get(scope).filter(|_| watching)?;
        Some(until.as_jiff().as_second())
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
                if resumed {
                    if watch.covered.is_empty() && !watch.incomplete() && !watch.failed() {
                        watch = Watch::new(self, scope, at);
                    }
                    watch.watched_since = at;
                    // Since then the app was closed, rather than the bridge paused.
                    if let Some(until) =
                        self.seen_by_v03(scope).filter(|_| watch.covered.is_empty())
                    {
                        watch.watched_since = (until - REREAD).clamp(at - 7 * DAY, at);
                        watch.start = watch.start.min(watch.watched_since);
                    }
                }
                (scope.to_owned(), watch)
            })
            .collect();
        self.coverage
            .retain(|r| self.watches.contains_key(&r.scope));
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
        if self.last_scan == 0 {
            // A forced scan may need several passes to fit the delivery cap.
            for watch in self.watches.values_mut() {
                watch.next_due = 0;
            }
        }
        self.last_scan = at;
        for report in reports {
            if let Some(w) = self.watches.get_mut(&report.scope) {
                w.record(&report, self.interval);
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
