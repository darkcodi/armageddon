//! The governor (plan §3.5, the risk table's "a per-run `--max-budget-usd` and a daily
//! budget"): what may start now, so agents never cost more than the person allowed.
//!
//! - **At once**: a limit for each role, and one for all roles together.
//! - **Each day**: a budget for each role, and one for all together, in US dollars over the
//!   person's local day.
//!
//! Every run asks for a [`Permit`] with its most (its `--max-budget-usd`). It starts when
//! its role and the total both have a slot, and today's spending, plus what is reserved,
//! plus its most, fits both days. Otherwise it waits, first in first out in its role; one
//! role's queue never holds up another's. A day that can't fit it makes it wait for the
//! next local midnight.
//!
//! A run is reserved in the [`Ledger`] before it starts, and charged what it cost when it
//! ends, even past its most (`--max-budget-usd` can overshoot by one call). A run with no
//! cost is charged its most; a run that never started, nothing. A daemon that restarts
//! charges every run it left open its most, so it never hands out a day twice.
//!
//! Money is whole micro-dollars inside, rounded up as it comes in.
//!
//! The wrappers in [`wrap`] put every inference call and every session through it.

pub mod day;
pub mod ledger;
mod state;
pub mod wall;
pub mod wrap;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use jiff::Timestamp;
use jiff::civil::Date;
use tokio::sync::oneshot;

use crate::model::Role;
use crate::spec::Budget;
pub use day::Micros;
use day::{day_of, micros, next_day, start_of, usd};
pub use ledger::{Charge, Entry, Ledger, LedgerError, MemoryLedger, Reservation, RunId};
use state::{State, Waiter};
pub use wall::{SystemWall, Wall};
pub use wrap::{GovernedInference, GovernedRuntime};

/// One role's limits, or the total's.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Limit {
    /// How many may run at once. 0 turns the role off.
    pub at_once: u32,
    pub per_day: Budget,
}

impl Limit {
    pub const fn new(at_once: u32, per_day_usd: f64) -> Self {
        Self {
            at_once,
            per_day: Budget::fixed(per_day_usd),
        }
    }
}

/// Every role's limits and the total's. A role with none of its own is limited by the
/// total alone.
#[derive(Debug, Clone, PartialEq)]
pub struct Limits {
    pub roles: BTreeMap<Role, Limit>,
    pub total: Limit,
}

impl Limits {
    pub fn new(total: Limit) -> Self {
        Self {
            roles: BTreeMap::new(),
            total,
        }
    }

    pub fn with(mut self, role: Role, limit: Limit) -> Self {
        self.roles.insert(role, limit);
        self
    }

    pub fn with_total(mut self, total: Limit) -> Self {
        self.total = total;
        self
    }

    pub fn of(&self, role: Role) -> Limit {
        self.roles.get(&role).copied().unwrap_or(self.total)
    }

    /// The defaults proposed to the person (M6-governor's READY): estimates, until real
    /// drafts and reviews give figures.
    pub fn proposed() -> Self {
        Self::new(Limit::new(6, 25.0))
            .with(Role::Triage, Limit::new(1, 1.0))
            .with(Role::Summarize, Limit::new(1, 1.0))
            .with(Role::Drafter, Limit::new(3, 5.0))
            .with(Role::Assistant, Limit::new(1, 5.0))
            .with(Role::Reviewer, Limit::new(2, 5.0))
            .with(Role::Investigator, Limit::new(2, 10.0))
            .with(Role::Coder, Limit::new(1, 15.0))
    }
}

/// Why a run will never start.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refused {
    #[error("this role is turned off")]
    Off,
    #[error("the run's budget is more than a whole day's")]
    MoreThanADay,
    #[error("its reservation couldn't be written: {0}")]
    Ledger(String),
}

/// How a run ended, for its charge.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Outcome {
    /// It ran; `cost` as the runtime reported it. No cost, or one that is NaN, infinite or
    /// negative, charges the run's most.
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
    /// Its role's budget is spent for today: the next run may start at `next_at`.
    RoleDay { next_at: Timestamp },
    /// The total budget is spent for today.
    TotalDay { next_at: Timestamp },
    /// Behind an earlier run of its role.
    Behind,
}

/// A role's day so far, or all roles'.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Usage {
    pub running: u32,
    pub at_once: u32,
    pub spent_usd: f64,
    pub reserved_usd: f64,
    pub per_day_usd: f64,
    /// Runs that failed today, or never started: so the app can tell a failing runtime
    /// from a spent budget.
    pub failed: u32,
    pub queued: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Queued {
    pub role: Role,
    pub most_usd: f64,
    pub since: Timestamp,
    pub waiting: Waiting,
}

/// What the app shows of today's spending.
#[derive(Debug, Clone, PartialEq)]
pub struct Status {
    pub day: Date,
    pub roles: BTreeMap<Role, Usage>,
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

    fn release(&self, role: Role, most: Micros, charge: Charge) {
        let (now, tz) = (self.wall.now(), self.wall.tz());
        let mut s = self.lock();
        s.roll(now, &tz);
        // A charge is the governor's day's unless the wall has passed a midnight since it
        // was made. Not the charge's own date: a wall that reads an earlier day than the
        // governor's (a clock set back, a move west) would drop every charge.
        let counts = day_of(charge.at, &tz) >= day_of(now, &tz);
        s.release(role, most, charge.usd, charge.failed, counts);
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
    /// A governor over what `ledger` already holds for today. A run it holds open, left by a
    /// daemon that stopped, is charged its most at the time it was reserved.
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
                        usd: r.most,
                        at: r.at,
                        failed: true,
                        session_total: None,
                    };
                    ledger.charge(r.id.clone(), c).await?;
                    c
                }
            };
            // A charge stamped on a later day (a clock that ran ahead, then set right
            // before this restart) counted against that later day in memory: it counts
            // here too, or the day would be handed out again.
            let day = day_of(charge.at, &tz);
            if day >= today {
                state.spend(r.role, charge.usd, charge.failed);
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

    /// Waits for a permit to run `role` with at most `most`. Dropping the future at any
    /// point leaves nothing reserved and nothing charged.
    pub async fn permit(&self, role: Role, most: Budget) -> Result<Permit, Refused> {
        self.permit_for(role, most, None).await
    }

    pub(crate) async fn permit_for(
        &self,
        role: Role,
        most: Budget,
        session: Option<String>,
    ) -> Result<Permit, Refused> {
        let sh = &self.shared;
        let most = micros(most.as_usd()).unwrap_or(Micros::MAX);
        let (key, mut rx) = {
            let mut s = sh.today();
            if let Some(r) = s.never(role, most) {
                return Err(r);
            }
            let key = s.next_key;
            s.next_key += 1;
            let (tx, rx) = oneshot::channel();
            s.queues.entry(role).or_default().push_back(Waiter {
                key,
                most,
                since: sh.wall.now(),
                tx: Some(tx),
            });
            s.dispatch();
            (key, rx)
        };
        let mut guard = Pending {
            shared: Arc::clone(sh),
            role,
            key,
            most,
            stage: Stage::Queued,
        };
        let admission = loop {
            // Recomputed on every wake: a person who moved zones gets their new midnight.
            let midnight = next_day(sh.wall.now(), &sh.wall.tz());
            let turn = sh.wall.sleep_until(midnight);
            tokio::select! {
                a = &mut rx => break a,
                () = turn => sh.today().dispatch(),
            }
        };
        match admission {
            Ok(Ok(())) => {}
            Ok(Err(refused)) => {
                guard.stage = Stage::Done;
                return Err(refused);
            }
            // The sender is only dropped after sending.
            Err(_) => {
                guard.stage = Stage::Done;
                return Err(Refused::Off);
            }
        }
        let id = RunId::random();
        {
            let mut s = sh.lock();
            s.admitted.remove(&key);
            guard.stage = Stage::Reserving(id.clone());
        }
        let reservation = Reservation {
            id: id.clone(),
            role,
            most,
            at: sh.wall.now(),
            session,
        };
        if let Err(e) = sh.ledger.reserve(reservation).await {
            // Nothing was written: give the slot back, charging nothing.
            guard.stage = Stage::Done;
            let mut s = sh.lock();
            s.unadmit(role, most);
            s.dispatch();
            return Err(Refused::Ledger(e.0));
        }
        guard.stage = Stage::Done;
        Ok(Permit {
            shared: Arc::clone(sh),
            id,
            role,
            most,
            state: PermitState::Open,
        })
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

    /// Today's spending, what runs and what waits.
    ///
    /// - The probe (`armctl doctor --probe`) is not counted: the person starts it, outside
    ///   the daemon.
    /// - A live session waiting for the person still holds its slot: it is a running
    ///   `claude`. Ending idle sessions is the daemon's.
    /// - A run reserved before midnight and charged after counts against the new day: a
    ///   charge belongs to the day it is made.
    /// - The day only moves forward. A clock that jumped forward and came back, or a move
    ///   west across midnight, keeps the later day, and what it has spent, until the wall
    ///   reaches the day after it or the daemon restarts. That fails closed: a day is never
    ///   handed out twice.
    pub fn status(&self) -> Status {
        let sh = &self.shared;
        let (now, tz) = (sh.wall.now(), sh.wall.tz());
        let mut s = sh.lock();
        s.roll(now, &tz);
        // When the day really turns: at the wall's next midnight, or, while the wall reads
        // a day before the governor's, at the start of the day after the governor's.
        let after = s.day.tomorrow().ok().and_then(|d| start_of(d, &tz));
        let next_at = after.map_or(next_day(now, &tz), |a| a.max(next_day(now, &tz)));
        let usage = |u: state::Use, l: Limit, queued: usize| Usage {
            running: u.running,
            at_once: l.at_once,
            spent_usd: usd(u.spent),
            reserved_usd: usd(u.reserved),
            per_day_usd: l.per_day.as_usd(),
            failed: u.failed,
            queued,
        };
        let roles = Role::ALL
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
                    match s.fits(*role, w.most) {
                        (_, false, _) => Waiting::RoleDay { next_at },
                        (_, _, false) => Waiting::TotalDay { next_at },
                        _ => Waiting::Slots,
                    }
                };
                queue.push((
                    w.key,
                    Queued {
                        role: *role,
                        most_usd: usd(w.most),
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

    /// New limits (Settings → Agents), applied at once: what now fits starts, and what can
    /// now never start is refused.
    pub fn set_limits(&self, limits: Limits) {
        let mut s = self.shared.today();
        s.limits = limits;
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
    role: Role,
    key: u64,
    most: Micros,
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
                    s.unadmit(self.role, self.most);
                }
                s.dispatch();
            }
            Stage::Reserving(id) => {
                {
                    let mut s = sh.lock();
                    s.unadmit(self.role, self.most);
                    s.dispatch();
                }
                // The reservation may have been written: close it at $0, or the next
                // `open()` charges a run that never ran.
                let zero = Charge {
                    usd: 0,
                    at: sh.wall.now(),
                    failed: false,
                    session_total: None,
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

/// A run's right to start. Charge it with [`Permit::finish`] when it ends; dropped, it is
/// charged its most.
pub struct Permit {
    shared: Arc<Shared>,
    id: RunId,
    role: Role,
    most: Micros,
    state: PermitState,
}

impl std::fmt::Debug for Permit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Permit")
            .field("id", &self.id)
            .field("role", &self.role)
            .field("most", &self.most)
            .finish_non_exhaustive()
    }
}

impl Permit {
    pub fn id(&self) -> &RunId {
        &self.id
    }

    pub fn role(&self) -> Role {
        self.role
    }

    pub fn most(&self) -> Micros {
        self.most
    }

    /// Charges the run and frees its slot, once the charge is written. A charge that
    /// can't be written still counts here, and the ledger's open reservation charges the
    /// run its most at the next `open()`.
    pub async fn finish(self, outcome: Outcome) -> Result<(), LedgerError> {
        let (usd, failed) = match outcome {
            Outcome::Ran { cost } => (cost.and_then(micros).unwrap_or(self.most), false),
            Outcome::Failed { cost } => (cost.and_then(micros).unwrap_or(self.most), true),
            Outcome::NothingRan => (0, true),
        };
        self.settle(usd, failed, None).await
    }

    pub(crate) async fn settle(
        mut self,
        usd: Micros,
        failed: bool,
        session_total: Option<Micros>,
    ) -> Result<(), LedgerError> {
        let charge = Charge {
            usd,
            at: self.shared.wall.now(),
            failed,
            session_total,
        };
        self.state = PermitState::Charging(charge);
        let written = self.shared.ledger.charge(self.id.clone(), charge).await;
        self.state = PermitState::Released;
        self.shared.release(self.role, self.most, charge);
        written
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        let charge = match std::mem::replace(&mut self.state, PermitState::Released) {
            PermitState::Released => return,
            PermitState::Charging(c) => c,
            PermitState::Open => Charge {
                usd: self.most,
                at: self.shared.wall.now(),
                failed: true,
                session_total: None,
            },
        };
        let (sh, id, role, most) = (
            Arc::clone(&self.shared),
            self.id.clone(),
            self.role,
            self.most,
        );
        match tokio::runtime::Handle::try_current() {
            Ok(h) => {
                h.spawn(async move {
                    let _ = sh.ledger.charge(id, charge).await;
                    sh.release(role, most, charge);
                });
            }
            // No runtime to write on: the slot is freed now, and the open reservation
            // charges the run its most at the next `open()`.
            Err(_) => sh.release(role, most, charge),
        }
    }
}
