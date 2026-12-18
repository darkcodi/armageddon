//! The executor: an approved action from its reserved key to its final outcome (SPEC §12.6,
//! §17.2, plan §3.4).
//!
//! Every call is one `IMMEDIATE` transaction that takes `now`, writes the action's new state
//! **and the call it is about to make**, and returns them as [`Executed`]. So a crash anywhere
//! resumes from the store alone ([`Store::resume`](crate::store::Store::resume)).
//!
//! - **One call in flight per key.** `call` numbers them; an answer quotes its number, and one
//!   for any other call (it died in a crash, or the action moved on) changes nothing.
//! - **The same bytes every time.** A Post carries the body stored at reservation, read back.
//! - **The same sender every time.** After removal or sender change the executor starts no Post or Get
//!   for the old key. A bridge added back under the same id with its outbox intact can still
//!   push a queued outcome for that key ([`outcomes`]).
//! - **Before every Post:** never at or after the deadline, and never when what the store
//!   already knows breaks a precondition ([`check`]).
//! - **A Post with no answer** is never assumed lost: a Get follows. `404` within the deadline
//!   sends the same bytes again, up to five Posts that may have reached the bridge, within 10
//!   minutes of the first. A Post whose connection was never made reached nothing: it doesn't
//!   count, and is tried again until the deadline.
//! - **When the window closes** with no answer from the bridge at all, the action is `unknown`
//!   (§17.2), unless no Post ever connected: then it expires at its deadline. Once the bridge
//!   has answered, a Get 15 minutes after the deadline settles it (§12.6).
//! - **What a `404` proves:** within 7 days of the first Post that may have reached the bridge
//!   (the bridge's own 7 days start no earlier), that it never arrived; after them, nothing.
//!   Past the deadline it never leads to a Post.
//! - **Once the bridge has acknowledged a key** (a Post answered `202`, `pending`, final or
//!   `409`; any Get answered `pending` or final; an outcome recorded), it holds it for 7 days
//!   (SPEC §9.5). A `404` then means it lost its store: an anomaly, and the action is
//!   `unknown`. It is never sent again and never expires.
//! - **Outcomes** ([`outcomes`]): the same one again is a duplicate; `unknown` is replaced once.
//! - **The card follows** the action while the action is the proposal's current one.

mod answers;
mod check;
pub(super) use check::read_at;
mod local;
mod outcomes;
mod send;
#[cfg(test)]
mod tests;
mod timers;
mod unknown;

use armageddon_proto::local_api::proposals::{CheckedBy, ConfirmedBy, SendStep};
use armageddon_proto::local_api::{Approval, Approver, ProposalId, ProposalState};
use armageddon_proto::{
    ActionOutcome, ActionStatus, BridgeId, ErrorCode, IdempotencyKey, PreconditionName, Timestamp,
};
use jiff::SignedDuration;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::{ns, set_state};
use crate::effects::{Changed, Effect, Executed};
use crate::store::StoreError;
use crate::store::time::from_ns;

/// How long the executor keeps sending again after the first Post that may have reached the
/// bridge (SPEC §17.2).
pub const WINDOW: SignedDuration = SignedDuration::from_mins(10);
/// At most this many Posts may reach the bridge (SPEC §17.2).
pub const MAX_POSTS: usize = 5;
/// The most calls of its own loop one action makes, Posts and Gets: `action_calls` stays
/// bounded whatever a bridge does (one that flaps, or answers `pending` then `404`). Past it,
/// the executor stops as when its window closes.
pub const MAX_CALLS: usize = 64;
/// How long a bridge remembers a key (SPEC §9.5): a `404` after it proves nothing.
pub const MEMORY: SignedDuration = SignedDuration::from_hours(7 * 24);
/// With no outcome this long after the deadline, the executor asks (SPEC §12.6).
pub const AFTER_DEADLINE: SignedDuration = SignedDuration::from_mins(15);

/// `at` plus `by`, or the end of time.
fn later(at: Timestamp, by: SignedDuration) -> Timestamp {
    Timestamp::from(at.as_jiff().checked_add(by).unwrap_or(jiff::Timestamp::MAX))
}

/// The wait after the `misses`-th call in a row that went unanswered: 1, 2, 4 … 60 s (SPEC
/// §17.1's steps, without jitter, so a run is the same every time).
fn backoff(misses: u32) -> SignedDuration {
    let doubling = misses.saturating_sub(1).min(6);
    SignedDuration::from_secs((1_i64 << doubling).min(60))
}

/// Where an action is, as the executor tracks it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ActionState {
    /// Its key reserved, nothing sent.
    Reserved,
    /// A Post went, or is going; nothing heard that settles it.
    Sent,
    /// The bridge took it (`202`, or `pending`): its outcome will be pushed.
    Accepted,
    Succeeded,
    Failed,
    Rejected,
    /// The bridge's `unknown`, or the executor's own when it couldn't find out.
    Unknown,
    /// Its deadline passed before it began.
    Expired,
    /// The executor's own check found a precondition broken; nothing reached the bridge.
    NotSent,
}

impl ActionState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Reserved => "reserved",
            Self::Sent => "sent",
            Self::Accepted => "accepted",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Rejected => "rejected",
            Self::Unknown => "unknown",
            Self::Expired => "expired",
            Self::NotSent => "not_sent",
        }
    }

    fn parse(text: &str) -> Result<Self, StoreError> {
        Ok(match text {
            "reserved" => Self::Reserved,
            "sent" => Self::Sent,
            "accepted" => Self::Accepted,
            "succeeded" => Self::Succeeded,
            "failed" => Self::Failed,
            "rejected" => Self::Rejected,
            "unknown" => Self::Unknown,
            "expired" => Self::Expired,
            "not_sent" => Self::NotSent,
            other => return Err(StoreError::decode("action state", other)),
        })
    }

    /// Still with the executor: no outcome yet.
    pub fn open(self) -> bool {
        matches!(self, Self::Reserved | Self::Sent | Self::Accepted)
    }
}

/// The call in flight.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Calling {
    Post,
    /// The executor's own Get, after a Post with no answer or on its backoff.
    Get,
    /// The first Get after a restart.
    Resume,
    /// The Get 15 minutes after the deadline.
    Deadline,
    /// A Get that never leads to a Post: *Check*, or the bridge coming back.
    Check,
}

impl Calling {
    fn as_str(self) -> &'static str {
        match self {
            Self::Post => "post",
            Self::Get => "get",
            Self::Resume => "resume",
            Self::Deadline => "deadline",
            Self::Check => "check",
        }
    }

    fn parse(text: &str) -> Result<Self, StoreError> {
        Ok(match text {
            "post" => Self::Post,
            "get" => Self::Get,
            "resume" => Self::Resume,
            "deadline" => Self::Deadline,
            "check" => Self::Check,
            other => return Err(StoreError::decode("action call", other)),
        })
    }

    /// Written to `action_calls`: the executor's own loop. Asks are counted instead.
    fn logged(self) -> bool {
        matches!(self, Self::Post | Self::Get | Self::Deadline)
    }
}

/// What the executor does when it wakes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WakeFor {
    /// Post again: the last one never connected.
    Send,
    /// Ask again: the last Get went unanswered.
    Get,
    /// Ask 15 minutes after the deadline.
    Deadline,
}

impl WakeFor {
    fn as_str(self) -> &'static str {
        match self {
            Self::Send => "send",
            Self::Get => "get",
            Self::Deadline => "deadline",
        }
    }

    fn parse(text: &str) -> Result<Self, StoreError> {
        Ok(match text {
            "send" => Self::Send,
            "get" => Self::Get,
            "deadline" => Self::Deadline,
            other => return Err(StoreError::decode("action wake", other)),
        })
    }
}

/// Why a call of the executor's own loop was made, as `action_calls` records it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Why {
    Send,
    Retry,
    Resume,
    Deadline,
}

impl Why {
    fn as_str(self) -> &'static str {
        match self {
            Self::Send => "send",
            Self::Retry => "retry",
            Self::Resume => "resume",
            Self::Deadline => "deadline",
        }
    }
}

/// Whose `unknown` it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UnknownBy {
    Bridge,
    Daemon,
}

/// A precondition found broken: by the executor's check, or in the bridge's
/// `precondition_failed`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Finding {
    precondition: PreconditionName,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    found: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    changed_at: Option<Timestamp>,
}

/// An action as its row and its approval hold it.
#[derive(Clone, Debug)]
struct Action {
    key: IdempotencyKey,
    proposal: ProposalId,
    bridge: BridgeId,
    orphaned: bool,
    revision: u32,
    approval: Approval,
    /// `git.push`: the executor's own, never a bridge's ([`local`]).
    local: bool,
    state: ActionState,
    call: u32,
    calling: Option<Calling>,
    wake: Option<(Timestamp, WakeFor)>,
    /// The wake as loaded: a new one is announced with [`Effect::WakeAt`].
    loaded_wake: Option<(Timestamp, WakeFor)>,
    misses: u32,
    heard_at: Option<Timestamp>,
    /// When the bridge first acknowledged the key: it never forgets it before 7 days.
    acked_at: Option<Timestamp>,
    /// The bridge's outcome as recorded, in JCS, and parsed.
    outcome: Option<(String, ActionOutcome)>,
    outcomes: u32,
    unknown_by: Option<UnknownBy>,
    settled_at: Option<Timestamp>,
    finding: Option<Finding>,
    /// Your answer to *Did it post?*, and when.
    answered: Option<(bool, Timestamp)>,
    asks: u32,
    last_ask_at: Option<Timestamp>,
}

const ACTION_COLUMNS: &str = "a.idempotency_key, a.proposal_id, a.bridge_id, a.revision, a.state, \
     a.call, a.calling, a.wake_at, a.wake_for, a.misses, a.heard_at, a.outcome, a.outcomes, \
     a.unknown_by, a.settled_at, a.finding, a.answered, a.answered_at, a.asks, a.last_ask_at, \
     p.by, p.at, p.deadline, a.acked_at, a.orphaned_at IS NOT NULL OR NOT EXISTS \
     (SELECT 1 FROM bridges b WHERE b.bridge_id = a.bridge_id AND b.removing = 0), a.local";

fn checked<T>(what: &'static str, text: &str) -> Result<T, StoreError>
where
    T: for<'a> TryFrom<&'a str>,
    for<'a> <T as TryFrom<&'a str>>::Error: std::fmt::Display,
{
    T::try_from(text).map_err(|e| StoreError::decode(what, e))
}

fn read_action(row: &rusqlite::Row<'_>) -> Result<Action, StoreError> {
    let key: String = row.get(0)?;
    let key: IdempotencyKey = checked("idempotency key", &key)?;
    let proposal: String = row.get(1)?;
    let bridge: String = row.get(2)?;
    let revision: u32 = row.get(3)?;
    let state: String = row.get(4)?;
    let calling: Option<String> = row.get(6)?;
    let wake_at: Option<i64> = row.get(7)?;
    let wake_for: Option<String> = row.get(8)?;
    let wake = match (wake_at, wake_for) {
        (Some(at), Some(what)) => Some((from_ns(at), WakeFor::parse(&what)?)),
        _ => None,
    };
    let outcome: Option<String> = row.get(11)?;
    let outcome = outcome
        .map(|text| {
            let parsed =
                serde_json::from_str(&text).map_err(|e| StoreError::decode("outcome", e))?;
            Ok::<_, StoreError>((text, parsed))
        })
        .transpose()?;
    let unknown_by: Option<String> = row.get(13)?;
    let finding: Option<String> = row.get(15)?;
    let answered: Option<bool> = row.get(16)?;
    let answered_at: Option<i64> = row.get(17)?;
    let by: String = row.get(20)?;
    let by = match by.as_str() {
        "you" => Approver::You,
        "countdown" => Approver::Countdown,
        "auto" => Approver::Auto,
        other => return Err(StoreError::decode("approver", other)),
    };
    Ok(Action {
        approval: Approval {
            by,
            at: from_ns(row.get(21)?),
            revision,
            idempotency_key: key.clone(),
            deadline: from_ns(row.get(22)?),
        },
        key,
        proposal: checked("proposal id", &proposal)?,
        bridge: checked("bridge id", &bridge)?,
        revision,
        state: ActionState::parse(&state)?,
        call: row.get(5)?,
        calling: calling.as_deref().map(Calling::parse).transpose()?,
        wake,
        loaded_wake: wake,
        misses: row.get(9)?,
        heard_at: row.get::<_, Option<i64>>(10)?.map(from_ns),
        outcome,
        outcomes: row.get(12)?,
        unknown_by: match unknown_by.as_deref() {
            None => None,
            Some("bridge") => Some(UnknownBy::Bridge),
            Some("daemon") => Some(UnknownBy::Daemon),
            Some(other) => return Err(StoreError::decode("unknown by", other)),
        },
        settled_at: row.get::<_, Option<i64>>(14)?.map(from_ns),
        finding: finding
            .map(|text| serde_json::from_str(&text).map_err(|e| StoreError::decode("finding", e)))
            .transpose()?,
        answered: match (answered, answered_at) {
            (Some(posted), Some(at)) => Some((posted, from_ns(at))),
            _ => None,
        },
        asks: row.get(18)?,
        last_ask_at: row.get::<_, Option<i64>>(19)?.map(from_ns),
        acked_at: row.get::<_, Option<i64>>(23)?.map(from_ns),
        orphaned: row.get(24)?,
        local: row.get(25)?,
    })
}

fn load(conn: &Connection, key: &IdempotencyKey) -> Result<Option<Action>, StoreError> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {ACTION_COLUMNS} FROM actions a
         JOIN approvals p ON p.idempotency_key = a.idempotency_key
         WHERE a.idempotency_key = ?1"
    ))?;
    let mut rows = stmt.query([key.as_str()])?;
    match rows.next()? {
        Some(row) => Ok(Some(read_action(row)?)),
        None => Ok(None),
    }
}

/// The keys `sql` selects, given `params`.
fn keys(
    conn: &Connection,
    sql: &str,
    params: impl rusqlite::Params,
) -> Result<Vec<IdempotencyKey>, StoreError> {
    let mut stmt = conn.prepare_cached(sql)?;
    let texts = stmt
        .query_map(params, |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    texts
        .iter()
        .map(|t| checked("idempotency key", t))
        .collect()
}

fn opt_ns(at: Option<Timestamp>) -> Result<Option<i64>, StoreError> {
    at.map(ns).transpose()
}

/// Writes every field the executor changes.
fn save(conn: &Connection, a: &Action) -> Result<(), StoreError> {
    let finding = a
        .finding
        .as_ref()
        .map(|f| serde_json::to_string(f).map_err(|e| StoreError::decode("finding", e)))
        .transpose()?;
    let receipt_ref = a
        .outcome
        .as_ref()
        .and_then(|(_, o)| o.receipt.as_ref()?.r#ref.as_ref())
        .map(|r| r.as_str().to_owned());
    conn.prepare_cached(
        "UPDATE actions SET state = ?2, call = ?3, calling = ?4, wake_at = ?5, wake_for = ?6,
           misses = ?7, heard_at = ?8, outcome = ?9, outcomes = ?10, unknown_by = ?11,
           settled_at = ?12, finding = ?13, answered = ?14, answered_at = ?15, asks = ?16,
           last_ask_at = ?17, receipt_ref = ?18, acked_at = ?19
         WHERE idempotency_key = ?1",
    )?
    .execute(params![
        a.key.as_str(),
        a.state.as_str(),
        a.call,
        a.calling.map(Calling::as_str),
        opt_ns(a.wake.map(|(at, _)| at))?,
        a.wake.map(|(_, what)| what.as_str()),
        a.misses,
        opt_ns(a.heard_at)?,
        a.outcome.as_ref().map(|(text, _)| text.as_str()),
        a.outcomes,
        a.unknown_by.map(|by| match by {
            UnknownBy::Bridge => "bridge",
            UnknownBy::Daemon => "daemon",
        }),
        opt_ns(a.settled_at)?,
        finding,
        a.answered.map(|(posted, _)| posted),
        opt_ns(a.answered.map(|(_, at)| at))?,
        a.asks,
        opt_ns(a.last_ask_at)?,
        receipt_ref,
        opt_ns(a.acked_at)?,
    ])?;
    Ok(())
}

/// The Posts an action made that may have reached the bridge: all but those whose connection
/// was never made. One still unanswered (it died in a crash) may have.
#[derive(Clone, Copy, Debug, Default)]
struct Posts {
    reached: usize,
    first: Option<Timestamp>,
    last: Option<Timestamp>,
}

impl Posts {
    /// Whether the 10 minutes since the first Post that may have reached the bridge are still
    /// running at `now`: the executor keeps asking within them.
    fn time_open(&self, now: Timestamp) -> bool {
        self.first.is_none_or(|first| later(first, WINDOW) > now)
    }

    /// Whether another Post may go at `now`: fewer than five reached the bridge, within the 10
    /// minutes.
    fn window_open(&self, now: Timestamp) -> bool {
        self.reached < MAX_POSTS && self.time_open(now)
    }

    /// Whether a `404` at `now` still proves the bridge never got any of them: within 7 days of
    /// the first, since the bridge can't have taken the key earlier than that, though a Post
    /// that arrived late may have been taken later.
    fn remembered(&self, now: Timestamp) -> bool {
        self.first.is_some_and(|first| later(first, MEMORY) >= now)
    }

    /// Whether the bridge may still hold the key at `now`, so asking is worth it: within 7 days
    /// of the last Post that may have reached it.
    fn may_hold(&self, now: Timestamp) -> bool {
        self.last.is_some_and(|last| later(last, MEMORY) >= now)
    }
}

fn posts(conn: &Connection, key: &IdempotencyKey) -> Result<Posts, StoreError> {
    let mut stmt = conn.prepare_cached(
        "SELECT at FROM action_calls
         WHERE idempotency_key = ?1 AND call = 'post' AND answer IS NOT 'not_delivered'
         ORDER BY n",
    )?;
    let ats = stmt
        .query_map([key.as_str()], |row| row.get::<_, i64>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Posts {
        reached: ats.len(),
        first: ats.first().copied().map(from_ns),
        last: ats.last().copied().map(from_ns),
    })
}

/// How many calls of its own loop `key` made.
fn logged_calls(conn: &Connection, key: &IdempotencyKey) -> Result<usize, StoreError> {
    let n: i64 = conn
        .prepare_cached("SELECT count(*) FROM action_calls WHERE idempotency_key = ?1")?
        .query_row([key.as_str()], |row| row.get(0))?;
    Ok(usize::try_from(n).unwrap_or(usize::MAX))
}

/// Records the start of a call of the executor's own loop.
fn log_call(
    conn: &Connection,
    a: &Action,
    call: &'static str,
    why: Why,
    now: Timestamp,
) -> Result<(), StoreError> {
    conn.prepare_cached(
        "INSERT INTO action_calls (idempotency_key, n, call, why, at) VALUES (?1, ?2, ?3, ?4, ?5)",
    )?
    .execute(params![
        a.key.as_str(),
        a.call,
        call,
        why.as_str(),
        ns(now)?
    ])?;
    Ok(())
}

/// Records the answer to call `n`, if it was logged.
fn log_answer(
    conn: &Connection,
    key: &IdempotencyKey,
    n: u32,
    answer: &'static str,
    now: Timestamp,
) -> Result<(), StoreError> {
    conn.prepare_cached(
        "UPDATE action_calls SET answer = ?3, answered_at = ?4
         WHERE idempotency_key = ?1 AND n = ?2 AND answer IS NULL",
    )?
    .execute(params![key.as_str(), n, answer, ns(now)?])?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Moves.

/// Waits for the Get 15 minutes after the deadline.
fn wait_deadline(a: &mut Action) {
    a.wake = Some((
        later(a.approval.deadline, AFTER_DEADLINE),
        WakeFor::Deadline,
    ));
}

fn settle(a: &mut Action, state: ActionState, now: Timestamp) {
    a.state = state;
    a.settled_at = Some(now);
    a.wake = None;
    a.misses = 0;
}

/// The executor's own `unknown`: it couldn't find out.
fn unknown_daemon(a: &mut Action, now: Timestamp) {
    settle(a, ActionState::Unknown, now);
    a.unknown_by = Some(UnknownBy::Daemon);
}

/// Nothing began: `not_sent` when the executor's check found why, `expired` otherwise.
fn never_began(a: &mut Action, now: Timestamp) {
    let state = if a.finding.is_some() {
        ActionState::NotSent
    } else {
        ActionState::Expired
    };
    settle(a, state, now);
}

/// A prior declaration held for comparison cannot authorize traffic.
/// Keep temporary unavailability separate from permanent detachment so
/// a fresh hello for the same sender can still take up an open key.
fn callable(conn: &Connection, a: &Action) -> Result<bool, StoreError> {
    Ok(!a.orphaned
        && conn
            .prepare_cached("SELECT 1 FROM hellos WHERE bridge_id = ?1")?
            .exists([a.bridge.as_str()])?)
}

/// Starts a Get, logged when it is the executor's own.
fn ask(
    conn: &Connection,
    a: &mut Action,
    kind: Calling,
    why: Why,
    now: Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    if !callable(conn, a)? {
        return answers::missed(conn, a, kind, now);
    }
    if kind.logged() && logged_calls(conn, &a.key)? >= MAX_CALLS {
        // Past the bound: what the window's end does.
        if kind == Calling::Get && a.heard_at.is_some() {
            wait_deadline(a);
        } else if a.state.open() {
            unknown_daemon(a, now);
        }
        return Ok(());
    }
    a.call += 1;
    a.calling = Some(kind);
    if kind.logged() {
        log_call(conn, a, "get", why, now)?;
    } else {
        a.asks += 1;
        a.last_ask_at = Some(now);
    }
    out.effects.push(Effect::Get {
        bridge: a.bridge.clone(),
        key: a.key.clone(),
        call: a.call,
    });
    Ok(())
}

/// Whether the executor settled `a` as never begun: `expired` or `not_sent`.
fn unsent(a: &Action) -> bool {
    matches!(a.state, ActionState::Expired | ActionState::NotSent)
}

/// Whether `a` is `rejected` by a `422` only: the bridge refused it and kept nothing, and never
/// acknowledged it otherwise.
fn refused(a: &Action) -> bool {
    a.state == ActionState::Rejected && a.acked_at.is_none()
}

/// The bridge has acknowledged the key: it holds it for 7 days (SPEC §9.5). Called once the
/// action's state is known, from [`holds`] (`202`, `pending`, `409`) and when an outcome is
/// recorded: one still `expired` or `not_sent` takes no acknowledgement. A `422` never calls it,
/// so its `rejected` is the only one without (see [`refused`]).
fn acked(a: &mut Action, now: Timestamp) {
    if unsent(a) {
        return;
    }
    a.heard_at.get_or_insert(now);
    a.acked_at.get_or_insert(now);
}

/// The bridge says it holds the key (`202`, `pending`, `409`), whatever the action's state.
/// Returns whether the action takes it as held:
/// - not for one that never reached the bridge (`expired` or `not_sent`, no Post that may have
///   connected): the bridge claims a key it can't hold, an anomaly, and nothing changes;
/// - for one in `expired` or `not_sent` that may have reached it, the bridge holds it after
///   all, and it may still happen: an anomaly, and the executor's own `unknown`, acknowledged;
/// - not for one the bridge refused with a `422`: it is final, so an anomaly and no change;
/// - otherwise, acknowledged.
fn holds(
    conn: &Connection,
    a: &mut Action,
    now: Timestamp,
    out: &mut Executed,
) -> Result<bool, StoreError> {
    if refused(a) {
        anomaly(
            a,
            format!("the bridge refused {}, and then said it holds it", a.key),
            out,
        );
        return Ok(false);
    }
    if !unsent(a) {
        acked(a, now);
        return Ok(true);
    }
    if posts(conn, &a.key)?.reached == 0 {
        anomaly(
            a,
            format!("the bridge says it holds {}, which never reached it", a.key),
            out,
        );
    } else {
        anomaly(
            a,
            format!(
                "the bridge answered 404 for {} past its deadline, and then that it holds it",
                a.key
            ),
            out,
        );
        unknown_daemon(a, now);
        acked(a, now);
    }
    Ok(false)
}

fn anomaly(a: &Action, what: String, out: &mut Executed) {
    out.effects.push(Effect::Anomaly {
        bridge: a.bridge.clone(),
        key: a.key.clone(),
        what,
    });
}

// ---------------------------------------------------------------------------------------------
// The card.

/// The card state this action gives.
fn card(conn: &Connection, a: &Action) -> Result<ProposalState, StoreError> {
    let approval = a.approval.clone();
    let settled = || {
        a.settled_at
            .ok_or_else(|| StoreError::decode("action", "never settled"))
    };
    let outcome = || {
        a.outcome
            .as_ref()
            .map(|(_, o)| o)
            .ok_or_else(|| StoreError::decode("action", "an outcome state without its outcome"))
    };
    let finding = || {
        a.finding
            .clone()
            .ok_or_else(|| StoreError::decode("action", "not sent without its finding"))
    };
    Ok(match a.state {
        ActionState::Reserved => ProposalState::Sending {
            approval,
            step: SendStep::Reserved,
        },
        ActionState::Sent => ProposalState::Sending {
            approval,
            step: SendStep::Sent,
        },
        ActionState::Accepted => ProposalState::Sending {
            approval,
            step: SendStep::Accepted,
        },
        ActionState::Succeeded if a.local => ProposalState::Sent {
            approval,
            at: settled()?,
            receipt: None,
            confirmed: ConfirmedBy::Remote,
        },
        ActionState::Failed if a.local => ProposalState::Failed {
            approval,
            at: settled()?,
            error: Some(armageddon_proto::ErrorDetail::new(
                ErrorCode::UpstreamError,
                local::failed_text(conn, a)?,
            )),
            confirmed: ConfirmedBy::Remote,
        },
        ActionState::Succeeded => {
            let o = outcome()?;
            ProposalState::Sent {
                approval,
                at: o.at,
                receipt: o.receipt.clone(),
                confirmed: ConfirmedBy::Bridge,
            }
        }
        ActionState::Failed => {
            let o = outcome()?;
            ProposalState::Failed {
                approval,
                at: o.at,
                error: o.error.clone(),
                confirmed: ConfirmedBy::Bridge,
            }
        }
        ActionState::Rejected => {
            let o = outcome()?;
            match o.error.as_ref().map(|e| &e.code) {
                Some(ErrorCode::PreconditionFailed) => {
                    let f = finding()?;
                    ProposalState::NotSent {
                        approval,
                        at: o.at,
                        precondition: f.precondition,
                        found: f.found,
                        by: CheckedBy::Bridge,
                        changed_at: f.changed_at,
                    }
                }
                Some(ErrorCode::Expired) => ProposalState::Expired { approval, at: o.at },
                _ => ProposalState::Failed {
                    approval,
                    at: o.at,
                    error: o.error.clone(),
                    confirmed: ConfirmedBy::Bridge,
                },
            }
        }
        ActionState::Unknown => match a.answered {
            Some((true, at)) => ProposalState::Sent {
                approval,
                at,
                receipt: None,
                confirmed: ConfirmedBy::You,
            },
            Some((false, at)) => ProposalState::Failed {
                approval,
                at,
                error: None,
                confirmed: ConfirmedBy::You,
            },
            None => ProposalState::Unknown {
                since: match (&a.outcome, a.unknown_by) {
                    (Some((_, o)), Some(UnknownBy::Bridge)) => o.at,
                    _ => settled()?,
                },
                approval,
                reason: if a.local { local::text(conn, a)? } else { None },
            },
        },
        ActionState::Expired => ProposalState::Expired {
            at: approval.deadline,
            approval,
        },
        // A retirement can stop a reservation or a Post that never
        // connected. There was no precondition failure to report. Show
        // the same withdrawal in Activity as on the original card.
        ActionState::NotSent if a.orphaned && a.finding.is_none() => ProposalState::Withdrawn {
            at: settled()?,
            bridge_change: super::removed::bridge_change(conn, &a.proposal)?,
        },
        ActionState::NotSent => {
            let f = finding()?;
            ProposalState::NotSent {
                approval,
                at: settled()?,
                precondition: f.precondition,
                found: f.found,
                by: CheckedBy::Daemon,
                changed_at: f.changed_at,
            }
        }
    })
}

/// The key a card state's approval names.
fn approval_key(state: &ProposalState) -> Option<&IdempotencyKey> {
    match state {
        ProposalState::CountingDown { approval, .. }
        | ProposalState::Sending { approval, .. }
        | ProposalState::Sent { approval, .. }
        | ProposalState::Failed { approval, .. }
        | ProposalState::NotSent { approval, .. }
        | ProposalState::Unknown { approval, .. }
        | ProposalState::Expired { approval, .. } => Some(&approval.idempotency_key),
        _ => None,
    }
}

/// Saves `a`, moves its proposal's card if `a` is the proposal's current action, and announces
/// a new wake.
fn finish(
    conn: &Connection,
    a: &Action,
    now: Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    save(conn, a)?;
    // Every road to `succeeded` ends here: your own event with the receipt is its result.
    if a.state == ActionState::Succeeded
        && let Some(receipt) = a
            .outcome
            .as_ref()
            .and_then(|(_, o)| o.receipt.as_ref()?.r#ref.as_ref())
    {
        super::results::settled(conn, &a.bridge, &a.key, receipt.as_str(), out)?;
        crate::store::agents::commitments::settled(
            conn,
            &a.bridge,
            receipt.as_str(),
            now.as_jiff(),
            out,
        )?;
    }
    match a.state {
        ActionState::Succeeded => {
            super::workstreams::review::succeeded(conn, &a.key, now.as_jiff(), out)?
        }
        ActionState::Failed | ActionState::Rejected => {
            super::workstreams::review::discard(conn, &a.key)?
        }
        _ => {}
    }
    if let Some((at, _)) = a.wake
        && a.wake != a.loaded_wake
    {
        out.effects.push(Effect::WakeAt { at });
    }
    let current: Option<String> = conn
        .prepare_cached("SELECT state FROM proposals WHERE id = ?1")?
        .query_row([a.proposal.as_str()], |row| row.get(0))
        .optional()?;
    let Some(current) = current else {
        return Ok(());
    };
    let current: ProposalState =
        serde_json::from_str(&current).map_err(|e| StoreError::decode("state", e))?;
    if approval_key(&current) != Some(&a.key) {
        return Ok(());
    }
    let card = card(conn, a)?;
    if card != current {
        set_state(conn, &a.proposal, &card, now.as_jiff())?;
        out.changed.push(Changed {
            proposal: a.proposal.clone(),
            key: a.key.clone(),
            from: current.name(),
            to: card.name(),
        });
    }
    Ok(())
}

/// Whether `status` came from the bridge: every outcome is.
fn state_of(status: ActionStatus) -> ActionState {
    match status {
        ActionStatus::Succeeded => ActionState::Succeeded,
        ActionStatus::Failed => ActionState::Failed,
        ActionStatus::Rejected => ActionState::Rejected,
        ActionStatus::Unknown => ActionState::Unknown,
    }
}

/// Begins sending a reserved action: what an approval does at once, in its own transaction.
pub(super) fn start(
    conn: &Connection,
    key: &IdempotencyKey,
    now: jiff::Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    let mut a =
        load(conn, key)?.ok_or_else(|| StoreError::decode("action", "reserved and gone"))?;
    let now = Timestamp::from(now);
    if a.local {
        local::start(conn, &mut a, now, out)?;
    } else {
        send::send(conn, &mut a, Why::Send, now, out)?;
    }
    finish(conn, &a, now, out)
}

/// The card state the action `key` gives, whether or not it is its proposal's current one;
/// `None` for a key no action has.
pub(in crate::store::proposals) fn card_of(
    conn: &Connection,
    key: &IdempotencyKey,
) -> Result<Option<ProposalState>, StoreError> {
    load(conn, key)?.map(|a| card(conn, &a)).transpose()
}

/// Exactly one immutable Activity item per reservation. The sequence orders retries
/// even when the clock repeats or goes backwards. A withdrawn countdown has no item.
const LAST_ACTION: &str = "SELECT idempotency_key FROM activity
    WHERE proposal_id = ?1 AND type = 'action' ORDER BY seq DESC LIMIT 1";

/// The latest attempt's card and whether its bridge registration has ended. The
/// executor may have learned more since the proposal was put away.
pub(super) fn last_card(
    conn: &Connection,
    id: &ProposalId,
    revision: u32,
) -> Result<Option<(ProposalState, bool)>, StoreError> {
    let key: Option<String> = conn
        .prepare_cached(LAST_ACTION)?
        .query_row([id.as_str()], |r| r.get(0))
        .optional()?;
    let Some(key) = key else { return Ok(None) };
    let key = checked("idempotency key", &key)?;
    let action =
        load(conn, &key)?.ok_or_else(|| StoreError::decode("activity", "its action is gone"))?;
    if action.proposal != *id || action.revision > revision || action.state.open() {
        return Err(StoreError::decode(
            "activity",
            "unexpected action on a put-away proposal",
        ));
    }
    // Only the current revision can be approved. If the latest reservation was for
    // an older revision there have been no attempts on this one.
    if action.revision != revision {
        return Ok(None);
    }
    Ok(Some((card(conn, &action)?, action.orphaned)))
}

impl crate::store::Store {
    /// The card state the action `key` gives, whether or not it is its proposal's current one:
    /// what its Activity item shows. `None` for a key no action has.
    pub fn action_state(&self, key: &IdempotencyKey) -> Result<Option<ProposalState>, StoreError> {
        card_of(&self.conn, key)
    }
}
