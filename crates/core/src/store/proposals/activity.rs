//! Workstream-scoped Activity: what was done or decided inside a workstream, newest first.
//!
//! Each item is a row of `activity` with a required `workstream_id`, appended once and never
//! changed. What it shows is read live from what it points at:
//! - **`action`**: an approval that reserved its key.
//! - **`disposition`**: a reject, dismissal, or accepted suggestion.
//! - **`event`**: a linked event.
//! - **`subagent`**: a subagent session spawned or changing state inside the workstream.
//! - **`workstream_change`**: a change to the workstream (folders, promises, title, etc.).
//! - **`rule`**: a rule change's re-evaluation or agent-run arrival hides.

use crate::store::proposals::names_an_item;
use armageddon_proto::IdempotencyKey;
use armageddon_proto::local_api::activity::{
    ActivityFilter, ActivityItem, ActivityPage, Happened, ListActivity,
};
use armageddon_proto::local_api::ids::{PlaybookId, SessionId};
use armageddon_proto::local_api::proposals::{PlaybookRef, page_limit};
use armageddon_proto::local_api::{ActivityId, Cursor, ProposalId, WorkstreamId};
use rusqlite::{Connection, OptionalExtension, params};

use super::executor::card_of;
use super::results::answered;
use super::workstreams::read::found;
use super::{CallError, StoreError, brief, checked, invalid, load, workstream_title};
use crate::store::events::EVENT_COLUMNS;
use crate::store::time::from_ns;
use crate::store::{Store, now_ns};

pub(super) const NAMED: &str = "SELECT 1 FROM activity WHERE seq = ?1 AND workstream_id = ?2";

pub(super) const ITEMS: &str =
    "SELECT v.seq, v.id, v.at, v.workstream_id, v.type, v.proposal_id, v.idempotency_key,
            v.bridge_id, v.event_id, v.session_id, v.summary,
            v.rule, v.hidden, v.held, v.shown
     FROM activity v
     JOIN workstreams w ON w.id = v.workstream_id
     WHERE v.workstream_id = ?1 AND v.seq < ?2 AND (?3 OR w.state IS NOT 'archived') AND {filter}
     ORDER BY v.seq DESC LIMIT ?4";

pub(super) fn filter(filter: ActivityFilter) -> &'static str {
    match filter {
        ActivityFilter::All => "1",
        ActivityFilter::AsYou => "v.type = 'action'",
        ActivityFilter::Agents => {
            "(v.type = 'subagent' OR EXISTS (
                SELECT 1 FROM revisions r WHERE r.proposal_id = v.proposal_id AND r.n = 1
                  AND json_extract(r.author, '$.by') IN ('lead', 'subagent')))"
        }
        ActivityFilter::Rules => "v.type = 'rule'",
    }
}

pub(super) const ITEM: &str =
    "SELECT v.seq, v.id, v.at, v.workstream_id, v.type, v.proposal_id, v.idempotency_key,
            v.bridge_id, v.event_id, v.session_id, v.summary,
            v.rule, v.hidden, v.held, v.shown
     FROM activity v
     JOIN workstreams w ON w.id = v.workstream_id
     WHERE v.id = ?1 AND w.state IS NOT 'archived'";

pub(super) const OF_PROPOSAL: &str =
    "SELECT v.seq, v.id, v.at, v.workstream_id, v.type, v.proposal_id, v.idempotency_key,
            v.bridge_id, v.event_id, v.session_id, v.summary,
            v.rule, v.hidden, v.held, v.shown
     FROM activity v
     JOIN workstreams w ON w.id = v.workstream_id
     WHERE v.proposal_id = ?1 AND w.state IS NOT 'archived'";

/// Appends one `Happened::WorkstreamChange` activity row inside the caller's transaction.
pub(in crate::store) fn add_workstream_change_activity(
    conn: &Connection,
    workstream_id: &WorkstreamId,
    summary: &str,
    now: jiff::Timestamp,
) -> Result<ActivityId, StoreError> {
    let id = crate::ids::activity_id(now)?;
    conn.prepare_cached(
        "INSERT INTO activity (id, at, workstream_id, type, summary)
         VALUES (?1, ?2, ?3, 'workstream_change', ?4)",
    )?
    .execute(params![
        id.as_str(),
        now_ns(now)?,
        workstream_id.as_str(),
        summary
    ])?;
    Ok(id)
}

/// Appends one `Happened::Subagent` activity row inside the caller's transaction.
pub(in crate::store) fn add_subagent_activity(
    conn: &Connection,
    workstream_id: &WorkstreamId,
    session_id: &SessionId,
    now: jiff::Timestamp,
) -> Result<ActivityId, StoreError> {
    let id = crate::ids::activity_id(now)?;
    conn.prepare_cached(
        "INSERT INTO activity (id, at, workstream_id, type, session_id)
         VALUES (?1, ?2, ?3, 'subagent', ?4)",
    )?
    .execute(params![
        id.as_str(),
        now_ns(now)?,
        workstream_id.as_str(),
        session_id.as_str()
    ])?;
    Ok(id)
}

/// Appends one `Happened::Rule` row for `rule_seq` scoped to `workstream_id`.
pub(super) fn add_rule_activity(
    conn: &Connection,
    workstream_id: &WorkstreamId,
    rule_seq: i64,
    hidden: u32,
    held: u32,
    shown: u32,
    now: jiff::Timestamp,
) -> Result<ActivityId, StoreError> {
    let id = crate::ids::activity_id(now)?;
    conn.prepare_cached(
        "INSERT INTO activity (id, at, workstream_id, type, rule, hidden, held, shown)
         VALUES (?1, ?2, ?3, 'rule', ?4, ?5, ?6, ?7)",
    )?
    .execute(params![
        id.as_str(),
        now_ns(now)?,
        workstream_id.as_str(),
        rule_seq,
        hidden,
        held,
        shown
    ])?;
    Ok(id)
}

/// Writes `Happened::Rule` items for proposals `run_seq` hid on arrival if the run belongs to a
/// workstream, and clears its tallies.
pub(in crate::store) fn flush_run_hides(
    conn: &Connection,
    run_seq: i64,
    at: jiff::Timestamp,
) -> Result<Vec<ActivityId>, StoreError> {
    let rows: Vec<(i64, i64)> = {
        let mut stmt = conn.prepare_cached(
            "SELECT rule, hidden FROM agent_rule_hides WHERE run_seq = ?1 ORDER BY rule",
        )?;
        stmt.query_map([run_seq], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?
    };
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    conn.prepare_cached("DELETE FROM agent_rule_hides WHERE run_seq = ?1")?
        .execute([run_seq])?;
    let ws: Option<String> = conn
        .prepare_cached(
            "SELECT s.workstream_id FROM agent_runs r
             JOIN agent_sessions s ON s.seq = r.session_seq
             WHERE r.seq = ?1",
        )?
        .query_row([run_seq], |r| r.get(0))
        .optional()?
        .flatten();
    let Some(ws_raw) = ws else {
        return Ok(Vec::new());
    };
    let ws_id: WorkstreamId = checked("workstream id", ws_raw)?;
    let mut ids = Vec::with_capacity(rows.len());
    for (rule_seq, hidden) in rows {
        let hidden = u32::try_from(hidden).map_err(|e| StoreError::decode("rule hidden", e))?;
        ids.push(add_rule_activity(conn, &ws_id, rule_seq, hidden, 0, 0, at)?);
    }
    Ok(ids)
}

fn rule_count(what: &'static str, value: Option<i64>) -> Result<u32, StoreError> {
    let value = value.ok_or_else(|| StoreError::decode(what, "missing count"))?;
    u32::try_from(value).map_err(|e| StoreError::decode(what, e))
}

fn read_item(
    conn: &Connection,
    row: &rusqlite::Row<'_>,
) -> Result<(i64, ActivityItem), StoreError> {
    let seq: i64 = row.get(0)?;
    let id: ActivityId = checked("activity id", row.get(1)?)?;
    let at = from_ns(row.get(2)?);
    let workstream_id: WorkstreamId = checked("workstream id", row.get(3)?)?;
    let kind: String = row.get(4)?;
    let proposal: Option<String> = row.get(5)?;
    let key: Option<String> = row.get(6)?;
    let bridge_id: Option<String> = row.get(7)?;
    let event_id: Option<String> = row.get(8)?;
    let session_id: Option<String> = row.get(9)?;
    let summary: Option<String> = row.get(10)?;

    let item = match kind.as_str() {
        "rule" => {
            let rule_seq: i64 = row
                .get::<_, Option<i64>>(11)?
                .ok_or_else(|| StoreError::decode("activity", "a rule item with no rule"))?;
            let hidden = rule_count("rule hidden", row.get(12)?)?;
            let held = rule_count("rule held", row.get(13)?)?;
            let shown = rule_count("rule shown", row.get(14)?)?;
            let rule = crate::store::rules::title_by_seq(conn, rule_seq)?;
            Happened::Rule {
                rule,
                hidden,
                shown,
                held,
            }
        }
        "workstream_change" => Happened::WorkstreamChange {
            summary: summary.unwrap_or_default(),
        },
        "subagent" => {
            let raw_session = session_id
                .ok_or_else(|| StoreError::decode("activity", "subagent item with no session"))?;
            let session: SessionId = checked("session id", raw_session)?;
            let (label, pb_id, pb_name, state_json): (
                Option<String>,
                Option<String>,
                Option<String>,
                String,
            ) = conn
                .prepare_cached(
                    "SELECT s.label, s.playbook_id, pb.name, s.state
                     FROM agent_sessions s
                     LEFT JOIN playbooks pb ON pb.id = s.playbook_id
                     WHERE s.id = ?1",
                )?
                .query_row([session.as_str()], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                })?;
            let playbook = match (pb_id, pb_name) {
                (Some(id), Some(name)) => Some(PlaybookRef {
                    id: checked::<PlaybookId>("playbook id", id)?,
                    name,
                }),
                _ => None,
            };
            let state = serde_json::from_str(&state_json)
                .map_err(|e| StoreError::decode("session state", e))?;
            Happened::Subagent {
                session,
                label: label.unwrap_or_else(|| "Subagent".to_owned()),
                playbook,
                state,
            }
        }
        "event" => {
            let (Some(b), Some(eid)) = (bridge_id, event_id) else {
                return Err(StoreError::decode(
                    "activity",
                    "event item missing bridge/event",
                ));
            };
            let sql = format!(
                "SELECT {EVENT_COLUMNS} FROM events e WHERE e.bridge_id = ?1 AND e.id = ?2"
            );
            let event = conn
                .prepare_cached(&sql)?
                .query_row(params![b, eid], |r| Ok(found(r)))??;
            Happened::Event { event }
        }
        "action" | "disposition" => {
            let Some(proposal) = proposal else {
                return Err(StoreError::decode("activity", "an item with no proposal"));
            };
            let proposal: ProposalId = checked("proposal id", proposal)?;
            let prow = load(conn, &proposal)?
                .ok_or_else(|| StoreError::decode("activity", "its proposal is gone"))?;
            let mut brief = brief(conn, &prow)?;
            match (kind.as_str(), key) {
                ("action", Some(key)) => {
                    let key: IdempotencyKey = checked("idempotency key", key)?;
                    if let Some(state) = card_of(conn, &key)? {
                        brief.needs_you = state.needs_you();
                        brief.state = state;
                    }
                    Happened::Action {
                        proposal: brief,
                        answered: answered(conn, &key)?,
                    }
                }
                ("disposition", None) => Happened::Disposition { proposal: brief },
                _ => return Err(StoreError::decode("activity", kind)),
            }
        }
        other => return Err(StoreError::decode("activity", other)),
    };

    let workstream = workstream_title(conn, Some(&workstream_id))?;
    Ok((
        seq,
        ActivityItem {
            id,
            at,
            workstream_id,
            workstream,
            item,
        },
    ))
}

fn cursor(seq: i64) -> Result<Cursor, StoreError> {
    Cursor::try_from(seq.to_string().as_str()).map_err(|e| StoreError::decode("cursor", e))
}

impl Store {
    /// `activity.list`: newest first, strictly scoped to `params.workstream_id`.
    pub fn activity(&self, params: &ListActivity) -> Result<ActivityPage, CallError> {
        let before = match &params.before {
            Some(cursor) => cursor
                .as_str()
                .parse::<i64>()
                .map_err(|_| invalid("before", "not a cursor this daemon gave"))?,
            None => i64::MAX,
        };
        let conn = &self.conn;
        if params.before.is_some() {
            names_an_item(conn, NAMED, params![before, params.workstream_id.as_str()])?;
        }
        let limit = page_limit(params.limit);
        let mut stmt = conn.prepare_cached(&ITEMS.replace("{filter}", filter(params.filter)))?;
        let mut rows = stmt.query(params![
            params.workstream_id.as_str(),
            before,
            params.archived,
            i64::from(limit) + 1
        ])?;
        let mut seqs = Vec::new();
        let mut items = Vec::new();
        while let Some(row) = rows.next()? {
            let (seq, item) = read_item(conn, row)?;
            seqs.push(seq);
            items.push(item);
        }
        let more = items.len() > usize::try_from(limit).unwrap_or(usize::MAX);
        if more {
            items.pop();
        }
        let mut page = ActivityPage { items, next: None };
        let dropped = page.fit();
        if more || dropped > 0 {
            page.next = page
                .items
                .len()
                .checked_sub(1)
                .and_then(|last| seqs.get(last))
                .map(|seq| cursor(*seq))
                .transpose()?;
        }
        Ok(page)
    }

    pub fn activity_item(&self, id: &ActivityId) -> Result<Option<ActivityItem>, StoreError> {
        let mut stmt = self.conn.prepare_cached(ITEM)?;
        let mut rows = stmt.query([id.as_str()])?;
        let Some(row) = rows.next()? else {
            return Ok(None);
        };
        let (_, mut item) = read_item(&self.conn, row)?;
        item.fit();
        Ok(Some(item))
    }

    pub fn activity_of(&self, proposals: &[ProposalId]) -> Result<Vec<ActivityItem>, StoreError> {
        let asked: std::collections::BTreeSet<&str> =
            proposals.iter().map(ProposalId::as_str).collect();
        let mut stmt = self.conn.prepare_cached(OF_PROPOSAL)?;
        let mut found = Vec::new();
        for proposal in asked {
            let mut rows = stmt.query([proposal])?;
            while let Some(row) = rows.next()? {
                let (seq, mut item) = read_item(&self.conn, row)?;
                item.fit();
                found.push((seq, item));
            }
        }
        found.sort_by_key(|(seq, _)| std::cmp::Reverse(*seq));
        Ok(found.into_iter().map(|(_, item)| item).collect())
    }

    /// Appends a `Happened::WorkstreamChange` item directly.
    pub fn record_workstream_change(
        &mut self,
        workstream_id: &WorkstreamId,
        summary: &str,
        now: jiff::Timestamp,
    ) -> Result<ActivityId, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let id = add_workstream_change_activity(&tx, workstream_id, summary, now)?;
        tx.commit()?;
        Ok(id)
    }

    /// Appends a `Happened::Subagent` item directly.
    pub fn record_subagent_activity(
        &mut self,
        workstream_id: &WorkstreamId,
        session_id: &SessionId,
        now: jiff::Timestamp,
    ) -> Result<ActivityId, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let id = add_subagent_activity(&tx, workstream_id, session_id, now)?;
        tx.commit()?;
        Ok(id)
    }
}
