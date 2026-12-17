//! Coverage (SPEC §11.3): per scope, its health, and over a range of time, its timeline.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::ids::{BridgeId, ScopeId};
use crate::scans::{LastReport, ScanStatus, Window};
use crate::time::Timestamp;

/// The range `coverage` answers for when it isn't given: the 24 hours ending now.
pub const DEFAULT_RANGE: Duration = Duration::from_secs(24 * 60 * 60);

/// `coverage`: every scope, a bridge's, or one scope, over `[from, to)`. A missing end is
/// [`DEFAULT_RANGE`] from the other, or ending now.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetCoverage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bridge: Option<BridgeId>,
    /// Needs `bridge`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<ScopeId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<Timestamp>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoverageReport {
    /// The range answered.
    pub from: Timestamp,
    pub to: Timestamp,
    pub scopes: Vec<ScopeCoverage>,
}

/// A scope now: what the `coverage` topic carries.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopeSummary {
    pub bridge: BridgeId,
    pub scope: ScopeId,
    /// From the bridge's current hello; `None` when on events only, or archived.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_seconds: Option<u32>,
    pub health: ScopeHealth,
    /// The largest `window.to` among its `complete` reports (SPEC §8.6): "Last complete 10:59".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub complete_until: Option<Timestamp>,
    /// The latest report to arrive: "Last scan 11:23".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_report: Option<LastReport>,
}

/// Whether a scope's scans can be trusted now (SPEC §11.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ScopeHealth {
    Fresh,
    /// The deadline `since` has passed. It is three scan intervals after the latest of
    /// complete coverage, the scope's declaration and the person's last turn-on of its bridge.
    Stale {
        since: Timestamp,
    },
    /// Its last 3 reports all `failed`.
    Broken,
    /// Its bridge's hello no longer declares it (SPEC §7.5); never stale.
    Archived,
}

/// A scope over a range: its summary, its timeline and what happened within the range.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopeCoverage {
    pub bridge: BridgeId,
    pub scope: ScopeId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_seconds: Option<u32>,
    pub health: ScopeHealth,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub complete_until: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_report: Option<LastReport>,
    /// Sorted, disjoint and never touching another of the same status: each status's windows
    /// merged, complete winning over partial and partial over failed.
    pub timeline: Vec<Segment>,
    /// Parts of the range with no segment of any status. Partial and failed scans have
    /// their own segments. While fresh, gaps stop at `complete_until` and there are none
    /// until the first complete report. Stale, broken and archived scopes use the whole range.
    pub gaps: Vec<Window>,
    /// Events that occurred within the range.
    pub events: u64,
    /// Of those, the ones that arrived after a `complete` report covering them (SPEC §10.4).
    pub late: u64,
    /// `failed` reports within the range.
    pub failed_scans: u64,
}

impl ScopeCoverage {
    /// Whether the time from `scanned_until`, where the scans end, to `now` is a gap: once the
    /// next scan is due (a whole interval has passed, or the interval isn't known), or where a
    /// reported gap reaches into it. Shorter, the next scan simply isn't due yet.
    pub fn unscanned_tail(&self, scanned_until: Timestamp, now: Timestamp) -> bool {
        let due = |interval: u32| {
            now.as_jiff().duration_since(scanned_until.as_jiff())
                >= jiff::SignedDuration::from_secs(interval.into())
        };
        scanned_until < now
            && (self.interval_seconds.is_none_or(due)
                || self.gaps.iter().any(|g| g.to() > scanned_until))
    }

    pub fn summary(&self) -> ScopeSummary {
        ScopeSummary {
            bridge: self.bridge.clone(),
            scope: self.scope.clone(),
            interval_seconds: self.interval_seconds,
            health: self.health,
            complete_until: self.complete_until,
            last_report: self.last_report.clone(),
        }
    }
}

/// A stretch of the timeline, `[from, to)`, and the best status any report gave it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Segment {
    pub from: Timestamp,
    pub to: Timestamp,
    pub status: ScanStatus,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(text: &str) -> Timestamp {
        Timestamp::parse(text).unwrap()
    }

    #[test]
    fn a_tail_is_unscanned_once_the_next_scan_is_due() {
        let c = |interval: Option<u32>, gaps: serde_json::Value| -> ScopeCoverage {
            serde_json::from_value(serde_json::json!({
                "bridge": "splunk", "scope": "saved:checkout-p95", "interval_seconds": interval,
                "health": {"state": "fresh"}, "timeline": [], "gaps": gaps,
                "events": 0, "late": 0, "failed_scans": 0
            }))
            .unwrap()
        };
        let none = serde_json::json!([]);
        let now = t("2026-12-15T23:33:15.430118129Z");
        for (coverage, until, unscanned) in [
            (
                c(Some(60), none.clone()),
                "2026-12-15T23:33:15.137314216Z",
                false,
            ),
            (
                c(Some(60), none.clone()),
                "2026-12-15T23:32:15.430118130Z",
                false,
            ),
            (
                c(Some(60), none.clone()),
                "2026-12-15T23:32:15.430118129Z",
                true,
            ),
            (c(Some(60), none.clone()), "2026-12-15T23:30:00Z", true),
            (
                c(None, none.clone()),
                "2026-12-15T23:33:15.137314216Z",
                true,
            ),
            (
                c(None, none.clone()),
                "2026-12-15T23:33:15.430118129Z",
                false,
            ),
            (
                c(
                    Some(60),
                    serde_json::json!([{"from": "2026-12-15T23:33:00Z", "to": "2026-12-15T23:33:15Z"}]),
                ),
                "2026-12-15T23:33:00Z",
                true,
            ),
        ] {
            assert_eq!(
                coverage.unscanned_tail(t(until), now),
                unscanned,
                "{:?} {until}",
                coverage.interval_seconds
            );
        }
    }
}
