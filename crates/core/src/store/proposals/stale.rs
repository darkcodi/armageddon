//! Stale: its target changed after drafting (plan §3.4's card states).
//!
//! A proposal rests on its **target event**: the event on its own bridge whose id is the ref its
//! current revision acts on (`proposals.target`, [`crate::basis::target`]): the message replied
//! or reacted to, the ticket, the change. Only its own bridge says what its target is (SPEC
//! §6.2). A new message in the thread is not a change to it; an edit or a delete is.
//!
//! **Changed after the current revision was made**: the store keeps each replaced revision of an
//! event in `event_revisions`, with `replaced_at`, when it learned of the next, a tombstone
//! included. The target changed when one was replaced after the current revision's `created_at`;
//! `since` is the first such time and `changed` the target ([`changed`]). A revision made after
//! that, a redraft, rests on what it saw.
//!
//! **Where it applies:**
//! - at ingest, as the change arrives: a `pending` card becomes stale; one `counting_down` has
//!   its countdown withdrawn first ([`ingested`]);
//! - when a card comes back, by its deferral's time or watch, or by *Restore* or *Show anyway*:
//!   an attempted revision keeps its outcome. Otherwise a changed target makes it stale
//!   ([`back`]).
//!
//! Approving and `edit_and_approve` refuse a stale card (`APPROVABLE`); `proposals.recheck`
//! redrafts it (M6). No Activity item: nothing was decided.

use armageddon_proto::local_api::{ProposalId, ProposalState};
use armageddon_proto::{BridgeId, Event, Ref};
use rusqlite::{Connection, params};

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
pub(super) const CHANGED: &str = "SELECT p.target, min(v.replaced_at) FROM proposals p
                                  JOIN revisions r ON r.proposal_id = p.id AND r.n = p.revision
                                  JOIN events e ON e.bridge_id = p.bridge_id AND e.id = p.target
                                  JOIN event_revisions v ON v.event = e.rowid
                                  WHERE p.id = ?1 AND v.replaced_at > r.created_at";

/// The stale state of `row`, if its target changed after its current revision was made.
pub(super) fn changed(conn: &Connection, row: &Row) -> Result<Option<ProposalState>, StoreError> {
    if !matches!(row.what, Kind::Action { .. }) {
        return Ok(None);
    }
    let (target, since): (Option<String>, Option<i64>) = conn
        .prepare_cached(CHANGED)?
        .query_row([row.id.as_str()], |r| Ok((r.get(0)?, r.get(1)?)))?;
    let (Some(target), Some(since)) = (target, since) else {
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
pub(super) fn back(conn: &Connection, row: &Row) -> Result<(ProposalState, bool), StoreError> {
    if let Kind::Action { revision, .. } = &row.what
        && let Some((state, orphaned)) = super::executor::last_card(conn, &row.id, *revision)?
    {
        return Ok((state, row.orphaned || orphaned));
    }
    Ok((
        changed(conn, row)?.unwrap_or(ProposalState::Pending),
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
        let Some(stale) = changed(conn, &row)? else {
            continue;
        };
        match &row.state {
            ProposalState::CountingDown { approval, .. } => {
                countdown::withdraw(conn, &id, &approval.idempotency_key, &stale, now, out)?
            }
            _ => set_state(conn, &id, &stale, now)?,
        }
        if let Some(workstream) = &row.workstream {
            touch(conn, workstream, now)?;
            out.touched(workstream);
        }
        out.stale.push(id);
    }
    Ok(())
}
