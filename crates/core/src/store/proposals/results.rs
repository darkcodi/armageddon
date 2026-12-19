//! Your own event, matched to the action it is the result of (SPEC §21.3 step 4, §12.5).
//!
//! An event is a succeeded action's **result** when all hold:
//! - its actor is you (`actor.is_me`);
//! - it is on the action's bridge: ids and refs are unique per bridge (SPEC §6.2);
//! - its id, or one of its refs, is the action's `receipt.ref`, byte for byte. Never by text.
//!
//! Every such event is a result, not the first only: the message the action posted, and your
//! later event naming it among its refs (an update of the change it commented on, say), are
//! both. An event naming two actions' receipts is a result of both.
//!
//! **Both orders.** A scan can bring the event before the outcome is known, so the match runs
//! where each arrives, inside its transaction: at ingest, for your new or updated event
//! ([`ingested`]); and where core settles an action, for any road to `succeeded` with a receipt:
//! a final answer to a Post or a Get, a pushed outcome, `unknown` replaced ([`settled`]). An
//! answer of Yes to *Did it post?* has no receipt and matches nothing. Running a match twice
//! changes nothing (`action_results`' key).
//!
//! **Never new input.** A result shows as its action's ("posted"): the workstream's timeline and
//! *Since you last looked* leave it out, it fires no watch, and triage will skip it
//! ([`is_result`]). An event that came before its outcome was matched only then, after any watch
//! it fired.
//!
//! **Answered.** An action's Activity item says who answered it first: the first event after its
//! earliest result (by `occurred_at`, then as stored) on that result's subject (its thread), on
//! its bridge, by someone else, not a bot, not deleted ([`answered`]). An item is named in
//! [`Executed::activity`] whenever a result of it is recorded (an earlier one can change who
//! answered first) and when its first answer arrives.

use armageddon_proto::local_api::ActivityId;
use armageddon_proto::local_api::activity::Answered;
use armageddon_proto::{Actor, BridgeId, Event, IdempotencyKey};
use rusqlite::{Connection, OptionalExtension, params};

use super::workstreams::Arrived;
use super::{StoreError, checked};
use crate::effects::Executed;
use crate::store::time::from_ns;

/// The succeeded actions of `?1` whose receipt is `?2`: one step of `actions_by_receipt`.
pub(super) const BY_RECEIPT: &str = "SELECT idempotency_key FROM actions
                                     WHERE bridge_id = ?1 AND receipt_ref = ?2
                                       AND state = 'succeeded'
                                     ORDER BY idempotency_key";
/// Your event of `?1` whose id is `?2`.
pub(super) const MINE_BY_ID: &str = "SELECT rowid FROM events
                                     WHERE bridge_id = ?1 AND id = ?2
                                       AND json_extract(event, '$.actor.is_me') = 1";
/// Your events of `?1` with `?2` among their refs, oldest first.
pub(super) const MINE_BY_REF: &str = "SELECT e.rowid FROM event_refs r
                                      JOIN events e ON e.rowid = r.event
                                      WHERE r.ref = ?2 AND e.bridge_id = ?1
                                        AND json_extract(e.event, '$.actor.is_me') = 1
                                      ORDER BY e.occurred_at, e.rowid";
/// The earliest result of the action `?1`: its bridge, subject and time.
pub(super) const RESULT_OF: &str = "SELECT e.bridge_id, e.subject, e.occurred_at
                                    FROM action_results r JOIN events e ON e.rowid = r.event
                                    WHERE r.idempotency_key = ?1
                                    ORDER BY e.occurred_at, e.rowid LIMIT 1";
/// The first answer after a result: on its subject `?1` and bridge `?2`, after `?3`, by someone
/// else, not a bot, not deleted. One step of `events_by_subject`.
pub(super) const FIRST_ANSWER: &str = "SELECT rowid, event, occurred_at FROM events
     WHERE subject = ?1 AND occurred_at > ?3 AND bridge_id = ?2 AND deleted = 0
       AND coalesce(json_extract(event, '$.actor.is_me'), 0) = 0
       AND coalesce(json_extract(event, '$.actor.is_bot'), 0) = 0
       AND json_extract(event, '$.actor.id') IS NOT NULL
     ORDER BY occurred_at, rowid LIMIT 1";
/// The results on subject `?1` of bridge `?2` before `?3`: what a new answer may answer.
pub(super) const RESULTS_BEFORE: &str = "SELECT DISTINCT r.idempotency_key FROM events e
                                         JOIN action_results r ON r.event = e.rowid
                                         WHERE e.subject = ?1 AND e.occurred_at < ?3
                                           AND e.bridge_id = ?2
                                         ORDER BY r.idempotency_key";
/// The Activity items of the action `?1`.
const ITEMS_OF: &str = "SELECT v.id FROM actions a
                        JOIN activity v ON v.proposal_id = a.proposal_id
                                       AND v.idempotency_key = a.idempotency_key
                        WHERE a.idempotency_key = ?1 ORDER BY v.seq";

/// Whether the event `rowid` is an action's result: never new input.
pub(in crate::store) fn is_result(conn: &Connection, rowid: i64) -> Result<bool, StoreError> {
    Ok(conn
        .prepare_cached("SELECT 1 FROM action_results WHERE event = ?1")?
        .query_row([rowid], |_| Ok(()))
        .optional()?
        .is_some())
}

/// Records `rowid` as a result of `key`, unless it is already; a new one names `key`'s items.
fn record(conn: &Connection, rowid: i64, key: &str, out: &mut Executed) -> Result<(), StoreError> {
    let added = conn
        .prepare_cached(
            "INSERT OR IGNORE INTO action_results (event, idempotency_key) VALUES (?1, ?2)",
        )?
        .execute(params![rowid, key])?;
    if added == 1 {
        items_changed(conn, key, out)?;
    }
    Ok(())
}

/// Names the Activity items of `key` among those whose current state changed.
fn items_changed(conn: &Connection, key: &str, out: &mut Executed) -> Result<(), StoreError> {
    let mut stmt = conn.prepare_cached(ITEMS_OF)?;
    let ids = stmt
        .query_map([key], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    for id in ids {
        let id: ActivityId = checked("activity id", id)?;
        if !out.activity.contains(&id) {
            out.activity.push(id);
        }
    }
    Ok(())
}

/// An event `bridge` brought, stored as `rowid`: if it is yours, it is a result of each succeeded
/// action whose receipt is its id or one of its refs; if it is someone else's, it may be the
/// first answer to a result.
pub(super) fn ingested(
    conn: &Connection,
    bridge: &BridgeId,
    rowid: i64,
    event: &Event,
    arrived: Arrived,
    out: &mut Executed,
) -> Result<(), StoreError> {
    if arrived == Arrived::Duplicate {
        return Ok(());
    }
    let actor = event.actor.as_ref();
    if actor.is_some_and(|a| a.is_me) {
        for r in std::iter::once(event.id.as_str()).chain(event.refs.iter().map(|r| r.as_str())) {
            let mut stmt = conn.prepare_cached(BY_RECEIPT)?;
            let keys = stmt
                .query_map(params![bridge.as_str(), r], |row| row.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            for key in keys {
                record(conn, rowid, &key, out)?;
            }
        }
        return Ok(());
    }
    if arrived == Arrived::New && !event.deleted && actor.is_some_and(|a| !a.is_bot) {
        answers(conn, bridge, rowid, event, out)?;
    }
    Ok(())
}

/// Someone else's new event `rowid`: each result on its subject before it that it is now the
/// first answer to has its Activity items named.
fn answers(
    conn: &Connection,
    bridge: &BridgeId,
    rowid: i64,
    event: &Event,
    out: &mut Executed,
) -> Result<(), StoreError> {
    let occurred_at = super::ns(event.occurred_at)?;
    let mut stmt = conn.prepare_cached(RESULTS_BEFORE)?;
    let keys = stmt
        .query_map(
            params![event.subject.as_str(), bridge.as_str(), occurred_at],
            |row| row.get::<_, String>(0),
        )?
        .collect::<Result<Vec<_>, _>>()?;
    for key in keys {
        if first_answer(conn, &key)?.is_some_and(|(answer, _)| answer == rowid) {
            items_changed(conn, &key, out)?;
        }
    }
    Ok(())
}

/// The action `key` of `bridge` settled `succeeded` with a receipt naming `receipt`: your event
/// with that id, and each of yours with it among its refs, become its results.
pub(super) fn settled(
    conn: &Connection,
    bridge: &BridgeId,
    key: &IdempotencyKey,
    receipt: &str,
    out: &mut Executed,
) -> Result<(), StoreError> {
    for query in [MINE_BY_ID, MINE_BY_REF] {
        let mut stmt = conn.prepare_cached(query)?;
        let rowids = stmt
            .query_map(params![bridge.as_str(), receipt], |row| {
                row.get::<_, i64>(0)
            })?
            .collect::<Result<Vec<_>, _>>()?;
        for rowid in rowids {
            record(conn, rowid, key.as_str(), out)?;
        }
    }
    Ok(())
}

/// The first answer to `key`'s earliest result, as its event's rowid and who and when; `None`
/// until it has a result and an answer.
fn first_answer(conn: &Connection, key: &str) -> Result<Option<(i64, Answered)>, StoreError> {
    let result: Option<(String, String, i64)> = conn
        .prepare_cached(RESULT_OF)?
        .query_row([key], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .optional()?;
    let Some((bridge, subject, at)) = result else {
        return Ok(None);
    };
    let answer: Option<(i64, String, i64)> = conn
        .prepare_cached(FIRST_ANSWER)?
        .query_row(params![subject, bridge, at], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .optional()?;
    let Some((rowid, event, at)) = answer else {
        return Ok(None);
    };
    let event: Event = serde_json::from_str(&event).map_err(|e| StoreError::decode("event", e))?;
    let by: Actor = event
        .actor
        .ok_or_else(|| StoreError::decode("event", "an answer with no actor"))?;
    Ok(Some((
        rowid,
        Answered {
            by,
            at: from_ns(at),
        },
    )))
}

/// Who answered the action `key` first, and when.
pub(super) fn answered(
    conn: &Connection,
    key: &IdempotencyKey,
) -> Result<Option<Answered>, StoreError> {
    Ok(first_answer(conn, key.as_str())?.map(|(_, answered)| answered))
}
