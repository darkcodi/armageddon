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
