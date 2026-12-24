//! Requests (SPEC §9.6, §13): read-only asks for what events didn't carry.
//!
//! As with actions, `params` and `result` stay the JSON they came as; the standard kinds' shapes
//! are read by [`RequestCall::standard_params`] and [`RequestOutcome::result_as`].

use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::{ErrorCode, ErrorDetail, ItemError, Problem, from_value};
use crate::events::Fields;
use crate::ids::{CommitSha, Link, Ref, RepoPath, RequestId, ScopeId};
use crate::payloads::TextFormat;
use crate::scans::Window;
use crate::serde_util::{allow_null, is_default, or_default};
use crate::text::{RequestResult, Text};
use crate::time::Timestamp;
use crate::vocab::{RequestKind, StandardRequestKind};

/// `POST /v1/requests`: start a request (SPEC §9.6).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RequestCall {
    pub request_id: RequestId,
    pub kind: RequestKind,
    /// `{}` when absent.
    #[serde(default, deserialize_with = "or_default")]
    #[schemars(transform = allow_null)]
    pub params: Map<String, Value>,
    /// After this, the daemon stops waiting; late results are still stored.
    pub deadline: Timestamp,
}

impl RequestCall {
    /// The params read as the standard kind's: `None` for a vendor or unknown kind. A problem is
    /// `invalid_params`, with its path below `params`.
    pub fn standard_params(&self) -> Option<Result<StandardParams, ItemError>> {
        let kind = self.kind.standard()?;
        Some(StandardParams::parse(kind, &self.params))
    }
}

/// The params of a standard request kind (SPEC §13.4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StandardParams {
    Scan(ScanParams),
    History(HistoryParams),
    Thread(RefParams),
    Object(RefParams),
    ChangeDiff(RefParams),
    Search(SearchParams),
    TestPing,
}

impl StandardParams {
    pub fn parse(
        kind: StandardRequestKind,
        params: &Map<String, Value>,
    ) -> Result<Self, ItemError> {
        fn read<T: DeserializeOwned>(params: &Map<String, Value>) -> Result<T, ItemError> {
            from_value(Value::Object(params.clone())).map_err(|mut e| {
                if e.code == ErrorCode::InvalidField {
                    e.code = ErrorCode::InvalidParams;
                }
                e.field = Some(
                    e.field
                        .map_or_else(|| "params".to_owned(), |f| format!("params.{f}")),
                );
                e
            })
        }
        Ok(match kind {
            StandardRequestKind::Scan => Self::Scan(read(params)?),
            StandardRequestKind::History => Self::History(read(params)?),
            StandardRequestKind::Thread => Self::Thread(read(params)?),
            StandardRequestKind::Object => Self::Object(read(params)?),
            StandardRequestKind::ChangeDiff => Self::ChangeDiff(read(params)?),
            StandardRequestKind::Search => Self::Search(read(params)?),
            StandardRequestKind::TestPing => Self::TestPing,
        })
    }
}

/// `scan`: scan now, as a normal run. No scopes means all of them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScanParams {
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "is_default"
    )]
    #[schemars(transform = allow_null)]
    pub scopes: Vec<ScopeId>,
}

/// `history`: one past window of one scope, for an import (SPEC §11.5).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HistoryParams {
    pub scope: ScopeId,
    pub window: Window,
}

/// `thread`, `object` and `change.diff`: the thing asked about.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RefParams {
    pub r#ref: Ref,
}

/// `search`: events matching a query, in the source's own search semantics.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SearchParams {
    pub query: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<ScopeId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

/// `object`'s result: the current state of a ticket, MR, alert, …
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ObjectResult {
    pub r#ref: Ref,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<Link>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<Text>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_format: Option<TextFormat>,
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "is_default"
    )]
    #[schemars(transform = allow_null)]
    pub fields: Fields,
}

/// `change.diff`'s result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChangeDiffResult {
    pub head_sha: CommitSha,
    pub base_sha: CommitSha,
    pub files: Vec<DiffFile>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DiffFile {
    pub path: RepoPath,
    /// The path before a rename.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_path: Option<RepoPath>,
    pub status: FileStatus,
    /// A unified diff.
    pub diff: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FileStatus {
    Added,
    Modified,
    Deleted,
    Renamed,
}

/// `test.ping`'s result.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PingResult {
    pub pong: bool,
}

/// A bridge's answer to `POST /v1/requests` (SPEC §9.6). A refusal is an error body
/// (SPEC §16.1) instead.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum RequestReply {
    /// `202`: taken; results and an outcome will be pushed.
    Accepted,
    /// `200`: seen before and still in progress.
    Pending,
    /// `200`: finished before; the outcome again.
    Final { outcome: Box<RequestOutcome> },
}

/// The end of a request (SPEC §13.3), pushed as an outcome with `"type": "request"`
/// (SPEC §8.4).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RequestOutcome {
    pub request_id: RequestId,
    pub status: RequestStatus,
    pub at: Timestamp,
    /// How many events were pushed for this request.
    #[serde(default, deserialize_with = "or_default")]
    #[schemars(with = "Option<u32>")]
    pub events: u32,
    /// Set only for kinds whose answer isn't events. At most 4 MiB.
    #[serde(default)]
    pub result: Option<RequestResult>,
    #[serde(default)]
    pub error: Option<ErrorDetail>,
}

impl RequestOutcome {
    /// The result read as `T`, e.g. [`ObjectResult`]. `None` without a result.
    pub fn result_as<T: DeserializeOwned>(&self) -> Option<Result<T, ItemError>> {
        let result = self.result.as_ref()?;
        Some(from_value(result.as_value().clone()))
    }

    /// The rules that span fields, with SPEC's paths. Empty when the outcome is valid.
    pub fn check(&self) -> Vec<Problem> {
        let mut problems = Vec::new();
        if self.status == RequestStatus::Failed && self.error.is_none() {
            problems.push(Problem::new(
                "error",
                "a failed request says why in error (SPEC §13.3)",
            ));
        }
        problems
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RequestStatus {
    Completed,
    Failed,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn call(kind: &str, params: Value) -> RequestCall {
        from_value(json!({
            "request_id": "req_01JFAX7Z9Y8X7W6V5U4T3S2R1Q", "kind": kind, "params": params,
            "deadline": "2026-12-15T10:15:00Z"
        }))
        .unwrap()
    }

    #[test]
    fn standard_params() {
        assert_eq!(
            call("scan", json!({})).standard_params().unwrap().unwrap(),
            StandardParams::Scan(ScanParams::default())
        );
        assert_eq!(
            call("test.ping", Value::Null)
                .standard_params()
                .unwrap()
                .unwrap(),
            StandardParams::TestPing
        );
        let window = json!({"from": "2026-11-14T00:00:00Z", "to": "2026-11-15T00:00:00Z"});
        let history = call("history", json!({"scope": "mentions", "window": window}))
            .standard_params()
            .unwrap()
            .unwrap();
        assert_eq!(
            history,
            StandardParams::History(HistoryParams {
                scope: "mentions".parse().unwrap(),
                window: from_value(window).unwrap(),
            })
        );
        let thread = call("thread", json!({"ref": "slack:msg:C1:1.2"}))
            .standard_params()
            .unwrap()
            .unwrap();
        assert!(matches!(thread, StandardParams::Thread(RefParams { .. })));
        let search = call(
            "search",
            json!({"query": "PAY-42", "scope": null, "limit": 50}),
        )
        .standard_params()
        .unwrap()
        .unwrap();
        assert!(matches!(
            search,
            StandardParams::Search(SearchParams {
                limit: Some(50),
                ..
            })
        ));
        assert!(
            call("x.jira.sprint", json!({"a": 1}))
                .standard_params()
                .is_none()
        );
    }

    #[test]
    fn bad_params_are_invalid_params_with_a_path() {
        let err = call("object", json!({"ref": "nope"}))
            .standard_params()
            .unwrap()
            .unwrap_err();
        assert_eq!(
            (err.code, err.field.as_deref()),
            (ErrorCode::InvalidParams, Some("params.ref"))
        );
        let err = call("thread", json!({}))
            .standard_params()
            .unwrap()
            .unwrap_err();
        assert_eq!(err.field.as_deref(), Some("params.ref"));
        let backwards = json!({"from": "2026-11-15T00:00:00Z", "to": "2026-11-14T00:00:00Z"});
        for (params, field) in [
            (json!({"scope": "mentions"}), "params.window"),
            (
                json!({"scope": "mentions", "window": backwards}),
                "params.window",
            ),
        ] {
            let err = call("history", params)
                .standard_params()
                .unwrap()
                .unwrap_err();
            assert_eq!(
                (err.code, err.field.as_deref()),
                (ErrorCode::InvalidParams, Some(field))
            );
        }
    }

    #[test]
    fn results_read_as_their_kind() {
        let outcome: RequestOutcome = from_value(json!({
            "request_id": "req_01JFAX7Z9Y8X7W6V5U4T3S2R1Q", "status": "completed", "at": "2026-12-15T10:07:30Z",
            "events": 0, "result": {"pong": true}
        }))
        .unwrap();
        assert_eq!(
            outcome.result_as::<PingResult>().unwrap().unwrap(),
            PingResult { pong: true }
        );
        let diff: ChangeDiffResult = from_value(json!({
            "head_sha": "0123456789abcdef0123456789abcdef01234567", "base_sha": "abcdef0",
            "files": [{"path": "src/x.rs", "old_path": null, "status": "modified", "diff": "@@ -1 +1 @@"}]
        }))
        .unwrap();
        assert_eq!(diff.files[0].status, FileStatus::Modified);
        let object: ObjectResult = from_value(json!({"ref": "jira:issue:PAY-42", "title": "Refund rounding", "fields": {"status": "Done"}})).unwrap();
        assert_eq!(
            object.fields.ticket().unwrap().status.unwrap().as_str(),
            "Done"
        );
    }

    #[test]
    fn a_result_over_4_mib_is_too_large() {
        let big = "a".repeat(4 * 1024 * 1024);
        let err = from_value::<RequestOutcome>(json!({
            "request_id": "req_01JFAX7Z9Y8X7W6V5U4T3S2R1Q", "status": "completed", "at": "2026-12-15T10:07:30Z",
            "result": big
        }))
        .unwrap_err();
        assert_eq!(
            (err.code, err.field.as_deref()),
            (ErrorCode::TooLarge, Some("result"))
        );
    }
}
