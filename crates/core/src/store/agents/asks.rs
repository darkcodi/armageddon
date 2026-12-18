//! What agents ask of you (I6): permission requests and questions, each waiting in the Inbox
//! until it ends once: answered (by you, or at once by one of your rules), withdrawn, or
//! expired. And the rules "Always allow in this workstream" makes.
//!
//! **One rule holds a session and its asks together.** A session's waiting asks wait on it
//! needing you: its `needs_you` state names one of them, and moving it off `needs_you`
//! withdraws every one, in the same transaction ([`save_in`](super::sessions)). Each call
//! here that moves the session takes the host's next record of it and writes both at once.
//!
//! **One clock.** The host's permission driver expires a prompt on its own bound and calls
//! [`Store::expire_ask`]; nothing here wakes for asks. A question never expires: it waits
//! across a restart. A run's end withdraws its permission requests, whose process is gone.
//!
//! A call that ends an ask the session names (an answer, a withdrawal, an expiry, a run's
//! end) takes the session's next record and writes both at once, or is `conflict`
//! ([`names_a_waiting_ask`]): no session is left needing you for an ask that has ended. Only
//! [`Store::interrupt_runs`] leaves one, at a restart, for the host's restart rule to move.
//!
//! **The first recorded wins.** An answer, a withdrawal and an expiry each change an ask only
//! while it waits. A later answer is [`AgentsError::AskEnded`]; a later withdrawal or expiry
//! changes nothing. The host acts on Claude Code only after the store has taken its call.

use armageddon_proto::Timestamp;
use armageddon_proto::local_api::agents::SessionBrief;
use armageddon_proto::local_api::agents::asks::{
    Answer, AnswerPermission, AnswerQuestion, AskRow, AskState, AskWhat, PermissionChoice,
    QuestionAnswer,
};
use armageddon_proto::local_api::ids::{AskId, SessionId, WorkstreamId};
use armageddon_proto::local_api::inbox::MAX_INBOX_ASKS;
use armageddon_proto::local_api::pins::PinsChange;
use armageddon_proto::local_api::proposals::AgentRole;
use armageddon_proto::local_api::workstreams::WorkstreamTitle;
use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};

use super::incident::session::{self as incident, permission};
use super::runs::OPEN_RUN;
use super::sessions::{SessionRecord, read, role_name, role_of, save_in};
use super::{AgentsError, conflict, invalid, ns};
use crate::store::time::from_ns;
use crate::store::{Store, StoreError};

/// The host's key for an ask within its session (a prompt's request id, an `ask_user` call's
/// key), in bytes.
pub const MAX_ASK_KEY_BYTES: usize = 256;
/// The host's rule, as JSON, in bytes.
pub const MAX_RULE_BYTES: usize = 64 * 1024;

/// An ask as the host makes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewAsk {
    /// Made with [`crate::ids::ask_id`]. The state the host passes names it.
    pub id: AskId,
    pub session: SessionId,
    /// The host's key for it: the same key again answers the first ask, unchanged.
    pub key: String,
    /// Shown whole: what proto's fit would cut is refused.
    pub what: AskWhat,
    /// The rule "Always allow in this workstream" would make, as the host's JSON: set exactly
    /// when `what` offers it, and only for a session in a workstream.
    pub rule: Option<String>,
    pub asked_at: Timestamp,
    /// One of your rules allowed it at once: it is kept answered (allow once, by a rule) and
    /// never waits, so it is never in the Inbox.
    pub by_rule: bool,
}

/// The asks that came into the Inbox and those that left it, in their final state: the
/// daemon's `ask` and `ask_removed` pushes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AskChanges {
    pub asked: Vec<AskRow>,
    pub removed: Vec<AskRow>,
}

impl AskChanges {
    pub fn is_empty(&self) -> bool {
        self.asked.is_empty() && self.removed.is_empty()
    }
}

/// What a call on an ask did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AskSaved {
    /// The ask as it is now.
    pub ask: AskRow,
    /// The session, when the call wrote it.
    pub session: Option<SessionBrief>,
    /// Every ask that came or left: this one, and those withdrawn as its session moved.
    pub changes: AskChanges,
    /// Shown pins of this session whose `resting` state changed (session ended or resumed).
    pub pins: Vec<PinsChange>,
}

/// How an ask ends.
enum End<'a> {
    Answered {
        answer: &'a Answer,
        by: &'static str,
    },
    Withdrawn,
    Expired,
}

const COLUMNS: &str = "a.id, s.id, s.role, w.id, w.title, a.asked_at, a.what, a.state_name,
  a.answer, a.ended_at";
const JOINS: &str = "JOIN agent_sessions s ON s.seq = a.session_seq
  LEFT JOIN workstreams w ON w.id = s.workstream_id";

/// The query of rows for `rest`; `rest` starting `INDEXED BY` names the asks' index.
pub(super) fn sql(rest: &str) -> String {
    match rest.strip_prefix("INDEXED BY ") {
        Some(rest) => {
            let (index, rest) = rest.split_once(' ').unwrap_or((rest, ""));
            format!("SELECT {COLUMNS} FROM agent_asks a INDEXED BY {index} {JOINS} {rest}")
        }
        None => format!("SELECT {COLUMNS} FROM agent_asks a {JOINS} {rest}"),
    }
}

pub(super) const BY_ID: &str = "WHERE a.id = ?1";
pub(super) const BY_SEQ: &str = "WHERE a.seq = ?1";
pub(super) const BY_KEY: &str =
    "SELECT seq, what FROM agent_asks WHERE session_seq = ?1 AND ask_key = ?2";
pub(super) const WAITING: &str = "INDEXED BY agent_asks_waiting WHERE a.state_name = 'waiting'
  ORDER BY a.asked_at DESC, a.seq DESC LIMIT ?1";
pub(super) const WAITING_COUNT: &str =
    "SELECT count(*) FROM agent_asks WHERE state_name = 'waiting'";
pub(super) const IN_WORKSTREAM: &str = "SELECT count(*) FROM agent_sessions s
  JOIN agent_asks a ON a.session_seq = s.seq
  WHERE s.workstream_id = ?1 AND a.state_name = 'waiting'";
pub(super) const HELD: &str =
    "SELECT seq, session_seq, kind, rule, asked_at FROM agent_asks WHERE id = ?1";
pub(super) const WAITS_ON: &str =
    "SELECT 1 FROM agent_asks WHERE id = ?1 AND session_seq = ?2 AND state_name = 'waiting'";
pub(super) const NAMED: &str =
    "SELECT state_name, json_extract(state, '$.ask.id') FROM agent_sessions WHERE seq = ?1";
pub(super) const RULES: &str =
    "SELECT rule FROM agent_rules WHERE workstream_id = ?1 AND role = ?2 ORDER BY seq";
pub(super) const OF_SESSION: &str =
    "SELECT seq FROM agent_asks WHERE session_seq = ?1 AND state_name = 'waiting' ORDER BY seq";
pub(super) const OF_RUN: &str = "SELECT seq FROM agent_asks
  WHERE run_seq = ?1 AND state_name = 'waiting' AND kind = 'permission' ORDER BY seq";

fn decode<T: serde::de::DeserializeOwned>(text: &str, what: &'static str) -> Result<T, StoreError> {
    serde_json::from_str(text).map_err(|e| StoreError::decode(what, e))
}

fn encode<T: serde::Serialize>(value: &T, what: &'static str) -> Result<String, StoreError> {
    serde_json::to_string(value).map_err(|e| StoreError::decode(what, e))
}

fn row(r: &Row) -> Result<AskRow, StoreError> {
    let id: String = r.get(0)?;
    let session: String = r.get(1)?;
    let role: String = r.get(2)?;
    let workstream: Option<String> = r.get(3)?;
    let title: Option<String> = r.get(4)?;
    let what: String = r.get(6)?;
    let state_name: String = r.get(7)?;
    let answer: Option<String> = r.get(8)?;
    let ended_at: Option<i64> = r.get(9)?;
    let at = || {
        ended_at
            .map(from_ns)
            .ok_or_else(|| StoreError::decode("an ask's end", "no time"))
    };
    let state = match state_name.as_str() {
        "waiting" => AskState::Waiting,
        "answered" => AskState::Answered {
            answer: decode(answer.as_deref().unwrap_or_default(), "an ask's answer")?,
            at: at()?,
        },
        "withdrawn" => AskState::Withdrawn { at: at()? },
        "expired" => AskState::Expired { at: at()? },
        other => return Err(StoreError::decode("an ask's state", other.to_owned())),
    };
    let workstream = match (workstream, title) {
        (Some(id), Some(title)) => Some(WorkstreamTitle {
            id: id
                .parse()
                .map_err(|e| StoreError::decode("a workstream's id", e))?,
            title,
        }),
        _ => None,
    };
    let mut ask = AskRow {
        id: id
            .parse()
            .map_err(|e| StoreError::decode("an ask's id", e))?,
        session: session
            .parse()
            .map_err(|e| StoreError::decode("a session's id", e))?,
        role: role_of(&role)?,
        workstream,
        asked_at: from_ns(r.get(5)?),
        what: decode(&what, "what an ask asks")?,
        needs_you: state.needs_you(),
        state,
    };
    ask.fit();
    Ok(ask)
}

pub(super) fn by_seq(conn: &Connection, seq: i64) -> Result<AskRow, StoreError> {
    conn.prepare_cached(&sql(BY_SEQ))?
        .query_row([seq], |r| Ok(row(r)))?
}

/// The ask `id`: its seq, its session's, its kind, the rule it offers, and its row.
struct Held {
    seq: i64,
    session_seq: i64,
    kind: String,
    rule: Option<String>,
    asked_at: i64,
    row: AskRow,
}

fn held(conn: &Connection, id: &AskId) -> Result<Option<Held>, StoreError> {
    let found: Option<(i64, i64, String, Option<String>, i64)> = conn
        .prepare_cached(HELD)?
        .query_row([id.as_str()], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .optional()?;
    found
        .map(|(seq, session_seq, kind, rule, asked_at)| {
            Ok(Held {
                seq,
                session_seq,
                kind,
                rule,
                asked_at,
                row: by_seq(conn, seq)?,
            })
        })
        .transpose()
}

/// Ends the waiting ask `seq` at `at`, or its asking if later.
fn end(tx: &Transaction, seq: i64, how: &End, at: Timestamp) -> Result<AskRow, AgentsError> {
    let (name, answer, by) = match how {
        End::Answered { answer, by } => ("answered", Some(encode(answer, "an answer")?), Some(*by)),
        End::Withdrawn => ("withdrawn", None, None),
        End::Expired => ("expired", None, None),
    };
    tx.prepare_cached(
        "UPDATE agent_asks SET state_name = ?2, answer = ?3, answered_by = ?4,
           ended_at = max(?5, asked_at)
         WHERE seq = ?1 AND state_name = 'waiting'",
    )?
    .execute(params![seq, name, answer, by, ns(at)?])?;
    Ok(by_seq(tx, seq)?)
}

/// Withdraws each ask of `query` (by `key`) at `at`: the asks that leave the Inbox.
fn withdraw_all(
    tx: &Transaction,
    query: &str,
    key: i64,
    at: Timestamp,
) -> Result<Vec<AskRow>, AgentsError> {
    let seqs: Vec<i64> = tx
        .prepare_cached(query)?
        .query_map([key], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    seqs.into_iter()
        .map(|seq| end(tx, seq, &End::Withdrawn, at))
        .collect()
}

/// Every waiting ask of the session `session_seq`, withdrawn as it moves off `needs_you`.
pub(super) fn withdraw_session(
    tx: &Transaction,
    session_seq: i64,
    at: Timestamp,
) -> Result<Vec<AskRow>, AgentsError> {
    withdraw_all(tx, OF_SESSION, session_seq, at)
}

/// Every waiting permission request of the run `run_seq`, withdrawn as it ends: its process
/// is gone. A question waits on.
pub(super) fn withdraw_run(
    tx: &Transaction,
    run_seq: i64,
    at: Timestamp,
) -> Result<Vec<AskRow>, AgentsError> {
    withdraw_all(tx, OF_RUN, run_seq, at)
}

/// Whether `ask` is one of the session's waiting asks: what its `needs_you` may name.
pub(super) fn waits_on(
    conn: &Connection,
    session_seq: i64,
    ask: &AskId,
) -> Result<bool, StoreError> {
    Ok(conn
        .prepare_cached(WAITS_ON)?
        .query_row(params![ask.as_str(), session_seq], |_| Ok(()))
        .optional()?
        .is_some())
}

/// The waiting asks, newest first, at most `limit`, and how many wait in all.
pub(crate) fn waiting(conn: &Connection, limit: usize) -> Result<(Vec<AskRow>, u32), StoreError> {
    let rows = conn
        .prepare_cached(&sql(WAITING))?
        .query_map([i64::try_from(limit).unwrap_or(i64::MAX)], |r| Ok(row(r)))?
        .collect::<Result<Result<Vec<_>, _>, _>>()??;
    let total: i64 = conn
        .prepare_cached(WAITING_COUNT)?
        .query_row([], |r| r.get(0))?;
    Ok((rows, u32::try_from(total).unwrap_or(u32::MAX)))
}

/// How many asks of the sessions in `workstream` wait: on its head's needs-you count.
pub(crate) fn waiting_in(conn: &Connection, workstream: &WorkstreamId) -> Result<u32, StoreError> {
    let n: i64 = conn
        .prepare_cached(IN_WORKSTREAM)?
        .query_row([workstream.as_str()], |r| r.get(0))?;
    Ok(u32::try_from(n).unwrap_or(u32::MAX))
}

/// The Inbox's asks: at most [`MAX_INBOX_ASKS`] newest, and how many wait in all.
pub(crate) fn inbox(conn: &Connection) -> Result<(Vec<AskRow>, u32), StoreError> {
    waiting(conn, MAX_INBOX_ASKS)
}

/// The kind of `what`, as the store names it.
fn kind(what: &AskWhat) -> &'static str {
    match what {
        AskWhat::Permission(_) => "permission",
        AskWhat::Question(_) => "question",
    }
}

/// What `ask` may be, before the store is read.
fn check(a: &NewAsk) -> Result<(), AgentsError> {
    if a.key.is_empty() || a.key.len() > MAX_ASK_KEY_BYTES {
        return Err(invalid("key", format!("1 to {MAX_ASK_KEY_BYTES} bytes")));
    }
    let mut whole = AskRow {
        id: a.id.clone(),
        session: a.session.clone(),
        role: AgentRole::Assistant,
        workstream: None,
        asked_at: a.asked_at,
        what: a.what.clone(),
        state: AskState::Waiting,
        needs_you: true,
    };
    whole.fit();
    if whole.what != a.what {
        return Err(invalid("what", "an ask is shown whole: it is over a bound"));
    }
    let offers = match &a.what {
        AskWhat::Permission(p) => p.always_allow.is_some(),
        AskWhat::Question(q) => {
            if let Err(problems) = q.check() {
                let first = problems.into_iter().next();
                return Err(invalid(
                    "what",
                    first.map_or_else(String::new, |p| format!("{}: {}", p.path, p.message)),
                ));
            }
            if a.by_rule {
                return Err(invalid(
                    "by_rule",
                    "a rule answers only a permission request",
                ));
            }
            false
        }
    };
    match &a.rule {
        Some(_) if !offers => Err(invalid(
            "rule",
            "a rule exactly when the ask offers \"Always allow\"",
        )),
        None if offers => Err(invalid(
            "rule",
            "an ask that offers \"Always allow\" carries its rule",
        )),
        Some(rule) if rule.len() > MAX_RULE_BYTES => {
            Err(invalid("rule", format!("at most {MAX_RULE_BYTES} bytes")))
        }
        Some(rule) if serde_json::from_str::<serde::de::IgnoredAny>(rule).is_err() => {
            Err(invalid("rule", "JSON"))
        }
        _ => Ok(()),
    }
}

/// What `answer` may be for `ask`.
fn check_answer(ask: &Held, answer: &Answer) -> Result<(), AgentsError> {
    match (&ask.row.what, answer) {
        (AskWhat::Permission(_), Answer::Permission(choice)) => {
            let call = AnswerPermission {
                ask: ask.row.id.clone(),
                choice: choice.clone(),
            };
            if let Err(problems) = call.check() {
                return Err(first(problems));
            }
            if matches!(choice, PermissionChoice::AlwaysAllow) && ask.rule.is_none() {
                return Err(conflict("this ask offers no rule to always allow"));
            }
            Ok(())
        }
        (AskWhat::Question(q), Answer::Question(given)) => {
            let call = AnswerQuestion {
                ask: ask.row.id.clone(),
                answer: given.clone(),
            };
            if let Err(problems) = call.check() {
                return Err(first(problems));
            }
            if let QuestionAnswer::Choice { index } = given
                && usize::try_from(*index).map_or(true, |i| i >= q.choices.len())
            {
                return Err(invalid(
                    "answer.index",
                    format!("the question has {} choices", q.choices.len()),
                ));
            }
            Ok(())
        }
        (AskWhat::Permission(_), Answer::Question(_)) => Err(invalid(
            "answer",
            "a permission request is answered with a choice",
        )),
        (AskWhat::Question(_), Answer::Permission(_)) => Err(invalid(
            "answer",
            "a question is answered with a choice or words",
        )),
    }
}

fn first(problems: Vec<armageddon_proto::error::Problem>) -> AgentsError {
    let p = problems.into_iter().next();
    match p {
        Some(p) => AgentsError::Invalid {
            path: match p.path.as_str() {
                "choice.words" => "choice.words",
                "answer.text" => "answer.text",
                "answer.index" => "answer.index",
                _ => "answer",
            },
            message: p.message,
        },
        None => invalid("answer", "refused"),
    }
}

/// `session` is the ask's session, or the call is refused.
fn same_session(ask_session: &SessionId, record: &SessionRecord) -> Result<(), AgentsError> {
    if &record.id == ask_session {
        Ok(())
    } else {
        Err(invalid("session", "the ask's own session"))
    }
}

/// Before a call that ends an ask commits: a session that needs you names an ask of its own
/// that still waits. Ending the ask it names is the host's to pair with the session's next
/// record, in the same call.
pub(super) fn names_a_waiting_ask(tx: &Transaction, session_seq: i64) -> Result<(), AgentsError> {
    let (name, named): (String, Option<String>) = tx
        .prepare_cached(NAMED)?
        .query_row([session_seq], |r| Ok((r.get(0)?, r.get(1)?)))?;
    if name != "needs_you" {
        return Ok(());
    }
    let named: AskId = named
        .unwrap_or_default()
        .parse()
        .map_err(|e| StoreError::decode("the ask a session needs you for", e))?;
    if waits_on(tx, session_seq, &named)? {
        Ok(())
    } else {
        Err(conflict(format!(
            "the session needs you for {named}: move the session in the same call"
        )))
    }
}

/// After a call: a waiting ask waits on a session needing you.
fn needs_you(tx: &Transaction, session_seq: i64) -> Result<(), AgentsError> {
    let name: String = tx
        .prepare_cached("SELECT state_name FROM agent_sessions WHERE seq = ?1")?
        .query_row([session_seq], |r| r.get(0))?;
    if name == "needs_you" {
        Ok(())
    } else {
        Err(conflict("an ask waits only on a session that needs you"))
    }
}

impl Store {
    /// The session asks `a`, and moves to `session` (its next record, `needs_you` naming a
    /// waiting ask) in the same transaction. A waiting ask needs a session that needs you:
    /// `session`, or the session already. An ask by a rule is kept answered, and the session
    /// is written only if given. The same key again answers the first ask, and writes nothing.
    pub fn ask(
        &mut self,
        a: &NewAsk,
        session: Option<&SessionRecord>,
    ) -> Result<AskSaved, AgentsError> {
        self.create_ask(a, session, None)
    }

    /// Only the one permission frozen at begin. No rules or replay.
    pub fn ask_incident(
        &mut self,
        a: &NewAsk,
        session: &SessionRecord,
        now: Timestamp,
    ) -> Result<AskSaved, AgentsError> {
        self.create_ask(a, Some(session), Some(now))
    }

    fn create_ask(
        &mut self,
        a: &NewAsk,
        session: Option<&SessionRecord>,
        incident_at: Option<Timestamp>,
    ) -> Result<AskSaved, AgentsError> {
        check(a)?;
        if let Some(record) = session {
            same_session(&a.session, record)?;
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(stored) = read(&tx, &a.session)? else {
            return Err(AgentsError::NotFound("session"));
        };
        let session_seq = super::known_session(&tx, &a.session)?;
        if let Some(now) = incident_at {
            permission::check(
                &tx,
                session.ok_or_else(|| conflict("incident record required"))?,
                now,
                Some(a),
                None,
            )?;
        } else {
            super::assistant::ordinary(&tx, session_seq)?;
        }
        let what = encode(&a.what, "what an ask asks")?;
        let repeat: Option<(i64, String)> = tx
            .prepare_cached(BY_KEY)?
            .query_row(params![session_seq, a.key], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        if let Some((seq, was)) = repeat {
            if incident_at.is_some() || was != what {
                return Err(conflict("that key asked something else"));
            }
            return Ok(AskSaved {
                ask: by_seq(&tx, seq)?,
                session: None,
                changes: AskChanges::default(),
                pins: Vec::new(),
            });
        }
        if a.rule.is_some() && stored.record.workstream.is_none() {
            return Err(invalid("rule", "a rule needs its session's workstream"));
        }
        let run: Option<i64> = tx
            .prepare_cached(OPEN_RUN)?
            .query_row([session_seq], |r| r.get(0))
            .optional()?;
        let Some(run) = run else {
            return Err(conflict("no run of this session is under way"));
        };
        if held(&tx, &a.id)?.is_some() {
            return Err(conflict("that ask id was given before"));
        }
        let (state, answer, by, ended) = if a.by_rule {
            let allow = Answer::Permission(PermissionChoice::AllowOnce);
            (
                "answered",
                Some(encode(&allow, "an answer")?),
                Some("rule"),
                Some(ns(a.asked_at)?),
            )
        } else {
            ("waiting", None, None, None)
        };
        tx.prepare_cached(
            "INSERT INTO agent_asks (id, session_seq, run_seq, ask_key, kind, what, rule, asked_at,
               state_name, answer, answered_by, ended_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        )?
        .execute(params![
            a.id.as_str(),
            session_seq,
            run,
            a.key,
            kind(&a.what),
            what,
            a.rule,
            ns(a.asked_at)?,
            state,
            answer,
            by,
            ended,
        ])?;
        let seq = tx.last_insert_rowid();
        if incident_at.is_some() {
            tx.execute(
                "UPDATE incident_sessions SET ask=?2 WHERE session_id=?1",
                params![a.session.as_str(), a.id.as_str()],
            )?;
        }
        let mut changes = AskChanges::default();
        let mut pins = Vec::new();
        let brief = match session {
            Some(record) => {
                let saved = save_in(&tx, record, a.asked_at)?;
                changes.removed = saved.withdrawn;
                pins = saved.pins;
                Some(saved.brief)
            }
            None => None,
        };
        let ask = by_seq(&tx, seq)?;
        if !a.by_rule {
            needs_you(&tx, session_seq)?;
            changes.asked.push(ask.clone());
        }
        tx.commit()?;
        Ok(AskSaved {
            ask,
            session: brief.map(fit),
            changes,
            pins,
        })
    }

    /// You answer `id` at `at`, and its session moves to `session`, its next record, in the
    /// same transaction: off `needs_you`, or to `needs_you` naming another ask still waiting.
    /// "Always allow" makes its rule in that transaction too.
    ///
    /// `not_found` for no such ask; [`AgentsError::AskEnded`] once it no longer waits;
    /// `conflict` for "Always allow" when it offers no rule; `invalid_params` for an answer
    /// that isn't one of its own.
    pub fn answer_ask(
        &mut self,
        id: &AskId,
        answer: &Answer,
        at: Timestamp,
        session: &SessionRecord,
    ) -> Result<AskSaved, AgentsError> {
        self.answer_owned(id, answer, at, session, None)
    }

    /// For an incident answer processed at the command time.
    pub fn answer_incident(
        &mut self,
        id: &AskId,
        answer: &Answer,
        at: Timestamp,
        session: &SessionRecord,
    ) -> Result<AskSaved, AgentsError> {
        self.answer_incident_at(id, answer, at, session, at)
    }

    /// Record the command's original time only if the permission is still
    /// valid when the writer handles the command at `now`.
    pub fn answer_incident_at(
        &mut self,
        id: &AskId,
        answer: &Answer,
        at: Timestamp,
        session: &SessionRecord,
        now: Timestamp,
    ) -> Result<AskSaved, AgentsError> {
        self.answer_owned(id, answer, at, session, Some(now))
    }

    fn answer_owned(
        &mut self,
        id: &AskId,
        answer: &Answer,
        at: Timestamp,
        session: &SessionRecord,
        incident_now: Option<Timestamp>,
    ) -> Result<AskSaved, AgentsError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let ask = held(&tx, id)?.ok_or(AgentsError::NotFound("ask"))?;
        if let Some(now) = incident_now {
            if !matches!(
                answer,
                Answer::Permission(
                    PermissionChoice::AllowOnce
                        | PermissionChoice::Deny
                        | PermissionChoice::DenyAndExplain { .. }
                )
            ) {
                return Err(conflict("an incident permits a single decision"));
            }
            permission::check(&tx, session, at, None, Some(id))?;
            permission::answerable(&tx, &session.id, at, now)?;
        } else {
            incident::ordinary(&tx, ask.session_seq)?;
        }
        if !ask.row.state.needs_you() {
            return Err(AgentsError::AskEnded {
                state: ask.row.state,
            });
        }
        check_answer(&ask, answer)?;
        same_session(&ask.row.session, session)?;
        let answered = end(&tx, ask.seq, &End::Answered { answer, by: "you" }, at)?;
        if matches!(answer, Answer::Permission(PermissionChoice::AlwaysAllow)) {
            let stored = read(&tx, &ask.row.session)?.ok_or(AgentsError::NotFound("session"))?;
            let workstream = stored
                .record
                .workstream
                .as_ref()
                .ok_or_else(|| conflict("a rule needs its session's workstream"))?;
            tx.prepare_cached(
                "INSERT INTO agent_rules (workstream_id, role, rule, made_at, ask_seq)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )?
            .execute(params![
                workstream.as_str(),
                role_name(stored.record.role),
                ask.rule,
                ns(at)?.max(ask.asked_at),
                ask.seq,
            ])?;
        }
        // The session's next record is always written: `save_in` refuses one still naming
        // this ask, as `names_a_waiting_ask` would.
        let saved = save_in(&tx, session, at)?;
        tx.commit()?;
        let mut changes = AskChanges::default();
        changes.removed.push(answered.clone());
        changes.removed.extend(saved.withdrawn);
        Ok(AskSaved {
            ask: answered,
            session: Some(fit(saved.brief)),
            changes,
            pins: saved.pins,
        })
    }

    /// Claude Code withdrew `id` (its call was cancelled) at `at`. Changes nothing once it no
    /// longer waits; else withdraws it, and writes `session` if given, in one transaction. The
    /// ask its session needs you for is withdrawn only with the session's next record:
    /// without one it is `conflict`, and nothing is written.
    pub fn withdraw_ask(
        &mut self,
        id: &AskId,
        at: Timestamp,
        session: Option<&SessionRecord>,
    ) -> Result<AskSaved, AgentsError> {
        self.end_ask(id, &End::Withdrawn, at, session, false)
    }

    /// The host's driver found no answer for the permission request `id` within its bound, at
    /// `at`. Changes nothing once it no longer waits; else expires it, and writes `session` if
    /// given, in one transaction. As for a withdrawal, the ask its session needs you for
    /// expires only with the session's next record. A question never expires: `conflict`.
    pub fn expire_ask(
        &mut self,
        id: &AskId,
        at: Timestamp,
        session: Option<&SessionRecord>,
    ) -> Result<AskSaved, AgentsError> {
        self.end_ask(id, &End::Expired, at, session, false)
    }

    pub fn expire_incident(
        &mut self,
        id: &AskId,
        at: Timestamp,
        session: &SessionRecord,
    ) -> Result<AskSaved, AgentsError> {
        self.end_ask(id, &End::Expired, at, Some(session), true)
    }

    fn end_ask(
        &mut self,
        id: &AskId,
        how: &End,
        at: Timestamp,
        session: Option<&SessionRecord>,
        incident: bool,
    ) -> Result<AskSaved, AgentsError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let ask = held(&tx, id)?.ok_or(AgentsError::NotFound("ask"))?;
        if incident {
            permission::check(
                &tx,
                session.ok_or_else(|| conflict("incident record required"))?,
                at,
                None,
                Some(id),
            )?;
        } else {
            incident::ordinary(&tx, ask.session_seq)?;
        }
        if matches!(how, End::Expired) && ask.kind != "permission" {
            return Err(conflict("a question doesn't expire"));
        }
        if let Some(record) = session {
            same_session(&ask.row.session, record)?;
        }
        if !ask.row.state.needs_you() {
            return Ok(AskSaved {
                ask: ask.row,
                session: None,
                changes: AskChanges::default(),
                pins: Vec::new(),
            });
        }
        let ended = end(&tx, ask.seq, how, at)?;
        let mut changes = AskChanges::default();
        changes.removed.push(ended.clone());
        let mut pins = Vec::new();
        let brief = match session {
            Some(record) => {
                let saved = save_in(&tx, record, at)?;
                changes.removed.extend(saved.withdrawn);
                pins = saved.pins;
                Some(saved.brief)
            }
            None => None,
        };
        names_a_waiting_ask(&tx, ask.session_seq)?;
        tx.commit()?;
        Ok(AskSaved {
            ask: ended,
            session: brief.map(fit),
            changes,
            pins,
        })
    }

    /// The ask `id`, as the Inbox and its session show it.
    pub fn ask_row(&self, id: &AskId) -> Result<Option<AskRow>, StoreError> {
        self.conn
            .prepare_cached(&sql(BY_ID))?
            .query_row([id.as_str()], |r| Ok(row(r)))
            .optional()?
            .transpose()
    }

    /// The ask and its private call key, for checking a host record before writing it.
    /// The key is never part of the row shown in the Inbox.
    pub fn ask_row_with_key(&self, id: &AskId) -> Result<Option<(AskRow, String)>, StoreError> {
        let query = format!("SELECT {COLUMNS}, a.ask_key FROM agent_asks a {JOINS} {BY_ID}");
        self.conn
            .prepare_cached(&query)?
            .query_row([id.as_str()], |r| {
                let key = r.get("ask_key")?;
                Ok(row(r).map(|ask| (ask, key)))
            })
            .optional()?
            .transpose()
    }

    /// The rules you made for `role`'s sessions in `workstream`, oldest first, as the host's
    /// JSON. The host matches them; an ask one covers is asked [`NewAsk::by_rule`].
    pub fn agent_rules(
        &self,
        workstream: &WorkstreamId,
        role: AgentRole,
    ) -> Result<Vec<String>, StoreError> {
        Ok(self
            .conn
            .prepare_cached(RULES)?
            .query_map(params![workstream.as_str(), role_name(role)], |r| r.get(0))?
            .collect::<Result<_, _>>()?)
    }
}

fn fit(mut brief: SessionBrief) -> SessionBrief {
    brief.fit();
    brief
}
