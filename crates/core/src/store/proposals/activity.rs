//! Activity (plan §4 M4): what was done or decided, newest first, each item with its state as it
//! is now, not as it was written ("Reply posted · Sending", then "Sent · answered by Marco").
//!
//! An item is a row of `activity`, appended once and never changed; what it shows is read at
//! once from what it points at:
//! - **`action`**: an approval that reserved its key. Its proposal's brief, with the state that
//!   action gives (a retry's earlier key keeps its own), and who answered its result first
//!   ([`results::answered`](super::results)).
//! - **`disposition`**: a reject or a dismissal. Its proposal's brief as it now stands.
//! - **`source`**: a source fallen behind, its lapse as it now stands: still behind, or ended,
//!   recovered or unwatched (`store::lapses`). It belongs to no workstream.
//! - **`rule`**: a rule change's re-evaluation, or one agent run's arrival-hides for a rule,
//!   carrying its `hidden`, `held` and `shown` counts; its title is read from `rules` as it now
//!   stands. It belongs to no workstream.
//!
//! Nothing writes `event` items yet: an event worth a line comes with triage (M6). `Bridges`
//! lists `source` items, and `Rules` lists `rule` items.
//!
//! An item of an archived workstream is listed only with `archived`.

use crate::store::proposals::names_an_item;
use armageddon_proto::IdempotencyKey;
use armageddon_proto::local_api::activity::{
    ActivityFilter, ActivityItem, ActivityPage, Happened, ListActivity,
};
use armageddon_proto::local_api::proposals::page_limit;
use armageddon_proto::local_api::{ActivityId, Cursor, ProposalId, WorkstreamId};
use rusqlite::{Connection, params};

use super::executor::card_of;
use super::results::answered;
use super::{CallError, StoreError, brief, checked, invalid, load, workstream_title};
use crate::store::time::from_ns;
use crate::store::{Store, now_ns};

/// One page of Activity before seq `?1`, newest first: one range of the primary key.
/// Whether a cursor names an item: any, archived or not, in the filter or not, since an item
/// leaves a filter between pages.
pub(super) const NAMED: &str = "SELECT 1 FROM activity WHERE seq = ?1";

pub(super) const ITEMS: &str =
    "SELECT v.seq, v.id, v.at, v.type, v.proposal_id, v.workstream_id, v.idempotency_key,
            v.rule, v.hidden, v.held, v.shown
     FROM activity v LEFT JOIN workstreams w ON w.id = v.workstream_id
     WHERE v.seq < ?1 AND (?2 OR w.state IS NOT 'archived') AND {filter}
     ORDER BY v.seq DESC LIMIT ?3";

/// The rows `filter` keeps, over `activity v`.
pub(super) fn filter(filter: ActivityFilter) -> &'static str {
    match filter {
        ActivityFilter::All => "1",
        // Sent under your account: every action, approved by you or by a level.
        ActivityFilter::AsYou => "v.type = 'action'",
        // On what an agent drafted.
        ActivityFilter::Agents => {
            "EXISTS (SELECT 1 FROM revisions r WHERE r.proposal_id = v.proposal_id AND r.n = 1
                       AND json_extract(r.author, '$.by') = 'agent')"
        }
        ActivityFilter::Bridges => "v.type = 'source'",
        ActivityFilter::Rules => "v.type = 'rule'",
    }
}

/// One item by its id, as [`ITEMS`] reads it, unless its workstream is archived.
pub(super) const ITEM: &str =
    "SELECT v.seq, v.id, v.at, v.type, v.proposal_id, v.workstream_id, v.idempotency_key,
            v.rule, v.hidden, v.held, v.shown
     FROM activity v LEFT JOIN workstreams w ON w.id = v.workstream_id
     WHERE v.id = ?1 AND w.state IS NOT 'archived'";

/// Every item of one proposal, by `activity_by_proposal`, unless its workstream is archived.
pub(super) const OF_PROPOSAL: &str =
    "SELECT v.seq, v.id, v.at, v.type, v.proposal_id, v.workstream_id, v.idempotency_key,
            v.rule, v.hidden, v.held, v.shown
     FROM activity v LEFT JOIN workstreams w ON w.id = v.workstream_id
     WHERE v.proposal_id = ?1 AND w.state IS NOT 'archived'";

/// Appends one `Happened::Rule` row for `rule_seq` with its counts (`hidden + held + shown > 0`).
pub(super) fn add_rule_activity(
    conn: &Connection,
    rule_seq: i64,
    hidden: u32,
    held: u32,
    shown: u32,
    now: jiff::Timestamp,
) -> Result<ActivityId, StoreError> {
    let id = crate::ids::activity_id(now)?;
    conn.prepare_cached(
        "INSERT INTO activity (id, at, type, rule, hidden, held, shown)
         VALUES (?1, ?2, 'rule', ?3, ?4, ?5, ?6)",
    )?
    .execute(params![
        id.as_str(),
        now_ns(now)?,
        rule_seq,
        hidden,
        held,
        shown
    ])?;
    Ok(id)
}

/// Writes one `Happened::Rule` item per rule for the proposals `run_seq` hid on arrival, and
/// clears its tallies.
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
    let mut ids = Vec::with_capacity(rows.len());
    for (rule_seq, hidden) in rows {
        let hidden = u32::try_from(hidden).map_err(|e| StoreError::decode("rule hidden", e))?;
        ids.push(add_rule_activity(conn, rule_seq, hidden, 0, 0, at)?);
    }
    Ok(ids)
}

fn rule_count(what: &'static str, value: Option<i64>) -> Result<u32, StoreError> {
    let value = value.ok_or_else(|| StoreError::decode(what, "missing count"))?;
    u32::try_from(value).map_err(|e| StoreError::decode(what, e))
}

/// One row of [`ITEMS`], [`ITEM`] or [`OF_PROPOSAL`] as its item now stands, with its seq: an
/// action's or a disposition's proposal as it is now, a source's lapse as it is now, or a rule's
/// counts with its title as it now stands.
fn read_item(
    conn: &Connection,
    row: &rusqlite::Row<'_>,
) -> Result<(i64, ActivityItem), StoreError> {
    let seq: i64 = row.get(0)?;
    let id: ActivityId = checked("activity id", row.get(1)?)?;
    let at = from_ns(row.get(2)?);
    let kind: String = row.get(3)?;
    let proposal: Option<String> = row.get(4)?;
    let workstream: Option<String> = row.get(5)?;
    let key: Option<String> = row.get(6)?;
    let workstream: Option<WorkstreamId> = workstream
        .map(|w| checked("workstream id", w))
        .transpose()?;
    let item = if kind == "source" {
        crate::store::lapses::item(conn, &id)?
    } else if kind == "rule" {
        let rule_seq: i64 = row
            .get::<_, Option<i64>>(7)?
            .ok_or_else(|| StoreError::decode("activity", "a rule item with no rule"))?;
        let hidden = rule_count("rule hidden", row.get(8)?)?;
        let held = rule_count("rule held", row.get(9)?)?;
        let shown = rule_count("rule shown", row.get(10)?)?;
        let rule = crate::store::rules::title_by_seq(conn, rule_seq)?;
        Happened::Rule {
            rule,
            hidden,
            shown,
            held,
        }
    } else {
        let Some(proposal) = proposal else {
            return Err(StoreError::decode("activity", "an item with no proposal"));
        };
        let proposal: ProposalId = checked("proposal id", proposal)?;
        let row = load(conn, &proposal)?
            .ok_or_else(|| StoreError::decode("activity", "its proposal is gone"))?;
        let mut brief = brief(conn, &row)?;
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
    };
    Ok((
        seq,
        ActivityItem {
            id,
            at,
            workstream: workstream_title(conn, workstream.as_ref())?,
            item,
        },
    ))
}

/// A page's cursor: the last item's seq.
fn cursor(seq: i64) -> Result<Cursor, StoreError> {
    Cursor::try_from(seq.to_string().as_str()).map_err(|e| StoreError::decode("cursor", e))
}

impl Store {
    /// `activity.list`: a filter's items, newest first, a page at a time, each as it now
    /// stands. `before` is the `next` of the page before; one this store didn't make, or that
    /// names no item, is `invalid_params` at `before`.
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
            names_an_item(conn, NAMED, [before])?;
        }
        let limit = page_limit(params.limit);
        let mut stmt = conn.prepare_cached(&ITEMS.replace("{filter}", filter(params.filter)))?;
        let mut rows = stmt.query(params![before, params.archived, i64::from(limit) + 1])?;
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

    /// One item of Activity by its id, as a page has it (fit to its bounds): what the
    /// `activity` topic pushes when [`Executed::activity`](crate::effects::Executed::activity)
    /// names it. `None` when there is no such item, or its workstream is archived: the topic's
    /// snapshot leaves those out, and an item it doesn't have is never pushed.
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

    /// Every item of Activity of `proposals`, newest first, each as a page has it: what the
    /// `activity` topic pushes for the proposals a change marked, whose items change with them
    /// (an action's state, a disposition's brief). An archived workstream's items are left out,
    /// as [`Store::activity_item`] leaves them; a proposal asked twice is read once.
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
}
