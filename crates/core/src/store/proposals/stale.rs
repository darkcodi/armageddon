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

use armageddon_proto::local_api::{ProposalId, ProposalState};
use armageddon_proto::{BridgeId, Event, Ref};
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

/// An event `bridge` brought, stored as `rowid`: a new revision of it, or its tombstone, stales
/// every pending or counting-down card resting on it.
pub(super) fn ingested(
    conn: &Connection,
    bridge: &BridgeId,
    event: &Event,
    arrived: Arrived,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    head::ingested(conn, bridge, event, now, out)?;
    super::push::ingested(conn, bridge, event, now, out)?;
    if arrived != Arrived::Updated {
        return Ok(());
    }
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
