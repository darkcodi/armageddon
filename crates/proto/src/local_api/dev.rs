//! `dev.propose`: the injector that stands in for an agent until M6 (plan §4 M4).
//!
//! **Only a daemon started with `--dev` serves it.** Any other daemon answers `unknown_method`,
//! as it would for a method it doesn't have. It proposes, and never approves: what it makes is a
//! pending proposal like any agent's, which only `decide` can send.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::Problem;
use crate::ids::{BridgeId, EventId, OpaqueId, Ref};
use crate::serde_util::{is_default, or_default};
use crate::vocab::ActionKind;

use super::ids::{ProposalId, WorkstreamId};
use super::proposals::{
    Cause, Chart, ContextDiff, ContextObject, Packet, check_context, done, payload_too_large,
    too_many,
};
use super::workstreams::{MAX_LINKS, check_title};

/// `dev.propose`'s params: what an agent's `propose_action` will give, plus where it goes.
///
/// - [`DevPropose::check`] refuses what `propose_action` will: a payload over
///   [`MAX_PAYLOAD_BYTES`](super::proposals::MAX_PAYLOAD_BYTES), the packet as
///   [`Packet::check`], the context as [`Context::check`](super::proposals::Context::check), a
///   new workstream's title; each is `invalid_params` at its path. The daemon then checks the
///   payload against SPEC §15.2 or the bridge's `payload_schema`, at `payload.…`.
/// - The daemon embeds the stored events named in `context.events`, without `raw`, and fixes
///   the preconditions from the context, as each revision's are (see
///   [`proposals`](super::proposals)).
/// - `key` makes it safe to repeat: the same key gives the same proposal, `created: false`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DevPropose {
    pub key: OpaqueId,
    pub workstream: Target,
    pub bridge: BridgeId,
    pub kind: ActionKind,
    pub payload: Value,
    pub packet: Box<Packet>,
    #[serde(default, skip_serializing_if = "is_default")]
    pub context: DevContext,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<Box<Cause>>,
}

/// A proposal's [`Context`](super::proposals::Context), with its events named by id.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DevContext {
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
}

impl DevPropose {
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let mut problems = Vec::new();
        if let Target::New { title, links } = &self.workstream {
            check_title(&mut problems, "workstream.title", title);
            too_many(&mut problems, "workstream.links", links.len(), MAX_LINKS);
        }
        payload_too_large(&mut problems, "payload", &self.payload);
        if let Err(packet) = self.packet.check() {
            problems.extend(packet);
        }
        let context = &self.context;
        check_context(
            &mut problems,
            context.events.len(),
            &context.objects,
            &context.charts,
        );
        done(problems)
    }
}

/// Which workstream: one that exists, a new one, or none. `{"target": "existing", "id": "ws_…"}`,
/// `{"target": "new", "title": …, "links": […]}` or `{"target": "none"}`: tagged inside, so a
/// key it doesn't know is ignored (SPEC §1.3).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "target", rename_all = "snake_case")]
pub enum Target {
    Existing {
        id: WorkstreamId,
    },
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
    use serde_json::json;

    use super::*;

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

    /// It refuses at the paths `propose_action` will: the packet's and the context's.
    #[test]
    fn it_refuses_as_propose_action_will() {
        let mut propose: DevPropose = serde_json::from_value(json!({
            "key": "k1",
            "workstream": {"target": "new", "title": "PAY-42 Refund rounding",
                "x_unknown": 1},
            "bridge": "slack",
            "kind": "message.reply",
            "payload": {"in": "slack:msg:C0123:1734259200.000100", "text": "On it"},
            "packet": {"why_now": "Dana asked", "provenance": {"by": "dev"},
                "prepared_at": "2026-12-15T11:18:00Z"},
            "context": {"events": ["slack:msg:C0123:1734259200.000100"]}
        }))
        .unwrap();
        assert_eq!(propose.check(), Ok(()));
        propose.workstream = Target::New {
            title: " ".into(),
            links: Vec::new(),
        };
        propose.packet.why_now = "x".repeat(201);
        propose.context.events = vec![propose.context.events[0].clone(); 31];
        let problems = propose.check().unwrap_err();
        let paths: Vec<&str> = problems.iter().map(|p| p.path.as_str()).collect();
        assert_eq!(
            paths,
            ["workstream.title", "packet.why_now", "context.events"]
        );
    }
}
