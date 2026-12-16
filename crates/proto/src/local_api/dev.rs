//! `dev.propose`: the injector that stands in for an agent until M6 (plan §4 M4).
//!
//! **Only a daemon started with `--dev` serves it.** Any other daemon answers `unknown_method`,
//! as it would for a method it doesn't have. It proposes, and never approves: what it makes is a
//! pending proposal like any agent's, which only `decide` can send.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ids::{BridgeId, EventId, OpaqueId, Ref};
use crate::serde_util::or_default;
use crate::vocab::ActionKind;

use super::ids::{ProposalId, WorkstreamId};
use super::proposals::{Cause, Chart, ContextDiff, ContextObject, Packet};

/// `dev.propose`'s params: what an agent's `propose_action` will give, plus where it goes.
///
/// - The payload is checked as `propose_action` checks it (SPEC §15.2, or the bridge's
///   `payload_schema`); the packet and context as [`Packet::check`] and
///   [`Context::check`](super::proposals::Context::check); each refusal is `invalid_params` at
///   its path.
/// - The daemon embeds the stored events named in `events`, and fixes the preconditions from the
///   context, as each revision's are (see [`proposals`](super::proposals)).
/// - `key` makes it safe to repeat: the same key gives the same proposal, `created: false`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DevPropose {
    pub key: OpaqueId,
    pub workstream: Target,
    pub bridge: BridgeId,
    pub kind: ActionKind,
    pub payload: Value,
    pub packet: Box<Packet>,
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub events: Vec<EventId>,
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub objects: Vec<ContextObject>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<Box<ContextDiff>>,
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub charts: Vec<Chart>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<Box<Cause>>,
}

/// Which workstream: one that exists, a new one, or none. `{"existing": "ws_…"}`,
/// `{"new": {"title": …, "links": […]}}` or `"none"`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    Existing(WorkstreamId),
    New {
        title: String,
        #[serde(
            default,
            deserialize_with = "or_default",
            skip_serializing_if = "Vec::is_empty"
        )]
        links: Vec<Ref>,
    },
    None,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Proposed {
    pub proposal: ProposalId,
    /// `false` when `key` was seen before: the proposal is the one made then.
    pub created: bool,
}

#[cfg(test)]
mod tests {
    /// The module's doc names `--dev`, so the refusal is part of the contract both sides read.
    #[test]
    fn its_doc_says_only_a_dev_daemon_serves_it() {
        let doc: String = include_str!("dev.rs")
            .lines()
            .filter_map(|line| line.strip_prefix("//!"))
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            doc.contains("**Only a daemon started with `--dev` serves it.**"),
            "{doc}"
        );
        assert!(doc.contains("answers `unknown_method`"), "{doc}");
    }
}
