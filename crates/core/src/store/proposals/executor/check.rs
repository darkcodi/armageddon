//! The check before sending (plan §3.4): what the store already knows that breaks one of the
//! revision's preconditions. Only the proposal's own bridge's events count, and only those not
//! deleted; a precondition the revision doesn't carry isn't checked.
//!
//! - `not_replied_since`: your own message (`actor.is_me`) in the target's thread after it;
//! - `ticket_status`: the ticket's latest status, stated after the basis was read, is another;
//! - `change_head_sha`: the revision encountered a different or ambiguous head;
//! - `exists`: the target is stored deleted.

use armageddon_proto::local_api::bounds::MAX_LABEL_CHARS;
use armageddon_proto::local_api::{Approver, Context, ProposalId};
use armageddon_proto::vocab::RULE;
use armageddon_proto::{ActionKind, BridgeId, FieldValue, Precondition, Ref, Timestamp};
use rusqlite::{Connection, OptionalExtension, params};

use super::super::incident::guard;
use super::{Action, Finding, checked};
use crate::basis;
use crate::store::StoreError;
use crate::store::rules;
use crate::store::time::from_ns;

/// The first precondition the store shows broken, in SPEC's order, or `None`.
pub(super) fn before_sending(
    conn: &Connection,
    a: &Action,
    now: Timestamp,
) -> Result<Option<Finding>, StoreError> {
    before_sending_in(conn, a, Some(now), true)
}

/// Read-only form of [`before_sending`] for [`Store::action_call_current_at`]: checks every
/// guard, rule, and precondition without incrementing `rules.applied`.
pub(super) fn before_sending_read_only(
    conn: &Connection,
    a: &Action,
    now: Option<Timestamp>,
) -> Result<Option<Finding>, StoreError> {
    before_sending_in(conn, a, now, false)
}

fn before_sending_in(
    conn: &Connection,
    a: &Action,
    now: Option<Timestamp>,
    record: bool,
) -> Result<Option<Finding>, StoreError> {
    let kind: String = conn
        .prepare_cached("SELECT kind FROM proposals WHERE id = ?1")?
        .query_row([a.proposal.as_str()], |row| row.get(0))?;
    let kind: ActionKind = checked("action kind", &kind)?;
    let revision = super::super::revision(conn, &a.proposal, a.revision)?;
    if kind.as_str() == "message.send"
        && !super::super::incident::guard::allowed(
            conn,
            &a.proposal,
            a.approval.by,
            now.as_ref().map(Timestamp::as_jiff),
        )?
    {
        return Ok(Some(Finding {
            precondition: "the incident"
                .try_into()
                .map_err(|_| StoreError::decode("incident", "invalid guard"))?,
            found: None,
            changed_at: None,
        }));
    }
    if kind.as_str() == "ticket.transition" && super::super::fixes::retired(conn, &a.proposal)? {
        // A local playbook guard. The two bridge preconditions and the
        // approved bytes remain unchanged.
        return Ok(Some(Finding {
            precondition: "the linked fix"
                .try_into()
                .map_err(|_| StoreError::decode("move", "invalid guard"))?,
            found: None,
            changed_at: None,
        }));
    }
    if let Some(finding) = ruled(conn, a, &kind, &revision.payload, record)? {
        return Ok(Some(finding));
    }
    let Some(target) = basis::target(&kind, &revision.payload) else {
        return Ok(None);
    };
    let pre = &revision.preconditions;
    if let Some(Ok(since)) = pre.not_replied_since()
        && let Some(found) = replied(conn, a, &target, since)?
    {
        return Ok(Some(found));
    }
    if let Some(Ok(status)) = pre.ticket_status() {
        let basis = read_at(conn, &a.proposal, a.revision, &a.bridge, &target, None)?;
        if let Some((at, now)) = latest(conn, a, &target, basis, STATUS)?
            && now != status.as_str()
        {
            return Ok(Some(finding(
                Precondition::TicketStatus,
                Some(now),
                Some(at),
            )));
        }
    }
    if let Some(Ok(_)) = pre.change_head_sha()
        && let Some((at, found)) =
            super::super::stale::head::finding(conn, &a.proposal, a.revision)?
    {
        return Ok(Some(finding(Precondition::ChangeHeadSha, found, Some(at))));
    }
    if let Some(Ok(true)) = pre.exists() {
        let deleted: Option<i64> = conn
            .prepare_cached(
                "SELECT 1 FROM events WHERE bridge_id = ?1 AND id = ?2 AND deleted = 1",
            )?
            .query_row(params![a.bridge.as_str(), target.as_str()], |row| {
                row.get(0)
            })
            .optional()?;
        if deleted.is_some() {
            return Ok(Some(finding(Precondition::Exists, None, None)));
        }
    }
    Ok(None)
}

/// Your rules, checked again before a Post: a `never` rule on its target stops it, yours too; an
/// `ask` rule stops what auto or a countdown approved. The rule counts as applied when `record`.
fn ruled(
    conn: &Connection,
    a: &Action,
    kind: &ActionKind,
    payload: &serde_json::Value,
    record: bool,
) -> Result<Option<Finding>, StoreError> {
    let never = match basis::target(kind, payload) {
        Some(target) => rules::never_to(conn, &a.bridge, target.as_str())?,
        None => None,
    };
    let rule = match never {
        Some(rule) => rule,
        None if a.approval.by != Approver::You => {
            let decided = guard::decided(conn, &a.proposal, &a.bridge, kind, payload)?;
            let Some(rule) = decided.held else {
                return Ok(None);
            };
            rule
        }
        None => return Ok(None),
    };
    if record {
        rules::applied(conn, &rule)?;
    }
    Ok(Some(Finding {
        precondition: RULE
            .try_into()
            .map_err(|_| StoreError::decode("rule", "invalid precondition"))?,
        found: Some(cut(&rule.title.name)),
        changed_at: None,
    }))
}

fn finding(which: Precondition, found: Option<String>, changed_at: Option<Timestamp>) -> Finding {
    Finding {
        precondition: which.into(),
        found: found.map(|f| cut(&f)),
        changed_at,
    }
}

/// `text` within [`MAX_LABEL_CHARS`].
pub(super) fn cut(text: &str) -> String {
    text.chars().take(MAX_LABEL_CHARS).collect()
}

/// Your own reply in the thread of `target` after `since`: the earliest.
fn replied(
    conn: &Connection,
    a: &Action,
    target: &Ref,
    since: Timestamp,
) -> Result<Option<Finding>, StoreError> {
    let subject: Option<String> = conn
        .prepare_cached("SELECT subject FROM events WHERE bridge_id = ?1 AND id = ?2")?
        .query_row(params![a.bridge.as_str(), target.as_str()], |row| {
            row.get(0)
        })
        .optional()?;
    let subject = subject.unwrap_or_else(|| target.as_str().to_owned());
    let reply: Option<(i64, Option<String>)> = conn
        .prepare_cached(
            "SELECT occurred_at, json_extract(event, '$.actor.name') FROM events
             WHERE bridge_id = ?1 AND subject = ?2 AND deleted = 0 AND occurred_at > ?3
               AND json_extract(event, '$.actor.is_me') = 1
             ORDER BY occurred_at LIMIT 1",
        )?
        .query_row(
            params![a.bridge.as_str(), subject, super::ns(since)?],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    Ok(reply.map(|(at, name)| {
        let by = name.map_or_else(|| "you".to_owned(), |n| format!("by {n}"));
        finding(
            Precondition::NotRepliedSince,
            Some(format!("a reply {by}")),
            Some(from_ns(at)),
        )
    }))
}

const STATUS: &str =
    "COALESCE(json_extract(event, '$.fields.to_status'), json_extract(event, '$.fields.status'))";

/// The latest value `field` states about `target` after `basis`, with when.
fn latest(
    conn: &Connection,
    a: &Action,
    target: &Ref,
    basis: Timestamp,
    field: &str,
) -> Result<Option<(Timestamp, String)>, StoreError> {
    let found: Option<(i64, String)> = conn
        .prepare_cached(&format!(
            "SELECT occurred_at, CAST({field} AS TEXT) FROM events
             WHERE bridge_id = ?1 AND subject = ?2 AND deleted = 0 AND occurred_at > ?3
               AND {field} IS NOT NULL
             ORDER BY occurred_at DESC, rowid DESC LIMIT 1"
        ))?
        .query_row(
            params![a.bridge.as_str(), target.as_str(), super::ns(basis)?],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    Ok(found.map(|(at, value)| (from_ns(at), value)))
}

/// When the revision's basis was read: its context's object of `target` on this bridge, else
/// the diff, else when the revision with that context was made. For
/// change_head_sha use the evidence that supplied the SHA (basis.rs).
/// A later object without a head does not refresh the diff.
pub(in crate::store::proposals) fn read_at(
    conn: &Connection,
    id: &ProposalId,
    n: u32,
    bridge: &BridgeId,
    target: &Ref,
    head: Option<&str>,
) -> Result<Timestamp, StoreError> {
    let (context, made): (String, i64) = conn
        .prepare_cached(
            "SELECT context, created_at FROM revisions
             WHERE proposal_id = ?1 AND n <= ?2 AND context IS NOT NULL
             ORDER BY n DESC LIMIT 1",
        )?
        .query_row(params![id.as_str(), n], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?;
    let context: Context =
        serde_json::from_str(&context).map_err(|e| StoreError::decode("context", e))?;
    let object = context
        .objects
        .iter()
        .find(|o| &o.bridge == bridge && o.object.r#ref.as_str() == target.as_str())
        .filter(|o| {
            head.is_none_or(|sha| {
                matches!(o.object.fields.get("head_sha"),
            Some(FieldValue::String(value)) if value.as_str()==sha)
            })
        })
        .map(|o| o.fetched_at);
    let diff = context
        .diff
        .as_ref()
        .filter(|d| &d.bridge == bridge && head.is_none_or(|sha| d.diff.head_sha.as_str() == sha))
        .map(|d| d.fetched_at);
    Ok(object.or(diff).unwrap_or_else(|| from_ns(made)))
}
