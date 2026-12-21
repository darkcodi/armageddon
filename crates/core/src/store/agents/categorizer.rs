//! The Categorizer's intake cursor, event categorization batching, workstream proposals,
//! `events.list`, and `events.relink`.
//!
//! - Intake reads stored events strictly after `agent_intake.cursor` (by `events.change_seq`).
//!   Each batch advances the cursor atomically with its `event_categorizations`, M:N
//!   `workstream_events` links (`delivered_to_lead = 0`), and `workstream_proposals` updates.
//! - Pending `workstream_proposals` accept both in-batch (by batch key) and cross-batch (by
//!   `WorkstreamProposalId`) event attachments.
//! - Approving or merging a proposal moves all of its events into `workstream_events` with
//!   `delivered_to_lead = 0` so the Lead is woken cleanly.

use std::collections::{BTreeMap, BTreeSet};

use armageddon_proto::local_action::folder_path_problem;
use armageddon_proto::local_api::bounds::MAX_LABEL_CHARS;
use armageddon_proto::local_api::events::{
    EventCatStatus, EventListPage, EventRow, EventStatusFilter, FoundEvent, ListEvents, RelinkEvent,
};
use armageddon_proto::local_api::ids::{Cursor, WorkstreamId, WorkstreamProposalId};
use armageddon_proto::local_api::proposals::page_limit;
use armageddon_proto::local_api::workstreams::{
    ApproveWorkstreamProposal, DiscardWorkstreamProposal, MAX_PROPOSAL_EVENTS,
    MAX_PROPOSAL_WHY_CHARS, MAX_WORKSTREAM_FOLDERS, MergeWorkstreamProposal, Priority,
    WorkstreamProposal, WorkstreamProposalList, WorkstreamTitle,
};
use armageddon_proto::text::cleaned;
use armageddon_proto::{BridgeId, EventId, Timestamp};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use super::{AgentsError, conflict, invalid, ns};
use crate::effects::Executed;
use crate::store::events::{EVENT_COLUMNS, last_change, read_event};
use crate::store::proposals::{CallError, invalid_all, names_an_item, not_found};
use crate::store::time::from_ns;
use crate::store::{Store, StoreError, StoredEvent};
use armageddon_proto::local_api::{ApiError, ApiErrorCode};

/// Maximum events returned by one intake read.
pub const MAX_INTAKE_BATCH: u32 = 500;
/// Maximum serialized event JSON bytes returned by one intake read (always at least one event).
pub const MAX_INTAKE_BYTES: usize = 8 * 1024 * 1024;

/// An event read from `events` after the intake cursor, with facts for categorizer filtering.
#[derive(Clone, Debug, PartialEq)]
pub struct IntakeEvent {
    /// Monotonic `events.change_seq`.
    pub seq: i64,
    pub event: StoredEvent,
    /// Workstreams currently linked to this event.
    pub workstreams: Vec<WorkstreamTitle>,
    /// You replied in its subject after it.
    pub answered: bool,
    /// Event occurred before its bridge was turned on or its scope was declared.
    pub history: bool,
    /// Event matches a succeeded Armageddon action's receipt (`action_results`).
    pub sent_by_armageddon: bool,
}

/// One event decision inside a [`CategorizationBatch`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CategorizeItem {
    pub bridge: BridgeId,
    pub event_id: EventId,
    pub why: Option<String>,
    pub action: CategorizeAction,
}

/// What the categorizer decided for one event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CategorizeAction {
    /// Link this event M:N into existing workstreams.
    Link { workstream_ids: Vec<WorkstreamId> },
    /// Attach this event to a brand-new proposal created in the same batch (matched by `temp_key`).
    ProposeNew { temp_key: String },
    /// Attach this event to an already-pending proposal from an earlier batch.
    AttachProposal { proposal_id: WorkstreamProposalId },
    /// Explicitly discard the event as noise/unactionable.
    Discard,
}

/// A brand-new workstream proposal emitted in a categorization batch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewWorkstreamProposal {
    pub temp_key: String,
    pub title: String,
    pub goal: Option<String>,
    pub priority: Priority,
    pub folders: Vec<String>,
    pub why: String,
}

/// Input to [`Store::apply_categorization_batch`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CategorizationBatch {
    pub at: Timestamp,
    /// New `agent_intake.cursor`; must be strictly greater than the current cursor and `<= last_change`.
    pub through: i64,
    /// New proposals created in this batch, keyed by `temp_key`.
    pub new_proposals: Vec<NewWorkstreamProposal>,
    /// Per-event categorization decisions.
    pub items: Vec<CategorizeItem>,
}

/// Outcome of [`Store::apply_categorization_batch`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CategorizerBatchResult {
    /// Workstreams that gained at least one new undelivered event (wake their Leads).
    pub wake_workstreams: Vec<WorkstreamId>,
    /// Whether any `workstream_proposals` row was inserted or updated.
    pub proposals_changed: bool,
    /// Newly created proposals in this batch.
    pub created_proposals: Vec<WorkstreamProposalId>,
}

pub(super) const AFTER: &str = "SELECT {EVENT_COLUMNS}, e.change_seq,
       length(CAST(e.event AS BLOB)), e.rowid, e.occurred_at, e.scope, e.subject
     FROM events e WHERE e.change_seq > ?1 ORDER BY e.change_seq LIMIT ?2";

pub(super) const ANSWERED: &str = "SELECT 1 FROM events
     WHERE subject = ?1 AND bridge_id = ?2 AND occurred_at > ?3 AND deleted = 0
       AND json_extract(event, '$.actor.is_me') = 1
     LIMIT 1";

pub(super) const WATCHED_FROM: &str = "SELECT b.watched_since, s.declared_at FROM bridges b
       LEFT JOIN scopes s ON s.bridge_id = b.bridge_id AND s.scope = ?2
     WHERE b.bridge_id = ?1";

pub(super) const LINKED_WS: &str = "SELECT w.id, w.title
     FROM workstream_events we
     JOIN workstreams w ON w.id = we.workstream_id
     WHERE we.bridge_id = ?1 AND we.event_id = ?2
     ORDER BY w.state IN ('done', 'archived'), w.updated_at DESC, we.linked_at DESC, w.id DESC";

/// Sanitizes suggested folders from a categorizer proposal: trims each entry, drops any path that
/// fails [`folder_path_problem`], deduplicates preserving order, and caps at
/// [`MAX_WORKSTREAM_FOLDERS`].
fn sanitize_suggested_folders(folders: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for raw in folders {
        if out.len() >= MAX_WORKSTREAM_FOLDERS {
            break;
        }
        let trimmed = raw.trim();
        if folder_path_problem(trimmed).is_some() {
            continue;
        }
        if seen.insert(trimmed) {
            out.push(trimmed.to_owned());
        }
    }
    out
}

pub(in crate::store) fn priority_str(priority: Priority) -> &'static str {
    match priority {
        Priority::Urgent => "urgent",
        Priority::High => "high",
        Priority::Normal => "normal",
        Priority::Low => "low",
    }
}

pub(in crate::store) fn parse_priority(text: &str) -> Result<Priority, StoreError> {
    match text {
        "urgent" => Ok(Priority::Urgent),
        "high" => Ok(Priority::High),
        "normal" => Ok(Priority::Normal),
        "low" => Ok(Priority::Low),
        other => Err(StoreError::decode("priority", other)),
    }
}

fn cursor(conn: &Connection) -> Result<Option<i64>, StoreError> {
    Ok(conn
        .prepare_cached("SELECT cursor FROM agent_intake WHERE only = 1")?
        .query_row([], |row| row.get(0))
        .optional()?)
}

fn found_from_stored(stored: StoredEvent) -> FoundEvent {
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

fn linked_workstreams(
    conn: &Connection,
    bridge: &str,
    event_id: &str,
) -> Result<Vec<WorkstreamTitle>, StoreError> {
    let mut stmt = conn.prepare_cached(LINKED_WS)?;
    let rows = stmt.query_map(params![bridge, event_id], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })?;
    let mut out = Vec::new();
    for r in rows {
        let (id, title) = r?;
        out.push(WorkstreamTitle {
            id: id
                .parse()
                .map_err(|e| StoreError::decode("workstream id", e))?,
            title,
        });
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
    let workstreams = linked_workstreams(conn, event.bridge.as_str(), event.event.id.as_str())?;
    Ok(IntakeEvent {
        seq: row.get(8)?,
        event,
        workstreams,
        answered,
        history,
        sent_by_armageddon,
    })
}

/// Reads stored events strictly after `cursor` by `change_seq`.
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

fn load_found_events(
    conn: &Connection,
    keys: &[(String, String)],
) -> Result<Vec<FoundEvent>, StoreError> {
    let mut out = Vec::with_capacity(keys.len());
    let sql = format!("SELECT {EVENT_COLUMNS} FROM events e WHERE e.bridge_id = ?1 AND e.id = ?2");
    let mut stmt = conn.prepare_cached(&sql)?;
    for (bridge, event_id) in keys {
        let mut rows = stmt.query(params![bridge, event_id])?;
        if let Some(row) = rows.next()? {
            out.push(found_from_stored(read_event(row)?));
        }
    }
    Ok(out)
}

fn load_proposal(
    conn: &Connection,
    id: &WorkstreamProposalId,
) -> Result<Option<WorkstreamProposal>, StoreError> {
    type ProposalRow = (String, Option<String>, String, String, String, i64, i64);
    let row: Option<ProposalRow> = conn
        .prepare_cached(
            "SELECT title, goal, priority, folders_json, why, created_at, updated_at
             FROM workstream_proposals WHERE id = ?1",
        )?
        .query_row([id.as_str()], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
            ))
        })
        .optional()?;
    let Some((title, goal, priority, folders_json, why, created_at, updated_at)) = row else {
        return Ok(None);
    };
    let folders: Vec<String> = serde_json::from_str(&folders_json)
        .map_err(|e| StoreError::decode("workstream proposal folders", e))?;
    let event_count: u32 = conn
        .prepare_cached("SELECT count(*) FROM workstream_proposal_events WHERE proposal_id = ?1")?
        .query_row([id.as_str()], |r| r.get(0))?;
    let keys: Vec<(String, String)> = {
        let mut stmt = conn.prepare_cached(
            "SELECT bridge_id, event_id FROM workstream_proposal_events
             WHERE proposal_id = ?1
             ORDER BY linked_at DESC, bridge_id ASC, event_id ASC
             LIMIT ?2",
        )?;
        stmt.query_map(
            params![
                id.as_str(),
                i64::try_from(MAX_PROPOSAL_EVENTS).unwrap_or(20)
            ],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?
        .collect::<Result<_, _>>()?
    };
    let events = load_found_events(conn, &keys)?;
    Ok(Some(WorkstreamProposal {
        id: id.clone(),
        title,
        goal,
        priority: parse_priority(&priority)?,
        folders,
        events,
        event_count,
        why,
        created_at: from_ns(created_at),
        updated_at: from_ns(updated_at),
    }))
}

fn event_row(
    conn: &Connection,
    bridge: &str,
    event_id: &str,
) -> Result<Option<EventRow>, StoreError> {
    let sql = format!("SELECT {EVENT_COLUMNS} FROM events e WHERE e.bridge_id = ?1 AND e.id = ?2");
    let found = conn
        .prepare_cached(&sql)?
        .query_row(params![bridge, event_id], |row| Ok(read_event(row)))
        .optional()?
        .transpose()?;
    let Some(stored) = found else {
        return Ok(None);
    };
    let why: Option<String> = conn
        .prepare_cached(
            "SELECT why FROM event_categorizations WHERE bridge_id = ?1 AND event_id = ?2",
        )?
        .query_row(params![bridge, event_id], |r| r.get(0))
        .optional()?
        .flatten();
    let cat_status: Option<String> = conn
        .prepare_cached(
            "SELECT status FROM event_categorizations WHERE bridge_id = ?1 AND event_id = ?2",
        )?
        .query_row(params![bridge, event_id], |r| r.get(0))
        .optional()?;
    let ws = linked_workstreams(conn, bridge, event_id)?;
    let status = if !ws.is_empty() {
        EventCatStatus::Linked { workstreams: ws }
    } else if let Some((pid, ptitle)) = conn
        .prepare_cached(
            "SELECT p.id, p.title
             FROM workstream_proposal_events pe
             JOIN workstream_proposals p ON p.id = pe.proposal_id
             WHERE pe.bridge_id = ?1 AND pe.event_id = ?2 AND p.state = 'pending'
             ORDER BY p.updated_at DESC, p.id DESC
             LIMIT 1",
        )?
        .query_row(params![bridge, event_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })
        .optional()?
    {
        EventCatStatus::Proposed {
            proposal_id: pid
                .parse()
                .map_err(|e| StoreError::decode("workstream proposal id", e))?,
            title: ptitle,
        }
    } else if cat_status.as_deref() == Some("discarded") {
        EventCatStatus::Discarded
    } else {
        EventCatStatus::Pending
    };
    Ok(Some(EventRow {
        event: found_from_stored(stored),
        status,
        why,
    }))
}

fn api_conflict(message: impl Into<String>) -> CallError {
    CallError::Refused(ApiError::new(ApiErrorCode::Conflict, message))
}

fn insert_workstream_event(
    conn: &Connection,
    ws_id: &WorkstreamId,
    bridge: &str,
    event_id: &str,
    linked_at: i64,
    linked_by: &str,
) -> Result<bool, StoreError> {
    let changed = conn
        .prepare_cached(
            "INSERT OR IGNORE INTO workstream_events
               (workstream_id, bridge_id, event_id, linked_at, linked_by, delivered_to_lead)
             VALUES (?1, ?2, ?3, ?4, ?5, 0)",
        )?
        .execute(params![
            ws_id.as_str(),
            bridge,
            event_id,
            linked_at,
            linked_by
        ])?;
    Ok(changed > 0)
}

fn upsert_categorization(
    conn: &Connection,
    bridge: &str,
    event_id: &str,
    status: &str,
    why: Option<&str>,
    at_ns: i64,
) -> Result<(), StoreError> {
    conn.prepare_cached(
        "INSERT INTO event_categorizations (bridge_id, event_id, status, why, categorized_at)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT (bridge_id, event_id) DO UPDATE SET
           status = excluded.status,
           why = excluded.why,
           categorized_at = excluded.categorized_at",
    )?
    .execute(params![bridge, event_id, status, why, at_ns])?;
    Ok(())
}

impl Store {
    /// Current `agent_intake.cursor`; `None` until [`Store::begin_intake`].
    pub fn intake_cursor(&self) -> Result<Option<i64>, StoreError> {
        cursor(&self.conn)
    }

    /// Initializes `agent_intake.cursor` to the newest `events.change_seq` (0 if empty).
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

    /// Reads stored events strictly after `agent_intake.cursor`.
    pub fn intake_after(
        &self,
        cursor: i64,
        limit: u32,
        most: usize,
    ) -> Result<Vec<IntakeEvent>, StoreError> {
        after(&self.conn, cursor, limit, most)
    }

    /// Atomically applies one categorizer batch: advances `agent_intake.cursor`, records
    /// `event_categorizations`, links events M:N into `workstream_events` (`delivered_to_lead = 0`),
    /// creates new `workstream_proposals`, attaches in-batch AND cross-batch events to pending
    /// proposals, and marks discarded events.
    pub fn apply_categorization_batch(
        &mut self,
        batch: &CategorizationBatch,
    ) -> Result<CategorizerBatchResult, AgentsError> {
        let at_ns = ns(batch.at)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(current) = cursor(&tx)? else {
            return Err(conflict("the intake hasn't begun"));
        };
        if batch.through <= current {
            return Err(conflict(format!(
                "the intake read through {current} already; {} would go back",
                batch.through
            )));
        }
        let newest = last_change(&tx)?;
        if batch.through > newest {
            return Err(invalid(
                "through",
                format!("{} is past the newest event, {newest}", batch.through),
            ));
        }

        let mut result = CategorizerBatchResult::default();
        let mut wake_set: BTreeSet<WorkstreamId> = BTreeSet::new();
        let mut temp_map: BTreeMap<String, WorkstreamProposalId> = BTreeMap::new();

        for np in &batch.new_proposals {
            if np.temp_key.trim().is_empty() {
                return Err(invalid("new_proposals.temp_key", "must not be empty"));
            }
            if temp_map.contains_key(&np.temp_key) {
                return Err(invalid("new_proposals.temp_key", "duplicate temp_key"));
            }
            let id =
                crate::ids::workstream_proposal_id(batch.at.as_jiff()).map_err(StoreError::from)?;
            let title = cleaned(&np.title, MAX_LABEL_CHARS);
            let why = cleaned(&np.why, MAX_PROPOSAL_WHY_CHARS);
            let folders = sanitize_suggested_folders(&np.folders);
            let folders_json = serde_json::to_string(&folders)
                .map_err(|e| StoreError::decode("workstream proposal folders", e))?;
            tx.prepare_cached(
                "INSERT INTO workstream_proposals
                   (id, title, goal, priority, folders_json, why, state, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'pending', ?7, ?7)",
            )?
            .execute(params![
                id.as_str(),
                title,
                np.goal.as_deref(),
                priority_str(np.priority),
                folders_json,
                why,
                at_ns
            ])?;
            temp_map.insert(np.temp_key.clone(), id.clone());
            result.created_proposals.push(id);
            result.proposals_changed = true;
        }

        for item in &batch.items {
            let bridge = item.bridge.as_str();
            let event_id = item.event_id.as_str();
            let why = item
                .why
                .as_deref()
                .map(|w| cleaned(w, MAX_PROPOSAL_WHY_CHARS));
            match &item.action {
                CategorizeAction::Link { workstream_ids } => {
                    let mut linked_any = false;
                    for ws_id in workstream_ids {
                        let exists: bool = tx
                            .prepare_cached("SELECT 1 FROM workstreams WHERE id = ?1")?
                            .exists([ws_id.as_str()])?;
                        if !exists {
                            return Err(AgentsError::NotFound("workstream"));
                        }
                        if insert_workstream_event(
                            &tx,
                            ws_id,
                            bridge,
                            event_id,
                            at_ns,
                            "categorizer",
                        )? {
                            wake_set.insert(ws_id.clone());
                            tx.prepare_cached(
                                "UPDATE workstreams SET updated_at = max(updated_at, ?2) WHERE id = ?1",
                            )?
                            .execute(params![ws_id.as_str(), at_ns])?;
                        }
                        linked_any = true;
                    }
                    upsert_categorization(
                        &tx,
                        bridge,
                        event_id,
                        if linked_any { "linked" } else { "discarded" },
                        why.as_deref(),
                        at_ns,
                    )?;
                }
                CategorizeAction::ProposeNew { temp_key } => {
                    let Some(pid) = temp_map.get(temp_key) else {
                        return Err(invalid(
                            "items.action.temp_key",
                            format!("unknown temp_key '{temp_key}'"),
                        ));
                    };
                    tx.prepare_cached(
                        "INSERT OR IGNORE INTO workstream_proposal_events
                           (proposal_id, bridge_id, event_id, linked_at)
                         VALUES (?1, ?2, ?3, ?4)",
                    )?
                    .execute(params![
                        pid.as_str(),
                        bridge,
                        event_id,
                        at_ns
                    ])?;
                    upsert_categorization(
                        &tx,
                        bridge,
                        event_id,
                        "proposed",
                        why.as_deref(),
                        at_ns,
                    )?;
                    result.proposals_changed = true;
                }
                CategorizeAction::AttachProposal { proposal_id } => {
                    let pending: bool = tx
                        .prepare_cached(
                            "SELECT 1 FROM workstream_proposals WHERE id = ?1 AND state = 'pending'",
                        )?
                        .exists([proposal_id.as_str()])?;
                    if !pending {
                        return Err(conflict(format!(
                            "workstream proposal {proposal_id} is not pending"
                        )));
                    }
                    tx.prepare_cached(
                        "INSERT OR IGNORE INTO workstream_proposal_events
                           (proposal_id, bridge_id, event_id, linked_at)
                         VALUES (?1, ?2, ?3, ?4)",
                    )?
                    .execute(params![
                        proposal_id.as_str(),
                        bridge,
                        event_id,
                        at_ns
                    ])?;
                    tx.prepare_cached(
                        "UPDATE workstream_proposals SET updated_at = max(updated_at, ?2) WHERE id = ?1",
                    )?
                    .execute(params![proposal_id.as_str(), at_ns])?;
                    upsert_categorization(
                        &tx,
                        bridge,
                        event_id,
                        "proposed",
                        why.as_deref(),
                        at_ns,
                    )?;
                    result.proposals_changed = true;
                }
                CategorizeAction::Discard => {
                    upsert_categorization(
                        &tx,
                        bridge,
                        event_id,
                        "discarded",
                        why.as_deref(),
                        at_ns,
                    )?;
                }
            }
        }

        tx.prepare_cached("UPDATE agent_intake SET cursor = ?1 WHERE only = 1")?
            .execute([batch.through])?;
        tx.commit()?;
        result.wake_workstreams = wake_set.into_iter().collect();
        Ok(result)
    }

    /// Returns undelivered events linked to `ws_id`, oldest link first, without `raw`.
    pub fn undelivered_workstream_events(
        &self,
        ws_id: &WorkstreamId,
    ) -> Result<Vec<FoundEvent>, StoreError> {
        let keys: Vec<(String, String)> = {
            let mut stmt = self.conn.prepare_cached(
                "SELECT bridge_id, event_id FROM workstream_events
                 WHERE workstream_id = ?1 AND delivered_to_lead = 0
                 ORDER BY linked_at ASC, bridge_id ASC, event_id ASC",
            )?;
            stmt.query_map([ws_id.as_str()], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?
        };
        load_found_events(&self.conn, &keys)
    }

    /// Marks the specified events as delivered to `ws_id`'s Lead session.
    pub fn mark_events_delivered(
        &mut self,
        ws_id: &WorkstreamId,
        event_keys: &[(BridgeId, EventId)],
    ) -> Result<u64, StoreError> {
        if event_keys.is_empty() {
            return Ok(0);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut total = 0u64;
        {
            let mut stmt = tx.prepare_cached(
                "UPDATE workstream_events SET delivered_to_lead = 1
                 WHERE workstream_id = ?1 AND bridge_id = ?2 AND event_id = ?3
                   AND delivered_to_lead = 0",
            )?;
            for (bridge, event_id) in event_keys {
                let n =
                    stmt.execute(params![ws_id.as_str(), bridge.as_str(), event_id.as_str()])?;
                total += u64::try_from(n).unwrap_or(0);
            }
        }
        tx.commit()?;
        Ok(total)
    }

    /// Lists all pending workstream proposals, newest updated first.
    pub fn list_workstream_proposals(&self) -> Result<WorkstreamProposalList, StoreError> {
        let ids: Vec<String> = {
            let mut stmt = self.conn.prepare_cached(
                "SELECT id FROM workstream_proposals
                 WHERE state = 'pending'
                 ORDER BY updated_at DESC, id DESC",
            )?;
            stmt.query_map([], |r| r.get(0))?
                .collect::<Result<_, _>>()?
        };
        let mut proposals = Vec::with_capacity(ids.len());
        for raw in ids {
            let id: WorkstreamProposalId = raw
                .parse()
                .map_err(|e| StoreError::decode("workstream proposal id", e))?;
            if let Some(p) = load_proposal(&self.conn, &id)? {
                proposals.push(p);
            }
        }
        Ok(WorkstreamProposalList { proposals })
    }

    /// Reads one pending workstream proposal by id.
    pub fn workstream_proposal(
        &self,
        id: &WorkstreamProposalId,
    ) -> Result<Option<WorkstreamProposal>, StoreError> {
        let pending: bool = self
            .conn
            .prepare_cached(
                "SELECT 1 FROM workstream_proposals WHERE id = ?1 AND state = 'pending'",
            )?
            .exists([id.as_str()])?;
        if !pending {
            return Ok(None);
        }
        load_proposal(&self.conn, id)
    }

    /// Approves a pending workstream proposal: creates the workstream + granted folders, moves
    /// all proposal events into `workstream_events` (`delivered_to_lead = 0`), updates
    /// `event_categorizations`, and returns `(WorkstreamHead, Vec<FoundEvent>, Executed)`.
    pub fn approve_workstream_proposal(
        &mut self,
        params: &ApproveWorkstreamProposal,
        now: jiff::Timestamp,
    ) -> Result<
        (
            armageddon_proto::local_api::workstreams::WorkstreamHead,
            Vec<FoundEvent>,
            Executed,
        ),
        CallError,
    > {
        params.check().map_err(invalid_all)?;
        let at_ns = crate::store::now_ns(now)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row: Option<(String, Option<String>, String, String, String)> = tx
            .prepare_cached(
                "SELECT title, goal, priority, folders_json, state
                 FROM workstream_proposals WHERE id = ?1",
            )?
            .query_row([params.id.as_str()], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })
            .optional()?;
        let Some((cur_title, cur_goal, cur_priority, cur_folders, state)) = row else {
            return Err(not_found(format!("no workstream proposal {}", params.id)));
        };
        if state != "pending" {
            return Err(api_conflict(format!(
                "workstream proposal {} is already {state}",
                params.id
            )));
        }
        let title = params.title.as_deref().map(str::trim).unwrap_or(&cur_title);
        let goal: Option<String> = match &params.goal {
            None => cur_goal,
            Some(None) => None,
            Some(Some(g)) => {
                let t = g.trim();
                (!t.is_empty()).then(|| t.to_owned())
            }
        };
        let priority = match params.priority {
            Some(p) => p,
            None => parse_priority(&cur_priority)?,
        };
        let folders: Vec<String> = match &params.folders {
            Some(f) => f.clone(),
            None => {
                let stored: Vec<String> = serde_json::from_str(&cur_folders)
                    .map_err(|e| StoreError::decode("workstream proposal folders", e))?;
                let check = ApproveWorkstreamProposal {
                    id: params.id.clone(),
                    title: None,
                    goal: None,
                    priority: None,
                    folders: Some(stored),
                };
                check.check().map_err(invalid_all)?;
                check.folders.unwrap_or_default()
            }
        };

        let ws_id = crate::ids::workstream_id(now)?;
        tx.prepare_cached(
            "INSERT INTO workstreams (id, title, goal, state, priority, created_at, updated_at)
             VALUES (?1, ?2, ?3, 'next', ?4, ?5, ?5)",
        )?
        .execute(params![
            ws_id.as_str(),
            title,
            goal.as_deref(),
            priority_str(priority),
            at_ns
        ])?;
        for folder in &folders {
            tx.prepare_cached(
                "INSERT OR IGNORE INTO workstream_folders (workstream_id, path, added_at)
                 VALUES (?1, ?2, ?3)",
            )?
            .execute(params![ws_id.as_str(), folder, at_ns])?;
        }

        let keys: Vec<(String, String)> = {
            let mut stmt = tx.prepare_cached(
                "SELECT bridge_id, event_id FROM workstream_proposal_events
                 WHERE proposal_id = ?1
                 ORDER BY linked_at ASC, bridge_id ASC, event_id ASC",
            )?;
            stmt.query_map([params.id.as_str()], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?
        };
        for (bridge, event_id) in &keys {
            insert_workstream_event(&tx, &ws_id, bridge, event_id, at_ns, "proposal")?;
            upsert_categorization(&tx, bridge, event_id, "linked", None, at_ns)?;
        }

        tx.prepare_cached(
            "UPDATE workstream_proposals
             SET state = 'approved', resolved_workstream_id = ?2, updated_at = ?3
             WHERE id = ?1",
        )?
        .execute(params![params.id.as_str(), ws_id.as_str(), at_ns])?;

        let events = load_found_events(&tx, &keys)?;
        let mut head = crate::store::proposals::search_head(&tx, &ws_id)?
            .ok_or_else(|| StoreError::decode("workstream", "gone"))?;
        head.fit();
        let mut out = Executed::default();
        out.touched(&ws_id);
        tx.commit()?;
        Ok((head, events, out))
    }

    /// Merges a pending workstream proposal's events into an existing workstream.
    pub fn merge_workstream_proposal(
        &mut self,
        params: &MergeWorkstreamProposal,
        now: jiff::Timestamp,
    ) -> Result<
        (
            armageddon_proto::local_api::workstreams::WorkstreamHead,
            Executed,
        ),
        CallError,
    > {
        let at_ns = crate::store::now_ns(now)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let state: Option<String> = tx
            .prepare_cached("SELECT state FROM workstream_proposals WHERE id = ?1")?
            .query_row([params.id.as_str()], |r| r.get(0))
            .optional()?;
        let Some(state) = state else {
            return Err(not_found(format!("no workstream proposal {}", params.id)));
        };
        if state != "pending" {
            return Err(api_conflict(format!(
                "workstream proposal {} is already {state}",
                params.id
            )));
        }
        let ws_exists: bool = tx
            .prepare_cached("SELECT 1 FROM workstreams WHERE id = ?1")?
            .exists([params.workstream_id.as_str()])?;
        if !ws_exists {
            return Err(not_found(format!("no workstream {}", params.workstream_id)));
        }

        let keys: Vec<(String, String)> = {
            let mut stmt = tx.prepare_cached(
                "SELECT bridge_id, event_id FROM workstream_proposal_events
                 WHERE proposal_id = ?1
                 ORDER BY linked_at ASC, bridge_id ASC, event_id ASC",
            )?;
            stmt.query_map([params.id.as_str()], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?
        };
        for (bridge, event_id) in &keys {
            insert_workstream_event(
                &tx,
                &params.workstream_id,
                bridge,
                event_id,
                at_ns,
                "proposal",
            )?;
            upsert_categorization(&tx, bridge, event_id, "linked", None, at_ns)?;
        }
        tx.prepare_cached("UPDATE workstreams SET updated_at = max(updated_at, ?2) WHERE id = ?1")?
            .execute(params![params.workstream_id.as_str(), at_ns])?;
        tx.prepare_cached(
            "UPDATE workstream_proposals
             SET state = 'merged', resolved_workstream_id = ?2, updated_at = ?3
             WHERE id = ?1",
        )?
        .execute(params![
            params.id.as_str(),
            params.workstream_id.as_str(),
            at_ns
        ])?;

        let mut head = crate::store::proposals::search_head(&tx, &params.workstream_id)?
            .ok_or_else(|| StoreError::decode("workstream", "gone"))?;
        head.fit();
        let mut out = Executed::default();
        out.touched(&params.workstream_id);
        tx.commit()?;
        Ok((head, out))
    }

    /// Discards a pending workstream proposal and marks its attached events discarded if not
    /// linked to any workstream or other pending proposal.
    pub fn discard_workstream_proposal(
        &mut self,
        params: &DiscardWorkstreamProposal,
        now: jiff::Timestamp,
    ) -> Result<(), CallError> {
        let at_ns = crate::store::now_ns(now)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let state: Option<String> = tx
            .prepare_cached("SELECT state FROM workstream_proposals WHERE id = ?1")?
            .query_row([params.id.as_str()], |r| r.get(0))
            .optional()?;
        let Some(state) = state else {
            return Err(not_found(format!("no workstream proposal {}", params.id)));
        };
        if state != "pending" {
            return Err(api_conflict(format!(
                "workstream proposal {} is already {state}",
                params.id
            )));
        }
        tx.prepare_cached(
            "UPDATE workstream_proposals SET state = 'discarded', updated_at = ?2 WHERE id = ?1",
        )?
        .execute(params![params.id.as_str(), at_ns])?;

        let keys: Vec<(String, String)> = {
            let mut stmt = tx.prepare_cached(
                "SELECT bridge_id, event_id FROM workstream_proposal_events WHERE proposal_id = ?1",
            )?;
            stmt.query_map([params.id.as_str()], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?
        };
        for (bridge, event_id) in keys {
            let still_linked: bool = tx
                .prepare_cached(
                    "SELECT 1 FROM workstream_events WHERE bridge_id = ?1 AND event_id = ?2 LIMIT 1",
                )?
                .exists(params![&bridge, &event_id])?;
            let still_proposed: bool = tx
                .prepare_cached(
                    "SELECT 1 FROM workstream_proposal_events pe
                     JOIN workstream_proposals p ON p.id = pe.proposal_id
                     WHERE pe.bridge_id = ?1 AND pe.event_id = ?2 AND p.state = 'pending' LIMIT 1",
                )?
                .exists(params![&bridge, &event_id])?;
            if !still_linked && !still_proposed {
                upsert_categorization(&tx, &bridge, &event_id, "discarded", None, at_ns)?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// `events.list`: newest first, filterable by bridge, workstream, status, and substring query.
    pub fn list_events(&self, params: &ListEvents) -> Result<EventListPage, CallError> {
        let before: i64 = match &params.before {
            Some(c) => c.as_str().parse::<i64>().map_err(|_| {
                crate::store::proposals::invalid("before", "not a cursor this daemon gave")
            })?,
            None => i64::MAX,
        };
        if params.before.is_some() {
            names_an_item(
                &self.conn,
                "SELECT 1 FROM events WHERE rowid = ?1",
                [before],
            )?;
        }
        let limit = page_limit(params.limit);
        let bridge_filter = params.bridge.as_ref().map(|b| b.as_str().to_owned());
        let ws_filter = params.workstream_id.as_ref().map(|w| w.as_str().to_owned());
        let query_filter = params
            .query
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| format!("%{}%", s.to_lowercase()));
        let status_clause = match params.status {
            None => "1",
            Some(EventStatusFilter::Linked) => {
                "EXISTS (SELECT 1 FROM workstream_events we WHERE we.bridge_id = e.bridge_id AND we.event_id = e.id)"
            }
            Some(EventStatusFilter::Proposed) => {
                "NOT EXISTS (SELECT 1 FROM workstream_events we WHERE we.bridge_id = e.bridge_id AND we.event_id = e.id)
                 AND EXISTS (SELECT 1 FROM workstream_proposal_events pe
                             JOIN workstream_proposals p ON p.id = pe.proposal_id
                             WHERE pe.bridge_id = e.bridge_id AND pe.event_id = e.id AND p.state = 'pending')"
            }
            Some(EventStatusFilter::Discarded) => {
                "NOT EXISTS (SELECT 1 FROM workstream_events we WHERE we.bridge_id = e.bridge_id AND we.event_id = e.id)
                 AND NOT EXISTS (SELECT 1 FROM workstream_proposal_events pe
                                 JOIN workstream_proposals p ON p.id = pe.proposal_id
                                 WHERE pe.bridge_id = e.bridge_id AND pe.event_id = e.id AND p.state = 'pending')
                 AND EXISTS (SELECT 1 FROM event_categorizations ec
                             WHERE ec.bridge_id = e.bridge_id AND ec.event_id = e.id AND ec.status = 'discarded')"
            }
            Some(EventStatusFilter::Pending) => {
                "NOT EXISTS (SELECT 1 FROM workstream_events we WHERE we.bridge_id = e.bridge_id AND we.event_id = e.id)
                 AND NOT EXISTS (SELECT 1 FROM workstream_proposal_events pe
                                 JOIN workstream_proposals p ON p.id = pe.proposal_id
                                 WHERE pe.bridge_id = e.bridge_id AND pe.event_id = e.id AND p.state = 'pending')
                 AND NOT EXISTS (SELECT 1 FROM event_categorizations ec
                                 WHERE ec.bridge_id = e.bridge_id AND ec.event_id = e.id AND ec.status = 'discarded')"
            }
        };
        let sql = format!(
            "SELECT e.rowid, e.bridge_id, e.id
             FROM events e
             WHERE e.rowid < ?1
               AND (?2 IS NULL OR e.bridge_id = ?2)
               AND (?3 IS NULL OR EXISTS (
                     SELECT 1 FROM workstream_events we
                     WHERE we.workstream_id = ?3 AND we.bridge_id = e.bridge_id AND we.event_id = e.id))
               AND (?4 IS NULL OR lower(e.event) LIKE ?4)
               AND ({status_clause})
             ORDER BY e.rowid DESC
             LIMIT ?5"
        );
        let rows: Vec<(i64, String, String)> = {
            let mut stmt = self.conn.prepare_cached(&sql)?;
            stmt.query_map(
                params![
                    before,
                    bridge_filter,
                    ws_filter,
                    query_filter,
                    i64::from(limit) + 1
                ],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?
            .collect::<Result<_, _>>()?
        };
        let has_more = rows.len() > usize::try_from(limit).unwrap_or(usize::MAX);
        let take = if has_more { rows.len() - 1 } else { rows.len() };
        let mut items = Vec::with_capacity(take);
        let mut last_rowid = None;
        for (rowid, bridge, event_id) in rows.into_iter().take(take) {
            if let Some(row) = event_row(&self.conn, &bridge, &event_id)? {
                items.push(row);
                last_rowid = Some(rowid);
            }
        }
        let next = if has_more {
            last_rowid
                .map(|r| {
                    Cursor::try_from(r.to_string().as_str())
                        .map_err(|e| StoreError::decode("cursor", e))
                })
                .transpose()?
        } else {
            None
        };
        Ok(EventListPage { items, next })
    }

    /// `events.relink`: replaces the workstream links for one event. Newly added links are marked
    /// `delivered_to_lead = 0` and returned so the daemon wakes their Leads. If at least one
    /// workstream is linked, removes the event from any pending `workstream_proposals`.
    pub fn relink_event(
        &mut self,
        params: &RelinkEvent,
        now: jiff::Timestamp,
    ) -> Result<(EventRow, Vec<WorkstreamId>), CallError> {
        params.check().map_err(invalid_all)?;
        let at_ns = crate::store::now_ns(now)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let exists: bool = tx
            .prepare_cached("SELECT 1 FROM events WHERE bridge_id = ?1 AND id = ?2")?
            .exists(params![params.bridge.as_str(), params.event_id.as_str()])?;
        if !exists {
            return Err(not_found(format!(
                "no event {} on bridge {}",
                params.event_id, params.bridge
            )));
        }
        for ws_id in &params.workstream_ids {
            let ws_exists: bool = tx
                .prepare_cached("SELECT 1 FROM workstreams WHERE id = ?1")?
                .exists([ws_id.as_str()])?;
            if !ws_exists {
                return Err(not_found(format!("no workstream {ws_id}")));
            }
        }

        let current_ws: BTreeSet<String> = {
            let mut stmt = tx.prepare_cached(
                "SELECT workstream_id FROM workstream_events WHERE bridge_id = ?1 AND event_id = ?2",
            )?;
            stmt.query_map(
                params![params.bridge.as_str(), params.event_id.as_str()],
                |r| r.get(0),
            )?
            .collect::<Result<_, _>>()?
        };
        let desired_ws: BTreeSet<String> = params
            .workstream_ids
            .iter()
            .map(|id| id.as_str().to_owned())
            .collect();

        // Remove links no longer desired.
        for old in current_ws.difference(&desired_ws) {
            tx.prepare_cached(
                "DELETE FROM workstream_events
                 WHERE workstream_id = ?1 AND bridge_id = ?2 AND event_id = ?3",
            )?
            .execute(params![
                old,
                params.bridge.as_str(),
                params.event_id.as_str()
            ])?;
        }

        // Insert newly added links with delivered_to_lead = 0.
        let mut wake = Vec::new();
        for ws_id in &params.workstream_ids {
            if insert_workstream_event(
                &tx,
                ws_id,
                params.bridge.as_str(),
                params.event_id.as_str(),
                at_ns,
                "user",
            )? {
                wake.push(ws_id.clone());
                tx.prepare_cached(
                    "UPDATE workstreams SET updated_at = max(updated_at, ?2) WHERE id = ?1",
                )?
                .execute(params![ws_id.as_str(), at_ns])?;
            }
        }

        if !params.workstream_ids.is_empty() {
            // Remove from pending workstream proposals now that the user explicitly linked it.
            tx.prepare_cached(
                "DELETE FROM workstream_proposal_events
                 WHERE bridge_id = ?1 AND event_id = ?2
                   AND proposal_id IN (SELECT id FROM workstream_proposals WHERE state = 'pending')",
            )?
            .execute(params![params.bridge.as_str(), params.event_id.as_str()])?;
            upsert_categorization(
                &tx,
                params.bridge.as_str(),
                params.event_id.as_str(),
                "linked",
                Some("Manually linked"),
                at_ns,
            )?;
        } else {
            // Check if still in a pending proposal; otherwise mark discarded.
            let in_proposal: bool = tx
                .prepare_cached(
                    "SELECT 1 FROM workstream_proposal_events pe
                     JOIN workstream_proposals p ON p.id = pe.proposal_id
                     WHERE pe.bridge_id = ?1 AND pe.event_id = ?2 AND p.state = 'pending' LIMIT 1",
                )?
                .exists(params![params.bridge.as_str(), params.event_id.as_str()])?;
            if !in_proposal {
                upsert_categorization(
                    &tx,
                    params.bridge.as_str(),
                    params.event_id.as_str(),
                    "discarded",
                    Some("Manually unlinked"),
                    at_ns,
                )?;
            }
        }

        let row = event_row(&tx, params.bridge.as_str(), params.event_id.as_str())?
            .ok_or_else(|| StoreError::decode("event", "disappeared during relink"))?;
        tx.commit()?;
        Ok((row, wake))
    }
}
