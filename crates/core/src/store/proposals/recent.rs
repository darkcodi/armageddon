//! A bridge's Recent (plan §4 M4, bridge-settings-full's *Recent*): the calls the daemon made
//! to it, requests and actions, newest first, with who asked and how each ended.
//!
//! - **Requests**, by when they were made. Every request is yours for now: the local API's and
//!   *Scan now*. Agents ask from M6, which records who.
//! - **Actions**, by when their key was reserved, asked by you or by a level (`approvals.by`),
//!   with the bridge's last word. One `expired` or `not_sent` never reached the bridge and is no
//!   call: it is left out.
//! - **The order** is time, then a request before an action, then the id, newest first. The
//!   cursor is `{ns}.{r|a}.{id}`. Each page reads at most `limit + 1` of each kind.

use crate::store::proposals::names_an_item;
use std::cmp::Ordering;

use armageddon_proto::local_api::Cursor;
use armageddon_proto::local_api::proposals::page_limit;
use armageddon_proto::local_api::recent::{
    ActionState, Asker, GetRecent, RecentCall, RecentItem, RecentPage, RequestState,
};
use armageddon_proto::{ActionOutcome, BridgeId, ErrorDetail, IdempotencyKey, Location};
use rusqlite::{Connection, params};
use serde_json::Value;

use super::{CallError, StoreError, checked, invalid, not_found};
use crate::store::Store;
use crate::store::time::from_ns;

/// A bridge's requests before `(?2, ?3)`, newest first: one range of `requests_by_bridge`.
pub(super) const REQUESTS: &str =
    "SELECT request_id, kind, params, state, created_at, sent_at, finished_at, outcome_at, error
     FROM requests WHERE bridge_id = ?1 AND (created_at, request_id) < (?2, ?3)
     ORDER BY created_at DESC, request_id DESC LIMIT ?4";

/// What an action's item is read from, before its `WHERE`: the columns [`action`] reads.
macro_rules! action_rows {
    () => {
        "SELECT a.idempotency_key, a.proposal_id, q.kind, r.payload, q.place, a.state, a.outcome,
            p.by, a.reserved_at, a.settled_at,
            (SELECT min(c.at) FROM action_calls c
             WHERE c.idempotency_key = a.idempotency_key AND c.call = 'post')
     FROM actions a
     JOIN approvals p ON p.idempotency_key = a.idempotency_key
     JOIN proposals q ON q.id = a.proposal_id
     JOIN revisions r ON r.proposal_id = a.proposal_id AND r.n = a.revision
     "
    };
}

/// A bridge's actions that reached it, before `(?2, ?3)`, newest first: one range of
/// `actions_by_bridge`.
pub(super) const ACTIONS: &str = concat!(
    action_rows!(),
    "WHERE a.bridge_id = ?1 AND (a.reserved_at, a.idempotency_key) < (?2, ?3)
       AND a.state NOT IN ('expired', 'not_sent')
     ORDER BY a.reserved_at DESC, a.idempotency_key DESC LIMIT ?4"
);

/// The action `?2` of bridge `?1`, if it reached it: one step of the primary key of `actions`.
pub(super) const ACTION: &str = concat!(
    action_rows!(),
    "WHERE a.idempotency_key = ?2 AND a.bridge_id = ?1
       AND a.state NOT IN ('expired', 'not_sent')"
);

/// Whether a cursor names a request of bridge `?1`: its id and time.
pub(super) const NAMED_REQUEST: &str = "SELECT 1 FROM requests
     WHERE request_id = ?2 AND bridge_id = ?1 AND created_at = ?3";

/// Whether a cursor names an action of bridge `?1`: its key and time.
pub(super) const NAMED_ACTION: &str = "SELECT 1 FROM actions
     WHERE idempotency_key = ?2 AND bridge_id = ?1 AND reserved_at = ?3";

/// Above every id: a cursor at an action takes every request of its time.
const ABOVE_ALL: &str = "\u{10ffff}";

/// Where an item sits in the order, greatest first.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Key {
    at: i64,
    request: bool,
    id: String,
}

impl Ord for Key {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.at, self.request, &self.id).cmp(&(other.at, other.request, &other.id))
    }
}

impl PartialOrd for Key {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Key {
    fn cursor(&self) -> Result<Cursor, StoreError> {
        let kind = if self.request { "r" } else { "a" };
        Cursor::try_from(format!("{}.{kind}.{}", self.at, self.id).as_str())
            .map_err(|e| StoreError::decode("cursor", e))
    }

    fn parse(cursor: &Cursor) -> Option<Self> {
        let mut parts = cursor.as_str().splitn(3, '.');
        let at = parts.next()?.parse().ok()?;
        let request = match parts.next()? {
            "r" => true,
            "a" => false,
            _ => return None,
        };
        let id = parts.next()?.to_owned();
        (!id.is_empty()).then_some(Self { at, request, id })
    }

    /// The bound a request must be below: `(at, id)`.
    fn for_requests(&self) -> (i64, &str) {
        if self.request {
            (self.at, &self.id)
        } else {
            // Below an action of this time: only earlier requests.
            (self.at, "")
        }
    }

    /// The bound an action must be below: `(at, key)`.
    fn for_actions(&self) -> (i64, &str) {
        if self.request {
            // Below a request of this time: every action of it.
            (self.at, ABOVE_ALL)
        } else {
            (self.at, &self.id)
        }
    }
}

fn latency(from: Option<i64>, to: Option<i64>) -> Option<u64> {
    let ns = to?.checked_sub(from?)?;
    u64::try_from(ns / 1_000_000).ok()
}

fn requests(
    conn: &Connection,
    bridge: &str,
    (at, id): (i64, &str),
    limit: i64,
) -> Result<Vec<(Key, RecentItem)>, CallError> {
    let mut stmt = conn.prepare_cached(REQUESTS)?;
    let mut rows = stmt.query(params![bridge, at, id, limit])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let kind: String = row.get(1)?;
        let params: String = row.get(2)?;
        let state: String = row.get(3)?;
        let created_at: i64 = row.get(4)?;
        let sent_at: Option<i64> = row.get(5)?;
        let finished_at: Option<i64> = row.get(6)?;
        let outcome_at: Option<i64> = row.get(7)?;
        let error: Option<String> = row.get(8)?;
        let status = match state.as_str() {
            "created" | "sent" => RequestState::Pending,
            "completed" => RequestState::Completed,
            "failed" | "expired" => RequestState::Failed,
            other => return Err(StoreError::decode("request state", other).into()),
        };
        let error: Option<ErrorDetail> = error
            .map(|e| serde_json::from_str(&e).map_err(|e| StoreError::decode("error", e)))
            .transpose()?;
        let params: Value =
            serde_json::from_str(&params).map_err(|e| StoreError::decode("params", e))?;
        out.push((
            Key {
                at: created_at,
                request: true,
                id: id.clone(),
            },
            RecentItem {
                at: from_ns(created_at),
                by: Asker::You,
                call: RecentCall::Request {
                    id: checked("request id", id)?,
                    kind: checked("request kind", kind)?,
                    params,
                    params_cut: false,
                    status,
                    error,
                    latency_ms: latency(sent_at, outcome_at.or(finished_at)),
                },
            },
        ));
    }
    Ok(out)
}

fn actions(
    conn: &Connection,
    bridge: &str,
    (at, id): (i64, &str),
    limit: i64,
) -> Result<Vec<(Key, RecentItem)>, CallError> {
    let mut stmt = conn.prepare_cached(ACTIONS)?;
    let mut rows = stmt.query(params![bridge, at, id, limit])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(action(row)?);
    }
    Ok(out)
}

/// One row of [`ACTIONS`] or [`ACTION`]: its place in the order, and its item.
fn action(row: &rusqlite::Row<'_>) -> Result<(Key, RecentItem), CallError> {
    let key: String = row.get(0)?;
    let proposal: String = row.get(1)?;
    let kind: String = row.get(2)?;
    let payload: String = row.get(3)?;
    let place: Option<String> = row.get(4)?;
    let state: String = row.get(5)?;
    let outcome: Option<String> = row.get(6)?;
    let by: String = row.get(7)?;
    let reserved_at: i64 = row.get(8)?;
    let settled_at: Option<i64> = row.get(9)?;
    let first_post: Option<i64> = row.get(10)?;
    let status = match state.as_str() {
        "reserved" | "sent" | "accepted" => ActionState::Pending,
        "succeeded" => ActionState::Succeeded,
        "failed" => ActionState::Failed,
        "rejected" => ActionState::Rejected,
        "unknown" => ActionState::Unknown,
        other => return Err(StoreError::decode("action state", other).into()),
    };
    let by = match by.as_str() {
        "you" => Asker::You,
        "countdown" | "auto" => Asker::Policy,
        other => return Err(StoreError::decode("approver", other).into()),
    };
    let outcome: Option<ActionOutcome> = outcome
        .map(|o| serde_json::from_str(&o).map_err(|e| StoreError::decode("outcome", e)))
        .transpose()?;
    let (receipt, error) = match outcome {
        Some(o) => (o.receipt, o.error),
        None => (None, None),
    };
    let place: Option<Location> = place
        .map(|p| serde_json::from_str(&p).map_err(|e| StoreError::decode("place", e)))
        .transpose()?;
    let gist: Value =
        serde_json::from_str(&payload).map_err(|e| StoreError::decode("payload", e))?;
    Ok((
        Key {
            at: reserved_at,
            request: false,
            id: key.clone(),
        },
        RecentItem {
            at: from_ns(reserved_at),
            by,
            call: RecentCall::Action {
                idempotency_key: checked("idempotency key", key)?,
                proposal: checked("proposal id", proposal)?,
                kind: checked("action kind", kind)?,
                gist,
                gist_cut: false,
                place,
                status,
                receipt,
                error,
                latency_ms: latency(first_post, settled_at),
            },
        },
    ))
}

impl Store {
    /// An action of `bridge`'s as Recent shows it, fit: `None` unless it is one of that bridge's
    /// that reached it (Recent leaves out one `expired` or `not_sent`). `bridges.check_action`'s
    /// answer.
    pub fn recent_action(
        &self,
        bridge: &BridgeId,
        key: &IdempotencyKey,
    ) -> Result<Option<RecentItem>, CallError> {
        let mut stmt = self.conn.prepare_cached(ACTION)?;
        let mut rows = stmt.query(params![bridge.as_str(), key.as_str()])?;
        let Some(row) = rows.next()? else {
            return Ok(None);
        };
        let (_, mut item) = action(row)?;
        item.fit();
        Ok(Some(item))
    }

    /// `bridges.recent`: a bridge's requests and actions, newest first, a page at a time.
    /// `not_found` for a bridge not registered; a cursor this store didn't make, or that names
    /// no request or action of this bridge, is `invalid_params` at `before`.
    pub fn recent(&self, params: &GetRecent) -> Result<RecentPage, CallError> {
        let before = match &params.before {
            Some(cursor) => Some(
                Key::parse(cursor)
                    .ok_or_else(|| invalid("before", "not a cursor this daemon gave"))?,
            ),
            None => None,
        };
        let conn = &self.conn;
        let known: bool = conn
            .prepare_cached("SELECT EXISTS (SELECT 1 FROM bridges WHERE bridge_id = ?1)")?
            .query_row([params.bridge.as_str()], |row| row.get(0))?;
        if !known {
            return Err(not_found(format!("no bridge {}", params.bridge)));
        }
        if let Some(key) = &before {
            let query = if key.request {
                NAMED_REQUEST
            } else {
                NAMED_ACTION
            };
            names_an_item(conn, query, params![params.bridge.as_str(), key.id, key.at])?;
        }
        let limit = page_limit(params.limit);
        let take = i64::from(limit) + 1;
        let bridge = params.bridge.as_str();
        let (for_requests, for_actions) = match &before {
            Some(key) => (key.for_requests(), key.for_actions()),
            None => ((i64::MAX, ABOVE_ALL), (i64::MAX, ABOVE_ALL)),
        };
        let mut items = requests(conn, bridge, for_requests, take)?;
        items.extend(actions(conn, bridge, for_actions, take)?);
        items.sort_by(|a, b| b.0.cmp(&a.0));
        let more = items.len() > usize::try_from(limit).unwrap_or(usize::MAX);
        items.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
        let (keys, items): (Vec<Key>, Vec<RecentItem>) = items.into_iter().unzip();
        let mut page = RecentPage { items, next: None };
        let dropped = page.fit();
        if more || dropped > 0 {
            page.next = page
                .items
                .len()
                .checked_sub(1)
                .and_then(|last| keys.get(last))
                .map(Key::cursor)
                .transpose()?;
        }
        Ok(page)
    }
}
