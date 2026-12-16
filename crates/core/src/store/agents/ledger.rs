//! The governor's ledger: what each run was allowed and what it was charged, across restarts.
//! The rules are its trait's (crates/agents' `Ledger`), which the daemon implements over these.

use armageddon_proto::Timestamp;
use armageddon_proto::local_api::proposals::AgentRole;
use rusqlite::{Row, TransactionBehavior, params};

use super::sessions::{role_name, role_of};
use super::{AgentsError, conflict, from_col, invalid, ns, u64_col};
use crate::store::time::from_ns;
use crate::store::{Store, StoreError};

/// A session's key in the ledger (Claude Code's id for it), in bytes.
pub const MAX_LEDGER_SESSION_BYTES: usize = 64;
/// A run's id in the ledger, in bytes.
const MAX_LEDGER_RUN_BYTES: usize = 128;

/// A run's reservation, written before it starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LedgerReservation {
    /// The governor's id for the run.
    pub run: String,
    pub role: AgentRole,
    /// The most it may spend, in micro-dollars, when it has a budget.
    pub most: Option<u64>,
    pub at: Timestamp,
    /// The session it runs, by the governor's key for it: opaque.
    pub session: Option<String>,
}

/// What a run was charged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LedgerCharge {
    pub usd: u64,
    pub at: Timestamp,
    /// It failed, or nothing ran.
    pub failed: bool,
    /// The session's whole cost so far, as Claude Code reports it.
    pub session_total: Option<u64>,
    /// No cost was reported.
    pub estimated: bool,
}

/// A reservation, and its charge once it has one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LedgerEntry {
    pub reservation: LedgerReservation,
    pub charge: Option<LedgerCharge>,
}

pub(super) const SINCE: &str =
    "SELECT rowid AS r, run_id, role, most, at, session, charged_at, usd, failed,
       session_total, estimated FROM agent_ledger INDEXED BY agent_ledger_charged
     WHERE charged_at >= ?1
     UNION ALL
     SELECT rowid AS r, run_id, role, most, at, session, charged_at, usd, failed,
       session_total, estimated FROM agent_ledger INDEXED BY agent_ledger_charged
     WHERE charged_at IS NULL
     ORDER BY r";

pub(super) const SESSION_TOTAL: &str = "SELECT max(session_total) FROM agent_ledger
     WHERE session = ?1 AND session_total IS NOT NULL";

fn entry(row: &Row) -> Result<LedgerEntry, StoreError> {
    let opt_u64 = |i: usize, what| -> Result<Option<u64>, StoreError> {
        row.get::<_, Option<i64>>(i)?
            .map(|v| from_col(v, what))
            .transpose()
    };
    let charged_at: Option<i64> = row.get(6)?;
    let charge = match charged_at {
        None => None,
        Some(at) => Some(LedgerCharge {
            usd: opt_u64(7, "a charge")?.unwrap_or(0),
            at: from_ns(at),
            failed: row.get::<_, Option<bool>>(8)?.unwrap_or(false),
            session_total: opt_u64(9, "a session's total")?,
            estimated: row.get::<_, Option<bool>>(10)?.unwrap_or(false),
        }),
    };
    Ok(LedgerEntry {
        reservation: LedgerReservation {
            run: row.get(1)?,
            role: role_of(&row.get::<_, String>(2)?)?,
            most: opt_u64(3, "a run's most")?,
            at: from_ns(row.get(4)?),
            session: row.get(5)?,
        },
        charge,
    })
}

impl Store {
    /// Writes a run's reservation: one INSERT, all or nothing. `conflict` for a run reserved
    /// before.
    pub fn ledger_reserve(&mut self, r: &LedgerReservation) -> Result<(), AgentsError> {
        if r.run.is_empty() || r.run.len() > MAX_LEDGER_RUN_BYTES {
            return Err(invalid("run", format!("1 to {MAX_LEDGER_RUN_BYTES} bytes")));
        }
        if r.session
            .as_ref()
            .is_some_and(|s| s.len() > MAX_LEDGER_SESSION_BYTES)
        {
            return Err(invalid(
                "session",
                format!("at most {MAX_LEDGER_SESSION_BYTES} bytes"),
            ));
        }
        let most = r.most.map(|m| u64_col(m, "most")).transpose()?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let inserted = tx
            .prepare_cached(
                "INSERT INTO agent_ledger (run_id, role, most, at, session)
                 VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT (run_id) DO NOTHING",
            )?
            .execute(params![
                r.run,
                role_name(r.role),
                most,
                ns(r.at)?,
                r.session
            ])?;
        if inserted == 0 {
            return Err(conflict("that run was reserved before"));
        }
        tx.commit()?;
        Ok(())
    }

    /// Closes a run's reservation with `charge`. Charging it again replaces the charge; a run
    /// never reserved changes nothing.
    pub fn ledger_charge(&mut self, run: &str, charge: &LedgerCharge) -> Result<(), AgentsError> {
        let usd = u64_col(charge.usd, "usd")?;
        let total = charge
            .session_total
            .map(|t| u64_col(t, "session_total"))
            .transpose()?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.prepare_cached(
            "UPDATE agent_ledger SET charged_at = ?2, usd = ?3, failed = ?4, session_total = ?5,
               estimated = ?6 WHERE run_id = ?1",
        )?
        .execute(params![
            run,
            ns(charge.at)?,
            usd,
            charge.failed,
            total,
            charge.estimated
        ])?;
        tx.commit()?;
        Ok(())
    }

    /// Every run charged at or after `from`, and every reservation still open however old, in
    /// the order reserved.
    pub fn ledger_since(&self, from: Timestamp) -> Result<Vec<LedgerEntry>, StoreError> {
        let mut stmt = self.conn.prepare_cached(SINCE)?;
        let rows = stmt.query_map([ns(from)?], |row| Ok(entry(row)))?;
        rows.map(|r| r?).collect()
    }

    /// The highest `session_total` charged for `session` (the governor's key for it).
    pub fn ledger_session_total(&self, session: &str) -> Result<Option<u64>, StoreError> {
        let total: Option<i64> = self
            .conn
            .prepare_cached(SESSION_TOTAL)?
            .query_row([session], |row| row.get(0))?;
        total.map(|t| from_col(t, "a session's total")).transpose()
    }
}
