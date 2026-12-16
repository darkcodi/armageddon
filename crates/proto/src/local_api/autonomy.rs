//! Autonomy: how much each action kind may do without you (plan §4 M4, Settings → Autonomy).
//!
//! Every kind a bridge declares starts at [`Level::Ask`], so nothing is sent without you. A
//! level is set per bridge and kind, and an override per scope ("Reply in #team-payments"). Every
//! bridge kind is outward (`test.echo` isn't listed), so *Auto* is set only with
//! [`SetAutonomy::confirmed`], which the app sets only from the confirmation dialog (I1).

use serde::{Deserialize, Serialize};

use crate::error::Problem;
use crate::ids::{BridgeId, ScopeId};
use crate::vocab::ActionKind;

/// A kind's level. `{"level": "countdown", "seconds": 30}` where it sits in its owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "level", rename_all = "snake_case")]
pub enum Level {
    /// Each one waits for your approval.
    Ask,
    /// Sends when the timer runs out unless you cancel.
    Countdown { seconds: u32 },
    /// Sends without showing it to you first.
    Auto,
    /// Never even prepared.
    Never,
}

/// The longest countdown, in seconds.
pub const MAX_COUNTDOWN_SECONDS: u32 = 3_600;

/// `autonomy.get`'s answer: every kind each bridge declares, and the overrides.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Autonomy {
    pub kinds: Vec<KindLevel>,
    pub overrides: Vec<Override>,
}

/// A kind of a bridge, at its level. Its label is the bridge's, from hello.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KindLevel {
    pub bridge: BridgeId,
    pub kind: ActionKind,
    #[serde(flatten)]
    pub level: Level,
}

/// A kind of a bridge in one scope, at its own level.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Override {
    pub bridge: BridgeId,
    pub kind: ActionKind,
    pub scope: ScopeId,
    #[serde(flatten)]
    pub level: Level,
}

/// `autonomy.get`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetAutonomy {}

/// `autonomy.set`: a kind's level, or with `scope` an override's. Answers the whole
/// [`Autonomy`]. `{"bridge": "slack", "kind": "message.react", "level": "countdown", "seconds": 30}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetAutonomy {
    pub bridge: BridgeId,
    pub kind: ActionKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<ScopeId>,
    #[serde(flatten)]
    pub level: Level,
    /// The person confirmed *Set to Auto* in the dialog. Required for [`Level::Auto`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub confirmed: bool,
}

impl SetAutonomy {
    /// What the daemon refuses as `invalid_params`, at its path: *Auto* without the dialog's
    /// confirmation, and a countdown of 0 or over [`MAX_COUNTDOWN_SECONDS`].
    pub fn check(&self) -> Result<(), Problem> {
        match self.level {
            Level::Auto if !self.confirmed => Err(Problem::new(
                "confirmed",
                "auto sends without asking: it needs the person's confirmation",
            )),
            Level::Countdown { seconds } if seconds == 0 || seconds > MAX_COUNTDOWN_SECONDS => Err(
                Problem::new("seconds", format!("1 to {MAX_COUNTDOWN_SECONDS} seconds")),
            ),
            _ => Ok(()),
        }
    }
}

/// `autonomy.remove_override`: the kind in that scope follows the kind's level again. Answers
/// the whole [`Autonomy`]; an override that isn't there is `not_found`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoveOverride {
    pub bridge: BridgeId,
    pub kind: ActionKind,
    pub scope: ScopeId,
}
