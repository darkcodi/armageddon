//! The Inbox's card: a proposal as DESIGN draws it (§Behaviour; frames `inbox*`,
//! `sheet-previews`, `sheet-card-states`), from the local API's objects.

pub mod card;
pub mod chart;
pub mod details;
pub mod flow;
#[cfg(test)]
pub(crate) mod group_fixtures;
mod inline;
pub mod list;
pub mod look;
pub mod markdown;
pub mod preview;
pub mod push;
pub mod reactions;
pub mod replay;
pub mod state_line;
pub mod title;
pub mod triage_audit;
pub mod words;

#[cfg(test)]
use crate::api::fake::FakeDaemon;
