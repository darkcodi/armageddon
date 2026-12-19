//! What a Stage-1 triage call answers in: one schemars type, never hand-written JSON. Its
//! schema is pinned by `tests/golden/triage-schema.json`.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The most characters of a `why` sentence kept.
pub const WHY_MAX: usize = 200;
/// Alias kept for compatibility with earlier tests.
pub const WHY_NOW_MAX: usize = WHY_MAX;

/// A triage call's answer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TriageAnswer {
    /// One for each event ref.
    pub verdicts: Vec<ModelVerdict>,
}

/// The cheap Stage-1 workstream operation to apply for an event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ModelWorkstreamAction {
    None,
    Link,
    Create,
    Hide,
}

/// The model's verdict on one event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ModelVerdict {
    /// The event's ref: e1, e2…
    #[schemars(regex(pattern = r"^e[0-9]{1,3}$"))]
    pub event: String,
    /// Exact `id` of one enabled playbook from the `playbooks` list, or `null` if none applies.
    pub playbook: Option<String>,
    /// Whether to link to an existing workstream, create one, hide the event as noise, or do
    /// nothing.
    pub workstream_action: ModelWorkstreamAction,
    /// Existing workstream id when `workstream_action` is `"link"`.
    pub workstream_id: Option<String>,
    /// Short title when `workstream_action` is `"create"`.
    pub workstream_title: Option<String>,
    /// Initial state (`"todo"` or `"doing"`) when `workstream_action` is `"create"`.
    pub workstream_state: Option<String>,
    /// True only when the person must act or answer.
    pub needs_you: bool,
    /// One short sentence in plain words explaining this triage decision.
    #[schemars(length(max = 200))]
    pub why: String,
}
