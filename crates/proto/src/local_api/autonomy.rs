//! Autonomy: how much each action kind may do without you (plan §4 M4, Settings → Autonomy).
//!
//! Every kind a bridge declares starts at [`Level::Ask`], so nothing is sent without you. A
//! level is set per bridge and kind, and an override per scope ("Reply in #team-payments"). Every
//! bridge kind is outward (`test.echo` isn't listed), so *Auto* is set only with
//! the person's explicit confirmation (I1).
//!
//! The daemon refuses legacy `autonomy.set` and `autonomy.remove_override` writes
//! as `unavailable`. Neither compares the context the person saw.
//! Settings must use [`ApplyAutonomy`] exclusively for edits. A snapshot without a
//! revision or an `unknown_method` response leaves it read-only. Never retry a write
//! via a legacy method or reuse a confirmation after a refresh.

use serde::{Deserialize, Serialize};

use crate::error::Problem;
use crate::ids::{BridgeId, ScopeId, ascii_grammar};
use crate::macros::checked_string;
use crate::vocab::{ActionKind, RequestKind};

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

/// A request kind's level: Always allow (`auto`), `ask`, or `never`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "level", rename_all = "snake_case")]
pub enum RequestLevel {
    /// Allowed without asking (the default for requests).
    Auto,
    /// Asks the person each time.
    Ask,
    /// Denied without asking.
    Never,
}

/// The longest countdown, in seconds.
pub const MAX_COUNTDOWN_SECONDS: u32 = 3_600;

checked_string! {
    /// An opaque comparison token for the whole snapshot. Echo the exact string.
    /// Stable across reads, fresh on changes to registrations, account, declared
    /// kinds or scopes (including labels), or rules. Removing and re-adding the
    /// same id must invalidate an old token even when the clock and facts match.
    pub struct AutonomyRevision;
    check = |value| {
        fn allowed(b:u8)->bool { b.is_ascii_alphanumeric() || matches!(b,b'_'|b'-') }
        ascii_grammar(value, "autonomy revision", allowed, allowed, 128)
    };
    schema = {"type":"string","pattern":"^[A-Za-z0-9_-]{1,128}$"};
}

// Absence has a defined meaning. An explicit null must never turn a scoped
// request into one that changes the whole kind.
fn present<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

/// `autonomy.get`'s answer: every kind each bridge declares, and the overrides.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Autonomy {
    /// Absent on legacy replies. A guarded write always needs a revision.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub revision: Option<AutonomyRevision>,
    pub kinds: Vec<KindLevel>,
    pub overrides: Vec<Override>,
    /// Request kinds each bridge declares (excluding `test.ping` and `scan`), at their level.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requests: Vec<RequestKindLevel>,
}

/// A request kind of a bridge, at its level. Its label is the bridge's, from hello.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestKindLevel {
    pub bridge: BridgeId,
    pub kind: RequestKind,
    #[serde(flatten)]
    pub level: RequestLevel,
}

/// A kind of a bridge, at its level. Its label is the bridge's, from hello.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KindLevel {
    pub bridge: BridgeId,
    pub kind: ActionKind,
    #[serde(flatten)]
    pub level: Level,
    /// An earlier grant awaiting review after upgrade. Only `level` is in
    /// effect. Explicitly setting this rule (even to its current level)
    /// or removing it clears this reminder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_level: Option<Level>,
}

/// A kind of a bridge in one scope, at its own level.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Override {
    pub bridge: BridgeId,
    pub kind: ActionKind,
    pub scope: ScopeId,
    #[serde(flatten)]
    pub level: Level,
    /// An earlier grant awaiting review after upgrade. Only `level` is in
    /// effect. Explicitly setting this rule (even to its current level)
    /// or removing it clears this reminder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_level: Option<Level>,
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
        check_kind_level(&self.kind, self.level)?;
        check_level(self.level, self.confirmed)
    }
}

/// The daemon's own kinds take only the levels they allow: `git.push` is Ask or Never.
fn check_kind_level(kind: &ActionKind, level: Level) -> Result<(), Problem> {
    match kind.local() {
        Some(local) if !local.allows(level) => Err(Problem::new(
            "level",
            format!("{local} waits for each approval: ask or never"),
        )),
        _ => Ok(()),
    }
}

fn check_level(level: Level, confirmed: bool) -> Result<(), Problem> {
    match level {
        Level::Auto if !confirmed => Err(Problem::new(
            "confirmed",
            "auto sends without asking: it needs the person's confirmation",
        )),
        Level::Countdown { seconds } if seconds == 0 || seconds > MAX_COUNTDOWN_SECONDS => Err(
            Problem::new("seconds", format!("1 to {MAX_COUNTDOWN_SECONDS} seconds")),
        ),
        _ => Ok(()),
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

/// `autonomy.apply` updates one setting at the exact revision the person saw.
/// A conflict requires a fresh read and a new choice.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyAutonomy {
    pub revision: AutonomyRevision,
    pub change: AutonomyChange,
}

/// One change, tagged by `op`. Confirmation belongs only to this change.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum AutonomyChange {
    Set {
        bridge: BridgeId,
        kind: ActionKind,
        /// Omit for the whole kind. Include for an override.
        #[serde(
            default,
            deserialize_with = "present",
            skip_serializing_if = "Option::is_none"
        )]
        scope: Option<ScopeId>,
        #[serde(flatten)]
        level: Level,
        /// True only after confirming Auto for this target.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        confirmed: bool,
    },
    Remove {
        bridge: BridgeId,
        kind: ActionKind,
        scope: ScopeId,
        /// True only after confirming removal can expose Auto.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        confirmed: bool,
    },
    SetRequest {
        bridge: BridgeId,
        kind: RequestKind,
        #[serde(flatten)]
        level: RequestLevel,
    },
}

/// The resulting snapshot. Unlike a legacy read, a successful apply always
/// carries the revision needed for the next edit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppliedAutonomy {
    pub revision: AutonomyRevision,
    pub kinds: Vec<KindLevel>,
    pub overrides: Vec<Override>,
    /// Request kinds each bridge declares (excluding `test.ping` and `scan`), at their level.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requests: Vec<RequestKindLevel>,
}

impl From<AppliedAutonomy> for Autonomy {
    fn from(value: AppliedAutonomy) -> Self {
        Self {
            revision: Some(value.revision),
            kinds: value.kinds,
            overrides: value.overrides,
            requests: value.requests,
        }
    }
}

impl Autonomy {
    /// Removing the last override may expose the base level even for targets
    /// of unknown scope. On overlapping scopes a remaining Auto override may
    /// take effect even when the base level is Ask.
    pub fn removal_may_enable_auto(
        &self,
        bridge: &BridgeId,
        kind: &ActionKind,
        scope: &ScopeId,
    ) -> bool {
        self.kinds
            .iter()
            .any(|k| &k.bridge == bridge && &k.kind == kind && k.level == Level::Auto)
            || self.overrides.iter().any(|o| {
                &o.bridge == bridge
                    && &o.kind == kind
                    && &o.scope != scope
                    && o.level == Level::Auto
            })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApplyError {
    Conflict,
    Invalid(Problem),
}

impl ApplyAutonomy {
    /// Check the complete current snapshot inside the same transaction as
    /// target validation and the write. The store still checks declarations,
    /// registration and the existence of an override being removed.
    pub fn check_against(&self, current: &Autonomy) -> Result<(), ApplyError> {
        if current.revision.as_ref() != Some(&self.revision) {
            return Err(ApplyError::Conflict);
        }
        let (needs_confirmation, confirmed) = match &self.change {
            AutonomyChange::Set {
                kind,
                level,
                confirmed,
                ..
            } => {
                check_kind_level(kind, *level)
                    .and_then(|()| check_level(*level, *confirmed))
                    .map_err(|p| {
                        ApplyError::Invalid(Problem::new(format!("change.{}", p.path), p.message))
                    })?;
                (*level == Level::Auto, *confirmed)
            }
            AutonomyChange::Remove {
                bridge,
                kind,
                scope,
                confirmed,
            } => (
                current.removal_may_enable_auto(bridge, kind, scope),
                *confirmed,
            ),
            AutonomyChange::SetRequest { .. } => (false, false),
        };
        if confirmed != needs_confirmation {
            return Err(ApplyError::Invalid(Problem::new(
                "change.confirmed",
                if needs_confirmation {
                    "removing this override can enable Auto and needs confirmation"
                } else {
                    "only a change that can enable Auto takes confirmation"
                },
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn git_push_only_ever_asks_or_never_runs() {
        let current = Autonomy {
            revision: Some("r1".try_into().unwrap()),
            ..Autonomy::default()
        };
        let apply = |kind: &str, level: Level, confirmed: bool| {
            ApplyAutonomy {
                revision: "r1".try_into().unwrap(),
                change: AutonomyChange::Set {
                    bridge: "gitlab".try_into().unwrap(),
                    kind: kind.try_into().unwrap(),
                    scope: None,
                    level,
                    confirmed,
                },
            }
            .check_against(&current)
        };
        assert_eq!(apply("git.push", Level::Ask, false), Ok(()));
        assert_eq!(apply("git.push", Level::Never, false), Ok(()));
        for (level, confirmed) in [
            (Level::Countdown { seconds: 30 }, false),
            (Level::Auto, true),
            (Level::Auto, false),
        ] {
            let Err(ApplyError::Invalid(p)) = apply("git.push", level, confirmed) else {
                panic!("{level:?}")
            };
            assert_eq!(p.path, "change.level");
        }
        // Bridge kinds are unchanged.
        assert_eq!(
            apply("change.open", Level::Countdown { seconds: 30 }, false),
            Ok(())
        );
        assert_eq!(apply("change.open", Level::Auto, true), Ok(()));
        let legacy = SetAutonomy {
            bridge: "gitlab".try_into().unwrap(),
            kind: "git.push".try_into().unwrap(),
            scope: None,
            level: Level::Auto,
            confirmed: true,
        };
        assert_eq!(legacy.check().unwrap_err().path, "level");
    }

    #[test]
    fn previous_levels_round_trip_separately_from_effective_levels() {
        let mut data = json!({
            "revision":"r1",
            "kinds":[{"bridge":"slack","kind":"message.reply","level":"ask"}],
            "overrides":[{"bridge":"slack","kind":"message.reply","scope":"c","level":"never"}]
        });
        let old: Autonomy = serde_json::from_value(data.clone()).unwrap();
        assert_eq!(json!(old), data);
        data["kinds"][0]["previous_level"] = json!({"level":"auto"});
        data["overrides"][0]["previous_level"] = json!({"level":"countdown","seconds":30});
        let applied: AppliedAutonomy = serde_json::from_value(data.clone()).unwrap();
        assert_eq!(json!(applied), data);
        let current: Autonomy = applied.into();
        assert_eq!(json!(current), data);
        let k = &current.kinds[0];
        let o = &current.overrides[0];
        assert_eq!((k.level, k.previous_level), (Level::Ask, Some(Level::Auto)));
        assert_eq!(o.level, Level::Never);
        assert_eq!(o.previous_level, Some(Level::Countdown { seconds: 30 }));
        assert!(!current.removal_may_enable_auto(&k.bridge, &k.kind, &o.scope));
    }

    #[test]
    fn request_levels_round_trip_and_set_request_checks_revision() {
        let data = json!({
            "revision": "r1",
            "kinds": [],
            "overrides": [],
            "requests": [
                {"bridge": "slack", "kind": "search", "level": "auto"},
                {"bridge": "slack", "kind": "thread", "level": "ask"},
                {"bridge": "splunk", "kind": "x.splunk.export", "level": "never"}
            ]
        });
        let applied: AppliedAutonomy = serde_json::from_value(data.clone()).unwrap();
        assert_eq!(json!(applied), data);
        let current: Autonomy = applied.into();
        assert_eq!(current.requests[0].level, RequestLevel::Auto);
        assert_eq!(current.requests[1].level, RequestLevel::Ask);
        assert_eq!(current.requests[2].level, RequestLevel::Never);

        let change = ApplyAutonomy {
            revision: "r1".try_into().unwrap(),
            change: AutonomyChange::SetRequest {
                bridge: "slack".try_into().unwrap(),
                kind: "search".try_into().unwrap(),
                level: RequestLevel::Ask,
            },
        };
        assert_eq!(change.check_against(&current), Ok(()));
        assert_eq!(
            json!(change),
            json!({
                "revision": "r1",
                "change": {
                    "op": "set_request",
                    "bridge": "slack",
                    "kind": "search",
                    "level": "ask"
                }
            })
        );
    }
}
