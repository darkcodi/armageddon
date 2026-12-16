//! `POST /v1/outcomes` carries both kinds of outcome, told apart by `type` (SPEC §8.4).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::actions::ActionOutcome;
use crate::error::Problem;
use crate::requests::RequestOutcome;

/// The result of an action (SPEC §12.5) or of a request (SPEC §13.3).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Outcome {
    Action(ActionOutcome),
    Request(RequestOutcome),
}

impl Outcome {
    /// The rules that span fields, with SPEC's paths. Empty when the outcome is valid.
    pub fn check(&self) -> Vec<Problem> {
        match self {
            Self::Action(outcome) => outcome.check(),
            Self::Request(outcome) => outcome.check(),
        }
    }
}
