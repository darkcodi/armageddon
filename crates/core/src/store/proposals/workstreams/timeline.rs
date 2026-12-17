//! A workstream's timeline: its linked events and its decided proposals, newest first, a page at
//! a time (`workstreams.timeline`, and the first page on `workstreams.get`).
//!
//! The two are merged by one order: the time (an event's `occurred_at`, a proposal's decision),
//! then events before decisions at the same time, then the newest row first. A cursor names
//! the last line given in that order, `{ns}.{e|a}.{rowid|seq}`, and the next page starts strictly
//! after it. A run of bots' messages in a row is one line, *Hidden*; a bot's pipeline or other
//! event is a line of its own.
//!
//! The filters: *Messages* is `message.*` events; *As you* is what was sent as you and your own
//! events; *Agents* is the decisions on what an agent drafted; *Pipelines* is `pipeline.*` and
//! `deployment.*` events.

use crate::store::proposals::names_an_item;
use armageddon_proto::local_api::proposals::page_limit;
use armageddon_proto::local_api::workstreams::{
    GetTimeline, TimelineFilter, TimelineItem, TimelinePage,
};
use armageddon_proto::local_api::{Cursor, WorkstreamId};
use rusqlite::{Connection, params};

use super::super::{CallError, ROW_COLUMNS, brief, invalid, not_found, read_row};
use super::read::found;
use super::{at, exists};
use crate::store::{Store, StoreError};

/// Events come before decisions at the same time.
const EVENT: u8 = 1;
const ACTION: u8 = 0;

/// A line's place in the order: compared as a tuple, the greatest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(in crate::store::proposals) struct Key {
    at: i64,
    rank: u8,
    id: i64,
}

impl Key {
    fn cursor(self) -> Result<Cursor, StoreError> {
        let stream = if self.rank == EVENT { 'e' } else { 'a' };
        Cursor::try_from(format!("{}.{stream}.{}", self.at, self.id).as_str())
            .map_err(|e| StoreError::decode("cursor", e))
    }

    fn parse(cursor: &Cursor) -> Option<Self> {
        let mut parts = cursor.as_str().splitn(3, '.');
        let at = parts.next()?.parse().ok()?;
        let rank = match parts.next()? {
            "e" => EVENT,
            "a" => ACTION,
            _ => return None,
        };
        let id = parts.next()?.parse().ok()?;
        Some(Self { at, rank, id })
    }

    /// Where the events' stream continues: `(occurred_at, rowid) < (at, id)`.
    fn events_before(self) -> (i64, i64) {
        match self.rank {
            EVENT => (self.at, self.id),
            // After a decision at `at`, every event at `at` was already given.
            _ => (self.at, i64::MIN),
        }
    }

    /// Where the decisions' stream continues: `(state_at, seq) < (at, id)`.
    fn actions_before(self) -> (i64, i64) {
        match self.rank {
            ACTION => (self.at, self.id),
            // After an event at `at`, every decision at `at` is still to come.
            _ => (self.at, i64::MAX),
        }
    }
}

/// One row of either stream.
enum Row {
    Event {
        key: Key,
        bot: bool,
        item: TimelineItem,
    },
    Action {
        key: Key,
        item: TimelineItem,
    },
}

impl Row {
    fn key(&self) -> Key {
        match self {
            Self::Event { key, .. } | Self::Action { key, .. } => *key,
        }
    }
}

/// Whether a cursor names an event linked to workstream `?1`, by its link, which is never
/// removed. Not by its time: a revision moves an event's `occurred_at` between pages, and the
/// page goes on from the cursor's position as it was given.
pub(in crate::store::proposals) const NAMED_EVENT: &str =
    "SELECT 1 FROM workstream_events WHERE workstream_id = ?1 AND event = ?2";

/// Whether a cursor names a proposal of workstream `?1`, by its seq, in any state: a proposal
/// never moves to another workstream, and every move of its state rewrites its `state_at` (a
/// restore between pages, say), so the time isn't what names it.
pub(in crate::store::proposals) const NAMED_ACTION: &str =
    "SELECT 1 FROM proposals WHERE seq = ?2 AND workstream_id = ?1";

/// The linked events after `before`, newest first: one range of `workstream_events_by_time`.
pub(in crate::store::proposals) const EVENTS: &str =
    "SELECT e.bridge_id, e.event, e.received_at, e.revised_at,
                                   e.seen_at, e.observed_at, e.revision, e.late,
                                   w.occurred_at, w.event,
                                   e.kind LIKE 'message.%'
                                     AND coalesce(json_extract(e.event, '$.actor.is_bot'), 0)
                                 FROM workstream_events w JOIN events e ON e.rowid = w.event
                                 WHERE w.workstream_id = ?1 AND (w.occurred_at, w.event) < (?2, ?3)
                                   AND {filter}
                                   AND NOT EXISTS (SELECT 1 FROM action_results r
                                                   WHERE r.event = w.event)
                                 ORDER BY w.occurred_at DESC, w.event DESC LIMIT ?4";

/// The decided proposals after `before`, newest first: one range of
/// `proposals_decided_by_workstream`.
pub(in crate::store::proposals) const ACTIONS: &str =
    "SELECT {ROW_COLUMNS}, state_at FROM proposals p
                                  WHERE workstream_id = ?1
                                    AND state_name IN ('sent', 'rejected', 'dismissed', 'accepted')
                                    AND (state_at, seq) < (?2, ?3) AND {filter}
                                  ORDER BY state_at DESC, seq DESC LIMIT ?4";

pub(in crate::store::proposals) fn event_filter(filter: TimelineFilter) -> &'static str {
    match filter {
        TimelineFilter::All => "1",
        TimelineFilter::Messages => "e.kind LIKE 'message.%'",
        TimelineFilter::AsYou => "json_extract(e.event, '$.actor.is_me') = 1",
        TimelineFilter::Agents => "0",
        TimelineFilter::Pipelines => "(e.kind LIKE 'pipeline.%' OR e.kind LIKE 'deployment.%')",
    }
}

pub(in crate::store::proposals) fn action_filter(filter: TimelineFilter) -> &'static str {
    match filter {
        TimelineFilter::All => "1",
        TimelineFilter::AsYou => "state_name = 'sent'",
        TimelineFilter::Agents => {
            "EXISTS (SELECT 1 FROM revisions r WHERE r.proposal_id = p.id AND r.n = 1
                       AND json_extract(r.author, '$.by') = 'agent')"
        }
        TimelineFilter::Messages | TimelineFilter::Pipelines => "0",
    }
}

/// A page of at most `lines` lines after `before`, the key of each line's last row, and
/// whether more follow.
pub(super) struct Page {
    pub items: Vec<TimelineItem>,
    keys: Vec<Key>,
    pub more: bool,
}

pub(super) fn page(
    conn: &Connection,
    id: &WorkstreamId,
    filter: TimelineFilter,
    before: Option<Key>,
    lines: usize,
) -> Result<Page, StoreError> {
    let before = before.unwrap_or(Key {
        at: i64::MAX,
        rank: EVENT,
        id: i64::MAX,
    });
    let batch = i64::try_from(lines).unwrap_or(i64::MAX).saturating_add(1);
    let mut events = Stream::new(EVENT, before.events_before(), batch);
    let mut actions = Stream::new(ACTION, before.actions_before(), batch);
    let next = |events: &mut Stream, actions: &mut Stream| -> Result<Option<Row>, StoreError> {
        let e = events.peek(conn, id, filter)?.map(Row::key);
        let a = actions.peek(conn, id, filter)?.map(Row::key);
        Ok(match (e, a) {
            (Some(e), Some(a)) if a > e => actions.take(),
            (Some(_), _) => events.take(),
            (None, Some(_)) => actions.take(),
            (None, None) => None,
        })
    };

    let mut items = Vec::new();
    let mut keys = Vec::new();
    while items.len() < lines {
        let Some(row) = next(&mut events, &mut actions)? else {
            break;
        };
        match row {
            Row::Event { key, bot: true, .. } => {
                // The whole run is one line, however many rows it takes: a run is never split
                // where a fetch ended.
                let mut count: u32 = 1;
                let mut last = key;
                loop {
                    let e = events.peek(conn, id, filter)?;
                    let bot = matches!(e, Some(Row::Event { bot: true, .. }));
                    let after = e.map(Row::key);
                    let a = actions.peek(conn, id, filter)?.map(Row::key);
                    if !bot || a.is_some_and(|a| after.is_some_and(|e| a > e)) {
                        break;
                    }
                    let Some(row) = events.take() else { break };
                    count = count.saturating_add(1);
                    last = row.key();
                }
                items.push(TimelineItem::Hidden {
                    count,
                    at: at(key.at),
                });
                keys.push(last);
            }
            Row::Event { key, item, .. } | Row::Action { key, item } => {
                items.push(item);
                keys.push(key);
            }
        }
    }
    let more =
        events.peek(conn, id, filter)?.is_some() || actions.peek(conn, id, filter)?.is_some();
    Ok(Page { items, keys, more })
}

/// One of the two streams, read a batch at a time as the page needs it.
struct Stream {
    rank: u8,
    /// Where the next batch starts: strictly before this `(time, id)`.
    before: (i64, i64),
    batch: i64,
    rows: std::collections::VecDeque<Row>,
    done: bool,
}

impl Stream {
    fn new(rank: u8, before: (i64, i64), batch: i64) -> Self {
        Self {
            rank,
            before,
            batch,
            rows: std::collections::VecDeque::new(),
            done: false,
        }
    }

    fn take(&mut self) -> Option<Row> {
        self.rows.pop_front()
    }

    fn peek(
        &mut self,
        conn: &Connection,
        id: &WorkstreamId,
        filter: TimelineFilter,
    ) -> Result<Option<&Row>, StoreError> {
        if self.rows.is_empty() && !self.done {
            self.fill(conn, id, filter)?;
        }
        Ok(self.rows.front())
    }

    fn fill(
        &mut self,
        conn: &Connection,
        id: &WorkstreamId,
        filter: TimelineFilter,
    ) -> Result<(), StoreError> {
        let (at_ns, last) = self.before;
        let mut read = 0;
        if self.rank == EVENT {
            let mut stmt =
                conn.prepare_cached(&EVENTS.replace("{filter}", event_filter(filter)))?;
            let mut rows = stmt.query(params![id.as_str(), at_ns, last, self.batch])?;
            while let Some(row) = rows.next()? {
                let key = Key {
                    at: row.get(8)?,
                    rank: EVENT,
                    id: row.get(9)?,
                };
                let bot: bool = row.get(10)?;
                self.rows.push_back(Row::Event {
                    key,
                    bot,
                    item: TimelineItem::Event { event: found(row)? },
                });
                read += 1;
            }
        } else {
            let query = ACTIONS
                .replace("{ROW_COLUMNS}", ROW_COLUMNS)
                .replace("{filter}", action_filter(filter));
            let mut stmt = conn.prepare_cached(&query)?;
            let mut rows = stmt.query(params![id.as_str(), at_ns, last, self.batch])?;
            while let Some(row) = rows.next()? {
                let proposal = read_row(row)?;
                let key = Key {
                    at: row.get("state_at")?,
                    rank: ACTION,
                    id: proposal.seq,
                };
                self.rows.push_back(Row::Action {
                    key,
                    item: TimelineItem::Action {
                        proposal: brief(conn, &proposal)?,
                    },
                });
                read += 1;
            }
        }
        if let Some(last) = self.rows.back() {
            let key = last.key();
            self.before = (key.at, key.id);
        }
        self.done = read < self.batch;
        Ok(())
    }
}

impl Store {
    /// `workstreams.timeline`: older lines, newest first, by a filter. `before` is the `next` of
    /// the page before; one this store didn't make, or that names no line of this workstream
    /// (an event linked to it, or a proposal of it, whatever its time now), is `invalid_params`
    /// at `before`. A line that moved since pages on from where the cursor put it. `not_found`
    /// for an unknown id.
    pub fn timeline(&self, params: &GetTimeline) -> Result<TimelinePage, CallError> {
        let before = match &params.before {
            Some(cursor) => Some(
                Key::parse(cursor)
                    .ok_or_else(|| invalid("before", "not a cursor this daemon gave"))?,
            ),
            None => None,
        };
        if !exists(&self.conn, &params.id)? {
            return Err(not_found(format!("no workstream {}", params.id)));
        }
        if let Some(key) = before {
            let query = if key.rank == EVENT {
                NAMED_EVENT
            } else {
                NAMED_ACTION
            };
            names_an_item(&self.conn, query, params![params.id.as_str(), key.id])?;
        }
        let lines = usize::try_from(page_limit(params.limit)).unwrap_or(usize::MAX);
        let found = page(&self.conn, &params.id, params.filter, before, lines)?;
        let keys = found.keys;
        let mut page = TimelinePage {
            items: found.items,
            next: None,
        };
        let dropped = page.fit();
        if found.more || dropped > 0 {
            page.next = page
                .items
                .len()
                .checked_sub(1)
                .and_then(|last| keys.get(last))
                .map(|key| key.cursor())
                .transpose()?;
        }
        Ok(page)
    }
}
