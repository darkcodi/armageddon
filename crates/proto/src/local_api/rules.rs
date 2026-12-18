//! Rules and memory (plan §4 M9, Settings → Rules and memory).
//!
//! A [`Rule`] is the person's words ([`Rule::name`]) and a machine part ([`RulePart`]) the
//! daemon applies without a model:
//!
//! - `hide`: proposals of one kind whose packet says they are a finding of a hideable
//!   [`FindingCategory`] don't reach the Inbox. Correctness and security can never be hidden,
//!   so "Correctness and security findings will still be shown" holds by type.
//! - `never`: nothing is ever proposed, or sent, to one target ("Never post in #random").
//! - `ask`: one kind at one scope always waits for you, whatever its autonomy level ("Ask
//!   before moving OPS tickets").
//! - `guide`: words only the drafter reads ("Keep Slack replies under three sentences").
//!
//! A [`Memory`] is a fact for the drafter ("The release train leaves on Thursdays").
//!
//! Every change to a rule or a memory makes a version: added, edited, turned on or off, removed,
//! undone or accepted from a card. History lists them, newest first. Undo restores the version
//! before the current one, as a new version. Each write names the version it was made on, and
//! any other version is `conflict`. An unknown id is `not_found`. A removed rule or memory is
//! listed nowhere, and its undo brings it back.
//!
//! There is no topic: the page reads on open and each write answers the item it changed.
//!
//! # The store's rules (core)
//!
//! 1. **A rule stops sends, not only cards.** [`Hidden`](super::proposals::ProposalState::Hidden)
//!    is terminal: nothing in it is sent under any autonomy level, and only *Show anyway*
//!    (`proposals.restore`) brings it back, as restore says. An enabled `never` rule, and an
//!    `ask` rule's cap, are checked again at dispatch: a matching send ends `not_sent`, or, under
//!    `ask`, goes back to waiting for you. A send auto already reserved, not yet sent, ends
//!    `not_sent` by the `ask` rule all the same; either way its precondition is
//!    [`RULE`](crate::vocab::RULE), found the rule's name. A countdown already running for
//!    something a new `never` or `ask` rule covers is cancelled, never sent: under `ask` it goes
//!    back to waiting for you, counted in its item's `held`; under `never` it ends `hidden` by
//!    that rule, so its state carries the reason, counted in `hidden`.
//! 2. **Re-evaluation runs both ways.** Turning a `hide` or `never` rule on hides the still-current
//!    pending proposals it matches, as `hidden` by that rule. Turning it off, removing it or
//!    undoing it brings back those it hid that are still current, as restore would. Each is one
//!    version, and one [`Happened::Rule`](super::activity::Happened::Rule) with its counts:
//!    `hidden`, `held` and `shown`. The proposals one agent run hides as they arrive make one
//!    item with their count too.
//! 3. **A suggested rule adds exactly itself.** Accepting a `rule.add` card records exactly its
//!    [`NewRule`], enabled, with origin [`RuleOrigin::Learned`], and nothing else. A card whose
//!    rule no longer checks (a category that can't be hidden, a rule list already full) can't
//!    be accepted: `invalid_params` at `id`.
//! 4. **When a rule is suggested.** Dismissing a proposal, or *Don't bring me this*
//!    (`proposals.feedback` with `not_like_this`), counts against its kind, bridge and packet
//!    [`finding`](super::proposals::Packet::finding). Only proposals with a finding count, and
//!    never correctness or security. The fifth within seven days proposes a `rule.add` card
//!    with `dismissed_often`, whose rule hides that category for that kind and bridge. One card
//!    per key at once; none while an enabled rule already hides it; none again within seven
//!    days of the person dismissing one.
//! 5. **Applied.** `hide` and `never`: each proposal they hid. `ask`: each send they held for
//!    you. `guide`: each draft they were given to. Re-evaluation never lowers it.
//! 6. **Bounds.** At most [`MAX_RULES`] rules and [`MAX_MEMORIES`] memories that aren't
//!    removed: one more is `invalid_params` at `name` or `text`.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::Timestamp;
use crate::error::Problem;
use crate::events::Location;
use crate::ids::{BridgeId, Ref, ScopeId};
use crate::text::short_text_problem;
use crate::vocab::ActionKind;

use super::bounds::{MAX_LABEL_CHARS, MAX_LINK_BYTES};
use super::ids::{MemoryId, ProposalId, RuleId};

/// Rules that aren't removed.
pub const MAX_RULES: usize = 100;
/// Memories that aren't removed.
pub const MAX_MEMORIES: usize = 100;
/// A rule's words: "Hide review findings about formatting".
pub const MAX_RULE_NAME_CHARS: usize = 120;
/// A memory's words: "Dana is the PM for PAY; Sam reviews pay/api".
pub const MAX_MEMORY_CHARS: usize = 200;
/// The categories one `hide` rule names.
pub const MAX_HIDE_FINDINGS: usize = 8;
/// Versions one history answer holds, newest first; the rest are counted.
pub const MAX_HISTORY: usize = 50;
/// Dismissals of one kind of finding that suggest a rule, within [`SUGGEST_WITHIN_DAYS`].
pub const SUGGEST_AFTER: u32 = 5;
pub const SUGGEST_WITHIN_DAYS: u32 = 7;

/// What kind of finding a card is: the reviewer's label for it, on its packet. A newer
/// category reads as `Other` and is refused where it would be written.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingCategory {
    Correctness,
    Security,
    Performance,
    Tests,
    Docs,
    Naming,
    Formatting,
    Style,
    #[serde(untagged)]
    Other(String),
}

impl FindingCategory {
    /// Whether a rule may hide it. Correctness, security, and unknown categories always show.
    pub fn hideable(&self) -> bool {
        matches!(
            self,
            Self::Performance
                | Self::Tests
                | Self::Docs
                | Self::Naming
                | Self::Formatting
                | Self::Style
        )
    }

    /// `None` if it's one this daemon knows.
    pub fn problem(&self) -> Option<&'static str> {
        matches!(self, Self::Other(_)).then_some("a finding category this daemon doesn't know")
    }
}

/// What a rule does. `{"does": "hide", ...}`. A newer part reads as `Other`; check refuses it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "does", rename_all = "snake_case")]
pub enum RulePart {
    /// Proposals of `kind` (from `bridge`, or any) whose packet's finding is one of `findings`
    /// are hidden. "Reviews" in the frame.
    Hide {
        kind: ActionKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bridge: Option<BridgeId>,
        /// 1 to [`MAX_HIDE_FINDINGS`], each hideable, none twice.
        findings: Vec<FindingCategory>,
    },
    /// Nothing is proposed or sent whose place is `target`.
    Never { bridge: BridgeId, target: Ref },
    /// `kind` at `scope` waits for you, whatever its level.
    Ask {
        bridge: BridgeId,
        kind: ActionKind,
        scope: ScopeId,
    },
    /// The rule's words go to the drafter for drafts of `kind` on `bridge`, either one or both
    /// left out for every one.
    Guide {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bridge: Option<BridgeId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        kind: Option<ActionKind>,
    },
    #[serde(other)]
    Other,
}

impl RulePart {
    /// Hides proposals: `hide` and `never`, whose turning on or off re-evaluates the Inbox.
    pub fn hides(&self) -> bool {
        matches!(self, Self::Hide { .. } | Self::Never { .. })
    }

    fn check(&self, problems: &mut Vec<Problem>, at: &str) {
        match self {
            Self::Hide { findings, .. } => {
                let at = format!("{at}.findings");
                if findings.is_empty() || findings.len() > MAX_HIDE_FINDINGS {
                    problems.push(Problem::new(
                        &at,
                        format!("1 to {MAX_HIDE_FINDINGS} categories"),
                    ));
                }
                let mut seen = HashSet::new();
                for (i, finding) in findings.iter().enumerate() {
                    let at = format!("{at}[{i}]");
                    if let Some(problem) = finding.problem() {
                        problems.push(Problem::new(at, problem));
                    } else if !finding.hideable() {
                        problems.push(Problem::new(
                            at,
                            "correctness and security findings are always shown",
                        ));
                    } else if !seen.insert(finding) {
                        problems.push(Problem::new(at, "named twice"));
                    }
                }
            }
            Self::Never { .. } | Self::Ask { .. } | Self::Guide { .. } => {}
            Self::Other => problems.push(Problem::new(at, "a part this daemon doesn't know")),
        }
    }
}

/// How a rule came: "you said" or "learned from your feedback".
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "origin", rename_all = "snake_case")]
pub enum RuleOrigin {
    YouSaid {
        at: Timestamp,
    },
    /// The `rule.add` card you accepted, and the dismissals it counted.
    Learned {
        proposal: ProposalId,
        dismissed: u32,
    },
    #[serde(other)]
    Other,
}

/// A rule as the page shows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rule {
    pub id: RuleId,
    /// The person's words, or a suggested rule's once accepted.
    pub name: String,
    pub does: RulePart,
    pub origin: RuleOrigin,
    pub enabled: bool,
    /// "applied 9 times"; 0 is "not applied yet".
    pub applied: u32,
    /// 1, then one more for each change.
    pub version: u32,
    pub updated_at: Timestamp,
    /// Only in the answer to `rules.remove`, for its *Undo*.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub removed: bool,
}

impl Rule {
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let mut problems = Vec::new();
        words(&mut problems, "name", &self.name, MAX_RULE_NAME_CHARS);
        self.does.check(&mut problems, "does");
        if self.origin == RuleOrigin::Other {
            problems.push(Problem::new("origin", "an origin this daemon doesn't know"));
        }
        version(&mut problems, "version", self.version);
        done(problems)
    }
}

/// Where a memory came from: "Learned from 12 of your edits", "You said · 3 Dec", "From
/// #team-payments · 10 Dec".
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "origin", rename_all = "snake_case")]
pub enum MemoryOrigin {
    YouSaid {
        at: Timestamp,
    },
    Learned {
        edits: u32,
    },
    From {
        place: Location,
        at: Timestamp,
    },
    #[serde(other)]
    Other,
}

/// A fact for the drafter.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Memory {
    pub id: MemoryId,
    pub text: String,
    pub origin: MemoryOrigin,
    pub version: u32,
    pub updated_at: Timestamp,
    /// Only in the answer to `memories.remove`, for its *Undo*.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub removed: bool,
}

impl Memory {
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let mut problems = Vec::new();
        words(&mut problems, "text", &self.text, MAX_MEMORY_CHARS);
        match &self.origin {
            MemoryOrigin::From { place, .. } => {
                if let Some(problem) = short_text_problem(&place.label, MAX_LABEL_CHARS) {
                    problems.push(Problem::new("origin.place.label", problem));
                }
                if place
                    .url
                    .as_ref()
                    .is_some_and(|u| u.as_str().len() > MAX_LINK_BYTES)
                {
                    problems.push(Problem::new(
                        "origin.place.url",
                        format!("at most {MAX_LINK_BYTES} bytes"),
                    ));
                }
            }
            MemoryOrigin::Other => {
                problems.push(Problem::new("origin", "an origin this daemon doesn't know"));
            }
            MemoryOrigin::YouSaid { .. } | MemoryOrigin::Learned { .. } => {}
        }
        version(&mut problems, "version", self.version);
        done(problems)
    }
}

/// `rules.list`: every rule and memory not removed, in the page's order.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleBook {
    pub rules: Vec<Rule>,
    pub memories: Vec<Memory>,
}

impl RuleBook {
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let mut problems = Vec::new();
        if self.rules.len() > MAX_RULES {
            problems.push(Problem::new("rules", format!("at most {MAX_RULES}")));
        }
        if self.memories.len() > MAX_MEMORIES {
            problems.push(Problem::new("memories", format!("at most {MAX_MEMORIES}")));
        }
        let mut ids = HashSet::new();
        for (i, rule) in self.rules.iter().enumerate() {
            nested(&mut problems, &format!("rules[{i}]"), rule.check());
            if !ids.insert(rule.id.as_str()) {
                problems.push(Problem::new(format!("rules[{i}].id"), "listed twice"));
            }
            if rule.removed {
                problems.push(Problem::new(format!("rules[{i}].removed"), "never listed"));
            }
        }
        let mut ids = HashSet::new();
        for (i, memory) in self.memories.iter().enumerate() {
            nested(&mut problems, &format!("memories[{i}]"), memory.check());
            if !ids.insert(memory.id.as_str()) {
                problems.push(Problem::new(format!("memories[{i}].id"), "listed twice"));
            }
            if memory.removed {
                problems.push(Problem::new(
                    format!("memories[{i}].removed"),
                    "never listed",
                ));
            }
        }
        done(problems)
    }
}

/// What a version changed. `{"change": "undone", "to": 2}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "change", rename_all = "snake_case")]
pub enum Change {
    Added,
    Edited,
    /// Rules only.
    Enabled,
    /// Rules only.
    Disabled,
    Removed,
    /// Restored version `to`.
    Undone {
        to: u32,
    },
    /// A rule added by accepting its card.
    Accepted {
        proposal: ProposalId,
    },
    #[serde(other)]
    Other,
}

/// One version of a rule: what it was after `change`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleVersion {
    pub version: u32,
    pub name: String,
    pub does: RulePart,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub removed: bool,
    pub change: Change,
    pub at: Timestamp,
}

/// One version of a memory.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryVersion {
    pub version: u32,
    pub text: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub removed: bool,
    pub change: Change,
    pub at: Timestamp,
}

/// `rules.history`: at most [`MAX_HISTORY`] versions, newest first; `more` older ones.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleHistory {
    pub versions: Vec<RuleVersion>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub more: u32,
}

/// `memories.history`, as [`RuleHistory`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryHistory {
    pub versions: Vec<MemoryVersion>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub more: u32,
}

impl RuleHistory {
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        history(self.versions.iter().map(|v| v.version).collect())
    }
}

impl MemoryHistory {
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        history(self.versions.iter().map(|v| v.version).collect())
    }
}

fn history(versions: Vec<u32>) -> Result<(), Vec<Problem>> {
    let mut problems = Vec::new();
    if versions.is_empty() || versions.len() > MAX_HISTORY {
        problems.push(Problem::new("versions", format!("1 to {MAX_HISTORY}")));
    }
    if versions.windows(2).any(|w| w[0] <= w[1]) || versions.contains(&0) {
        problems.push(Problem::new("versions", "newest first, each from 1"));
    }
    done(problems)
}

// ---------------------------------------------------------------------------------------------
// The calls.

/// `rules.list`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListRules {}

/// A rule's words and part: what `rules.add` takes, and what a `rule.add` card adds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewRule {
    pub name: String,
    pub does: RulePart,
}

impl NewRule {
    /// Problems at `{at}.name` and `{at}.does…`, or `name` and `does…` when `at` is empty.
    pub fn check_at(&self, problems: &mut Vec<Problem>, at: &str) {
        let path = |field: &str| {
            if at.is_empty() {
                field.to_owned()
            } else {
                format!("{at}.{field}")
            }
        };
        words(problems, &path("name"), &self.name, MAX_RULE_NAME_CHARS);
        self.does.check(problems, &path("does"));
    }
}

/// `rules.add`: a rule in your words, origin `you_said`. On unless `enabled` is false.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddRule {
    pub name: String,
    pub does: RulePart,
    #[serde(default = "yes", skip_serializing_if = "is_yes")]
    pub enabled: bool,
}

impl AddRule {
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let mut problems = Vec::new();
        words(&mut problems, "name", &self.name, MAX_RULE_NAME_CHARS);
        self.does.check(&mut problems, "does");
        done(problems)
    }
}

/// `rules.edit`: new words, a new part, or both, on `version`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditRule {
    pub id: RuleId,
    pub version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub does: Option<RulePart>,
}

impl EditRule {
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let mut problems = Vec::new();
        version(&mut problems, "version", self.version);
        if self.name.is_none() && self.does.is_none() {
            problems.push(Problem::new("name", "nothing to change"));
        }
        if let Some(name) = &self.name {
            words(&mut problems, "name", name, MAX_RULE_NAME_CHARS);
        }
        if let Some(does) = &self.does {
            does.check(&mut problems, "does");
        }
        done(problems)
    }
}

/// `rules.set_enabled`: the toggle, on `version`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetRuleEnabled {
    pub id: RuleId,
    pub version: u32,
    pub enabled: bool,
}

/// `rules.remove`, on `version`: answers the rule with `removed`, for its *Undo*.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoveRule {
    pub id: RuleId,
    pub version: u32,
}

/// `rules.undo`, on `version`: restores the version before it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UndoRule {
    pub id: RuleId,
    pub version: u32,
}

/// `rules.history`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetRuleHistory {
    pub id: RuleId,
}

/// `memories.add`: a fact in your words, origin `you_said`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddMemory {
    pub text: String,
}

impl AddMemory {
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let mut problems = Vec::new();
        words(&mut problems, "text", &self.text, MAX_MEMORY_CHARS);
        done(problems)
    }
}

/// `memories.edit`, on `version`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditMemory {
    pub id: MemoryId,
    pub version: u32,
    pub text: String,
}

impl EditMemory {
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let mut problems = Vec::new();
        version(&mut problems, "version", self.version);
        words(&mut problems, "text", &self.text, MAX_MEMORY_CHARS);
        done(problems)
    }
}

/// `memories.remove`, on `version`: answers the memory with `removed`, for its *Undo*.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoveMemory {
    pub id: MemoryId,
    pub version: u32,
}

/// `memories.undo`, on `version`: restores the version before it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UndoMemory {
    pub id: MemoryId,
    pub version: u32,
}

/// `memories.history`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetMemoryHistory {
    pub id: MemoryId,
}

// ---------------------------------------------------------------------------------------------

/// One line of the person's words: not blank, at most `max` characters, nothing hidden.
fn words(problems: &mut Vec<Problem>, at: &str, text: &str, max: usize) {
    if text.trim().is_empty() {
        problems.push(Problem::new(at, "at least one word"));
    } else if let Some(problem) = short_text_problem(text, max) {
        problems.push(Problem::new(at, problem));
    }
}

fn version(problems: &mut Vec<Problem>, at: &str, version: u32) {
    if version == 0 {
        problems.push(Problem::new(at, "from 1"));
    }
}

fn nested(problems: &mut Vec<Problem>, at: &str, result: Result<(), Vec<Problem>>) {
    if let Err(inner) = result {
        problems.extend(
            inner
                .into_iter()
                .map(|p| Problem::new(format!("{at}.{}", p.path), p.message)),
        );
    }
}

fn done(problems: Vec<Problem>) -> Result<(), Vec<Problem>> {
    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems)
    }
}

fn yes() -> bool {
    true
}

fn is_yes(b: &bool) -> bool {
    *b
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

#[cfg(test)]
mod tests;
