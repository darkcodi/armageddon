//! Activity (plan §4 M4): what was done or decided, newest first, each item with its state as it
//! is now, not as it was written ("Reply posted · Sending", then "Sent · answered by Marco").
//!
//! An item is a row of `activity`, appended once and never changed; what it shows is read at
//! once from what it points at:
//! - **`action`**: an approval that reserved its key. Its proposal's brief, with the state that
//!   action gives (a retry's earlier key keeps its own), and who answered its result first
//!   ([`results::answered`](super::results)).
//! - **`disposition`**: a reject or a dismissal. Its proposal's brief as it now stands.
//!
//! Nothing writes `event` or `source` items yet: an event worth a line comes with triage (M6),
//! a source falling behind with the scheduler's health loop. `Bridges` lists `source` items and
//! `Rules` the rules applied (M9), so both are empty for now.
//!
//! An item of an archived workstream is listed only with `archived`.

use armageddon_proto::IdempotencyKey;
use armageddon_proto::local_api::activity::{
    ActivityFilter, ActivityItem, ActivityPage, Happened, ListActivity,
};
use armageddon_proto::local_api::proposals::page_limit;
use armageddon_proto::local_api::{ActivityId, Cursor, ProposalId, WorkstreamId};
use rusqlite::params;

use super::executor::card_of;
use super::results::answered;
use super::{CallError, StoreError, brief, checked, invalid, load, workstream_title};
use crate::store::Store;
use crate::store::time::from_ns;

/// One page of Activity before seq `?1`, newest first: one range of the primary key.
pub(super) const ITEMS: &str =
    "SELECT v.seq, v.id, v.at, v.type, v.proposal_id, v.workstream_id, v.idempotency_key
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
        // Rules applied arrive with M9, as items of their own type.
        ActivityFilter::Rules => "v.type = 'rule'",
    }
}

/// A page's cursor: the last item's seq.
fn cursor(seq: i64) -> Result<Cursor, StoreError> {
    Cursor::try_from(seq.to_string().as_str()).map_err(|e| StoreError::decode("cursor", e))
}

impl Store {
    /// `activity.list`: a filter's items, newest first, a page at a time, each as it now
    /// stands. `before` is the `next` of the page before; one this store didn't make is
    /// `invalid_params` at `before`.
    pub fn activity(&self, params: &ListActivity) -> Result<ActivityPage, CallError> {
        let before = match &params.before {
            Some(cursor) => cursor
                .as_str()
                .parse::<i64>()
                .map_err(|_| invalid("before", "not a cursor this daemon gave"))?,
            None => i64::MAX,
        };
        let limit = page_limit(params.limit);
        let conn = &self.conn;
        let mut stmt = conn.prepare_cached(&ITEMS.replace("{filter}", filter(params.filter)))?;
        let mut rows = stmt.query(params![before, params.archived, i64::from(limit) + 1])?;
        let mut seqs = Vec::new();
        let mut items = Vec::new();
        while let Some(row) = rows.next()? {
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
            let Some(proposal) = proposal else {
                return Err(StoreError::decode("activity", "an item with no proposal").into());
            };
            let proposal: ProposalId = checked("proposal id", proposal)?;
            let row = load(conn, &proposal)?
                .ok_or_else(|| StoreError::decode("activity", "its proposal is gone"))?;
            let mut brief = brief(conn, &row)?;
            let item = match (kind.as_str(), key) {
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
                _ => return Err(StoreError::decode("activity", kind).into()),
            };
            seqs.push(seq);
            items.push(ActivityItem {
                id,
                at,
                workstream: workstream_title(conn, workstream.as_ref())?,
                item,
            });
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
}
