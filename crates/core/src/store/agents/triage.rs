//! Triage's records and the intake's cursor.
//!
//! The intake reads stored events after its cursor, the change seq of the last event it read
//! (V14): each insert and each new revision (an edit, a deletion) takes the next, so an edit
//! after the intake passed an event is read again, once, with its latest content. Its first
//! start begins at the newest, so the past isn't triaged. Each batch's record is
//! written in the same transaction that moves the cursor past everything the batch read
//! (those the rules dropped too), so after a restart each event is triaged once: never twice,
//! never none. Records are kept [`TRIAGE_KEPT_NS`] for replay.

use std::collections::BTreeSet;

use armageddon_proto::local_api::ApiError;
use armageddon_proto::local_api::bounds::{MAX_GOAL_CHARS, MAX_LABEL_CHARS};
use armageddon_proto::local_api::events::FoundEvent;
use armageddon_proto::local_api::ids::{SessionId, WorkstreamId};
use armageddon_proto::local_api::triage::{
    DismissTriageEvent, EventTriage, EventTriageDetail, GetEventTriage, ListTriageEvents,
    MAX_REPLAY_EVENTS, NeedsYouEvent, ReplaySelection, TriageEventList, TriageEventRow,
    TriageOutcome, WorkstreamDecision,
};
use armageddon_proto::local_api::workstreams::WorkstreamTitle;
use armageddon_proto::text::cleaned;
use armageddon_proto::{BridgeId, Event, EventId, Ref, Timestamp};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};

use super::{AgentsError, conflict, from_col, invalid, ns, sessions};

use crate::store::events::{EVENT_COLUMNS, last_change, read_event};
use crate::store::proposals::CallError;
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

/// One per-event triage decision to record alongside a triage batch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewEventDecision {
    pub bridge: BridgeId,
    pub event_id: EventId,
    pub event_revision: u32,
    pub outcome: TriageOutcome,
    pub playbook: Option<String>,
    pub workstream: WorkstreamDecision,
    pub needs_you: bool,
    pub reason: String,
    pub runs: Vec<SessionId>,
}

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
    /// Per-event triage decisions recorded with this batch.
    pub decisions: Vec<NewEventDecision>,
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
    /// This event matches a succeeded Armageddon action's receipt (`action_results`).
    pub sent_by_armageddon: bool,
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

fn event_flags(
    conn: &Connection,
    bridge: &str,
    rowid: i64,
    occurred_at: i64,
    scope: Option<&str>,
    subject: &str,
) -> Result<(bool, bool, bool), StoreError> {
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
    let history = since.is_some_and(|since| occurred_at < since);
    let sent_by_armageddon = crate::store::proposals::is_action_result(conn, rowid)?;
    Ok((answered, history, sent_by_armageddon))
}

fn intake(conn: &Connection, row: &rusqlite::Row<'_>) -> Result<IntakeEvent, StoreError> {
    let event = read_event(row)?;
    let rowid: i64 = row.get(10)?;
    let occurred_at: i64 = row.get(11)?;
    let scope: Option<String> = row.get(12)?;
    let subject: String = row.get(13)?;
    let (answered, history, sent_by_armageddon) = event_flags(
        conn,
        event.bridge.as_str(),
        rowid,
        occurred_at,
        scope.as_deref(),
        &subject,
    )?;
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
        history,
        sent_by_armageddon,
    })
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
        if let Some(e) = w.events.iter().find(|e| **e <= after || **e > w.through) {
            return Err(invalid(
                "events",
                format!("{e} is not after {after} and up to {}", w.through),
            ));
        }
        if w.decisions.iter().any(|d| d.event_revision == 0) {
            return Err(invalid("decisions", "event_revision must be at least 1"));
        }
        let events = serde_json::to_string(&w.events)
            .map_err(|e| StoreError::decode("a record's events", e))?;
        let at_ns = ns(w.at)?;
        tx.prepare_cached(
            "INSERT INTO triage_records (at, after, through, events, record)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        )?
        .execute(params![at_ns, after, w.through, events, w.record])?;
        let record_seq = tx.last_insert_rowid();
        insert_decisions(&tx, Some(record_seq), at_ns, &w.decisions)?;
        tx.prepare_cached("UPDATE agent_intake SET cursor = ?1 WHERE only = 1")?
            .execute([w.through])?;
        tx.commit()?;
        Ok(())
    }

    /// Persists replay triage decisions with `record_seq = NULL` and their run links without
    /// modifying `agent_intake.cursor` or `triage_records`.
    pub fn record_replay_decisions(
        &mut self,
        at: Timestamp,
        decisions: &[NewEventDecision],
    ) -> Result<(), StoreError> {
        if decisions.is_empty() {
            return Ok(());
        }
        let at_ns = ns(at)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        insert_decisions(&tx, None, at_ns, decisions)?;
        tx.commit()?;
        Ok(())
    }

    /// Attaches `session` to the newest triage decision recorded for `(bridge, event_id)`.
    /// Returns `true` if a new link was added.
    pub fn link_triage_run(
        &mut self,
        bridge: &BridgeId,
        event_id: &EventId,
        session: &SessionId,
    ) -> Result<bool, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let decision_id: Option<i64> = tx
            .prepare_cached(
                "SELECT id FROM event_triage_decisions
                 WHERE bridge_id = ?1 AND event_id = ?2
                 ORDER BY at DESC, id DESC
                 LIMIT 1",
            )?
            .query_row(params![bridge.as_str(), event_id.as_str()], |row| {
                row.get(0)
            })
            .optional()?;
        let changed = match decision_id {
            Some(id) => tx
                .prepare_cached(
                    "INSERT OR IGNORE INTO event_triage_runs (decision_id, session_id)
                     VALUES (?1, ?2)",
                )?
                .execute(params![id, session.as_str()])?,
            None => 0,
        };
        tx.commit()?;
        Ok(changed > 0)
    }

    /// `events.triage`: per-event triage audit history and associated sessions.
    pub fn event_triage(&self, params: &GetEventTriage) -> Result<EventTriageDetail, StoreError> {
        let tx = self.conn.unchecked_transaction()?;
        let event = {
            let mut stmt = tx.prepare_cached(&format!(
                "SELECT {EVENT_COLUMNS} FROM events e
                 WHERE e.bridge_id = ?1 AND e.id = ?2 AND e.deleted = 0"
            ))?;
            let mut rows = stmt.query(params![params.bridge.as_str(), params.id.as_str()])?;
            match rows.next()? {
                Some(row) => Some(found_event(read_event(row)?)),
                None => None,
            }
        };
        let mut decisions = Vec::new();
        {
            let mut stmt = tx.prepare_cached(&format!(
                "SELECT {DECISION_COLUMNS}
                 FROM event_triage_decisions d
                 WHERE d.bridge_id = ?1 AND d.event_id = ?2
                 ORDER BY d.at DESC, d.id DESC"
            ))?;
            let mut rows = stmt.query(params![params.bridge.as_str(), params.id.as_str()])?;
            while let Some(row) = rows.next()? {
                decisions.push(read_decision(&tx, row)?);
            }
        }
        let mut seen = BTreeSet::new();
        let mut runs = Vec::new();
        for decision in &decisions {
            for session_id in &decision.runs {
                if seen.insert(session_id.clone())
                    && let Some(brief) = sessions::brief_by_id(&tx, session_id)?
                {
                    runs.push(brief);
                }
            }
        }
        tx.commit()?;
        Ok(EventTriageDetail {
            event,
            decisions,
            runs,
        })
    }

    /// `triage.list`: filtered list of triaged events, newest first.
    pub fn list_triage_events(
        &self,
        params: &ListTriageEvents,
    ) -> Result<TriageEventList, StoreError> {
        let tx = self.conn.unchecked_transaction()?;
        let from = params.from.map(ns).transpose()?;
        let to = params.to.map(ns).transpose()?;
        let limit = params.limit();
        let mut items = Vec::new();
        let mut more = false;
        {
            let mut stmt = tx.prepare_cached(&format!(
                "SELECT {DECISION_COLUMNS}, e.occurred_at, e.subject, e.event
                 FROM event_triage_decisions d
                 JOIN events e ON e.bridge_id = d.bridge_id AND e.id = d.event_id AND e.deleted = 0
                 WHERE (?1 IS NULL OR d.bridge_id = ?1)
                   AND (?2 = 0 OR d.needs_you = 1)
                   AND (?3 = 1 OR d.dismissed_at IS NULL)
                   AND (?4 IS NULL OR d.at >= ?4)
                   AND (?5 IS NULL OR d.at < ?5)
                 ORDER BY d.at DESC, d.id DESC
                 LIMIT ?6"
            ))?;
            let mut rows = stmt.query(params![
                params.bridge.as_ref().map(|b| b.as_str()),
                params.needs_you_only,
                params.include_dismissed,
                from,
                to,
                i64::from(limit) + 1,
            ])?;
            while let Some(row) = rows.next()? {
                if items.len() == usize::try_from(limit).unwrap_or(usize::MAX) {
                    more = true;
                    break;
                }
                let decision = read_decision(&tx, row)?;
                let occurred_at = from_ns(row.get(14)?);
                let subject = Ref::try_from(row.get::<_, String>(15)?)
                    .map_err(|e| StoreError::decode("event subject", e))?;
                let event_json: String = row.get(16)?;
                let event: Event = serde_json::from_str(&event_json)
                    .map_err(|e| StoreError::decode("event", e))?;
                items.push(TriageEventRow {
                    decision,
                    event_title: event_title(&event),
                    event_summary: event_summary(&event),
                    occurred_at,
                    subject,
                });
            }
        }
        tx.commit()?;
        Ok(TriageEventList { items, more })
    }

    /// `triage.dismiss_event`: marks active needs-you decisions for `(bridge, id)` as dismissed.
    /// Returns `true` if any row changed.
    pub fn dismiss_triage_event(
        &mut self,
        params: &DismissTriageEvent,
        now: Timestamp,
    ) -> Result<bool, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx
            .prepare_cached(
                "UPDATE event_triage_decisions
                 SET dismissed_at = ?1
                 WHERE bridge_id = ?2 AND event_id = ?3
                   AND needs_you = 1 AND dismissed_at IS NULL",
            )?
            .execute(params![
                ns(now)?,
                params.bridge.as_str(),
                params.id.as_str()
            ])?;
        tx.commit()?;
        Ok(changed > 0)
    }

    /// Loads stored non-deleted events for `triage.replay` along with each event's newest
    /// recorded triage decision (if any).
    pub fn events_for_replay(
        &self,
        selection: &ReplaySelection,
    ) -> Result<Vec<(StoredEvent, Option<EventTriage>)>, CallError> {
        let tx = self.conn.unchecked_transaction()?;
        let mut out = Vec::new();
        match selection {
            ReplaySelection::Events { events } => {
                if events.is_empty() || events.len() > MAX_REPLAY_EVENTS as usize {
                    return Err(CallError::Refused(ApiError::invalid_params(
                        Some("selection.events".into()),
                        format!("1 to {MAX_REPLAY_EVENTS} events"),
                    )));
                }
                let mut event_stmt = tx.prepare_cached(&format!(
                    "SELECT {EVENT_COLUMNS} FROM events e
                     WHERE e.bridge_id = ?1 AND e.id = ?2 AND e.deleted = 0"
                ))?;
                for item in events {
                    let mut rows =
                        event_stmt.query(params![item.bridge.as_str(), item.id.as_str()])?;
                    if let Some(row) = rows.next()? {
                        let stored = read_event(row)?;
                        let decision = newest_decision(&tx, &stored.bridge, &stored.event.id)?;
                        out.push((stored, decision));
                    }
                }
            }
            ReplaySelection::Range {
                from,
                to,
                bridge,
                limit: _,
            } => {
                if from >= to {
                    return Err(CallError::Refused(ApiError::invalid_params(
                        Some("selection.to".into()),
                        "must be after from",
                    )));
                }
                let from_ns = ns(*from)?;
                let to_ns = ns(*to)?;
                let limit = i64::from(selection.limit());
                let mut stmt = tx.prepare_cached(&format!(
                    "SELECT {EVENT_COLUMNS} FROM events e
                     WHERE e.deleted = 0
                       AND e.occurred_at >= ?1
                       AND e.occurred_at < ?2
                       AND (?3 IS NULL OR e.bridge_id = ?3)
                     ORDER BY e.occurred_at DESC, e.rowid DESC
                     LIMIT ?4"
                ))?;
                let mut rows = stmt.query(params![
                    from_ns,
                    to_ns,
                    bridge.as_ref().map(|b| b.as_str()),
                    limit
                ])?;
                while let Some(row) = rows.next()? {
                    let stored = read_event(row)?;
                    let decision = newest_decision(&tx, &stored.bridge, &stored.event.id)?;
                    out.push((stored, decision));
                }
            }
        }
        tx.commit()?;
        Ok(out)
    }

    /// The stored events after `cursor`, by change seq: at most `limit` (within
    /// [`MAX_INTAKE_BATCH`]) and [`MAX_INTAKE_BYTES`], and always the first; each with whether
    /// it is history, whether you answered it, whether Armageddon sent it, and its workstream.
    pub fn events_after(&self, cursor: i64, limit: u32) -> Result<Vec<IntakeEvent>, StoreError> {
        after(&self.conn, cursor, limit, MAX_INTAKE_BYTES)
    }

    /// Re-checks `(change_seq, answered, history, sent_by_armageddon)` for each event currently
    /// at one of `seqs`, so triage can refresh flags right before calling the model.
    pub fn event_current_flags(
        &self,
        seqs: &[i64],
    ) -> Result<Vec<(i64, bool, bool, bool)>, StoreError> {
        let tx = self.conn.unchecked_transaction()?;
        let mut out = Vec::with_capacity(seqs.len());
        {
            let mut stmt = tx.prepare_cached(
                "SELECT bridge_id, rowid, occurred_at, scope, subject
                 FROM events
                 WHERE change_seq = ?1",
            )?;
            for &seq in seqs {
                let row: Option<(String, i64, i64, Option<String>, String)> = stmt
                    .query_row([seq], |r| {
                        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                    })
                    .optional()?;
                if let Some((bridge, rowid, occurred_at, scope, subject)) = row {
                    let (answered, history, sent_by_armageddon) =
                        event_flags(&tx, &bridge, rowid, occurred_at, scope.as_deref(), &subject)?;
                    out.push((seq, answered, history, sent_by_armageddon));
                }
            }
        }
        tx.commit()?;
        Ok(out)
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

const DECISION_COLUMNS: &str = "d.id, d.record_seq, d.at, d.bridge_id, d.event_id, \
    d.event_revision, d.outcome_kind, d.outcome_reason, d.playbook, d.workstream_kind, \
    d.workstream_id, d.needs_you, d.reason, d.dismissed_at";

const INBOX_EVENTS_FROM: &str = "FROM event_triage_decisions d
    JOIN events e ON e.bridge_id = d.bridge_id AND e.id = d.event_id AND e.deleted = 0
    WHERE d.needs_you = 1
      AND d.dismissed_at IS NULL
      AND NOT EXISTS (
        SELECT 1 FROM event_triage_decisions newer
        WHERE newer.bridge_id = d.bridge_id
          AND newer.event_id = d.event_id
          AND newer.id > d.id
      )
      AND (d.playbook IS NULL OR NOT EXISTS (
        SELECT 1 FROM event_triage_runs r WHERE r.decision_id = d.id
      ))";

fn encode_outcome(outcome: &TriageOutcome) -> (&'static str, &str) {
    match outcome {
        TriageOutcome::Skipped { reason } => ("skipped", reason.as_str()),
        TriageOutcome::Decided => ("decided", ""),
        TriageOutcome::Fallback { reason } => ("fallback", reason.as_str()),
    }
}

fn decode_outcome(kind: &str, reason: String) -> Result<TriageOutcome, StoreError> {
    match kind {
        "skipped" => Ok(TriageOutcome::Skipped { reason }),
        "decided" => Ok(TriageOutcome::Decided),
        "fallback" => Ok(TriageOutcome::Fallback { reason }),
        other => Err(StoreError::decode("triage outcome", other)),
    }
}

fn encode_workstream(ws: &WorkstreamDecision) -> (&'static str, Option<&str>) {
    match ws {
        WorkstreamDecision::None => ("none", None),
        WorkstreamDecision::Linked { workstream } => ("linked", Some(workstream.as_str())),
        WorkstreamDecision::Created { workstream } => ("created", Some(workstream.as_str())),
    }
}

fn decode_workstream(kind: &str, id: Option<String>) -> Result<WorkstreamDecision, StoreError> {
    let id = id
        .map(|w| {
            w.parse::<WorkstreamId>()
                .map_err(|e| StoreError::decode("a decision's workstream", e))
        })
        .transpose()?;
    match (kind, id) {
        ("none", _) => Ok(WorkstreamDecision::None),
        ("linked", Some(workstream)) => Ok(WorkstreamDecision::Linked { workstream }),
        ("created", Some(workstream)) => Ok(WorkstreamDecision::Created { workstream }),
        ("linked" | "created", None) => Ok(WorkstreamDecision::None),
        (other, _) => Err(StoreError::decode("workstream decision", other)),
    }
}

fn found_event(stored: StoredEvent) -> FoundEvent {
    let mut event = stored.event;
    event.raw = None;
    FoundEvent {
        bridge: stored.bridge,
        event,
        observed_at: stored.observed_at,
        received_at: stored.received_at,
        revised_at: stored.revised_at,
        revision: stored.revision,
        late: stored.late,
    }
}

fn event_title(event: &Event) -> String {
    for raw in [event.title.as_deref(), event.subject_title.as_deref()]
        .into_iter()
        .flatten()
    {
        let clean = cleaned(raw, MAX_LABEL_CHARS);
        if !clean.is_empty() {
            return clean;
        }
    }
    cleaned(event.kind.as_str(), MAX_LABEL_CHARS)
}

fn event_summary(event: &Event) -> String {
    event
        .text
        .as_ref()
        .map(|t| cleaned(t.as_str(), MAX_GOAL_CHARS))
        .unwrap_or_default()
}

fn newest_decision(
    conn: &Connection,
    bridge: &BridgeId,
    event_id: &EventId,
) -> Result<Option<EventTriage>, StoreError> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {DECISION_COLUMNS}
         FROM event_triage_decisions d
         WHERE d.bridge_id = ?1 AND d.event_id = ?2
         ORDER BY d.at DESC, d.id DESC
         LIMIT 1"
    ))?;
    let mut rows = stmt.query(params![bridge.as_str(), event_id.as_str()])?;
    match rows.next()? {
        Some(row) => Ok(Some(read_decision(conn, row)?)),
        None => Ok(None),
    }
}

fn insert_decisions(
    tx: &Transaction<'_>,
    record_seq: Option<i64>,
    at_ns: i64,
    decisions: &[NewEventDecision],
) -> Result<(), StoreError> {
    if decisions.is_empty() {
        return Ok(());
    }
    let mut insert_decision = tx.prepare_cached(
        "INSERT INTO event_triage_decisions
           (record_seq, at, bridge_id, event_id, event_revision,
            outcome_kind, outcome_reason, playbook,
            workstream_kind, workstream_id, needs_you, reason)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
    )?;
    let mut insert_run = tx.prepare_cached(
        "INSERT OR IGNORE INTO event_triage_runs (decision_id, session_id)
         VALUES (?1, ?2)",
    )?;
    for d in decisions {
        let (outcome_kind, outcome_reason) = encode_outcome(&d.outcome);
        let (workstream_kind, workstream_id) = encode_workstream(&d.workstream);
        insert_decision.execute(params![
            record_seq,
            at_ns,
            d.bridge.as_str(),
            d.event_id.as_str(),
            i64::from(d.event_revision),
            outcome_kind,
            outcome_reason,
            d.playbook.as_deref(),
            workstream_kind,
            workstream_id,
            d.needs_you,
            d.reason.as_str(),
        ])?;
        let decision_id = tx.last_insert_rowid();
        for session_id in &d.runs {
            insert_run.execute(params![decision_id, session_id.as_str()])?;
        }
    }
    Ok(())
}

fn read_decision_runs(conn: &Connection, decision_id: i64) -> Result<Vec<SessionId>, StoreError> {
    let mut stmt = conn.prepare_cached(
        "SELECT session_id FROM event_triage_runs
         WHERE decision_id = ?1
         ORDER BY session_id",
    )?;
    let rows = stmt.query_map([decision_id], |r| r.get::<_, String>(0))?;
    rows.map(|r| {
        r?.parse()
            .map_err(|e| StoreError::decode("a triage run's session id", e))
    })
    .collect()
}

fn read_decision(conn: &Connection, row: &rusqlite::Row<'_>) -> Result<EventTriage, StoreError> {
    let decision_id: i64 = row.get(0)?;
    let record_seq = row
        .get::<_, Option<i64>>(1)?
        .map(|s| from_col(s, "a triage record's seq"))
        .transpose()?;
    let at = from_ns(row.get(2)?);
    let bridge = BridgeId::try_from(row.get::<_, String>(3)?)
        .map_err(|e| StoreError::decode("bridge id", e))?;
    let event_id = EventId::try_from(row.get::<_, String>(4)?)
        .map_err(|e| StoreError::decode("event id", e))?;
    let event_revision = u32::try_from(row.get::<_, i64>(5)?)
        .map_err(|e| StoreError::decode("event revision", e))?;
    let outcome = decode_outcome(&row.get::<_, String>(6)?, row.get(7)?)?;
    let playbook: Option<String> = row.get(8)?;
    let workstream = decode_workstream(&row.get::<_, String>(9)?, row.get(10)?)?;
    let needs_you: bool = row.get(11)?;
    let reason: String = row.get(12)?;
    let dismissed_at = row.get::<_, Option<i64>>(13)?.map(from_ns);
    let runs = read_decision_runs(conn, decision_id)?;
    Ok(EventTriage {
        record_seq,
        at,
        bridge,
        event_id,
        event_revision,
        outcome,
        playbook,
        workstream,
        needs_you,
        reason,
        runs,
        dismissed: dismissed_at.is_some(),
        dismissed_at,
    })
}

/// How many active needs-you events without a playbook run are currently surfaced in Inbox.
pub(crate) fn inbox_events_count(conn: &Connection) -> Result<u32, StoreError> {
    let n: i64 = conn
        .prepare_cached(&format!("SELECT count(*) {INBOX_EVENTS_FROM}"))?
        .query_row([], |r| r.get(0))?;
    Ok(u32::try_from(n).unwrap_or(u32::MAX))
}

/// Active needs-you events for the Inbox, newest first, at most `limit`, and the total count.
pub(crate) fn inbox_events(
    conn: &Connection,
    limit: usize,
) -> Result<(Vec<NeedsYouEvent>, u32), StoreError> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT d.id, d.bridge_id, d.event_id, d.event_revision, d.at,
                d.workstream_id, d.reason, d.playbook,
                e.occurred_at, e.subject, e.event
         {INBOX_EVENTS_FROM}
         ORDER BY d.at DESC, d.id DESC
         LIMIT ?1"
    ))?;
    let mut rows = stmt.query([i64::try_from(limit).unwrap_or(i64::MAX)])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let decision_id: i64 = row.get(0)?;
        let bridge = BridgeId::try_from(row.get::<_, String>(1)?)
            .map_err(|e| StoreError::decode("bridge id", e))?;
        let event_id = EventId::try_from(row.get::<_, String>(2)?)
            .map_err(|e| StoreError::decode("event id", e))?;
        let event_revision = u32::try_from(row.get::<_, i64>(3)?)
            .map_err(|e| StoreError::decode("event revision", e))?;
        let triaged_at = from_ns(row.get(4)?);
        let workstream = row
            .get::<_, Option<String>>(5)?
            .map(|w| {
                w.parse::<WorkstreamId>()
                    .map_err(|e| StoreError::decode("a decision's workstream", e))
            })
            .transpose()?;
        let reason: String = row.get(6)?;
        let playbook: Option<String> = row.get(7)?;
        let occurred_at = from_ns(row.get(8)?);
        let subject = Ref::try_from(row.get::<_, String>(9)?)
            .map_err(|e| StoreError::decode("event subject", e))?;
        let event_json: String = row.get(10)?;
        let event: Event =
            serde_json::from_str(&event_json).map_err(|e| StoreError::decode("event", e))?;
        let runs = read_decision_runs(conn, decision_id)?;
        out.push(NeedsYouEvent {
            bridge,
            event_id,
            event_revision,
            occurred_at,
            triaged_at,
            subject,
            title: event_title(&event),
            summary: event_summary(&event),
            workstream,
            reason,
            playbook,
            runs,
        });
    }
    let total = inbox_events_count(conn)?;
    Ok((out, total))
}
