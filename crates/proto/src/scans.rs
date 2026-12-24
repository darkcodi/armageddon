//! Scans and coverage (SPEC §11, §8.6).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error::{ErrorDetail, Problem};
use crate::ids::{OpaqueId, RequestId, ScanId, ScopeId};
use crate::limits::InvalidValue;
use crate::time::Timestamp;

/// What one scan run examined in one scope, and whether that worked (SPEC §11.1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScanReport {
    /// Unique per report.
    pub scan_id: ScanId,
    /// Groups the reports of one run that covered several scopes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<OpaqueId>,
    /// A scope id from the current hello.
    pub scope: ScopeId,
    pub window: Window,
    pub status: ScanStatus,
    /// How many events this scan found in the window, including ones already sent.
    pub events: u32,
    pub started_at: Timestamp,
    pub finished_at: Timestamp,
    /// Required unless the status is `complete` (SPEC §11.1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrorDetail>,
    /// One line for the user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Set when the scan answered a `scan` or `history` request (SPEC §13.4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<RequestId>,
}

impl ScanReport {
    /// The rules that span fields, with SPEC's paths. Empty when the report is valid.
    pub fn check(&self) -> Vec<Problem> {
        let mut problems = Vec::new();
        if self.status != ScanStatus::Complete && self.error.is_none() {
            problems.push(Problem::new(
                "error",
                "a partial or failed report says why in error (SPEC §11.1)",
            ));
        }
        if self.finished_at < self.started_at {
            problems.push(Problem::new(
                "finished_at",
                "the scan finished before it started",
            ));
        }
        problems
    }
}

/// What a scan report asserts (SPEC §11.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScanStatus {
    /// Every happening in the window has been delivered.
    Complete,
    /// Some of the window was examined, not all. The absence of other events proves nothing.
    Partial,
    /// Nothing reliable was learned.
    Failed,
}

/// The time range a scan examined, half-open `[from, to)`, by `occurred_at`. `from` is never
/// after `to`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "WindowWire")]
pub struct Window {
    from: Timestamp,
    to: Timestamp,
}

impl Window {
    pub fn new(from: Timestamp, to: Timestamp) -> Result<Self, InvalidValue> {
        if from > to {
            return Err(InvalidValue::invalid(
                "window",
                format_args!("from ({from}) is after to ({to})"),
            ));
        }
        Ok(Self { from, to })
    }

    pub fn from(&self) -> Timestamp {
        self.from
    }

    pub fn to(&self) -> Timestamp {
        self.to
    }

    /// Whether `at` is in `[from, to)`.
    pub fn contains(&self, at: Timestamp) -> bool {
        self.from <= at && at < self.to
    }
}

/// A window as it comes, before its order is checked.
#[derive(Deserialize, JsonSchema)]
#[schemars(rename = "Window")]
struct WindowWire {
    from: Timestamp,
    to: Timestamp,
}

impl TryFrom<WindowWire> for Window {
    type Error = InvalidValue;

    fn try_from(wire: WindowWire) -> Result<Self, InvalidValue> {
        Self::new(wire.from, wire.to)
    }
}

/// `GET /v1/coverage`: what the daemon has recorded as covered, per scope (SPEC §8.6).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CoverageResponse {
    pub scopes: Vec<ScopeCoverage>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScopeCoverage {
    pub scope: ScopeId,
    /// The `window.to` of the latest `complete` report for the scope.
    #[serde(default)]
    pub complete_until: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_report: Option<LastReport>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LastReport {
    pub scan_id: ScanId,
    pub status: ScanStatus,
    pub received_at: Timestamp,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::error::{ErrorCode, from_value};

    #[test]
    fn a_window_backwards_is_invalid_and_an_empty_one_is_fine() {
        let err = from_value::<Window>(
            json!({"from": "2026-12-15T10:00:00Z", "to": "2026-12-15T09:00:00Z"}),
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidField);
        let empty: Window =
            from_value(json!({"from": "2026-12-15T10:00:00Z", "to": "2026-12-15T10:00:00Z"}))
                .unwrap();
        assert!(!empty.contains(empty.from()));
    }

    #[test]
    fn a_report_that_isnt_complete_says_why() {
        let mut report = json!({
            "scan_id": "s-1", "scope": "mentions",
            "window": {"from": "2026-12-15T09:50:00Z", "to": "2026-12-15T10:00:00Z"},
            "status": "partial", "events": 0,
            "started_at": "2026-12-15T10:00:01Z", "finished_at": "2026-12-15T10:00:02Z"
        });
        let partial: ScanReport = from_value(report.clone()).unwrap();
        assert_eq!(partial.check()[0].path, "error");
        report["error"] = json!({"code": "rate_limited", "message": "Slack said slow down"});
        assert!(from_value::<ScanReport>(report).unwrap().check().is_empty());
    }
}
