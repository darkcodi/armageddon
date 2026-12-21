//! Proposals and what the person does with them (plan §3.4, M4): the core half of the local
//! API's `dev.propose` and `proposals.*`.
//!
//! - **One transaction a call.** Each call reads, checks and writes inside one `IMMEDIATE`
//!   transaction on the store's one connection. A refusal returns before anything is written,
//!   and the transaction is dropped, so a refused call leaves the database exactly as it was.
//! - **Time is passed in**, from the daemon's one clock; core never reads one.
//! - **Effects are data**: an approval returns the [`Effect`]s the daemon carries out: the
//!   executor's first `Post` of the bytes stored when the key was reserved ([`executor`]), or
//!   the `WakeAt` of a countdown it began ([`countdown`]). A deferral or a watch returns the
//!   `WakeAt` of when it comes back or ends ([`workstreams`]).
//! - **Workstreams** ([`workstreams`]) link events by exact refs, inside ingest's transaction,
//!   and hold what you watch for, promised and noted.
//! - **Your own event** is matched to the action it is the result of, whichever comes first
//!   ([`results`]); a change to the event a card acts on makes it **stale** ([`stale`]).
//! - **Suggestions** ([`suggest`]): the daemon's own, from playbooks with no model; nothing
//!   approves one into a send.
//! - **Autonomy** ([`autonomy`]) decides what a proposal's level does when it is made, and
//!   whether Approve sends at once or counts down.
//! - **Answers and refusals are proto's local-API types**: a [`ProposalBrief`], a `conflict`
//!   with its [`ProposalConflict`]s, an `invalid_params` at its path. The daemon's API layer
//!   only routes and checks capability.
//!
//! **I1.** An approval covers one revision exactly: its payload, its preconditions, fixed when
//! the revision was made ([`crate::basis`]), and their [`PayloadHash`], which the caller must
//! send as shown. Approving reserves a new key with the whole `POST /v1/actions` body, in JCS,
//! stored once: the database refuses an action row without the approval of that same revision.
//!
//! **I2.** Every approval has a key of its own, and a key is never reused: a retry after
//! `failed` or `expired` is a new approval with a new key.
//!
//! **Approved by policy.** An approval says who made it: you, a countdown or auto. A countdown's
//! approval is made when it begins and reserved under its own key only when it ends; withdrawn
//! (a cancel, a revision, a level, its bridge's removal), it never sends.
//!
//! The rules of each call against each state are [`proposals`](armageddon_proto::local_api::proposals)'
//! docs; the table in `tests/table.rs` checks every one.

mod activity;
mod agent;
mod approve;
mod autonomy;
mod countdown;
mod dispositions;
mod executor;
mod propose;
mod push;
pub use push::PushDraft;
mod read;
mod recent;
pub(in crate::store) mod reeval;
mod removed;
mod results;
mod stale;
mod suggest;
#[cfg(test)]
pub(super) mod tests;
mod workstreams;

pub(in crate::store) use activity::flush_run_hides;
pub use agent::AgentProposed;
pub(super) use autonomy::revision as autonomy_revision;
pub use propose::{NewProposalPrecondition, ProposalExtras};
pub(super) use read::IN_INBOX;
pub(in crate::store) use removed::{
    forget as forget_actions, orphans, sender_changed, withdraw_marked,
};
pub(in crate::store) use results::is_result as is_action_result;
pub(in crate::store) use stale::action_kinds_removed;
pub(in crate::store) use suggest::{needs_settings, withdraw_satisfied_unlink_suggestions};
pub(in crate::store) use workstreams::Arrived;
pub(super) use workstreams::create::subject as link_subject;
pub(super) use workstreams::read::{found, head as search_head};
pub use workstreams::{WATCH_GRACE, WATCH_LIFE};

use armageddon_proto::error::Problem;
use armageddon_proto::local_api::ids::PlaybookId;
use armageddon_proto::local_api::proposals::{
    ActionBrief, Author, Defer, PlaybookRef, ProposalOrigin, Suggestion, What,
};
use armageddon_proto::local_api::workstreams::WorkstreamTitle;
use armageddon_proto::local_api::{
    ActivityId, ApiError, ApiErrorCode, Approver, Cause, ErrorDetails, ProposalBrief,
    ProposalConflict, ProposalId, ProposalState, StateName, WorkstreamId, gist,
};
use armageddon_proto::{
    ActionKind, Actor, BridgeId, IdempotencyKey, Location, PayloadHash, Preconditions, Timestamp,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::time::{from_ns, to_ns};
use super::{StoreError, now_ns};
use crate::effects::Effect;
use crate::token::RandomError;

/// Checks an action's payload against its kind: SPEC §15.2's schema for a standard kind, or the
/// bridge's own `payload_schema` from its hello. The daemon implements it with the schemas it
/// compiled; core never compiles one.
pub trait PayloadCheck {
    /// Every problem, each at its path under `payload` (`payload.text`).
    fn check(
        &self,
        bridge: &BridgeId,
        kind: &ActionKind,
        payload: &Value,
    ) -> Result<(), Vec<Problem>>;
}

/// Why a call didn't do what it asked.
#[derive(Debug, thiserror::Error)]
pub enum CallError {
    /// The call's answer: `not_found`, `invalid_params` or `conflict`, in proto's form. Nothing
    /// was written.
    #[error("{0}")]
    Refused(ApiError),
    /// The database failed; nothing was written. The daemon answers `internal`.
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Random(#[from] RandomError),
}

impl From<rusqlite::Error> for CallError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Store(error.into())
    }
}

/// An approval's answer, and what the daemon must do for it.
#[derive(Clone, Debug, PartialEq)]
pub struct Approved<T> {
    pub answer: T,
    /// What the executor does first for each action approved, in the order of the answer's rows:
    /// its first `Post`, nothing for one the store already shows broken, or the `WakeAt` of a
    /// countdown begun.
    pub effects: Vec<Effect>,
}

// ---------------------------------------------------------------------------------------------
// Refusals.

pub(in crate::store) fn invalid(path: &str, message: impl Into<String>) -> CallError {
    CallError::Refused(ApiError::invalid_params(Some(path.to_owned()), message))
}

/// `invalid_params` with every problem, at the first one's path.
pub(super) fn invalid_all(problems: Vec<Problem>) -> CallError {
    let path = problems.first().map(|p| p.path.clone());
    let message = problems
        .iter()
        .map(|p| format!("{}: {}", p.path, p.message))
        .collect::<Vec<_>>()
        .join("; ");
    CallError::Refused(ApiError::with(
        ApiErrorCode::InvalidParams,
        message,
        ErrorDetails {
            path,
            problems,
            ..ErrorDetails::default()
        },
    ))
}

/// A page's cursor that parsed but names no item of its list: `invalid_params` at `before`,
/// unless `query` (taking `params`) finds the item it names.
pub(in crate::store) fn names_an_item<P: rusqlite::Params>(
    conn: &Connection,
    query: &str,
    params: P,
) -> Result<(), CallError> {
    if conn.prepare_cached(query)?.exists(params)? {
        Ok(())
    } else {
        Err(invalid("before", "names nothing in this list"))
    }
}

pub(super) fn not_found(message: impl Into<String>) -> CallError {
    CallError::Refused(ApiError::new(ApiErrorCode::NotFound, message))
}

fn conflict(conflicts: Vec<ProposalConflict>) -> CallError {
    let message = conflicts
        .iter()
        .map(|c| match c.revision {
            Some(n) => format!("{} is {} at revision {n}", c.id, state_str(c.state)),
            None => format!("{} is {}", c.id, state_str(c.state)),
        })
        .collect::<Vec<_>>()
        .join("; ");
    CallError::Refused(ApiError::with(
        ApiErrorCode::Conflict,
        message,
        ErrorDetails {
            conflicts,
            ..ErrorDetails::default()
        },
    ))
}

/// `invalid_params` at `path` for a suggestion given to a call that sends.
fn suggestion_refused(path: &str) -> CallError {
    invalid(
        path,
        "a suggestion sends nothing: it is accepted or dismissed",
    )
}

// ---------------------------------------------------------------------------------------------
// Rows.

/// What a proposal is: an action at its current revision, or a suggestion.
#[derive(Clone, Debug)]
enum Kind {
    Action {
        bridge: BridgeId,
        kind: ActionKind,
        revision: u32,
    },
    Suggestion(Box<Suggestion>),
}

/// A proposal as its row holds it.
#[derive(Clone, Debug)]
struct Row {
    seq: i64,
    id: ProposalId,
    workstream: Option<WorkstreamId>,
    playbook: Option<PlaybookId>,
    origin: ProposalOrigin,
    created_at: Timestamp,
    about: Option<Actor>,
    place: Option<Location>,
    cause: Option<Cause>,
    why_now: Option<String>,
    what: Kind,
    state: ProposalState,
    orphaned: bool,
}

impl Row {
    fn conflict(&self) -> ProposalConflict {
        ProposalConflict {
            id: self.id.clone(),
            revision: match &self.what {
                Kind::Action { revision, .. } => Some(*revision),
                Kind::Suggestion(_) => None,
            },
            state: self.state.name(),
        }
    }

    fn is_suggestion(&self) -> bool {
        matches!(self.what, Kind::Suggestion(_))
    }
}

const ROW_COLUMNS: &str = "seq, id, workstream_id, created_at, about, place, cause, why_now, \
                           bridge_id, kind, suggestion, revision, state, orphaned, \
                           playbook_id, origin";

fn decode<T>(what: &'static str, text: Option<String>) -> Result<Option<T>, StoreError>
where
    T: DeserializeOwned,
{
    text.map(|text| serde_json::from_str(&text).map_err(|e| StoreError::decode(what, e)))
        .transpose()
}

fn checked<T>(what: &'static str, text: String) -> Result<T, StoreError>
where
    T: for<'a> TryFrom<&'a str>,
    for<'a> <T as TryFrom<&'a str>>::Error: std::fmt::Display,
{
    T::try_from(text.as_str()).map_err(|e| StoreError::decode(what, e))
}

fn read_row(row: &rusqlite::Row<'_>) -> Result<Row, StoreError> {
    let bridge: Option<String> = row.get(8)?;
    let kind: Option<String> = row.get(9)?;
    let suggestion: Option<String> = row.get(10)?;
    let revision: Option<u32> = row.get(11)?;
    let what = match (bridge, kind, revision) {
        (Some(bridge), Some(kind), Some(revision)) => Kind::Action {
            bridge: checked("bridge id", bridge)?,
            kind: checked("action kind", kind)?,
            revision,
        },
        _ => Kind::Suggestion(Box::new(decode("suggestion", suggestion)?.ok_or_else(
            || StoreError::decode("proposal", "neither action nor suggestion"),
        )?)),
    };
    let workstream: Option<String> = row.get(2)?;
    let state: String = row.get(12)?;
    let playbook: Option<String> = row.get(14)?;
    let origin: String = row.get(15)?;
    Ok(Row {
        seq: row.get(0)?,
        id: checked("proposal id", row.get(1)?)?,
        workstream: workstream
            .map(|w| checked("workstream id", w))
            .transpose()?,
        playbook: playbook.map(|p| checked("playbook id", p)).transpose()?,
        origin: parse_origin(&origin)?,
        created_at: from_ns(row.get(3)?),
        about: decode("about", row.get(4)?)?,
        place: decode("place", row.get(5)?)?,
        cause: decode("cause", row.get(6)?)?,
        why_now: row.get(7)?,
        what,
        state: serde_json::from_str(&state).map_err(|e| StoreError::decode("state", e))?,
        orphaned: row.get(13)?,
    })
}

pub(super) fn origin_str(origin: ProposalOrigin) -> &'static str {
    match origin {
        ProposalOrigin::Playbook => "playbook",
        ProposalOrigin::Proactive => "proactive",
        ProposalOrigin::UserChat => "user_chat",
        ProposalOrigin::System => "system",
    }
}

pub(super) fn parse_origin(text: &str) -> Result<ProposalOrigin, StoreError> {
    match text {
        "playbook" => Ok(ProposalOrigin::Playbook),
        "proactive" => Ok(ProposalOrigin::Proactive),
        "user_chat" => Ok(ProposalOrigin::UserChat),
        "system" => Ok(ProposalOrigin::System),
        other => Err(StoreError::decode("proposal origin", other)),
    }
}

pub(super) fn playbook_ref(
    conn: &Connection,
    id: Option<&PlaybookId>,
) -> Result<Option<PlaybookRef>, StoreError> {
    let Some(id) = id else { return Ok(None) };
    let name: Option<String> = conn
        .prepare_cached("SELECT name FROM playbooks WHERE id = ?1")?
        .query_row([id.as_str()], |r| r.get(0))
        .optional()?;
    Ok(name.map(|name| PlaybookRef {
        id: id.clone(),
        name,
    }))
}

fn load(conn: &Connection, id: &ProposalId) -> Result<Option<Row>, StoreError> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {ROW_COLUMNS} FROM proposals WHERE id = ?1"
    ))?;
    let mut rows = stmt.query([id.as_str()])?;
    match rows.next()? {
        Some(row) => Ok(Some(read_row(row)?)),
        None => Ok(None),
    }
}

fn load_or_not_found(conn: &Connection, id: &ProposalId) -> Result<Row, CallError> {
    load(conn, id)?.ok_or_else(|| not_found(format!("no proposal {id}")))
}

/// A revision as stored: its payload and preconditions as they were made, in JCS.
struct Revision {
    payload: Value,
    preconditions: Preconditions,
    /// The preconditions' stored text, copied as is into an edit's revision.
    preconditions_text: String,
    payload_hash: PayloadHash,
    author: Author,
    at: Timestamp,
}

fn revision(conn: &Connection, id: &ProposalId, n: u32) -> Result<Revision, StoreError> {
    let (payload, preconditions_text, hash, author, at): (String, String, String, String, i64) =
        conn.prepare_cached(
            "SELECT payload, preconditions, payload_hash, author, created_at FROM revisions
             WHERE proposal_id = ?1 AND n = ?2",
        )?
        .query_row(params![id.as_str(), n], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        })?;
    read_revision(payload, preconditions_text, &hash, &author, at)
}

fn read_revision(
    payload: String,
    preconditions_text: String,
    hash: &str,
    author: &str,
    at: i64,
) -> Result<Revision, StoreError> {
    Ok(Revision {
        payload: serde_json::from_str(&payload).map_err(|e| StoreError::decode("payload", e))?,
        preconditions: serde_json::from_str(&preconditions_text)
            .map_err(|e| StoreError::decode("preconditions", e))?,
        preconditions_text,
        payload_hash: hash
            .parse()
            .map_err(|_| StoreError::decode("payload hash", hash))?,
        author: serde_json::from_str(author).map_err(|e| StoreError::decode("author", e))?,
        at: from_ns(at),
    })
}

pub(super) fn workstream_title(
    conn: &Connection,
    id: Option<&WorkstreamId>,
) -> Result<Option<WorkstreamTitle>, StoreError> {
    let Some(id) = id else { return Ok(None) };
    let title: Option<String> = conn
        .prepare_cached("SELECT title FROM workstreams WHERE id = ?1")?
        .query_row([id.as_str()], |row| row.get(0))
        .optional()?;
    Ok(title.map(|title| WorkstreamTitle {
        id: id.clone(),
        title,
    }))
}

/// The row as the Inbox shows it, before [`ProposalBrief::fit`]. `needs_you` is the state's.
fn brief(conn: &Connection, row: &Row) -> Result<ProposalBrief, StoreError> {
    let what = match &row.what {
        Kind::Action {
            bridge,
            kind,
            revision: n,
        } => {
            let payload: String = conn
                .prepare_cached("SELECT payload FROM revisions WHERE proposal_id = ?1 AND n = ?2")?
                .query_row(params![row.id.as_str(), n], |r| r.get(0))?;
            let payload: Value =
                serde_json::from_str(&payload).map_err(|e| StoreError::decode("payload", e))?;
            let (gist, gist_cut) = gist(&payload);
            What::Action(ActionBrief {
                bridge: bridge.clone(),
                kind: kind.clone(),
                revision: *n,
                gist,
                gist_cut,
            })
        }
        Kind::Suggestion(suggestion) => What::Suggestion((**suggestion).clone()),
    };
    Ok(ProposalBrief {
        id: row.id.clone(),
        workstream: workstream_title(conn, row.workstream.as_ref())?,
        created_at: row.created_at,
        what,
        about: row.about.clone(),
        place: row.place.clone(),
        cause: row.cause.clone(),
        why_now: row.why_now.clone(),
        needs_you: row.state.needs_you(),
        state: row.state.clone(),
        // The Inbox adds the reason using its clock and time zone.
        breaks_through: None,
        playbook: playbook_ref(conn, row.playbook.as_ref())?,
        origin: row.origin,
    })
}

/// The brief of `id` as it now stands, fit to its bound: a call's answer.
pub(super) fn answer(conn: &Connection, id: &ProposalId) -> Result<ProposalBrief, StoreError> {
    let row = load(conn, id)?.ok_or_else(|| StoreError::decode("proposal", "gone"))?;
    let mut brief = brief(conn, &row)?;
    brief.fit();
    Ok(brief)
}

// ---------------------------------------------------------------------------------------------
// Writes every call shares.

/// What an event `bridge` brought does here, inside ingest's transaction, for every event
/// stored (new, updated or a duplicate) as `rowid`: your own is matched to the action it is the
/// result of, first, so it fires no watch ([`results`]); it joins its workstreams and may fire a
/// watch ([`workstreams`]); a ticket assigned to you may suggest a workstream ([`suggest`]); a
/// change to a card's target stales it ([`stale`]).
pub(in crate::store) fn ingested(
    conn: &Connection,
    bridge: &BridgeId,
    rowid: i64,
    event: &armageddon_proto::Event,
    arrived: Arrived,
    now: jiff::Timestamp,
    out: &mut crate::effects::Executed,
) -> Result<(), StoreError> {
    results::ingested(conn, bridge, rowid, event, arrived, out)?;
    workstreams::ingested(conn, bridge, rowid, event, arrived, now, out)?;
    stale::ingested(conn, bridge, rowid, event, arrived, now, out)
}

/// Moves `id` to `state` at `now`: the state, its name for the indexes, whether it needs you, and
/// a deferral's time for [`Store::next_wake`](crate::store::Store::next_wake), all from the one
/// value. Leaving a deferral until something happens withdraws its watch.
fn set_state(
    conn: &Connection,
    id: &ProposalId,
    state: &ProposalState,
    now: jiff::Timestamp,
) -> Result<(), StoreError> {
    let json = serde_json::to_string(state).map_err(|e| StoreError::decode("state", e))?;
    let deferred_until = match state {
        ProposalState::Deferred {
            until: Defer::Time { at },
        } => Some(ns(*at)?),
        _ => None,
    };
    conn.prepare_cached(
        "UPDATE proposals SET state = ?2, state_name = ?3, needs_you = ?4, state_at = ?5,
           deferred_until = ?6
         WHERE id = ?1",
    )?
    .execute(params![
        id.as_str(),
        json,
        state_str(state.name()),
        state.needs_you(),
        now_ns(now)?,
        deferred_until,
    ])?;
    workstreams::withdraw_watch(conn, id, now)?;
    Ok(())
}

/// What an Activity row records: an approval (with its key), or a disposition.
enum Happened<'a> {
    Action(&'a IdempotencyKey),
    Disposition,
}

/// Appends the Activity row of a decision on `row` if it belongs to a workstream.
fn add_activity(
    conn: &Connection,
    row: &Row,
    happened: Happened<'_>,
    now: jiff::Timestamp,
) -> Result<Option<ActivityId>, CallError> {
    let Some(ws) = &row.workstream else {
        return Ok(None);
    };
    let id = crate::ids::activity_id(now)?;
    let (kind, key) = match happened {
        Happened::Action(key) => ("action", Some(key.as_str())),
        Happened::Disposition => ("disposition", None),
    };
    conn.prepare_cached(
        "INSERT INTO activity (id, at, workstream_id, type, proposal_id, idempotency_key)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    )?
    .execute(params![
        id.as_str(),
        now_ns(now)?,
        ws.as_str(),
        kind,
        row.id.as_str(),
        key
    ])?;
    Ok(Some(id))
}

// ---------------------------------------------------------------------------------------------
// Names as stored.

fn state_str(name: StateName) -> &'static str {
    match name {
        StateName::Pending => "pending",
        StateName::CountingDown => "counting_down",
        StateName::Sending => "sending",
        StateName::Sent => "sent",
        StateName::Failed => "failed",
        StateName::NotSent => "not_sent",
        StateName::Unknown => "unknown",
        StateName::Expired => "expired",
        StateName::Stale => "stale",
        StateName::Deferred => "deferred",
        StateName::Hidden => "hidden",
        StateName::Rejected => "rejected",
        StateName::Dismissed => "dismissed",
        StateName::Accepted => "accepted",
        StateName::Withdrawn => "withdrawn",
    }
}

fn approver_str(by: Approver) -> &'static str {
    match by {
        Approver::You => "you",
        Approver::Countdown => "countdown",
        Approver::Auto => "auto",
    }
}

/// `at` in the store's nanoseconds, or the clock error.
fn ns(at: Timestamp) -> Result<i64, StoreError> {
    to_ns(at).ok_or(StoreError::Clock(at))
}

/// The states an approval takes: pending, a retry after failed or expired, and counting_down,
/// which sends at once. A draft is saved in them too.
const APPROVABLE: [StateName; 4] = [
    StateName::Pending,
    StateName::CountingDown,
    StateName::Failed,
    StateName::Expired,
];
