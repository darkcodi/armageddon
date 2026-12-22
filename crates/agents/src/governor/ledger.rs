//! What was spent, kept across a restart: the daemon's store implements [`Ledger`] with
//! SQLite, the tests with [`MemoryLedger`].

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use super::day::Micros;
use crate::model::AgentKind;
use crate::runtime::BoxFuture;

/// A run's id in the ledger: a v7 uuid, so ids sort by when they were made.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct RunId(String);

impl RunId {
    pub fn random() -> Self {
        Self(uuid::Uuid::now_v7().hyphenated().to_string())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// A run's id as the daemon's ledger kept it.
    pub fn kept(id: String) -> Self {
        Self(id)
    }
}

/// A run's reservation, written before it starts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reservation {
    pub id: RunId,
    pub role: AgentKind,
    /// The most it may spend, when it has a budget.
    pub most: Option<Micros>,
    pub at: Timestamp,
    /// The session it runs, for a session.
    pub session: Option<String>,
}

/// What a run was charged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Charge {
    pub usd: Micros,
    pub at: Timestamp,
    /// It failed, or nothing ran.
    pub failed: bool,
    /// The session's whole cost so far, as Claude Code reports it: a resume's charge is
    /// what it adds to this.
    pub session_total: Option<Micros>,
    /// No cost was reported, so `usd` is the run's most, or 0 for a run with no budget:
    /// Settings shows it as unknown, not as that figure.
    #[serde(default)]
    pub estimated: bool,
}

/// A reservation, and its charge once it has one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub reservation: Reservation,
    pub charge: Option<Charge>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the ledger: {0}")]
pub struct LedgerError(pub String);

pub trait Ledger: Send + Sync {
    fn reserve(&self, r: Reservation) -> BoxFuture<'_, Result<(), LedgerError>>;
    /// Closes the run's reservation with this charge. Charging a run again replaces its
    /// charge; charging an id never reserved does nothing.
    fn charge(&self, id: RunId, charge: Charge) -> BoxFuture<'_, Result<(), LedgerError>>;
    /// Every run charged at or after `from`, and every reservation still open.
    fn since(&self, from: Timestamp) -> BoxFuture<'_, Result<Vec<Entry>, LedgerError>>;
    /// The highest `session_total` charged for this session.
    fn session_total(&self, session: String) -> BoxFuture<'_, Result<Option<Micros>, LedgerError>>;
}

/// A ledger in memory. It counts every write, so tests can check each run is charged once,
/// and can be told to fail.
#[derive(Debug, Clone, Default)]
pub struct MemoryLedger {
    inner: Arc<Mutex<Memory>>,
}

#[derive(Debug, Default)]
struct Memory {
    entries: BTreeMap<RunId, Entry>,
    order: Vec<RunId>,
    charges: BTreeMap<RunId, u32>,
    fail_reserve: bool,
    fail_charge: bool,
}

impl MemoryLedger {
    fn lock(&self) -> std::sync::MutexGuard<'_, Memory> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Every entry, in the order reserved.
    pub fn entries(&self) -> Vec<Entry> {
        let m = self.lock();
        m.order
            .iter()
            .filter_map(|id| m.entries.get(id).cloned())
            .collect()
    }

    /// How many times each run was charged.
    pub fn charges(&self) -> BTreeMap<RunId, u32> {
        self.lock().charges.clone()
    }

    /// A ledger that already holds this entry, as one restarted over it would.
    pub fn insert(&self, e: Entry) {
        let mut m = self.lock();
        m.order.push(e.reservation.id.clone());
        m.entries.insert(e.reservation.id.clone(), e);
    }

    pub fn fail_reserve(&self, fail: bool) {
        self.lock().fail_reserve = fail;
    }

    pub fn fail_charge(&self, fail: bool) {
        self.lock().fail_charge = fail;
    }
}

impl Ledger for MemoryLedger {
    fn reserve(&self, r: Reservation) -> BoxFuture<'_, Result<(), LedgerError>> {
        let res = {
            let mut m = self.lock();
            if m.fail_reserve {
                Err(LedgerError("reserve refused".into()))
            } else {
                m.order.push(r.id.clone());
                m.entries.insert(
                    r.id.clone(),
                    Entry {
                        reservation: r,
                        charge: None,
                    },
                );
                Ok(())
            }
        };
        Box::pin(async move {
            tokio::task::yield_now().await;
            res
        })
    }

    fn charge(&self, id: RunId, charge: Charge) -> BoxFuture<'_, Result<(), LedgerError>> {
        Box::pin(async move {
            tokio::task::yield_now().await;
            let mut m = self.lock();
            if m.fail_charge {
                return Err(LedgerError("charge refused".into()));
            }
            if let Some(e) = m.entries.get_mut(&id) {
                e.charge = Some(charge);
                *m.charges.entry(id).or_default() += 1;
            }
            Ok(())
        })
    }

    fn since(&self, from: Timestamp) -> BoxFuture<'_, Result<Vec<Entry>, LedgerError>> {
        let all = self
            .entries()
            .into_iter()
            .filter(|e| e.charge.is_none_or(|c| c.at >= from))
            .collect();
        Box::pin(async move { Ok(all) })
    }

    fn session_total(&self, session: String) -> BoxFuture<'_, Result<Option<Micros>, LedgerError>> {
        let best = self
            .entries()
            .into_iter()
            .filter(|e| e.reservation.session.as_deref() == Some(session.as_str()))
            .filter_map(|e| e.charge.and_then(|c| c.session_total))
            .max();
        Box::pin(async move { Ok(best) })
    }
}
