//! A bridge's Recent: its requests and actions, newest first, with who asked and how each ended
//! (plan §4 M4, bridge-settings-full's *Recent*).

use serde::{Deserialize, Serialize};

use crate::actions::Receipt;
use crate::error::ErrorDetail;
use crate::events::Location;
use crate::ids::{BridgeId, IdempotencyKey, RequestId};
use crate::serde_util::is_default;
use crate::time::Timestamp;
use crate::vocab::{ActionKind, RequestKind};

use super::ids::{Cursor, ProposalId};
use super::proposals::AgentRole;

/// One call the daemon made to the bridge.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RecentItem {
    pub at: Timestamp,
    pub by: Asker,
    pub call: RecentCall,
}

/// Who asked for it. `{"by": "agent", "role": "reviewer"}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "by", rename_all = "snake_case")]
pub enum Asker {
    You,
    /// A level you set in Autonomy.
    Policy,
    Agent {
        role: AgentRole,
    },
    /// The daemon itself: a scan you didn't ask for.
    Daemon,
}

/// A request or an action. `{"type": "request", ...}`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RecentCall {
    /// "Read src/client.rs at a41c9e2 · 180 ms", "Pipeline status for !120 · Rate-limited". The
    /// label is the bridge's, from hello; the params are cut as a row's payload is.
    Request {
        id: RequestId,
        kind: RequestKind,
        params: serde_json::Value,
        #[serde(default, skip_serializing_if = "is_default")]
        params_cut: bool,
        status: RequestState,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<ErrorDetail>,
        /// From the call to its outcome.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        latency_ms: Option<u64>,
    },
    /// "Comment on pay/api!121 · Sent", "Approve pay/web!44 · Unknown · Check".
    Action {
        idempotency_key: IdempotencyKey,
        proposal: ProposalId,
        kind: ActionKind,
        gist: serde_json::Value,
        #[serde(default, skip_serializing_if = "is_default")]
        gist_cut: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        place: Option<Location>,
        status: ActionState,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        receipt: Option<Receipt>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<ErrorDetail>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        latency_ms: Option<u64>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestState {
    Pending,
    Completed,
    Failed,
}

/// An action as the bridge last reported it (SPEC §12.5), or `pending` before its outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionState {
    Pending,
    Succeeded,
    Failed,
    Rejected,
    Unknown,
}

/// `bridges.recent`: newest first. `not_found` for an unknown bridge.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetRecent {
    pub bridge: BridgeId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<Cursor>,
    /// See [`page_limit`](super::proposals::page_limit).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RecentPage {
    pub items: Vec<RecentItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<Cursor>,
}

/// `bridges.check_action`: *Check*. The daemon asks the bridge `GET /v1/actions/{key}` now and
/// records what it learns; it never sends the action again. Answers the item as it now stands.
/// A bridge that can't be called is `unavailable`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckAction {
    pub bridge: BridgeId,
    pub idempotency_key: IdempotencyKey,
}
