//! What a triage call answers in: one schemars type, never hand-written JSON. Its schema is
//! pinned by `tests/golden/triage-schema.json`.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{Kind, Playbook};

/// The most characters of a `why_now` kept.
pub const WHY_NOW_MAX: usize = 200;

/// A triage call's answer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TriageAnswer {
    /// One for each event ref.
    pub verdicts: Vec<ModelVerdict>,
}

/// The model's verdict on one event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ModelVerdict {
    /// The event's ref: e1, e2…
    #[schemars(regex(pattern = r"^e[0-9]{1,3}$"))]
    pub event: String,
    pub kind: ModelKind,
    /// The person must act or answer.
    pub needs_you: bool,
    pub playbook: ModelPlaybook,
    /// One short sentence: why it matters now.
    #[schemars(length(max = 200))]
    pub why_now: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ModelKind {
    Ask,
    Review,
    Incident,
    Update,
    Noise,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ModelPlaybook {
    None,
    Reply,
    Review,
    Investigate,
    Fix,
}

impl From<ModelKind> for Kind {
    fn from(k: ModelKind) -> Self {
        match k {
            ModelKind::Ask => Self::Ask,
            ModelKind::Review => Self::Review,
            ModelKind::Incident => Self::Incident,
            ModelKind::Update => Self::Update,
            ModelKind::Noise => Self::Noise,
        }
    }
}

impl ModelPlaybook {
    pub fn playbook(self) -> Option<Playbook> {
        match self {
            Self::None => None,
            Self::Reply => Some(Playbook::Reply),
            Self::Review => Some(Playbook::Review),
            Self::Investigate => Some(Playbook::Investigate),
            Self::Fix => Some(Playbook::Fix),
        }
    }
}
