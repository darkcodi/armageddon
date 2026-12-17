//! A local command in Ask. Only explicit Operate calls change suggestions.
//! Neither assistant text nor a selection of model-supplied IDs is a command.

use super::{MAX_GROUP, MAX_LABEL_CHARS, Problem, ProposalId, Suggestion, Timestamp};
use crate::OpaqueId;
use crate::ids::ascii_grammar;
use crate::local_api::ids::DeferralId;
use crate::macros::checked_string;
use serde::{Deserialize, Serialize};

checked_string! {
    /// Opaque evidence for the entire pending set, Focus visibility and deadline.
    pub struct SuggestionRevision;
    check = |value| {
        fn allowed(b: u8) -> bool { b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-') }
        ascii_grammar(value, "suggestion revision", allowed, allowed, 128)
    };
    schema = {"type":"string","pattern":"^[A-Za-z0-9_-]{1,128}$"};
}

/// Read the complete set, including rows held during Focus and omitted Inbox rows.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviewDeferSuggestions {}

/// A short label from the reviewed suggestion. No goal or links. Retain this
/// exact projection on the receipt even if the proposal later changes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SuggestionItem {
    pub id: ProposalId,
    pub suggestion: Suggestion,
    pub held: bool,
}

/// The next Monday at 09:00 in the daemon's current time zone. An overflow
/// has no items. A client must never offer a subset or defer an empty set.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SuggestionPreview {
    pub revision: SuggestionRevision,
    pub until: Timestamp,
    pub items: Vec<SuggestionItem>,
    pub too_many: bool,
}

/// Operate. Send exactly the revision and absolute time shown. For a fresh
/// key the daemon rechecks both atomically before deferring all or none.
/// The same request under the same key returns its receipt with current
/// status, even after Undo. Different input under a used key conflicts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeferSuggestions {
    pub key: OpaqueId,
    pub revision: SuggestionRevision,
    pub until: Timestamp,
}

/// Operate. Restore all members to Pending only if none has changed since
/// this deferral. Return the current receipt even if Undo is no longer possible.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UndoDefer {
    pub id: DeferralId,
}

// An explicit null must not turn a targeted read into a lookup of the latest receipt.
fn present<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

/// Read by receipt id, by the original command key after a lost reply,
/// or by commit order (latest) when both selectors are absent.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetSuggestionDeferral {
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub id: Option<DeferralId>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub key: Option<OpaqueId>,
}

impl GetSuggestionDeferral {
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        if let Some(key) = &self.key {
            if self.id.is_some() {
                return Err(vec![Problem::new("key", "use either id or key")]);
            }
            if key.as_str().trim().is_empty() {
                return Err(vec![Problem::new("key", "a nonempty command key")]);
            }
        }
        Ok(())
    }
}

/// An absent receipt has no replacement. In particular an unknown id never
/// resolves to a different operation.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SuggestionDeferral {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt: Option<SuggestionReceipt>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SuggestionReceipt {
    pub id: DeferralId,
    pub at: Timestamp,
    pub until: Timestamp,
    pub items: Vec<SuggestionItem>,
    pub status: DeferralStatus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeferralStatus {
    Active,
    Undone,
    Expired,
    Changed,
}

fn check_items(items: &[SuggestionItem]) -> Result<(), &'static str> {
    if items.len() > MAX_GROUP {
        return Err("too many suggestions");
    }
    for (i, item) in items.iter().enumerate() {
        if items[..i].iter().any(|prev| prev.id == item.id) {
            return Err("duplicate suggestion");
        }
        let label = match &item.suggestion {
            Suggestion::WorkstreamStart {
                title, goal, links, ..
            } => {
                if goal.is_some() || !links.is_empty() {
                    return Err("unexpected workstream details");
                }
                title
            }
            Suggestion::RuleAdd { name, .. } => name,
            Suggestion::BridgeSetup { .. } => continue,
        };
        if label.chars().nth(MAX_LABEL_CHARS).is_some() {
            return Err("suggestion label too long");
        }
    }
    Ok(())
}

impl SuggestionPreview {
    /// Check the display data before offering a review.
    pub fn check(&self) -> Result<(), &'static str> {
        if self.too_many && !self.items.is_empty() {
            return Err("partial suggestion preview");
        }
        check_items(&self.items)
    }
}

impl SuggestionReceipt {
    /// Also compare the id on lookup or Undo, or the reviewed items and
    /// deadline on Apply, before associating this receipt with a command.
    pub fn check(&self) -> Result<(), &'static str> {
        if self.items.is_empty() || self.until <= self.at {
            return Err("invalid suggestion deferral");
        }
        check_items(&self.items)
    }
}
