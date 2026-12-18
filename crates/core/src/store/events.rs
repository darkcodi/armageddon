//! Events in: dedupe, updates, tombstones and revisions (SPEC §10.2, §10.3), and lateness
//! (§10.4).

use std::collections::HashMap;

use armageddon_proto::{
    BridgeId, ErrorCode, ErrorDetail, Event, EventId, EventKind, EventsResponse, PerItem, Ref,
    Rejection, ScopeId, Timestamp,
};
use rusqlite::{OptionalExtension, Row, Transaction, TransactionBehavior, params};

use super::proposals::{Arrived, ingested as proposals_ingested};
use super::time::{from_ns, to_ns};
use super::{Store, StoreError, now_ns, scans};
use crate::coverage::{Interval, covers};
use crate::effects::Executed;

/// A committed batch. The host needs a wake only for a new event or revision.
#[derive(Debug)]
pub struct EventsReceipt {
    pub response: EventsResponse,
    pub executed: Executed,
    pub through: Option<i64>,
}

pub(super) const THREAD: &str = "SELECT {EVENT_COLUMNS}, length(CAST(e.event AS BLOB))
    FROM events e WHERE e.bridge_id = ?1 AND e.subject = ?2 AND e.deleted = 0
    ORDER BY e.occurred_at DESC, e.id DESC LIMIT ?3";

/// An event as the store holds it: the latest revision, and when it came.
#[derive(Clone, Debug, PartialEq)]
pub struct StoredEvent {
    pub bridge: BridgeId,
    /// The current revision, as the bridge last sent it (a tombstone merged into what it
    /// deleted).
    pub event: Event,
    /// When it first arrived.
    pub received_at: Timestamp,
    /// When the current revision arrived.
    pub revised_at: Timestamp,
    /// When it last arrived, as anything.
    pub seen_at: Timestamp,
    /// The bridge's `observed_at`, or else when it first arrived (SPEC §10.1).
    pub observed_at: Timestamp,
    /// 1, then one more for each update.
    pub revision: u32,
    /// It arrived after a `complete` report covering it (SPEC §10.4).
    pub late: bool,
}

/// A state an update replaced (SPEC §10.3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Revision {
    pub revision: u32,
    pub kind: EventKind,
    pub title: Option<String>,
    pub text: Option<String>,
    pub deleted: bool,
    pub edited_at: Option<Timestamp>,
    /// When this revision arrived.
    pub received_at: Timestamp,
    /// When the next one did.
    pub replaced_at: Timestamp,
}

/// What became of one valid event.
enum Outcome {
    Accepted,
    Duplicate,
    Updated,
}

/// The columns a [`StoredEvent`] is read from, `e` being `events`.
pub(super) const EVENT_COLUMNS: &str = "e.bridge_id, e.event, e.received_at, e.revised_at, \
                                        e.seen_at, e.observed_at, e.revision, e.late";

pub(super) fn read_event(row: &Row<'_>) -> Result<StoredEvent, StoreError> {
    let bridge: String = row.get(0)?;
    let event: String = row.get(1)?;
    Ok(StoredEvent {
        bridge: BridgeId::try_from(bridge).map_err(|e| StoreError::decode("bridge id", e))?,
        event: serde_json::from_str(&event).map_err(|e| StoreError::decode("event", e))?,
        received_at: from_ns(row.get(2)?),
        revised_at: from_ns(row.get(3)?),
        seen_at: from_ns(row.get(4)?),
        observed_at: from_ns(row.get(5)?),
        revision: row.get(6)?,
        late: row.get(7)?,
    })
}

impl Store {
    /// Takes a batch of events from `bridge` (SPEC §8.2). Each valid event is accepted (new), a
    /// duplicate (known, with the same kind, title, text and deleted) or updated (known and
    /// changed); each invalid one is rejected by its index. The batch goes in whole, in one
    /// transaction, or on a database failure not at all.
    ///
    /// Each event stored is linked to the workstreams it names, and a new one fires the watches
    /// waiting for it, in the same transaction: the [`Executed`] says what changed for the
    /// daemon to push, and which deferred proposals came back.
    pub fn ingest_events(
        &mut self,
        bridge: &BridgeId,
        items: &[PerItem<Event>],
        clock: jiff::Timestamp,
    ) -> Result<(EventsResponse, Executed), StoreError> {
        let batch = self.ingest_events_with_changes(bridge, items, clock)?;
        Ok((batch.response, batch.executed))
    }

    /// As [`Store::ingest_events`], with the highest change seq assigned in this transaction.
    pub fn ingest_events_with_changes(
        &mut self,
        bridge: &BridgeId,
        items: &[PerItem<Event>],
        clock: jiff::Timestamp,
    ) -> Result<EventsReceipt, StoreError> {
        let now = now_ns(clock)?;
        let mut out = Executed::default();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut response = EventsResponse::default();
        // Each scope's complete coverage, read once per batch, for lateness.
        let mut covered: HashMap<ScopeId, Vec<Interval>> = HashMap::new();
        for (index, item) in (0u32..).zip(items) {
            let event = match item {
                PerItem::Valid(event) => event,
                invalid => {
                    response.rejected.extend(Rejection::of(index, invalid));
                    continue;
                }
            };
            let result = ingest_one(&tx, bridge, event, (now, clock), &mut covered, &mut out)?;
            if let Ok(outcome) = &result {
                if let Some(id) = &event.request_id {
                    super::agents::incident::session::request::receipt::capture(
                        &tx, bridge, id, &event.id, now,
                    )?;
                }
                if event.subject.system() == "splunk" {
                    super::agents::incident::ingested(
                        &tx,
                        bridge,
                        event,
                        clock,
                        self.incident_intake_enabled && matches!(outcome, Outcome::Accepted),
                        &mut out,
                    )?;
                }
                super::fixes::intake::ingested(
                    &tx,
                    bridge,
                    event,
                    self.fix_intake_enabled && matches!(outcome, Outcome::Accepted),
                )?;
                super::agents::review::ingested(
                    &tx,
                    bridge,
                    event,
                    matches!(outcome, Outcome::Accepted),
                )?;
                super::agents::coder::intake::ingested(
                    &tx,
                    bridge,
                    event,
                    now,
                    self.coder_intake_enabled && matches!(outcome, Outcome::Accepted),
                )?;
            }
            match result {
                Ok(Outcome::Accepted) => response.accepted = response.accepted.saturating_add(1),
                Ok(Outcome::Duplicate) => {
                    response.duplicates = response.duplicates.saturating_add(1);
                }
                Ok(Outcome::Updated) => response.updated = response.updated.saturating_add(1),
                Err(error) => response.rejected.push(Rejection {
                    index,
                    id: Some(event.id.clone()),
                    error,
                }),
            }
        }
        super::proposals::invalidated_fixes(&tx, clock, &mut out)?;
        super::agents::commitments::marks(&tx, clock, &mut out)?;
        let through = (response.accepted != 0 || response.updated != 0)
            .then(|| last_change(&tx))
            .transpose()?;
        tx.commit()?;
        Ok(EventsReceipt {
            response,
            executed: out,
            through,
        })
    }

    /// The latest live events in one thread, oldest first. Keep at most the drafter's
    /// context limit and the intake's byte budget, always the newest for a positive limit.
    pub fn thread_events(
        &self,
        bridge: &BridgeId,
        subject: &Ref,
        limit: usize,
    ) -> Result<Vec<StoredEvent>, StoreError> {
        let limit = limit.min(armageddon_proto::local_api::proposals::MAX_CONTEXT_EVENTS);
        let mut stmt = self
            .conn
            .prepare_cached(&THREAD.replace("{EVENT_COLUMNS}", EVENT_COLUMNS))?;
        let mut rows = stmt.query(params![
            bridge.as_str(),
            subject.as_str(),
            i64::try_from(limit).unwrap_or(i64::MAX)
        ])?;
        let mut events = Vec::new();
        let mut bytes = 0usize;
        while let Some(row) = rows.next()? {
            bytes =
                bytes.saturating_add(usize::try_from(row.get::<_, i64>(8)?).unwrap_or(usize::MAX));
            if !events.is_empty() && bytes > super::MAX_INTAKE_BYTES {
                break;
            }
            events.push(read_event(row)?);
        }
        events.reverse();
        Ok(events)
    }

    /// Live references for a bridge answer. A request can span many
    /// pushes. Read only ids through events_by_request, never all the bodies.
    pub fn request_event_ids(
        &self,
        bridge: &BridgeId,
        request: &armageddon_proto::RequestId,
        limit: u32,
    ) -> Result<Vec<EventId>, StoreError> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id FROM events WHERE request_id = ?1 AND bridge_id = ?2 AND deleted = 0
             ORDER BY occurred_at, rowid LIMIT ?3",
        )?;
        let mut rows = stmt.query(params![request.as_str(), bridge.as_str(), limit])?;
        let mut ids = Vec::new();
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            ids.push(EventId::try_from(id).map_err(|e| StoreError::decode("event id", e))?);
        }
        Ok(ids)
    }

    /// The indexed event identity kept by an agent that read this event.
    pub fn event_rowid(&self, bridge: &BridgeId, id: &EventId) -> Result<Option<i64>, StoreError> {
        Ok(self
            .conn
            .prepare_cached("SELECT rowid FROM events WHERE bridge_id = ?1 AND id = ?2")?
            .query_row(params![bridge.as_str(), id.as_str()], |row| row.get(0))
            .optional()?)
    }

    /// The event `id` of `bridge`, as it stands.
    pub fn event(
        &self,
        bridge: &BridgeId,
        id: &EventId,
    ) -> Result<Option<StoredEvent>, StoreError> {
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT {EVENT_COLUMNS} FROM events e WHERE e.bridge_id = ?1 AND e.id = ?2"
        ))?;
        let mut rows = stmt.query(params![bridge.as_str(), id.as_str()])?;
        match rows.next()? {
            Some(row) => Ok(Some(read_event(row)?)),
            None => Ok(None),
        }
    }

    /// The states updates have replaced, oldest first.
    pub fn revisions(&self, bridge: &BridgeId, id: &EventId) -> Result<Vec<Revision>, StoreError> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT r.revision, r.kind, r.title, r.text, r.deleted, r.edited_at, r.received_at,
                    r.replaced_at
             FROM event_revisions r JOIN events e ON e.rowid = r.event
             WHERE e.bridge_id = ?1 AND e.id = ?2
             ORDER BY r.revision",
        )?;
        let mut rows = stmt.query(params![bridge.as_str(), id.as_str()])?;
        let mut revisions = Vec::new();
        while let Some(row) = rows.next()? {
            let kind: String = row.get(1)?;
            revisions.push(Revision {
                revision: row.get(0)?,
                kind: EventKind::try_from(kind).map_err(|e| StoreError::decode("kind", e))?,
                title: row.get(2)?,
                text: row.get(3)?,
                deleted: row.get(4)?,
                edited_at: row.get::<_, Option<i64>>(5)?.map(from_ns),
                received_at: from_ns(row.get(6)?),
                replaced_at: from_ns(row.get(7)?),
            });
        }
        Ok(revisions)
    }
}

/// A rejection for one field.
fn invalid(field: &str, message: impl Into<String>) -> ErrorDetail {
    ErrorDetail::new(ErrorCode::InvalidField, message).with_field(field)
}

/// The nanoseconds of `at`, or the rejection of the field that carries it.
fn ns(at: Timestamp, field: &str) -> Result<i64, ErrorDetail> {
    to_ns(at).ok_or_else(|| invalid(field, format!("{at} is outside 1677 to 2262")))
}

/// The row an event already has.
struct Known {
    rowid: i64,
    revision: u32,
    revised_at: i64,
    event: Event,
}

fn ingest_one(
    tx: &Transaction<'_>,
    bridge: &BridgeId,
    event: &Event,
    (now, clock): (i64, jiff::Timestamp),
    covered: &mut HashMap<ScopeId, Vec<Interval>>,
    out: &mut Executed,
) -> Result<Result<Outcome, ErrorDetail>, StoreError> {
    let problems = event.check();
    if let Some(first) = problems.first() {
        let message = problems
            .iter()
            .map(|p| p.message.as_str())
            .collect::<Vec<_>>()
            .join("; ");
        let error = invalid(&first.path, message).with_problems(problems.clone());
        return Ok(Err(error));
    }
    let times = (|| {
        Ok::<_, ErrorDetail>((
            ns(event.occurred_at, "occurred_at")?,
            event
                .observed_at
                .map(|at| ns(at, "observed_at"))
                .transpose()?,
            event.edited_at.map(|at| ns(at, "edited_at")).transpose()?,
        ))
    })();
    let (occurred_at, observed_at, _edited_at) = match times {
        Ok(times) => times,
        Err(error) => return Ok(Err(error)),
    };

    let known = tx
        .prepare_cached(
            "SELECT rowid, revision, revised_at, event FROM events
             WHERE bridge_id = ?1 AND id = ?2",
        )?
        .query_row(params![bridge.as_str(), event.id.as_str()], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get::<_, String>(3)?,
            ))
        })
        .optional()?;
    let Some((rowid, revision, revised_at, stored)) = known else {
        let late = match &event.scope {
            Some(scope) => covers(complete(tx, bridge, scope, covered)?, occurred_at),
            None => false,
        };
        let rowid = insert(tx, bridge, event, occurred_at, observed_at, now, late)?;
        proposals_ingested(tx, bridge, rowid, event, Arrived::New, clock, out)?;
        super::agents::commitments::ingested(tx, event)?;
        return Ok(Ok(Outcome::Accepted));
    };
    let known = Known {
        rowid,
        revision,
        revised_at,
        event: serde_json::from_str(&stored).map_err(|e| StoreError::decode("event", e))?,
    };

    // A tombstone needs only id, kind, occurred_at, subject and deleted (SPEC §10.3): what it
    // leaves out, the record keeps.
    let merged;
    let current = if event.deleted {
        merged = merge_tombstone(&known.event, event);
        &merged
    } else {
        event
    };
    let same = current.kind == known.event.kind
        && current.title == known.event.title
        && current.text == known.event.text
        && current.deleted == known.event.deleted;
    // Every report, a duplicate too, adds the scope it came under.
    // A partial tombstone may have inherited a place or scope from a
    // retained event of an earlier registration. Trust only this report.
    target_scopes(tx, bridge, event)?;
    // A tombstone always gives occurred_at, so `current` has the incoming one.
    if same {
        refresh(tx, &known, current, occurred_at, observed_at, now, None)?;
        proposals_ingested(
            tx,
            bridge,
            known.rowid,
            current,
            Arrived::Duplicate,
            clock,
            out,
        )?;
        Ok(Ok(Outcome::Duplicate))
    } else {
        tx.prepare_cached(
            "INSERT INTO event_revisions
               (event, revision, kind, title, text, deleted, edited_at, received_at, replaced_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        )?
        .execute(params![
            known.rowid,
            known.revision,
            known.event.kind.as_str(),
            known.event.title,
            known.event.text.as_ref().map(|t| t.as_str()),
            known.event.deleted,
            known.event.edited_at.and_then(to_ns),
            known.revised_at,
            now,
        ])?;
        refresh(
            tx,
            &known,
            current,
            occurred_at,
            observed_at,
            now,
            Some(now),
        )?;
        proposals_ingested(
            tx,
            bridge,
            known.rowid,
            current,
            Arrived::Updated,
            clock,
            out,
        )?;
        Ok(Ok(Outcome::Updated))
    }
}

/// The record `known` with every field the tombstone gives replaced by the tombstone's.
fn merge_tombstone(known: &Event, tombstone: &Event) -> Event {
    let merged = (|| {
        let mut base = serde_json::to_value(known).ok()?;
        let over = serde_json::to_value(tombstone).ok()?;
        let (Some(base_map), Some(over_map)) = (base.as_object_mut(), over.as_object()) else {
            return None;
        };
        for (key, value) in over_map {
            base_map.insert(key.clone(), value.clone());
        }
        serde_json::from_value::<Event>(base).ok()
    })();
    // Two valid events always merge into one; if not, the tombstone as it came is still true.
    merged.unwrap_or_else(|| tombstone.clone())
}

/// The complete coverage of `scope`, read on first use in this batch.
fn complete<'a>(
    tx: &Transaction<'_>,
    bridge: &BridgeId,
    scope: &ScopeId,
    covered: &'a mut HashMap<ScopeId, Vec<Interval>>,
) -> Result<&'a [Interval], StoreError> {
    if !covered.contains_key(scope) {
        let merged = scans::complete_coverage(tx, bridge, scope)?;
        covered.insert(scope.clone(), merged);
    }
    Ok(covered.get(scope).map(Vec::as_slice).unwrap_or_default())
}

fn insert(
    tx: &Transaction<'_>,
    bridge: &BridgeId,
    event: &Event,
    occurred_at: i64,
    observed_at: Option<i64>,
    now: i64,
    late: bool,
) -> Result<i64, StoreError> {
    let json = serde_json::to_string(event).map_err(|e| StoreError::decode("event", e))?;
    tx.prepare_cached(
        "INSERT INTO events
           (bridge_id, id, kind, scope, subject, occurred_at, observed_at, received_at,
            revised_at, seen_at, deleted, request_id, scan_id, revision, late, event, change_seq, link_source)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8, ?8, ?9, ?10, ?11, 1, ?12, ?13, ?14,
                 (SELECT link_source FROM bridges WHERE bridge_id=?1))",
    )?
    .execute(params![
        bridge.as_str(),
        event.id.as_str(),
        event.kind.as_str(),
        event.scope.as_ref().map(|s| s.as_str()),
        event.subject.as_str(),
        occurred_at,
        observed_at.unwrap_or(now),
        now,
        event.deleted,
        event.request_id.as_ref().map(|r| r.as_str()),
        event.scan_id.as_ref().map(|s| s.as_str()),
        late,
        json,
        next_change(tx)?,
    ])?;
    let rowid = tx.last_insert_rowid();
    index(tx, rowid, event)?;
    target_scopes(tx, bridge, event)?;
    Ok(rowid)
}

/// Keeps the scope `event` was reported under against each ref it carries: its id, its subject
/// and its place. Each report, including a duplicate, confirms just its own
/// memberships for this registration. Forgetting the bridge clears them.
fn target_scopes(tx: &Transaction<'_>, bridge: &BridgeId, event: &Event) -> Result<(), StoreError> {
    let Some(scope) = &event.scope else {
        return Ok(());
    };
    let place = event.location.as_ref().and_then(|l| l.r#ref.as_ref());
    let refs = [
        (Some(event.id.as_str()), "id"),
        (Some(event.subject.as_str()), "subject"),
        (place.map(|r| r.as_str()), "place"),
    ];
    let mut stmt = tx.prepare_cached(
        "INSERT INTO target_scopes (bridge_id, ref, role, scope, proven) VALUES (?1, ?2, ?3, ?4, 1)
         ON CONFLICT (bridge_id, ref, role, scope) DO UPDATE SET proven=1 WHERE proven=0",
    )?;
    for (r#ref, role) in refs {
        if let Some(r#ref) = r#ref {
            stmt.execute(params![bridge.as_str(), r#ref, role, scope.as_str()])?;
        }
    }
    Ok(())
}

/// The next change seq (V14): every insert and every new revision takes one, so the intake,
/// reading by it, reads an edit after it passed the event. It only grows.
pub(crate) fn next_change(tx: &Transaction<'_>) -> Result<i64, StoreError> {
    Ok(tx
        .prepare_cached("UPDATE event_changes SET last = last + 1 WHERE only = 1 RETURNING last")?
        .query_row([], |row| row.get(0))?)
}

/// The newest change seq given: 0 with none.
pub(crate) fn last_change(conn: &rusqlite::Connection) -> Result<i64, StoreError> {
    Ok(conn
        .prepare_cached("SELECT last FROM event_changes WHERE only = 1")?
        .query_row([], |row| row.get(0))?)
}

/// Writes `current` over the row of `known`. `revised` is the time of a new revision, `None` for
/// a duplicate, whose other fields are refreshed silently (SPEC §10.2). A new revision takes the
/// next change seq; a duplicate keeps its own.
fn refresh(
    tx: &Transaction<'_>,
    known: &Known,
    current: &Event,
    occurred_at: i64,
    observed_at: Option<i64>,
    now: i64,
    revised: Option<i64>,
) -> Result<(), StoreError> {
    let json = serde_json::to_string(current).map_err(|e| StoreError::decode("event", e))?;
    let revision = match revised {
        Some(_) => known.revision.saturating_add(1),
        None => known.revision,
    };
    tx.prepare_cached(
        "UPDATE events SET
           kind = ?2, scope = ?3, subject = ?4, occurred_at = ?5,
           observed_at = coalesce(?6, observed_at), revised_at = coalesce(?7, revised_at),
           seen_at = ?8, deleted = ?9, request_id = ?10, scan_id = ?11, revision = ?12,
           event = ?13, change_seq = coalesce(?14, change_seq),
           link_source = (SELECT b.link_source FROM bridges b WHERE b.bridge_id=events.bridge_id)
         WHERE rowid = ?1",
    )?
    .execute(params![
        known.rowid,
        current.kind.as_str(),
        current.scope.as_ref().map(|s| s.as_str()),
        current.subject.as_str(),
        occurred_at,
        observed_at,
        revised,
        now,
        current.deleted,
        current.request_id.as_ref().map(|r| r.as_str()),
        current.scan_id.as_ref().map(|s| s.as_str()),
        revision,
        json,
        revised.map(|_| next_change(tx)).transpose()?,
    ])?;
    if searchable(current) != searchable(&known.event) {
        tx.prepare_cached("DELETE FROM events_fts WHERE rowid = ?1")?
            .execute([known.rowid])?;
        index(tx, known.rowid, current)?;
    }
    Ok(())
}

/// What full-text search reads of an event: its title, text, subject's title, actor's names and
/// location's label.
pub(super) fn searchable(event: &Event) -> [Option<String>; 5] {
    let actor = event.actor.as_ref().map(|a| match &a.display_name {
        Some(display) => format!("{} {display}", a.name),
        None => a.name.clone(),
    });
    [
        event.title.clone(),
        event.text.as_ref().map(|t| t.as_str().to_owned()),
        event.subject_title.clone(),
        actor,
        event.location.as_ref().map(|l| l.label.clone()),
    ]
}

fn index(tx: &Transaction<'_>, rowid: i64, event: &Event) -> Result<(), StoreError> {
    let [title, text, subject_title, actor, location] = searchable(event);
    tx.prepare_cached(
        "INSERT INTO events_fts (rowid, title, text, subject_title, actor, location)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    )?
    .execute(params![rowid, title, text, subject_title, actor, location])?;
    Ok(())
}
