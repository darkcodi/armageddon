//! Triage's records and the intake's cursor.
//!
//! The intake reads stored events after its cursor, the change seq of the last event it read
//! (V14): each insert and each new revision (an edit, a deletion) takes the next, so an edit
//! after the intake passed an event is read again, once, with its latest content. Its first
//! start begins at the newest, so the past isn't triaged. Each batch's record is
//! written in the same transaction that moves the cursor past everything the batch read
//! (those the rules dropped too), so after a restart each event is triaged once: never twice,
//! never none. Records are kept [`TRIAGE_KEPT_NS`] for replay.

use armageddon_proto::Timestamp;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};

use super::commitments::{self, WorkQueued};
use super::review::ReviewId;
use super::{AgentsError, conflict, invalid, ns, review};
use armageddon_proto::local_api::workstreams::WorkstreamTitle;

use crate::store::events::{EVENT_COLUMNS, last_change, read_event};
use crate::store::time::from_ns;
use crate::store::{Store, StoreError, StoredEvent};

/// How long a triage record is kept: 30 days.
pub const TRIAGE_KEPT_NS: i64 = 30 * 24 * 60 * 60 * 1_000_000_000;
/// The most events a batch of the intake holds, and their bytes (always at least one).
pub const MAX_INTAKE_BATCH: u32 = 500;
pub const MAX_INTAKE_BYTES: usize = 8 * 1024 * 1024;
/// A record, in bytes.
const MAX_RECORD_BYTES: usize = 8 * 1024 * 1024;
/// The records one wake drops.
const DROP_BATCH: i64 = 500;

/// A batch's triage, with how far it read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TriageWrite {
    pub at: Timestamp,
    /// The seq of the last event the batch read: the cursor moves here.
    pub through: i64,
    /// The seqs of the events that went to the model, after the cursor and up to `through`;
    /// empty when the rules settled them all.
    pub events: Vec<i64>,
    /// The record, as JSON core keeps and never reads.
    pub record: String,
}

/// A record as kept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredTriage {
    pub at: Timestamp,
    /// The cursor before it, and after it.
    pub after: i64,
    pub through: i64,
    pub events: Vec<i64>,
    pub record: String,
}

pub(super) const AFTER: &str = "SELECT {EVENT_COLUMNS}, e.change_seq,
       length(CAST(e.event AS BLOB)), e.rowid, e.occurred_at, e.scope, e.subject
     FROM events e WHERE e.change_seq > ?1 ORDER BY e.change_seq LIMIT ?2";

/// Whether you replied in the subject after an event: one of yours, not deleted, later.
pub(super) const ANSWERED: &str = "SELECT 1 FROM events
     WHERE subject = ?1 AND bridge_id = ?2 AND occurred_at > ?3 AND deleted = 0
       AND json_extract(event, '$.actor.is_me') = 1
     LIMIT 1";

/// Since when an event's source is watched: its bridge's last turn-on, and when its scope was
/// first declared, if its bridge declares it now.
pub(super) const WATCHED_FROM: &str = "SELECT b.watched_since, s.declared_at FROM bridges b
       LEFT JOIN scopes s ON s.bridge_id = b.bridge_id AND s.scope = ?2
     WHERE b.bridge_id = ?1";

/// The workstream an event is linked to: one not done or archived first, then the one updated
/// last, then the newest link.
pub(super) const LINKED: &str = "SELECT w.id, w.title FROM workstream_events l
       JOIN workstreams w ON w.id = l.workstream_id
     WHERE l.event = ?1
     ORDER BY w.state IN ('done', 'archived'), w.updated_at DESC, l.arrived_at DESC,
       w.id DESC
     LIMIT 1";

/// An event the intake reads, with what triage needs to know of it.
#[derive(Clone, Debug, PartialEq)]
pub struct IntakeEvent {
    /// Its change seq: where the cursor moves past it.
    pub seq: i64,
    pub event: StoredEvent,
    /// The workstream it is linked to ([`LINKED`]'s choice when there are several).
    pub workstream: Option<WorkstreamTitle>,
    /// You replied in its subject after it (SPEC §10.1).
    pub answered: bool,
    /// It occurred before its source was watched: before its scope was declared or the person
    /// last turned its bridge on, whichever is later (the turn-on alone with no scope, or one
    /// no longer declared). History is never triaged: what came while a bridge was off is
    /// history, but a late event from while the daemon was down (no turn-off) is not.
    pub history: bool,
}

pub(super) const OLD: &str = "SELECT seq FROM triage_records WHERE at <= ?1 ORDER BY at LIMIT ?2";

pub(super) const BY_TIME: &str = "SELECT at, after, through, events, record FROM triage_records
     WHERE at >= ?1 AND at < ?2 ORDER BY at, seq LIMIT ?3";

fn cursor(conn: &Connection) -> Result<Option<i64>, StoreError> {
    Ok(conn
        .prepare_cached("SELECT cursor FROM agent_intake WHERE only = 1")?
        .query_row([], |row| row.get(0))
        .optional()?)
}

/// Drops records older than [`TRIAGE_KEPT_NS`] at `now`, [`DROP_BATCH`] at a time: the next
/// wake comes at once while more are due.
pub(crate) fn due(tx: &Transaction<'_>, now: jiff::Timestamp) -> Result<(), StoreError> {
    let before = crate::store::now_ns(now)?.saturating_sub(TRIAGE_KEPT_NS);
    let old: Vec<i64> = tx
        .prepare_cached(OLD)?
        .query_map(params![before, DROP_BATCH], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    for seq in old {
        tx.prepare_cached("DELETE FROM triage_records WHERE seq = ?1")?
            .execute([seq])?;
    }
    Ok(())
}

/// When the oldest record comes due.
pub(crate) fn next(conn: &Connection) -> Result<Option<i64>, StoreError> {
    let oldest: Option<i64> =
        conn.query_row("SELECT min(at) FROM triage_records", [], |row| row.get(0))?;
    Ok(oldest.map(|at| at.saturating_add(TRIAGE_KEPT_NS)))
}

/// The events after `cursor`, by change seq: at most `limit` (within [`MAX_INTAKE_BATCH`]) and
/// `bytes` of their JSON, and always the first; each with its facts.
pub(super) fn after(
    conn: &Connection,
    cursor: i64,
    limit: u32,
    most: usize,
) -> Result<Vec<IntakeEvent>, StoreError> {
    let limit = limit.clamp(1, MAX_INTAKE_BATCH);
    let mut stmt = conn.prepare_cached(&AFTER.replace("{EVENT_COLUMNS}", EVENT_COLUMNS))?;
    let mut rows = stmt.query(params![cursor, limit])?;
    let mut out = Vec::new();
    let mut bytes = 0usize;
    while let Some(row) = rows.next()? {
        let size = usize::try_from(row.get::<_, i64>(9)?).unwrap_or(usize::MAX);
        if !out.is_empty() && bytes.saturating_add(size) > most {
            break;
        }
        bytes = bytes.saturating_add(size);
        out.push(intake(conn, row)?);
    }
    Ok(out)
}

fn intake(conn: &Connection, row: &rusqlite::Row<'_>) -> Result<IntakeEvent, StoreError> {
    let event = read_event(row)?;
    let rowid: i64 = row.get(10)?;
    let occurred_at: i64 = row.get(11)?;
    let scope: Option<String> = row.get(12)?;
    let subject: String = row.get(13)?;
    let bridge = event.bridge.as_str();
    let answered = conn
        .prepare_cached(ANSWERED)?
        .exists(params![subject, bridge, occurred_at])?;
    let since: Option<i64> = conn
        .prepare_cached(WATCHED_FROM)?
        .query_row(params![bridge, scope], |r| {
            let turned_on: i64 = r.get(0)?;
            let declared: Option<i64> = r.get(1)?;
            Ok(declared.map_or(turned_on, |at| at.max(turned_on)))
        })
        .optional()?;
    let workstream = conn
        .prepare_cached(LINKED)?
        .query_row([rowid], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })
        .optional()?
        .map(|(id, title)| {
            Ok::<_, StoreError>(WorkstreamTitle {
                id: id
                    .parse()
                    .map_err(|e| StoreError::decode("a workstream's id", e))?,
                title,
            })
        })
        .transpose()?;
    Ok(IntakeEvent {
        seq: row.get(8)?,
        event,
        workstream,
        answered,
        history: since.is_some_and(|since| occurred_at < since),
    })
}

// Stream the committed range one row at a time. The host can combine
// several byte-limited pages. A gap in change_seq may just be an edit.
pub(super) const RANGE: &str =
    "SELECT {EVENT_COLUMNS},e.change_seq, NULL,e.rowid,e.occurred_at,e.scope,e.subject
 FROM events e WHERE e.change_seq>?1 AND e.change_seq<=?2 ORDER BY e.change_seq LIMIT ?3";

struct IntakeFlags {
    include_work: bool,
    fixes: bool,
    coders: bool,
}

fn select_work(
    tx: &Transaction<'_>,
    after: i64,
    write: &TriageWrite,
    select_incident: Option<&dyn Fn(&IntakeEvent) -> bool>,
    select: &dyn Fn(&IntakeEvent) -> bool,
    flags: IntakeFlags,
) -> Result<WorkQueued, AgentsError> {
    let mut stmt = tx.prepare_cached(&RANGE.replace("{EVENT_COLUMNS}", EVENT_COLUMNS))?;
    let mut rows = stmt.query(params![after, write.through, MAX_INTAKE_BATCH + 1])?;
    let mut picks = WorkQueued::default();
    let mut n = 0;
    while let Some(row) = rows.next()? {
        n += 1;
        if n > MAX_INTAKE_BATCH {
            return Err(invalid("through", "too many events in the triage range"));
        }
        let e = intake(tx, row)?;
        if select(&e)
            && let Some(id) = review::select(tx, &e)?
        {
            picks.reviews.push(id);
        }
        if flags.include_work {
            if let Some(choose) = select_incident
                && choose(&e)
            {
                picks.incidents |= super::incident::select(tx, &e, write.at, &mut picks.executed)?;
            }
            picks.commitments |= commitments::select(tx, e.seq)?;
            if flags.fixes {
                picks.fixes |= crate::store::fixes::intake::select(tx, e.seq)?;
            }
            if flags.coders {
                picks.coders |= super::coder::intake::select(tx, e.seq)?;
            }
        }
    }
    Ok(picks)
}

impl Store {
    /// The intake's cursor: the seq of the last event it read. `None` until its first start.
    pub fn intake_cursor(&self) -> Result<Option<i64>, StoreError> {
        cursor(&self.conn)
    }

    /// The intake's start: its cursor, set first to the newest change seq (0 with none), so a
    /// first start triages nothing of the past.
    pub fn begin_intake(&mut self) -> Result<i64, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(at) = cursor(&tx)? {
            return Ok(at);
        }
        let newest = last_change(&tx)?;
        tx.prepare_cached("INSERT INTO agent_intake (only, cursor) VALUES (1, ?1)")?
            .execute([newest])?;
        tx.commit()?;
        Ok(newest)
    }

    /// Records a batch's triage and moves the cursor to `through`, together. Refused with no
    /// cursor, with `through` at or below it or past the newest event (which would skip
    /// events yet to come), or with an event outside what the batch read (at or below the
    /// cursor, or above `through`).
    pub fn record_triage(&mut self, w: &TriageWrite) -> Result<(), AgentsError> {
        self.commit_triage(w, None, false, None).map(|_| ())
    }

    /// Select only by the deterministic triage rule. The callback receives
    /// the store's current events in this commit, never a model verdict.
    pub fn record_triage_with_reviews(
        &mut self,
        w: &TriageWrite,
        select: impl Fn(&IntakeEvent) -> bool,
    ) -> Result<Vec<ReviewId>, AgentsError> {
        self.commit_triage(w, Some(&select), false, None)
            .map(|p| p.reviews)
    }

    /// Select from the full committed range, including own messages
    /// dropped by triage. A passing pipeline also needs this store's
    /// [fix worker](Self::enable_fix_intake). The callback chooses reviews only.
    pub fn record_triage_with_work(
        &mut self,
        w: &TriageWrite,
        select_review: impl Fn(&IntakeEvent) -> bool,
    ) -> Result<WorkQueued, AgentsError> {
        self.commit_triage(w, Some(&select_review), true, None)
    }

    /// Both callbacks implement deterministic rules on actual committed rows.
    /// A model verdict cannot substitute for the stamp taken at ingest.
    pub fn record_triage_with_incidents(
        &mut self,
        w: &TriageWrite,
        select_review: impl Fn(&IntakeEvent) -> bool,
        select_incident: impl Fn(&IntakeEvent) -> bool,
    ) -> Result<WorkQueued, AgentsError> {
        let select = self
            .incident_intake_enabled
            .then_some(&select_incident as &dyn Fn(&IntakeEvent) -> bool);
        self.commit_triage(w, Some(&select_review), true, select)
    }

    fn commit_triage(
        &mut self,
        w: &TriageWrite,
        select: Option<&dyn Fn(&IntakeEvent) -> bool>,
        include_work: bool,
        select_incident: Option<&dyn Fn(&IntakeEvent) -> bool>,
    ) -> Result<WorkQueued, AgentsError> {
        if w.record.len() > MAX_RECORD_BYTES {
            return Err(invalid(
                "record",
                format!("at most {MAX_RECORD_BYTES} bytes"),
            ));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(after) = cursor(&tx)? else {
            return Err(conflict("the intake hasn't begun"));
        };
        if w.through <= after {
            return Err(conflict(format!(
                "the intake read through {after} already; {} would go back",
                w.through
            )));
        }
        let newest = last_change(&tx)?;
        if w.through > newest {
            return Err(invalid(
                "through",
                format!("{} is past the newest event, {newest}", w.through),
            ));
        }
        if select.is_some() && w.events.len() > MAX_INTAKE_BATCH as usize {
            return Err(invalid("events", "too many model events"));
        }
        if let Some(e) = w.events.iter().find(|e| **e <= after || **e > w.through) {
            return Err(invalid(
                "events",
                format!("{e} is not after {after} and up to {}", w.through),
            ));
        }
        let picks = if let Some(select) = select {
            select_work(
                &tx,
                after,
                w,
                select_incident,
                select,
                IntakeFlags {
                    include_work,
                    fixes: self.fix_intake_enabled,
                    coders: self.coder_intake_enabled,
                },
            )?
        } else {
            WorkQueued::default()
        };
        let events = serde_json::to_string(&w.events)
            .map_err(|e| StoreError::decode("a record's events", e))?;
        tx.prepare_cached(
            "INSERT INTO triage_records (at, after, through, events, record)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        )?
        .execute(params![ns(w.at)?, after, w.through, events, w.record])?;
        tx.prepare_cached("UPDATE agent_intake SET cursor = ?1 WHERE only = 1")?
            .execute([w.through])?;
        tx.commit()?;
        Ok(picks)
    }

    /// The stored events after `cursor`, by change seq: at most `limit` (within
    /// [`MAX_INTAKE_BATCH`]) and [`MAX_INTAKE_BYTES`], and always the first; each with whether
    /// it is history, whether you answered it, and its workstream.
    pub fn events_after(&self, cursor: i64, limit: u32) -> Result<Vec<IntakeEvent>, StoreError> {
        after(&self.conn, cursor, limit, MAX_INTAKE_BYTES)
    }

    /// Triage's records from `from` until `to`, oldest first, at most `limit`: for replay.
    pub fn triage_records(
        &self,
        from: Timestamp,
        to: Timestamp,
        limit: u32,
    ) -> Result<Vec<StoredTriage>, StoreError> {
        let mut stmt = self.conn.prepare_cached(BY_TIME)?;
        let rows = stmt.query_map(params![ns(from)?, ns(to)?, limit], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
            ))
        })?;
        rows.map(|r| {
            let (at, after, through, events, record) = r?;
            Ok(StoredTriage {
                at: from_ns(at),
                after,
                through,
                events: serde_json::from_str(&events)
                    .map_err(|e| StoreError::decode("a record's events", e))?,
                record,
            })
        })
        .collect()
    }
}
