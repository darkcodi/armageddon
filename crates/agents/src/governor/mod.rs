//! The governor (plan §3.5): what may start now, and what each run cost.
//!
//! - **At once**: a limit for each role, and one for all roles together. Always on.
//! - **Each day**: a cap in US dollars over the person's local day, for a role or for all
//!   together. Off unless set: the person chose no budget (16 Dec), so by default nothing
//!   stops a run for its cost, and [`Limits::proposed`] sets no cap.
//!
//! Every run asks for a [`Permit`] with its most (its `--max-budget-usd`), when it has a
//! budget. It starts when its role and the total both have a slot and, where a daily cap
//! is set, today's spending, plus what is reserved, plus its most, fits the day. Under a
//! cap a run must have a budget ([`Refused::NoBudget`]), so the cap holds, with two limits:
//! runs already going when a cap is set finish without one, so that day can pass it; and
//! `--max-budget-usd` can overshoot by one call. Otherwise it waits, first in first out in
//! its role; one role's queue never holds up another's. A day that can't fit it makes it
//! wait for the next local midnight.
//!
//! A run is reserved in the [`Ledger`] before it starts, and charged what it cost when it
//! ends, even past its most (`--max-budget-usd` can overshoot by one call), cap or no cap:
//! Settings shows the cost per agent. A run with no reported cost is charged its most, or 0
//! with no budget, and the charge is marked estimated; a run that never started, nothing. A
//! daemon that restarts charges every run it left open the same way, so it never hands out
//! a day twice.
//!
//! Money is whole micro-dollars inside, rounded up as it comes in.
//!
//! The wrappers in [`wrap`] put every inference call and every session through it.

pub mod day;
pub mod ledger;
mod state;
pub mod wall;
pub mod wrap;

#[cfg(test)]
mod left_tests;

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
pub use wrap::{Admit, Admitted, GovernedInference, GovernedRuntime, Ticket};

/// One role's limits, or the total's.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Limit {
    /// How many may run at once. 0 turns the role off.
    pub at_once: u32,
    /// The daily cap, when one is set.
    pub per_day: Option<Budget>,
}

impl Limit {
    /// `at_once` runs, with no daily cap.
    pub const fn new(at_once: u32) -> Self {
        Self {
            at_once,
            per_day: None,
        }
    }

    /// With a daily cap of `usd`.
    pub const fn per_day(mut self, usd: f64) -> Self {
        self.per_day = Some(Budget::fixed(usd));
        self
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

    /// The defaults: how many run at once, and no daily cap (the person's choice, 16 Dec).
    pub fn proposed() -> Self {
        Self::new(Limit::new(6))
            .with(Role::Triage, Limit::new(1))
            .with(Role::Summarize, Limit::new(1))
            .with(Role::Drafter, Limit::new(3))
            .with(Role::Assistant, Limit::new(1))
            .with(Role::Reviewer, Limit::new(2))
            .with(Role::Investigator, Limit::new(2))
            .with(Role::Coder, Limit::new(1))
    }
}

/// Why a run will never start.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refused {
    #[error("this role is turned off")]
    Off,
    #[error("the run's budget is more than a whole day's")]
    MoreThanADay,
    #[error("a daily cap is set, and the run has no budget")]
    NoBudget,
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
    /// The daily cap, when one is set.
    pub per_day_usd: Option<f64>,
    /// Runs that failed today, or never started: so the app can tell a failing runtime
    /// from a spent budget.
    pub failed: u32,
    pub queued: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Queued {
    pub role: Role,
    /// The session it would run, when it is one.
    pub session: Option<String>,
    /// Its most, when it has a budget.
    pub most_usd: Option<f64>,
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
    /// Zero-cost investigator runs a stopped daemon left open, by run id: each is taken back
    /// by its incident ([`Governor::reclaim`]) or charged by [`Governor::charge_left_open`].
    left_open: Mutex<BTreeMap<RunId, Reservation>>,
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

    fn release(&self, role: Role, most: Option<Micros>, charge: Charge) {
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
    /// daemon that stopped, is charged its most at the time it was reserved (0 with no
    /// budget), marked estimated. A zero-cost investigator run is kept open instead, for its
    /// incident to take back ([`reclaim`](Self::reclaim)) or for
    /// [`charge_left_open`](Self::charge_left_open) to charge the same way.
    pub async fn open(
        limits: Limits,
        ledger: Arc<dyn Ledger>,
        wall: Arc<dyn Wall>,
    ) -> Result<Self, LedgerError> {
        let (now, tz) = (wall.now(), wall.tz());
        let today = day_of(now, &tz);
        let start = start_of(today, &tz).unwrap_or(now);
        let mut state = State::new(limits, today);
        let mut left_open = BTreeMap::new();
        for e in ledger.since(start).await? {
            let r = &e.reservation;
            let charge = match e.charge {
                Some(c) => c,
                // An incident may resume its run after the restart: it costs nothing.
                None if r.role == Role::Investigator
                    && r.most == Some(0)
                    && r.session.is_some() =>
                {
                    left_open.insert(r.id.clone(), r.clone());
                    continue;
                }
                None => {
                    let c = Charge {
                        usd: r.most.unwrap_or(0),
                        at: r.at,
                        failed: true,
                        session_total: None,
                        estimated: true,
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
                left_open: Mutex::new(left_open),
            }),
        })
    }

    /// Waits for a permit to run `role` with at most `most`, when it has a budget. Dropping
    /// the future at any point leaves nothing reserved and nothing charged.
    pub async fn permit(&self, role: Role, most: Option<Budget>) -> Result<Permit, Refused> {
        self.permit_for(role, most, None).await
    }

    pub(crate) async fn permit_for(
        &self,
        role: Role,
        most: Option<Budget>,
        session: Option<String>,
    ) -> Result<Permit, Refused> {
        let most = most.map(|b| micros(b.as_usd()).unwrap_or(Micros::MAX));
        self.reserve_for(role, most, session).await
    }

    async fn reserve_for(
        &self,
        role: Role,
        most: Option<Micros>,
        session: Option<String>,
    ) -> Result<Permit, Refused> {
        let sh = &self.shared;
        let mut guard = queue(sh, role, most, session.clone()).await?;
        let id = RunId::random();
        {
            let mut s = sh.lock();
            s.admitted.remove(&guard.key);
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

    /// Takes back a run a stopped daemon left open for `session`: only a zero-cost
    /// investigator's, and only once. Nothing is written until it is admitted or settled.
    pub(crate) fn reclaim(&self, run: &RunId, session: &str) -> Option<LeftOpen> {
        let mut left = lock_left(&self.shared);
        if left.get(run)?.session.as_deref() != Some(session) {
            return None;
        }
        let reservation = left.remove(run)?;
        Some(LeftOpen {
            shared: Arc::clone(&self.shared),
            reservation: Some(reservation),
        })
    }

    /// Charges every run still left open the way [`open`](Self::open) charges any other:
    /// its most (0), failed, estimated. Called once the incidents have taken theirs back.
    pub(crate) async fn charge_left_open(&self) -> Result<(), LedgerError> {
        let rest = std::mem::take(&mut *lock_left(&self.shared));
        for (_, r) in rest {
            LeftOpen {
                shared: Arc::clone(&self.shared),
                reservation: Some(r),
            }
            .abandon()
            .await?;
        }
        Ok(())
    }
}

fn lock_left(sh: &Shared) -> MutexGuard<'_, BTreeMap<RunId, Reservation>> {
    sh.left_open.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Waits for a slot for `role` with at most `most`. The guard holds the admission: its
/// drop gives it back.
async fn queue(
    sh: &Arc<Shared>,
    role: Role,
    most: Option<Micros>,
    session: Option<String>,
) -> Result<Pending, Refused> {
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
            session: session.clone(),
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

/// A run a stopped daemon left open, taken back by its own incident. Admitted, it runs on
/// as the same run; settled, it is charged nothing; kept, it stays open for the next start.
/// Dropped, it is charged as [`Governor::open`] charges a run left open.
pub struct LeftOpen {
    shared: Arc<Shared>,
    reservation: Option<Reservation>,
}

impl LeftOpen {
    /// Waits for a slot like any run, then runs on under the same id. Refused, the run is
    /// charged nothing. A wait given up leaves the run with this, to settle or
    /// [`keep`](Self::keep).
    pub(crate) async fn admit(&mut self) -> Result<Permit, Refused> {
        let Some(r) = self.reservation.clone() else {
            return Err(Refused::Off);
        };
        let sh = Arc::clone(&self.shared);
        let mut guard = match queue(&sh, r.role, r.most, r.session.clone()).await {
            Ok(guard) => guard,
            Err(refused) => {
                let _ = self.charge_nothing(true).await;
                return Err(refused);
            }
        };
        {
            let mut s = sh.lock();
            s.admitted.remove(&guard.key);
            guard.stage = Stage::Done;
        }
        self.reservation = None;
        Ok(Permit {
            shared: sh,
            id: r.id,
            role: r.role,
            most: r.most,
            state: PermitState::Open,
        })
    }

    /// Ends the run without running it: charged nothing, as a run that ended now.
    pub(crate) async fn settle(mut self, failed: bool) -> Result<(), LedgerError> {
        self.charge_nothing(failed).await
    }

    /// Leaves the run open in the ledger, writing nothing, as a daemon that stops leaves it:
    /// the next [`Governor::open`] keeps it for its incident again.
    pub(crate) fn keep(mut self) {
        self.reservation = None;
    }

    async fn charge_nothing(&mut self, failed: bool) -> Result<(), LedgerError> {
        let Some(r) = self.reservation.take() else {
            return Ok(());
        };
        let charge = Charge {
            usd: 0,
            at: self.shared.wall.now(),
            failed,
            session_total: Some(0),
            estimated: false,
        };
        self.shared.charged(r, charge).await
    }

    async fn abandon(mut self) -> Result<(), LedgerError> {
        let Some(r) = self.reservation.take() else {
            return Ok(());
        };
        let charge = left_charge(&r);
        self.shared.charged(r, charge).await
    }
}

/// What [`Governor::open`] charges a run a stopped daemon left open.
fn left_charge(r: &Reservation) -> Charge {
    Charge {
        usd: r.most.unwrap_or(0),
        at: r.at,
        failed: true,
        session_total: None,
        estimated: true,
    }
}

impl Drop for LeftOpen {
    fn drop(&mut self) {
        let Some(r) = self.reservation.take() else {
            return;
        };
        let charge = left_charge(&r);
        let sh = Arc::clone(&self.shared);
        // With no runtime it stays open in the ledger: the next `open()` charges it.
        if let Ok(h) = tokio::runtime::Handle::try_current() {
            h.spawn(async move {
                let _ = sh.charged(r, charge).await;
            });
        }
    }
}

impl Shared {
    /// Charges a run that never held a slot here, counting it for the day it is charged in.
    async fn charged(&self, r: Reservation, charge: Charge) -> Result<(), LedgerError> {
        let written = self.ledger.charge(r.id.clone(), charge).await;
        let (now, tz) = (self.wall.now(), self.wall.tz());
        let mut s = self.lock();
        s.roll(now, &tz);
        if day_of(charge.at, &tz) >= day_of(now, &tz) {
            s.spend(r.role, charge.usd, charge.failed);
        }
        written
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
            per_day_usd: l.per_day.map(Budget::as_usd),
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
                        session: w.session.clone(),
                        most_usd: w.most.map(usd),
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
        s.refuse_never();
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
    most: Option<Micros>,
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

/// A run's right to start. Charge it with [`Permit::finish`] when it ends; dropped, it is
/// charged its most (0 with no budget), marked estimated.
pub struct Permit {
    shared: Arc<Shared>,
    id: RunId,
    role: Role,
    most: Option<Micros>,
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

    pub fn most(&self) -> Option<Micros> {
        self.most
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

    /// Frees the run's slot and writes nothing: the ledger keeps the run open, as a daemon
    /// that stops leaves it. Only for an incident's zero-cost run, which the next
    /// [`Governor::open`] keeps for its incident to take back rather than charges.
    pub(crate) fn leave_open(mut self) {
        self.state = PermitState::Released;
        let mut s = self.shared.today();
        s.unadmit(self.role, self.most);
        s.dispatch();
    }

    /// What a run with no reported cost is charged: its most, or 0 with no budget.
    pub fn unknown(&self) -> Micros {
        self.most.unwrap_or(0)
    }

    /// Charges the run and frees its slot, once the charge is written. A charge that
    /// can't be written still counts here, and the ledger's open reservation charges the
    /// run its most at the next `open()`.
    pub async fn finish(self, outcome: Outcome) -> Result<(), LedgerError> {
        let reported = |cost: Option<f64>| cost.and_then(micros);
        let (usd, failed, estimated) = match outcome {
            Outcome::Ran { cost } | Outcome::Failed { cost } => {
                let failed = matches!(outcome, Outcome::Failed { .. });
                match reported(cost) {
                    Some(u) => (u, failed, false),
                    None => (self.unknown(), failed, true),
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
                usd: self.unknown(),
                at: self.shared.wall.now(),
                failed: true,
                session_total: None,
                estimated: true,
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
