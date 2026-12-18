//! A session's runs: each time a process ran it, by the daemon's own run id (the MCP
//! endpoint's). Never on the wire; what a run fetched hangs from it.

use armageddon_proto::Timestamp;
use armageddon_proto::local_api::ActivityId;
use armageddon_proto::local_api::agents::SessionBrief;
use armageddon_proto::local_api::ids::SessionId;
use armageddon_proto::local_api::pins::PinsChange;
use rusqlite::{OptionalExtension, TransactionBehavior, params};

use super::asks::{AskChanges, names_a_waiting_ask, withdraw_run};
use super::sessions::{SessionRecord, save_in};
use super::{AgentsError, conflict, invalid, known_session, ns};
use crate::store::time::from_ns;
use crate::store::{Store, StoreError};

/// A run id, in bytes.
const MAX_RUN_ID_BYTES: usize = 128;

/// How a run ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunOutcome {
    /// Its turn ended well: idle or done.
    Rested,
    Failed,
    Stopped,
    /// Opened live: you drive it now.
    Parked,
    /// The daemon stopped under it.
    Interrupted,
}

impl RunOutcome {
    fn as_str(self) -> &'static str {
        match self {
            Self::Rested => "rested",
            Self::Failed => "failed",
            Self::Stopped => "stopped",
            Self::Parked => "parked",
            Self::Interrupted => "interrupted",
        }
    }
}

/// What the daemon's start found under way.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Interrupted {
    /// The runs ended, `interrupted`.
    pub runs: usize,
    /// Their permission requests, withdrawn: their processes are gone. Questions wait on.
    pub asks: AskChanges,
    /// `Happened::Rule` items written for the proposals those runs hid on arrival.
    pub activity: Vec<ActivityId>,
}

/// What a run's end did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunEnded {
    /// The session, when the call wrote it, fit.
    pub session: Option<SessionBrief>,
    /// The permission requests it withdrew, and the asks the session's move withdrew.
    pub asks: AskChanges,
    /// `Happened::Rule` items written for the proposals this run hid on arrival.
    pub activity: Vec<ActivityId>,
    /// Shown pins of this session whose `resting` state changed (session ended or resumed).
    pub pins: Vec<PinsChange>,
}

/// A run, by its id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunOf {
    pub session: SessionId,
    /// From 1 within its session.
    pub n: u32,
    /// Still under way.
    pub open: bool,
}

pub(super) const OPEN_RUN: &str =
    "SELECT seq, started_at FROM agent_runs WHERE session_seq = ?1 AND ended_at IS NULL";

impl Store {
    /// A run of `session` starts, as `run_id`; answers its `n`. `conflict` while another
    /// runs: a session has one process at a time.
    pub fn start_run(
        &mut self,
        session: &SessionId,
        run_id: &str,
        at: Timestamp,
    ) -> Result<u32, AgentsError> {
        if run_id.is_empty() || run_id.len() > MAX_RUN_ID_BYTES {
            return Err(invalid("run", format!("1 to {MAX_RUN_ID_BYTES} bytes")));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let seq = known_session(&tx, session)?;
        super::review::session::ordinary(&tx, seq)?;
        super::incident::session::ordinary(&tx, seq)?;
        let open: Option<i64> = tx
            .prepare_cached(OPEN_RUN)?
            .query_row([seq], |row| row.get(0))
            .optional()?;
        if open.is_some() {
            return Err(conflict("a run of this session is under way"));
        }
        let taken: Option<i64> = tx
            .prepare_cached("SELECT seq FROM agent_runs WHERE run_id = ?1")?
            .query_row([run_id], |row| row.get(0))
            .optional()?;
        if taken.is_some() {
            return Err(conflict("that run id was given before"));
        }
        let n: i64 = tx
            .prepare_cached(
                "SELECT coalesce(max(n), 0) + 1 FROM agent_runs WHERE session_seq = ?1",
            )?
            .query_row([seq], |row| row.get(0))?;
        tx.prepare_cached(
            "INSERT INTO agent_runs (session_seq, n, run_id, started_at) VALUES (?1, ?2, ?3, ?4)",
        )?
        .execute(params![seq, n, run_id, ns(at)?])?;
        super::assistant::bind_run(&tx, seq, tx.last_insert_rowid())?;
        let n = u32::try_from(n).map_err(|e| StoreError::decode("a run's n", e))?;
        tx.commit()?;
        Ok(n)
    }

    /// The run of `session` under way ends, at `at` or its start if later, and its permission
    /// requests still waiting are withdrawn: its process is gone. A question waits on. `next`,
    /// the session's next record, is written in the same transaction, after the withdrawals;
    /// without it, ending the run is `conflict` when it withdraws the ask the session needs
    /// you for. `conflict` too when no run is under way.
    pub fn end_run(
        &mut self,
        session: &SessionId,
        outcome: RunOutcome,
        at: Timestamp,
        next: Option<&SessionRecord>,
    ) -> Result<RunEnded, AgentsError> {
        if next.is_some_and(|r| &r.id != session) {
            return Err(invalid("session", "the run's own session"));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let seq = known_session(&tx, session)?;
        super::assistant::ordinary(&tx, seq)?;
        let ended = end_in(&tx, seq, outcome, at, next)?;
        tx.commit()?;
        Ok(ended)
    }

    /// Generic run lookup for tools. Automatic reviews, investigations and Coders have no tool
    /// grant and are visible only through their dedicated recovery API.
    pub fn run_of(&self, run_id: &str) -> Result<Option<RunOf>, StoreError> {
        let row: Option<(String, i64, bool)> = self
            .conn
            .prepare_cached(
                "SELECT s.id, r.n, r.ended_at IS NULL FROM agent_runs r
                 JOIN agent_sessions s ON s.seq = r.session_seq WHERE r.run_id = ?1
                 AND NOT EXISTS(SELECT 1 FROM review_sessions j WHERE j.session_id=s.id)
                 AND NOT EXISTS(SELECT 1 FROM incident_sessions i WHERE i.session_id=s.id)
                 AND NOT EXISTS(SELECT 1 FROM coder_jobs c WHERE c.session_id=s.id)",
            )?
            .query_row([run_id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .optional()?;
        row.map(|(session, n, open)| {
            Ok(RunOf {
                session: session
                    .parse()
                    .map_err(|e| StoreError::decode("a session's id", e))?,
                n: u32::try_from(n).map_err(|e| StoreError::decode("a run's n", e))?,
                open,
            })
        })
        .transpose()
    }

    /// At startup, recover the Ask panel separately with [`Store::pending_assistant`] first.
    /// Mark each remaining ordinary run still under way as `interrupted` at the later
    /// of its start and its session's last entry (the last thing
    /// known to have happened). Their permission requests still waiting are withdrawn at
    /// that time, in the same transaction; a question waits on.
    ///
    /// The one call that may leave a session needing you for an ask that has ended: core
    /// can't make the host's record. The host's restart rule moves each such session at each
    /// start, before anything runs, from [`Store::open_agent_sessions`] (to queued, or
    /// failed as interrupted), so it holds after a crash too.
    pub fn interrupt_runs(&mut self) -> Result<Interrupted, AgentsError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let ended: Vec<(i64, i64)> = tx
            .prepare_cached(
                "UPDATE agent_runs SET outcome = 'interrupted', ended_at = max(started_at,
                   coalesce((SELECT e.at FROM agent_entries e
                             WHERE e.session_seq = agent_runs.session_seq
                             ORDER BY e.n DESC LIMIT 1), started_at))
                 WHERE ended_at IS NULL AND session_seq NOT IN (SELECT session_seq FROM assistant_panel)
                 AND NOT EXISTS(SELECT 1 FROM agent_sessions s JOIN review_sessions j ON j.session_id=s.id WHERE s.seq=agent_runs.session_seq)
                 AND NOT EXISTS(SELECT 1 FROM agent_sessions s JOIN incident_sessions i ON i.session_id=s.id WHERE s.seq=agent_runs.session_seq)
                 AND NOT EXISTS(SELECT 1 FROM agent_sessions s JOIN coder_jobs c ON c.session_id=s.id WHERE s.seq=agent_runs.session_seq)
                 RETURNING seq, ended_at",
            )?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<_, _>>()?;
        let mut out = Interrupted {
            runs: ended.len(),
            asks: AskChanges::default(),
            activity: Vec::new(),
        };
        for (run, at) in ended {
            let at = from_ns(at);
            out.asks.removed.extend(withdraw_run(&tx, run, at)?);
            out.activity
                .extend(crate::store::proposals::flush_run_hides(
                    &tx,
                    run,
                    at.as_jiff(),
                )?);
        }
        tx.commit()?;
        Ok(out)
    }
}

pub(super) fn end_in(
    tx: &rusqlite::Transaction,
    seq: i64,
    outcome: RunOutcome,
    at: Timestamp,
    next: Option<&SessionRecord>,
) -> Result<RunEnded, AgentsError> {
    let open: Option<(i64, i64)> = tx
        .prepare_cached(OPEN_RUN)?
        .query_row([seq], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()?;
    let Some((run, started)) = open else {
        return Err(conflict("no run of this session is under way"));
    };
    let ended = ns(at)?.max(started);
    tx.prepare_cached("UPDATE agent_runs SET ended_at = ?2, outcome = ?3 WHERE seq = ?1")?
        .execute(params![run, ended, outcome.as_str()])?;
    let mut asks = AskChanges {
        asked: Vec::new(),
        removed: withdraw_run(tx, run, from_ns(ended))?,
    };
    let mut pins = Vec::new();
    let brief = match next {
        Some(record) => {
            let mut saved = save_in(tx, record, from_ns(ended))?;
            asks.removed.extend(saved.withdrawn);
            pins = saved.pins;
            saved.brief.fit();
            Some(saved.brief)
        }
        None => None,
    };
    names_a_waiting_ask(tx, seq)?;
    let activity = crate::store::proposals::flush_run_hides(tx, run, from_ns(ended).as_jiff())?;
    Ok(RunEnded {
        session: brief,
        asks,
        activity,
        pins,
    })
}
