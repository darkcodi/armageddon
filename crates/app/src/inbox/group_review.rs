//! A group is indivisible. Only verified outgoing fields and checked code cross into the view.
//! In particular the review owns no Proposal, draft, packet, or thread context.

use super::*;
use crate::inbox::inline;
use crate::inbox::preview;
use armageddon_proto::BridgeId;
use armageddon_proto::actions::Preconditions;
use armageddon_proto::local_api::{
    WorkstreamId,
    autonomy::Autonomy,
    bounds::gist,
    bridges::BridgeStatus,
    proposals::{Approve, ApproveWorkstream, Approver, MAX_GROUP, check_preview_fields},
};
use armageddon_proto::payloads::StandardPayload;
use serde_json::Value;
use std::collections::HashSet;

pub(super) const CHANGED: &str = "This workstream changed. Open it again to review all decisions.";
pub(in crate::inbox::list) const PUSH_ALONE: &str = "Review the push on its own first.";
const UNVERIFIED: &str = "Couldn't verify every action. Review these decisions individually.";
const UNAVAILABLE: &str = "A bridge or its account is unavailable. Check Bridges and try again.";

#[derive(Clone, PartialEq)]
pub(super) struct Registration {
    pub id: BridgeId,
    pub name: String,
    registered: armageddon_proto::time::Timestamp,
    pub hello: HelloFacts,
}

impl Registration {
    pub fn read(b: &Bridge) -> Result<Self, String> {
        if !b.enabled
            || !matches!(
                b.status,
                BridgeStatus::Ok { .. } | BridgeStatus::Degraded { .. }
            )
        {
            return Err(UNAVAILABLE.into());
        }
        let hello = b
            .hello
            .as_ref()
            .filter(|h| h.account.is_some())
            .ok_or(UNAVAILABLE)?;
        Ok(Self {
            id: b.id.clone(),
            name: b.name.clone(),
            registered: b.registered_at,
            hello: hello.clone(),
        })
    }
}

#[derive(Clone, PartialEq)]
pub(super) struct Members {
    pub socket: u64,
    pub workstream: WorkstreamId,
    pub rows: Vec<ProposalBrief>,
    pub bridges: Vec<Registration>,
    versions: Vec<u64>,
    epoch: u64,
}

impl Members {
    pub fn read(store: &Store, workstream: &WorkstreamId) -> Result<Self, String> {
        let socket = store.client().connection().ok_or(CHANGED)?;
        if !store.can(Capability::Decide)
            || !store.has_inbox_snapshot()
            || !store.has_bridges_snapshot()
        {
            return Err(CHANGED.into());
        }
        let inbox = store.inbox().ok_or(CHANGED)?;
        if inbox.more != 0 || inbox.asks_more != 0 {
            return Err(
                "Some decisions are missing from this Inbox. Review them individually.".into(),
            );
        }
        if inbox
            .asks
            .iter()
            .any(|r| r.workstream.as_ref().is_some_and(|w| &w.id == workstream))
        {
            return Err("Answer the waiting agent first.".into());
        }
        let rows: Vec<_> = inbox
            .rows
            .iter()
            .filter(|r| r.workstream.as_ref().is_some_and(|w| &w.id == workstream))
            .cloned()
            .collect();
        if !(2..=MAX_GROUP).contains(&rows.len()) {
            return Err(UNVERIFIED.into());
        }
        let mut bridges = Vec::new();
        let mut versions = Vec::new();
        let mut ids = HashSet::new();
        for row in &rows {
            let What::Action(a) = &row.what else {
                return Err("Review suggestions separately first.".into());
            };
            // The daemon's own actions are never approved in a group: a push waits for its card.
            if a.kind.local().is_some() {
                return Err(PUSH_ALONE.into());
            }
            if !row.needs_you
                || row.state != ProposalState::Pending
                || a.revision == 0
                || row.workstream != rows[0].workstream
                || !ids.insert(&row.id)
                || (inbox.summary.focus.is_some() && !through(row))
            {
                return Err(UNVERIFIED.into());
            }
            versions.push(inbox.version(&row.id));
            if !bridges.iter().any(|b: &Registration| b.id == a.bridge) {
                let b = store
                    .bridges()
                    .iter()
                    .find(|b| b.id == a.bridge)
                    .ok_or(UNAVAILABLE)?;
                bridges.push(Registration::read(b)?);
            }
        }
        Ok(Self {
            socket,
            workstream: workstream.clone(),
            rows,
            bridges,
            versions,
            epoch: inbox.epoch(),
        })
    }
}

#[derive(PartialEq)]
pub(super) struct Evidence {
    pub heading: String,
    pub identity: String,
    pub author: (String, String),
    pub text_key: Option<&'static str>,
    pub payload: Value,
    pub conditions: Preconditions,
    pub inline: Option<inline::Excerpt>,
}

#[derive(PartialEq)]
pub(super) struct Review {
    pub request: ApproveWorkstream,
    pub evidence: Vec<Evidence>,
}

impl Review {
    pub fn item(
        m: &Members,
        auth: &Autonomy,
        row: &ProposalBrief,
        p: Proposal,
    ) -> Result<(Approve, Evidence), String> {
        let What::Action(a) = &row.what else {
            return Err(UNVERIFIED.into());
        };
        if p.brief != *row {
            return Err(CHANGED.into());
        }
        let b = m
            .bridges
            .iter()
            .find(|b| b.id == a.bridge)
            .ok_or(UNAVAILABLE)?;
        let account = b.hello.account.as_ref().ok_or(UNAVAILABLE)?;
        let mut declarations = b.hello.action_kinds.iter().filter(|k| k.kind == a.kind);
        let decl = declarations.next().ok_or(UNAVAILABLE)?;
        if declarations.next().is_some()
            || auth
                .kinds
                .iter()
                .filter(|k| k.bridge == a.bridge && k.kind == a.kind)
                .count()
                != 1
        {
            return Err(UNAVAILABLE.into());
        }
        let d = p.action.as_ref().ok_or(UNVERIFIED)?;
        if d.bridge_change.is_some() {
            return Err(CHANGED.into());
        }
        if d.draft.is_some() {
            return Err(
                "One of these decisions has a saved edit. Review it separately first.".into(),
            );
        }
        let c = &d.preconditions;
        let kind = a.kind.standard().ok_or(UNVERIFIED)?;
        let parsed = StandardPayload::parse(kind, &d.payload).map_err(|_| UNVERIFIED)?;
        if gist(&d.payload) != (a.gist.clone(), a.gist_cut)
            || check_preview_fields(&a.kind, &d.payload).is_err()
            || c.names().any(|n| n.known().is_none())
            || c.unsupported(&decl.preconditions).next().is_some()
            || c.exists().is_some_and(|r| !matches!(r, Ok(true)))
            || c.change_head_sha().is_some_and(|r| r.is_err())
            || c.ticket_status().is_some_and(|r| r.is_err())
            || c.not_replied_since().is_some_and(|r| r.is_err())
            || p.payload_hash().and_then(Result::ok) != Some(d.payload_hash)
        {
            return Err(UNVERIFIED.into());
        }
        let item = Approve {
            id: row.id.clone(),
            revision: a.revision,
            payload_hash: d.payload_hash,
        };
        let heading = if broadcast(&p) {
            "Reply in thread and channel".to_owned()
        } else {
            match &parsed {
                StandardPayload::ChangeComment(c) if c.in_reply_to.is_some() => {
                    "Reply on a change".into()
                }
                StandardPayload::ChangeComment(c) if c.position.is_none() => {
                    "Comment on a change".into()
                }
                _ => decl.label.clone(),
            }
        };
        let name = account
            .name
            .as_ref()
            .map(|n| format!("@{n} · "))
            .unwrap_or_default();
        let identity = format!("{} ({}) · {name}{} · {}", b.name, b.id, account.id, a.kind);
        Ok((
            item,
            Evidence {
                inline: inline::check(&p, None)
                    .map_err(|reason| format!("{reason} Open the group again to review it."))?,
                author: preview::you(Some(&b.hello)),
                text_key: preview::text_field(&parsed),
                heading,
                identity,
                payload: d.payload.clone(),
                conditions: c.clone(),
            },
        ))
    }

    pub fn new(
        m: &Members,
        auth: Autonomy,
        verified: Vec<(Approve, Evidence)>,
    ) -> Result<Self, String> {
        let revision = auth.revision.ok_or(UNVERIFIED)?;
        if verified.len() != m.rows.len() {
            return Err(CHANGED.into());
        }
        let (items, evidence) = verified.into_iter().unzip();
        let request = ApproveWorkstream {
            workstream: m.workstream.clone(),
            revision,
            items,
        };
        request.check().map_err(|_| UNVERIFIED)?;
        Ok(Self { request, evidence })
    }
}

/// Replies can arrive in another order. Validate the entire set before applying the first row.
pub(super) fn complete(m: &Members, rows: &[ProposalBrief]) -> bool {
    let mut keys = HashSet::new();
    rows.len() == m.rows.len()
        && m.rows.iter().all(|old| {
            let Some(r) = rows.iter().find(|r| r.id == old.id) else {
                return false;
            };
            let What::Action(a) = &old.what else {
                return false;
            };
            let (ProposalState::Sending { approval, .. }
            | ProposalState::CountingDown { approval, .. }) = &r.state
            else {
                return false;
            };
            !r.needs_you
                && r.what == old.what
                && r.created_at == old.created_at
                && r.workstream == old.workstream
                && approval.by == Approver::You
                && approval.revision == a.revision
                && keys.insert(&approval.idempotency_key)
        })
}
