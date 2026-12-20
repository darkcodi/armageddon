//! Stale: its target changed after drafting (plan §3.4's card states).
//!
//! A proposal rests on its **target event**: the event on its own bridge whose id is the ref its
//! current revision acts on (`proposals.target`, [`crate::basis::target`]): the message replied
//! or reacted to, the ticket, the change. Only its own bridge says what its target is (SPEC
//! §6.2). A new message in the thread is not a change to it; an edit or a delete is.
//!
//! An MR head can also advance under a different event ID, or on
//! a duplicate. See [`head`] for the subject and sender check.
//!
//! Each proposal revision remembers the target event revision it saw. Its history entry in
//! `event_revisions` appears on the very first replacement, including a tombstone. That entry's
//! `replaced_at` is the time to show, even if the clock stood still or went backwards.
//!
//! **Where it applies:**
//! - at ingest, as the change arrives: a `pending` card becomes stale; one `counting_down` has
//!   its countdown withdrawn first ([`ingested`]);
//! - when a card comes back, by its deferral's time or watch, or by *Restore* or *Show anyway*:
//!   an attempted revision keeps its outcome. Otherwise a changed target makes it stale
//!   ([`back`]).
//!
//! Approving and `edit_and_approve` refuse a stale card (`APPROVABLE`); `proposals.recheck`
//! redrafts only eligible replies (M6). Staling writes no Activity item.

pub(super) mod head;
mod upgrade;
pub(in crate::store) use upgrade::upgrade_targets;

use std::collections::BTreeSet;

use armageddon_proto::local_api::{ProposalId, ProposalState, StateName};
use armageddon_proto::{BridgeId, Event, Ref, System, Timestamp};
use rusqlite::{Connection, OptionalExtension, params};

use super::workstreams::{Arrived, touch};
use super::{Kind, Row, StoreError, checked, countdown, load, set_state};
use crate::effects::Executed;
use crate::store::time::from_ns;

/// The cards of `?1` resting on `?2` that a change stales at once: one step of
/// `proposals_by_target`.
pub(super) const RESTING_ON: &str = "SELECT id FROM proposals
                                     WHERE bridge_id = ?1 AND target = ?2
                                       AND state_name IN ('pending', 'counting_down')
                                     ORDER BY seq";
/// When `?1`'s target first changed after its current revision was made, and what it is.
pub(super) const CHANGED: &str = "SELECT t.target, v.replaced_at FROM proposals p
    JOIN proposal_targets t ON t.proposal_id = p.id AND t.n = p.revision
    JOIN events e ON e.bridge_id = p.bridge_id AND e.id = t.target
    JOIN event_revisions v ON v.event = e.rowid AND v.revision = t.event_revision
    WHERE p.id = ?1";

/// The stale state of `row`, if its target changed after its current revision was made.
pub(super) fn changed(conn: &Connection, row: &Row) -> Result<Option<ProposalState>, StoreError> {
    if let Some(state) = head::stale(conn, row)? {
        return Ok(Some(state));
    }
    target_changed(conn, row)
}

fn target_changed(conn: &Connection, row: &Row) -> Result<Option<ProposalState>, StoreError> {
    if !matches!(row.what, Kind::Action { .. }) {
        return Ok(None);
    }
    let first: Option<(String, i64)> = conn
        .prepare_cached(CHANGED)?
        .query_row([row.id.as_str()], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    let Some((target, since)) = first else {
        return Ok(None);
    };
    let changed: Ref = checked("target", target)?;
    Ok(Some(ProposalState::Stale {
        since: from_ns(since),
        changed,
    }))
}

/// The state a card comes back to and whether the action belongs to a removed bridge.
/// A change to the target never erases evidence of what happened on this revision.
pub(super) fn back(
    conn: &Connection,
    row: &Row,
    now: jiff::Timestamp,
) -> Result<(ProposalState, bool), StoreError> {
    if let Kind::Action { revision, .. } = &row.what
        && let Some((state, orphaned)) = super::executor::last_card(conn, &row.id, *revision)?
    {
        return Ok((state, row.orphaned || orphaned));
    }
    Ok((
        playbook_change(conn, row, now)?
            .or(changed(conn, row)?)
            .unwrap_or(ProposalState::Pending),
        row.orphaned,
    ))
}

/// An event `bridge` brought, stored as `rowid`:
/// - Armageddon's own action receipt (`action_results`) never stales proposals;
/// - a new revision or tombstone of a card's target stales pending/counting-down cards resting on it;
/// - any non-duplicate event matching a ref in `proposal_dependent_refs` (by `event.id`,
///   `event.subject`, or any ref in `event.refs`) immediately stales pending/counting-down cards.
pub(super) fn ingested(
    conn: &Connection,
    bridge: &BridgeId,
    rowid: i64,
    event: &Event,
    arrived: Arrived,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    if super::results::is_result(conn, rowid)? {
        return Ok(());
    }
    head::ingested(conn, bridge, event, now, out)?;
    super::push::ingested(conn, bridge, event, now, out)?;
    if arrived == Arrived::Updated {
        let mut stmt = conn.prepare_cached(RESTING_ON)?;
        let ids = stmt
            .query_map(params![bridge.as_str(), event.id.as_str()], |row| {
                row.get::<_, String>(0)
            })?
            .collect::<Result<Vec<_>, _>>()?;
        for id in ids {
            let id: ProposalId = checked("proposal id", id)?;
            let Some(row) = load(conn, &id)? else {
                continue;
            };
            let Some(stale) = target_changed(conn, &row)? else {
                continue;
            };
            mark(conn, &row, &stale, now, out)?;
        }
    }
    if arrived == Arrived::Duplicate {
        return Ok(());
    }

    let mut seen_refs = BTreeSet::new();
    let mut candidate_refs = Vec::new();
    for raw in std::iter::once(event.id.as_str())
        .chain(std::iter::once(event.subject.as_str()))
        .chain(event.refs.iter().map(|r| r.as_str()))
    {
        if seen_refs.insert(raw) {
            candidate_refs.push(raw);
        }
    }
    let refs_json = serde_json::to_string(&candidate_refs)
        .map_err(|e| StoreError::decode("dependent refs", e))?;
    let mut stmt = conn.prepare_cached(
        "SELECT d.proposal_id, d.ref, p.bridge_id, p.target
         FROM proposal_dependent_refs d
         JOIN proposals p ON p.id = d.proposal_id
         WHERE d.ref IN (SELECT value FROM json_each(?1))
           AND p.state_name IN ('pending', 'counting_down')
         ORDER BY p.seq ASC, d.ref ASC",
    )?;
    let hits: Vec<(String, String, Option<String>, Option<String>)> = stmt
        .query_map([&refs_json], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut staled = BTreeSet::new();
    for (raw_id, matched_ref, p_bridge, p_target) in hits {
        if !staled.insert(raw_id.clone()) {
            continue;
        }
        // A proposal's own same-bridge target ref belongs to its own bridge (SPEC §6.2) unless
        // the proposal explicitly carries a cross-bridge precondition on `bridge`.
        if p_target.as_deref() == Some(matched_ref.as_str()) {
            if p_bridge.as_deref() != Some(bridge.as_str())
                && !conn
                    .prepare_cached(
                        "SELECT 1 FROM proposal_preconditions pp
                         JOIN proposals p ON p.id = pp.proposal_id AND p.revision = pp.revision
                         WHERE pp.proposal_id = ?1 AND pp.bridge_id = ?2
                         LIMIT 1",
                    )?
                    .exists(params![&raw_id, bridge.as_str()])?
            {
                continue;
            }
            if p_bridge.as_deref() == Some(bridge.as_str()) {
                // First observation of an absent target event is not a replacement.
                if arrived == Arrived::New && event.id.as_str() == matched_ref {
                    continue;
                }
                // For a proposal's own same-bridge target, edits/deletes of the target itself
                // (`event.id == target`) are handled above by `RESTING_ON`, and `change_head_sha`
                // updates are handled by `head::ingested`. Another event merely sharing
                // `subject == target` or naming `target` in `refs` only stales the proposal when
                // an open precondition explicitly binds that ref in its value.
                if event.id.as_str() != matched_ref {
                    let bound_in_precondition: bool = conn
                        .prepare_cached(
                            "SELECT 1 FROM proposal_preconditions pp
                             JOIN proposals p ON p.id = pp.proposal_id AND p.revision = pp.revision
                             WHERE pp.proposal_id = ?1 AND instr(pp.value, ?2) > 0
                             LIMIT 1",
                        )?
                        .exists(params![&raw_id, &matched_ref])?;
                    if !bound_in_precondition {
                        continue;
                    }
                }
            }
        }
        let id: ProposalId = checked("proposal id", raw_id)?;
        let Some(row) = load(conn, &id)? else {
            continue;
        };
        if !matches!(
            row.state.name(),
            StateName::Pending | StateName::CountingDown
        ) {
            continue;
        }
        let stale = ProposalState::Stale {
            since: Timestamp::from(now),
            changed: checked("dependent ref", matched_ref)?,
        };
        mark(conn, &row, &stale, now, out)?;
    }
    Ok(())
}

/// SPEC §7.5: when a bridge's new `Hello` stops declaring an action kind, mark every `pending`
/// and `counting_down` proposal of that `(bridge, kind)` stale.
pub(in crate::store) fn action_kinds_removed(
    conn: &Connection,
    bridge: &BridgeId,
    system: &System,
    declared_kinds: &BTreeSet<&str>,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, kind, target FROM proposals
         WHERE bridge_id = ?1 AND kind IS NOT NULL
           AND state_name IN ('pending', 'counting_down')
         ORDER BY seq ASC",
    )?;
    let candidates: Vec<(String, String, Option<String>)> = stmt
        .query_map([bridge.as_str()], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    for (raw_id, kind, target) in candidates {
        if declared_kinds.contains(kind.as_str()) {
            continue;
        }
        let id: ProposalId = checked("proposal id", raw_id)?;
        let Some(row) = load(conn, &id)? else {
            continue;
        };
        let changed = target
            .and_then(|t| Ref::try_from(t.as_str()).ok())
            .or_else(|| {
                conn.prepare_cached(
                    "SELECT ref FROM proposal_dependent_refs
                     WHERE proposal_id = ?1 ORDER BY ref ASC LIMIT 1",
                )
                .ok()?
                .query_row([id.as_str()], |r| r.get::<_, String>(0))
                .optional()
                .ok()
                .flatten()
                .and_then(|r| Ref::try_from(r.as_str()).ok())
            })
            .unwrap_or(checked(
                "action kind ref",
                format!("{system}:action:{kind}"),
            )?);
        let stale = ProposalState::Stale {
            since: Timestamp::from(now),
            changed,
        };
        mark(conn, &row, &stale, now, out)?;
    }
    Ok(())
}

pub(super) fn mark(
    conn: &Connection,
    row: &Row,
    stale: &ProposalState,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    let id = &row.id;
    match &row.state {
        ProposalState::CountingDown { approval, .. } => {
            countdown::withdraw(conn, id, &approval.idempotency_key, stale, now, out)?
        }
        _ => set_state(conn, id, stale, now)?,
    }
    if let Some(workstream) = &row.workstream {
        touch(conn, workstream, now)?;
        out.touched(workstream);
    }
    out.stale.push(id.clone());
    Ok(())
}

fn playbook_change(
    conn: &Connection,
    row: &Row,
    now: jiff::Timestamp,
) -> Result<Option<ProposalState>, StoreError> {
    super::push::stale(conn, row, now)
}

/// Check the durable decision even if the receipt is in a later batch.
/// An outstanding attempt keeps its outcome. A deferred card checks
/// the same decision on return.
pub(super) fn mark_playbook(
    conn: &Connection,
    row: &Row,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<bool, StoreError> {
    let Some(state) = playbook_change(conn, row, now)? else {
        return Ok(false);
    };
    mark(conn, row, &state, now, out)?;
    Ok(true)
}
