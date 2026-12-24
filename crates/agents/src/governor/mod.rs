//! The governor limits concurrent runs by role and across all roles. Each run holds a
//! [`Permit`] until it finishes. The [`Ledger`] records reported costs independently of
//! admission, including the incremental cost of a resumed session.

pub mod day;
pub mod ledger;
mod state;
pub mod wall;
pub mod wrap;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use jiff::Timestamp;
use jiff::civil::Date;
use tokio::sync::oneshot;

use crate::model::AgentKind;
pub use day::Micros;
use day::{day_of, micros, start_of};
pub use ledger::{Charge, Entry, Ledger, LedgerError, MemoryLedger, Reservation, RunId};
use state::{State, Waiter};
pub use wall::{SystemWall, Wall};
pub use wrap::{Admit, Admitted, GovernedInference, GovernedRuntime, Ticket};

/// One role's limits, or the total's.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Limit {
    /// How many may run at once. 0 turns the role off.
    pub at_once: u32,
}

impl Limit {
    pub const fn new(at_once: u32) -> Self {
        Self { at_once }
    }
}

/// Every role's limits and the total's. A role with none of its own is limited by the
/// total alone.
#[derive(Debug, Clone, PartialEq)]
pub struct Limits {
    pub roles: HashMap<AgentKind, Limit>,
    pub total: Limit,
}

impl Limits {
    pub fn new(total: Limit) -> Self {
        Self {
            roles: HashMap::new(),
            total,
        }
    }

    pub fn with(mut self, role: AgentKind, limit: Limit) -> Self {
        self.roles.insert(role, limit);
        self
    }

    pub fn with_total(mut self, total: Limit) -> Self {
        self.total = total;
        self
    }

    pub fn of(&self, role: AgentKind) -> Limit {
        self.roles.get(&role).copied().unwrap_or(self.total)
    }

    /// Default concurrency by role and in total.
    pub fn proposed() -> Self {
        Self::new(Limit::new(8))
            .with(AgentKind::Categorizer, Limit::new(1))
            .with(AgentKind::Hat, Limit::new(1))
            .with(AgentKind::Discovery, Limit::new(2))
            .with(AgentKind::Lead, Limit::new(6))
            .with(AgentKind::Subagent, Limit::new(4))
    }
}

/// Why a run will never start.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refused {
    #[error("this role is turned off")]
    Off,
    #[error("its reservation couldn't be written: {0}")]
    Ledger(String),
}

/// How a run ended, for its charge.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Outcome {
    /// The run completed. Missing or invalid costs are recorded as unknown.
    Ran { cost: Option<f64> },
    /// It ran and failed. Charged as [`Outcome::Ran`], and counted as failed.
    Failed { cost: Option<f64> },
    /// Nothing ran (a request refused before starting, a program that couldn't start):
    /// charged nothing, and counted as failed.
    NothingRan,
}

/// Why a queued run waits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Waiting {
    /// No slot in its role or in the total.
    Slots,
    /// Behind an earlier run of its role.
    Behind,
}

/// A role's day so far, or all roles'.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Usage {
    pub running: u32,
    pub at_once: u32,
    /// Runs that failed today, including those that never started.
    pub failed: u32,
    pub queued: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Queued {
    pub role: AgentKind,
    /// The session it would run, when it is one.
    pub session: Option<String>,
    pub since: Timestamp,
    pub waiting: Waiting,
}

/// Current concurrency, queue and daily failure counts.
#[derive(Debug, Clone, PartialEq)]
pub struct Status {
    pub day: Date,
    pub roles: HashMap<AgentKind, Usage>,
    pub total: Usage,
    /// In the order they asked.
    pub queue: Vec<Queued>,
}

struct Shared {
    state: Mutex<State>,
    ledger: Arc<dyn Ledger>,
    wall: Arc<dyn Wall>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Today, rolled to the wall's day.
    fn today(&self) -> MutexGuard<'_, State> {
        let (now, tz) = (self.wall.now(), self.wall.tz());
        let mut s = self.lock();
        s.roll(now, &tz);
        s
    }

    fn release(&self, role: AgentKind, charge: Charge) {
        let (now, tz) = (self.wall.now(), self.wall.tz());
        let mut s = self.lock();
        s.roll(now, &tz);
        s.unadmit(role);
        if charge.failed && day_of(charge.at, &tz) >= day_of(now, &tz) {
            s.record_failure(role);
        }
        s.dispatch();
    }
}

/// The governor. Cheap to clone: clones share one state.
#[derive(Clone)]
pub struct Governor {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for Governor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Governor").finish_non_exhaustive()
    }
}

impl Governor {
    /// Restore today's failure counts and close interrupted runs with an unknown cost.
    pub async fn open(
        limits: Limits,
        ledger: Arc<dyn Ledger>,
        wall: Arc<dyn Wall>,
    ) -> Result<Self, LedgerError> {
        let (now, tz) = (wall.now(), wall.tz());
        let today = day_of(now, &tz);
        let start = start_of(today, &tz).unwrap_or(now);
        let mut state = State::new(limits, today);
        for e in ledger.since(start).await? {
            let r = &e.reservation;
            let charge = match e.charge {
                Some(c) => c,
                None => {
                    let c = Charge {
                        usd: 0,
                        at: r.at,
                        failed: true,
                        session_total: None,
                        estimated: true,
                    };
                    ledger.charge(r.id.clone(), c).await?;
                    c
                }
            };
            if charge.failed && day_of(charge.at, &tz) >= today {
                state.record_failure(r.role);
            }
        }
        Ok(Self {
            shared: Arc::new(Shared {
                state: Mutex::new(state),
                ledger,
                wall,
            }),
        })
    }

    /// Waits for a slot. Dropping the future cancels the request.
    pub async fn permit(&self, role: AgentKind) -> Result<Permit, Refused> {
        self.permit_for(role, None).await
    }

    pub(crate) async fn permit_for(
        &self,
        role: AgentKind,
        session: Option<String>,
    ) -> Result<Permit, Refused> {
        let sh = &self.shared;
        let mut guard = queue(sh, role, session.clone()).await?;
        let id = RunId::random();
        {
            let mut s = sh.lock();
            s.admitted.remove(&guard.key);
            guard.stage = Stage::Reserving(id.clone());
        }
        let reservation = Reservation {
            id: id.clone(),
            role,
            at: sh.wall.now(),
            session,
        };
        if let Err(e) = sh.ledger.reserve(reservation).await {
            // Nothing was written: give the slot back, charging nothing.
            guard.stage = Stage::Done;
            let mut s = sh.lock();
            s.unadmit(role);
            s.dispatch();
            return Err(Refused::Ledger(e.0));
        }
        guard.stage = Stage::Done;
        Ok(Permit {
            shared: Arc::clone(sh),
            id,
            role,
            state: PermitState::Open,
        })
    }
}

/// The guard returns the slot if admission is cancelled.
async fn queue(
    sh: &Arc<Shared>,
    role: AgentKind,
    session: Option<String>,
) -> Result<Pending, Refused> {
    let (key, rx) = {
        let mut s = sh.lock();
        if s.disabled(role) {
            return Err(Refused::Off);
        }
        let key = s.next_key;
        s.next_key += 1;
        let (tx, rx) = oneshot::channel();
        s.queues.entry(role).or_default().push_back(Waiter {
            key,
            since: sh.wall.now(),
            session,
            tx,
        });
        s.dispatch();
        (key, rx)
    };
    let mut guard = Pending {
        shared: Arc::clone(sh),
        role,
        key,
        stage: Stage::Queued,
    };
    match rx.await {
        Ok(Ok(())) => Ok(guard),
        Ok(Err(refused)) => {
            guard.stage = Stage::Done;
            Err(refused)
        }
        // The sender is only dropped after sending.
        Err(_) => {
            guard.stage = Stage::Done;
            Err(Refused::Off)
        }
    }
}

impl Governor {
    /// Why `session` waits for a permit, while it does.
    pub fn waiting(&self, session: &str) -> Option<Waiting> {
        self.status()
            .queue
            .into_iter()
            .find(|q| q.session.as_deref() == Some(session))
            .map(|q| q.waiting)
    }

    /// The most a session has cost, as the ledger holds it: what a resume adds to.
    pub(crate) async fn session_total(&self, session: String) -> Option<Micros> {
        self.shared
            .ledger
            .session_total(session)
            .await
            .ok()
            .flatten()
    }

    /// What runs and what waits, including sessions waiting on a user decision.
    pub fn status(&self) -> Status {
        let s = self.shared.today();
        let usage = |u: state::Use, l: Limit, queued: usize| Usage {
            running: u.running,
            at_once: l.at_once,
            failed: u.failed,
            queued,
        };
        let roles = AgentKind::ALL
            .iter()
            .map(|r| {
                let q = s.queues.get(r).map_or(0, std::collections::VecDeque::len);
                let u = s.roles.get(r).copied().unwrap_or_default();
                (*r, usage(u, s.limits.of(*r), q))
            })
            .collect();
        let queued: usize = s.queues.values().map(std::collections::VecDeque::len).sum();
        let total = usage(s.total, s.limits.total, queued);
        let mut queue: Vec<(u64, Queued)> = Vec::new();
        for (role, q) in &s.queues {
            for (i, w) in q.iter().enumerate() {
                let waiting = if i > 0 {
                    Waiting::Behind
                } else {
                    Waiting::Slots
                };
                queue.push((
                    w.key,
                    Queued {
                        role: *role,
                        session: w.session.clone(),
                        since: w.since,
                        waiting,
                    },
                ));
            }
        }
        queue.sort_by_key(|(k, _)| *k);
        Status {
            day: s.day,
            roles,
            total,
            queue: queue.into_iter().map(|(_, q)| q).collect(),
        }
    }

    /// Apply concurrency changes immediately and refuse any newly disabled roles.
    pub fn set_limits(&self, limits: Limits) {
        let mut s = self.shared.lock();
        s.limits = limits;
        s.refuse_disabled();
        s.dispatch();
    }
}

/// Where a `permit()` is, for its drop.
enum Stage {
    Queued,
    Reserving(RunId),
    Done,
}

/// Undoes a `permit()` dropped before it returned.
struct Pending {
    shared: Arc<Shared>,
    role: AgentKind,
    key: u64,
    stage: Stage,
}

impl Drop for Pending {
    fn drop(&mut self) {
        let sh = &self.shared;
        match std::mem::replace(&mut self.stage, Stage::Done) {
            Stage::Done => {}
            Stage::Queued => {
                let mut s = sh.lock();
                if !s.remove(self.role, self.key) && s.admitted.remove(&self.key) {
                    // Admitted, never taken.
                    s.unadmit(self.role);
                }
                s.dispatch();
            }
            Stage::Reserving(id) => {
                {
                    let mut s = sh.lock();
                    s.unadmit(self.role);
                    s.dispatch();
                }
                // Close any ledger entry for this cancelled request before a restart
                // can count it as an interrupted run.
                let zero = Charge {
                    usd: 0,
                    at: sh.wall.now(),
                    failed: false,
                    session_total: None,
                    estimated: false,
                };
                if let Ok(h) = tokio::runtime::Handle::try_current() {
                    let sh = Arc::clone(sh);
                    h.spawn(async move {
                        let _ = sh.ledger.charge(id, zero).await;
                    });
                }
            }
        }
    }
}

enum PermitState {
    Open,
    /// Being charged this: a drop now charges the same.
    Charging(Charge),
    Released,
}

/// A run's right to start. Drop without [`Permit::finish`] records a failure with unknown cost.
pub struct Permit {
    shared: Arc<Shared>,
    id: RunId,
    role: AgentKind,
    state: PermitState,
}

impl std::fmt::Debug for Permit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Permit")
            .field("id", &self.id)
            .field("role", &self.role)
            .finish_non_exhaustive()
    }
}

impl Permit {
    pub fn id(&self) -> &RunId {
        &self.id
    }

    pub fn role(&self) -> AgentKind {
        self.role
    }

    /// Gives the permit back unused: nothing ran, so nothing is charged ([`Outcome::NothingRan`]).
    /// For a drop, where [`finish`](Self::finish) can't be awaited.
    pub(crate) fn unused(mut self) {
        self.state = PermitState::Charging(Charge {
            usd: 0,
            at: self.shared.wall.now(),
            failed: true,
            session_total: None,
            estimated: false,
        });
    }

    /// Record the outcome and free the slot after the ledger write.
    pub async fn finish(self, outcome: Outcome) -> Result<(), LedgerError> {
        let (usd, failed, estimated) = match outcome {
            Outcome::Ran { cost } | Outcome::Failed { cost } => {
                let failed = matches!(outcome, Outcome::Failed { .. });
                match cost.and_then(micros) {
                    Some(u) => (u, failed, false),
                    None => (0, failed, true),
                }
            }
            Outcome::NothingRan => (0, true, false),
        };
        self.settle(usd, failed, None, estimated).await
    }

    pub(crate) async fn settle(
        mut self,
        usd: Micros,
        failed: bool,
        session_total: Option<Micros>,
        estimated: bool,
    ) -> Result<(), LedgerError> {
        let charge = Charge {
            usd,
            at: self.shared.wall.now(),
            failed,
            session_total,
            estimated,
        };
        self.state = PermitState::Charging(charge);
        let written = self.shared.ledger.charge(self.id.clone(), charge).await;
        self.state = PermitState::Released;
        self.shared.release(self.role, charge);
        written
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        let charge = match std::mem::replace(&mut self.state, PermitState::Released) {
            PermitState::Released => return,
            PermitState::Charging(c) => c,
            PermitState::Open => Charge {
                usd: 0,
                at: self.shared.wall.now(),
                failed: true,
                session_total: None,
                estimated: true,
            },
        };
        let (sh, id, role) = (Arc::clone(&self.shared), self.id.clone(), self.role);
        match tokio::runtime::Handle::try_current() {
            Ok(h) => {
                h.spawn(async move {
                    let _ = sh.ledger.charge(id, charge).await;
                    sh.release(role, charge);
                });
            }
            // A restart closes the open ledger entry if there is no runtime to write it.
            Err(_) => sh.release(role, charge),
        }
    }
}
