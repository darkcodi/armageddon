//! Read-only precondition check (`POST /v1/check`, SPEC §9.7, §12.4).
//!
//! The daemon calls this before execution or during staleness re-checks to ask a bridge whether
//! named preconditions still hold without performing any outside write.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::actions::Preconditions;
use crate::ids::Ref;
use crate::serde_util::{allow_null, or_default};
use crate::vocab::PreconditionName;

/// `POST /v1/check`: evaluate named preconditions without performing any write.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CheckRequest {
    /// Named preconditions and their expected values or parameter objects.
    #[serde(default)]
    pub preconditions: Preconditions,
    /// Refs of Armageddon's own action receipts to ignore when evaluating preconditions such as
    /// quiet-thread checks.
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    #[schemars(transform = allow_null)]
    pub ignore_receipts: Vec<Ref>,
}

/// `POST /v1/check`'s `200 OK` answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum CheckResponse {
    /// Every requested precondition still holds.
    Ok,
    /// One precondition no longer holds.
    Failed {
        /// The precondition that failed.
        precondition: PreconditionName,
        /// What the bridge found instead (cleaned remote text, e.g. a commit SHA, status, or
        /// RFC 3339 timestamp).
        found: String,
        /// Optional human-readable explanation.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    /// The bridge does not support this precondition.
    Unsupported {
        /// The precondition the bridge could not evaluate.
        precondition: PreconditionName,
        /// Human-readable explanation.
        message: String,
    },
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::error::from_value;

    #[test]
    fn check_request_and_response_round_trip() {
        let empty: CheckRequest = from_value(json!({"preconditions": {}})).unwrap();
        assert!(empty.preconditions.is_empty());
        assert!(empty.ignore_receipts.is_empty());
        let wire = serde_json::to_value(&empty).unwrap();
        assert!(wire.get("ignore_receipts").is_none());

        let with_null: CheckRequest =
            from_value(json!({"preconditions": {}, "ignore_receipts": null})).unwrap();
        assert_eq!(with_null, empty);

        let full: CheckRequest = from_value(json!({
            "preconditions": {
                "slack.thread_quiet_since": {
                    "thread": "slack:msg:C0123:1",
                    "since": "2026-12-15T10:00:00Z"
                }
            },
            "ignore_receipts": ["slack:msg:C0123:2"]
        }))
        .unwrap();
        assert_eq!(
            from_value::<CheckRequest>(serde_json::to_value(&full).unwrap()).unwrap(),
            full
        );

        for (response, expected_status) in [
            (CheckResponse::Ok, "ok"),
            (
                CheckResponse::Failed {
                    precondition: "gitlab.head_sha".try_into().unwrap(),
                    found: "deadbeef".into(),
                    message: Some("MR head moved".into()),
                },
                "failed",
            ),
            (
                CheckResponse::Failed {
                    precondition: "slack.thread_quiet_since".try_into().unwrap(),
                    found: "2026-12-15T10:05:00Z".into(),
                    message: None,
                },
                "failed",
            ),
            (
                CheckResponse::Unsupported {
                    precondition: "unknown.check".try_into().unwrap(),
                    message: "not declared".into(),
                },
                "unsupported",
            ),
        ] {
            let wire = serde_json::to_value(&response).unwrap();
            assert_eq!(wire["status"], expected_status);
            assert_eq!(from_value::<CheckResponse>(wire).unwrap(), response);
        }
    }
}
