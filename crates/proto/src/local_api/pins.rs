//! Pins (plan §4 M9, the `pins` and `pins-blocks` frames): live panels on the Pins page. A pin
//! is a head and its [`Block`]s, the one view language: the built-in pins are made of them (My
//! MRs and Today by the daemon; On-call by the Investigator as one of an agent's own, so kind
//! `agent`), and an agent's are its own, set with `pin_set` ([`SetPin`]). There is no Sprint
//! pin: the person chose none. [`PinKind`] says where a pin comes from, never how it looks: a
//! decision, a plan, a checklist or progress is a pin of choices, of steps and buttons, of
//! ticks or of bars.
//!
//! **Nothing on a pin is a link or an action.** No field holds a URL, a text block refuses
//! links, and the app never makes one of pin text. A choice, a button, a tick or a field is a
//! [`PressPin`], which only answers the pin's owner: anything it leads to comes as its own card.
//!
//! **Waits on you.** A pin waits on you while it holds a choice you haven't made, or buttons
//! that await a press ([`Pin::waiting`]): its title has the amber dot. The daemon sets
//! `waits_on_you` from its blocks; an agent never does. Checklists and fields never wait, and
//! a pin's choice never blocks its agent (`ask_user` is the road that does). Nothing counts
//! waiting pins on the sidebar.
//!
//! **Versions.** Every set and every press raises a pin's `version`. A press names the version
//! you saw, and any change since is `conflict`: you pressed that exact pin.
//!
//! What the store keeps to (core):
//! - a press is recorded at once ([`Pin::press`]) and told to the owner as [`PinPressed`];
//! - a pin whose owner session has ended takes no press: `unavailable`, rather than an answer
//!   nobody will read;
//! - a set that keeps a choice's question and choices, or a row's buttons, keeps your answer;
//! - an agent session has at most [`MAX_AGENT_PINS`] pins, and doesn't set again a pin you
//!   unpinned;
//! - there are at most [`MAX_PINS`] pins.
//!
//! Each pin is within [`MAX_PIN_BYTES`] and the list within [`MAX_PINS`], so a [`PinList`] is
//! never cut: a pin over its bounds is refused.

pub mod blocks;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::Timestamp;
use crate::error::Problem;
use crate::ids::{BridgeId, alnum, ascii_grammar};
use crate::macros::checked_string;

pub use blocks::*;

use super::bounds::json_len;
use super::ids::{PinId, SessionId, WorkstreamId};
use super::proposals::AgentKind;
use super::workstreams::WorkstreamTitle;

/// Pins on the page, every kind.
pub const MAX_PINS: usize = 32;
/// Pins one agent session has at once.
pub const MAX_AGENT_PINS: usize = 4;
/// A pin's JSON.
pub const MAX_PIN_BYTES: usize = 64 * 1024;
/// A pin's title: "On-call: checkout p95".
pub const MAX_PIN_TITLE_CHARS: usize = 80;
/// The words sent from a pin's field.
pub const MAX_INPUT_CHARS: usize = 2_000;

checked_string! {
    /// A block's or an item's id, or an agent's name for its pin: 1 to 64 of `[A-Za-z0-9._-]`,
    /// the first a letter or digit.
    pub struct BlockId;
    check = |value| {
        fn allowed(b: u8) -> bool {
            alnum(b) || matches!(b, b'.' | b'_' | b'-')
        }
        ascii_grammar(value, "id", alnum, allowed, 64)
    };
    schema = {"type": "string", "pattern": "^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$"};
}

/// Where a pin comes from. An unknown kind is kept as it came.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PinKind {
    /// Set by an agent with `pin_set`.
    Agent,
    #[serde(untagged)]
    Other(String),
}

/// Who a pin is by, its byline: "Lead", "Jira", "You".
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "by", rename_all = "snake_case")]
pub enum PinBy {
    You,
    Bridge {
        bridge: BridgeId,
    },
    /// The owner its presses answer.
    Agent {
        kind: AgentKind,
        session: SessionId,
    },
}

/// One pin.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pin {
    pub id: PinId,
    pub kind: PinKind,
    /// Agent or source text.
    pub title: String,
    pub by: PinBy,
    /// The bridge whose health its byline shows ("GitLab is rate-limited"), from `bridges`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bridge: Option<BridgeId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workstream_id: Option<WorkstreamId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workstream: Option<WorkstreamTitle>,
    /// Two of the grid's four columns.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub wide: bool,
    pub version: u32,
    /// When its owner last set it: "12 min ago". A press doesn't change it.
    pub updated_at: Timestamp,
    /// When it stops mattering, and goes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub waits_on_you: bool,
    /// Its owning agent session has ended: its controls rest and it takes no presses.
    /// Always `false` on built-in pins (Today, My MRs).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub resting: bool,
    pub blocks: Vec<Block>,
}

impl Pin {
    /// Whether it waits on you, from its blocks: what `waits_on_you` must say. A resting pin
    /// never waits on you (nobody would read the answer).
    pub fn waiting(&self) -> bool {
        !self.resting && self.blocks.iter().any(Block::waits)
    }

    /// Its bounds, at their paths; `waits_on_you` as its blocks say; `resting` only on an
    /// agent's pin.
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let mut problems = Vec::new();
        title(&mut problems, &self.title);
        blocks::check_blocks(&mut problems, &self.blocks, false);
        if self.resting && !matches!(self.by, PinBy::Agent { .. }) {
            problems.push(Problem::new("resting", "only an agent's pin can rest"));
        }
        if self.waits_on_you != self.waiting() {
            let msg = if self.resting {
                "a resting pin never waits on you"
            } else {
                "as its blocks say"
            };
            problems.push(Problem::new("waits_on_you", msg));
        }
        size(&mut problems, json_len(self));
        done(problems)
    }

    /// Records `press` on it, as `pins.press` does: a choice made, a button pressed or an item
    /// ticked, `version` raised and `waits_on_you` set again. Words from a field change
    /// nothing shown, but raise the version too. `resting` when its owner session has ended;
    /// `conflict` when it changed since the version pressed.
    pub fn press(&mut self, press: &PressPin) -> Result<(), PressError> {
        if self.resting {
            return Err(PressError::Resting);
        }
        if press.version != self.version {
            return Err(PressError::Conflict);
        }
        let invalid = |path: &str, message: &str| PressError::Invalid(Problem::new(path, message));
        let block = self
            .blocks
            .iter_mut()
            .find(|b| b.id() == Some(&press.block))
            .ok_or_else(|| invalid("block", "no such block on this pin"))?;
        match (block, &press.press) {
            (Block::Choice(choice), Press::Choose { index }) => {
                if usize::try_from(*index).map_or(true, |i| i >= choice.choices.len()) {
                    return Err(invalid("press.index", "one of its choices"));
                }
                choice.chosen = Some(*index);
            }
            (Block::Buttons(row), Press::Button { id }) => {
                if !row.buttons.iter().any(|b| b.id == *id) {
                    return Err(invalid("press.id", "one of its buttons"));
                }
                row.pressed = Some(id.clone());
            }
            (Block::Checklist(list), Press::Tick { item, done }) => {
                let item = list
                    .items
                    .iter_mut()
                    .find(|i| i.id == *item)
                    .ok_or_else(|| invalid("press.item", "one of its items"))?;
                item.done = *done;
            }
            (Block::Input { .. }, Press::Input { .. }) => {}
            _ => return Err(invalid("press.press", "not this block's kind of press")),
        }
        self.version += 1;
        self.waits_on_you = self.waiting();
        Ok(())
    }
}

/// Why a press wasn't recorded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PressError {
    /// Its owning agent session has ended: nobody would read the answer.
    Resting,
    /// The pin changed since the version pressed.
    Conflict,
    Invalid(Problem),
}

/// `pins.list`, and the `pins` topic's snapshot: every pin, in the page's order.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinList {
    pub pins: Vec<Pin>,
}

impl PinList {
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let mut problems = Vec::new();
        if self.pins.len() > MAX_PINS {
            problems.push(Problem::new("pins", format!("at most {MAX_PINS}")));
        }
        for (n, pin) in self.pins.iter().enumerate() {
            if self.pins[..n].iter().any(|p| p.id == pin.id) {
                problems.push(Problem::new(format!("pins[{n}].id"), "another pin has it"));
            }
            if let Err(found) = pin.check() {
                problems.extend(
                    found
                        .into_iter()
                        .map(|p| Problem::new(format!("pins[{n}].{}", p.path), p.message)),
                );
            }
        }
        done(problems)
    }
}

/// `pins.list`'s params.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListPins {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workstream_id: Option<WorkstreamId>,
}

/// `pins.unpin`: the pin leaves the page. It only lessens what you see; `not_found` for a pin
/// that isn't there.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnpinPin {
    pub pin: PinId,
}

/// `pins.press`: a choice, a button, a tick or a field's words, on the version of the pin you
/// saw. Answers the pin, recorded ([`Pin::press`]). `conflict` when the pin changed since;
/// `invalid_params` at `block` or `press.…` for what it doesn't have; `unavailable` when its
/// owner session has ended; `not_found` for a pin that isn't there.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PressPin {
    pub pin: PinId,
    pub version: u32,
    pub block: BlockId,
    pub press: Press,
}

/// What was pressed, tagged by `press`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "press", rename_all = "snake_case")]
pub enum Press {
    /// A choice, by index.
    Choose { index: u32 },
    /// A button, by id.
    Button { id: BlockId },
    /// An item ticked, or not.
    Tick { item: BlockId, done: bool },
    /// A field's words: 1 to [`MAX_INPUT_CHARS`], one line.
    Input {
        #[schemars(length(min = 1, max = MAX_INPUT_CHARS))]
        text: String,
    },
}

impl PressPin {
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let mut problems = Vec::new();
        if let Press::Input { text } = &self.press {
            blocks::Check {
                problems: &mut problems,
            }
            .text("press.text", text, MAX_INPUT_CHARS);
        }
        done(problems)
    }
}

/// What the owner of a pin is told of a press: the version you pressed, the block and what.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PinPressed {
    /// The agent's own name for the pin.
    pub key: BlockId,
    pub version: u32,
    pub block: BlockId,
    pub press: Press,
    pub at: Timestamp,
}

/// `pin_set`'s input, an agent's pin: set again by the same `key`, a new version each time.
/// The person's answers (`chosen`, `pressed`) and whether it waits are never the agent's.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetPin {
    /// Your name for the pin.
    pub key: BlockId,
    /// Up to 80 characters.
    #[schemars(length(min = 1, max = MAX_PIN_TITLE_CHARS))]
    pub title: String,
    /// The workstream's id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workstream: Option<WorkstreamId>,
    /// Two columns wide, for a table or a chart.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub wide: bool,
    /// When the pin stops mattering.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<Timestamp>,
    /// 1 to 12 blocks.
    #[schemars(length(min = 1, max = MAX_BLOCKS))]
    pub blocks: Vec<Block>,
}

impl SetPin {
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let mut problems = Vec::new();
        title(&mut problems, &self.title);
        blocks::check_blocks(&mut problems, &self.blocks, true);
        size(&mut problems, json_len(self));
        done(problems)
    }
}

/// A push's `data` on `pins`: `{"change": "changed", "pin": {...}}`, a pin new or changed,
/// whole; or `{"change": "removed", "id": "pin_…"}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "change", rename_all = "snake_case")]
pub enum PinsChange {
    Changed { pin: Box<Pin> },
    Removed { id: PinId },
}

fn title(problems: &mut Vec<Problem>, title: &str) {
    blocks::Check { problems }.text("title", title, MAX_PIN_TITLE_CHARS);
}

fn size(problems: &mut Vec<Problem>, bytes: usize) {
    if bytes > MAX_PIN_BYTES {
        problems.push(Problem::new(
            "blocks",
            format!("{bytes} bytes in all; at most {MAX_PIN_BYTES}"),
        ));
    }
}

fn done(problems: Vec<Problem>) -> Result<(), Vec<Problem>> {
    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems)
    }
}

#[cfg(test)]
mod tests;
