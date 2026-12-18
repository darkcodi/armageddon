//! Every inference call and every session through the governor: the daemon holds only
//! these, so nothing reaches Claude Code without a permit.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::Value;
use tokio::sync::mpsc;

use super::day::{Micros, micros};
use super::{Governor, Outcome, Permit, RunId, Waiting};
use crate::model::{AgentEvent, Role, RuntimeCaps, SessionId};
use crate::playbook::commitments::{CommitmentRequest, Completed, ExtractError};
use crate::playbook::reply::{RedraftError, RedraftRequest};
use crate::runtime::{
    AgentRuntime, BoxFuture, Generated, Inference, InferenceError, RuntimeError, SessionHandle,
};
use crate::spec::{Budget, InferenceRequest, SessionSpec};

/// An [`Inference`] whose calls each wait for a permit.
pub struct GovernedInference<I> {
    inner: I,
    governor: Governor,
}

impl<I> GovernedInference<I> {
    pub fn new(inner: I, governor: Governor) -> Self {
        Self { inner, governor }
    }
}

/// During the writer check a reservation has been made but no call has
/// started. In particular a timeout here costs zero, even with a budget.
struct Unused(Option<Permit>);

impl Drop for Unused {
    fn drop(&mut self) {
        if let Some(permit) = self.0.take() {
            permit.unused();
        }
    }
}

impl<I: Inference> Inference for GovernedInference<I> {
    fn commitments(
        &self,
        request: CommitmentRequest,
    ) -> BoxFuture<'_, Result<Completed, ExtractError>> {
        Box::pin(async move {
            let permit = self
                .governor
                .permit(Role::Summarize, request.budget())
                .await
                .map_err(|e| match e {
                    super::Refused::Ledger(_) => ExtractError::Unavailable,
                    _ => ExtractError::Refused,
                })?;
            let id = permit.id().clone();
            let mut held = Unused(Some(permit));
            let (admitted, prepared, running) = request.preflight(id).await?;
            let permit = held.0.take().ok_or(ExtractError::Unavailable)?;
            let result = self.inner.admitted_commitments(admitted).await;
            finish_call(permit, &result)
                .await
                .map_err(|_| ExtractError::Settlement)?;
            let bytes = serde_json::to_vec(&result?.value).map_err(|_| ExtractError::Answer)?;
            let candidates = prepared.finish(&bytes).map_err(|_| ExtractError::Answer)?;
            Ok(Completed {
                running,
                candidates,
            })
        })
    }

    fn redraft_json(
        &self,
        request: RedraftRequest,
    ) -> BoxFuture<'_, Result<Generated<Value>, RedraftError>> {
        Box::pin(async move {
            let permit = self
                .governor
                .permit(Role::Drafter, request.budget())
                .await
                .map_err(|e| match e {
                    super::Refused::Ledger(_) => RedraftError::Unavailable,
                    _ => RedraftError::Refused,
                })?;
            let mut held = Unused(Some(permit));
            let admitted = request.preflight().await?;
            let permit = held.0.take().ok_or(RedraftError::Unavailable)?;
            let result = self.inner.admitted_redraft(admitted).await;
            let _ = finish_call(permit, &result).await;
            result.map_err(Into::into)
        })
    }

    fn generate_json(
        &self,
        req: InferenceRequest,
        schema: Value,
    ) -> BoxFuture<'_, Result<Generated<Value>, InferenceError>> {
        Box::pin(async move {
            // A request that can't run never waits for a permit.
            req.check()?;
            let permit = self
                .governor
                .permit(req.role, req.budget)
                .await
                .map_err(InferenceError::Refused)?;
            let r = self.inner.generate_json(req, schema).await;
            let _ = finish_call(permit, &r).await;
            r
        })
    }
}

async fn finish_call(
    permit: Permit,
    r: &Result<Generated<Value>, InferenceError>,
) -> Result<(), super::LedgerError> {
    let outcome = match r {
        Ok(g) => Outcome::Ran { cost: g.cost_usd },
        // Nothing ran: a missing or signed-out `claude` doesn't spend the day.
        Err(InferenceError::Spec(_) | InferenceError::Spawn(_)) => Outcome::NothingRan,
        Err(e) => Outcome::Failed { cost: e.cost_usd() },
    };
    // A charge that can't be written still counts in the governor.
    permit.finish(outcome).await
}

/// An [`AgentRuntime`] whose sessions each hold a permit for as long as their process
/// runs: from `start` or `resume` to `Exited`.
///
/// [`Admit::admit`] splits the two waits apart, so a caller can tell a session waiting for its
/// slot from one starting: the wait for the permit, then [`Admitted::start`].
pub struct GovernedRuntime<R> {
    inner: Arc<R>,
    governor: Governor,
    /// The most each session has cost so far, as Claude Code reports it.
    totals: Arc<Mutex<HashMap<String, Micros>>>,
}

impl<R> GovernedRuntime<R> {
    pub fn new(inner: R, governor: Governor) -> Self {
        Self {
            inner: Arc::new(inner),
            governor,
            totals: Arc::default(),
        }
    }
}

/// Issued only by the incident worker. Neither this nor its admission can
/// be converted into a runtime ticket, a generic permit or a model call.
pub struct IncidentTicket(pub(crate) SessionId);

pub struct IncidentSlot(Permit);

/// An incident's own run, left open by a daemon that stopped and taken back after the
/// restart. Only the incident worker holds one: admitted it is the same run's slot, settled
/// it is charged nothing, kept it stays open for the next start, dropped it is charged as a
/// run left open.
pub struct IncidentReclaim(super::LeftOpen);

impl IncidentReclaim {
    /// A wait given up leaves the run with this, to settle or keep.
    pub(crate) async fn admit(&mut self) -> Result<IncidentSlot, RuntimeError> {
        self.0
            .admit()
            .await
            .map(IncidentSlot)
            .map_err(RuntimeError::Refused)
    }

    pub(crate) async fn settle(self, failed: bool) -> Result<(), super::LedgerError> {
        self.0.settle(failed).await
    }

    /// The daemon is closing: the run stays open for its incident at the next start.
    pub(crate) fn keep(self) {
        self.0.keep();
    }
}

impl IncidentSlot {
    pub(crate) fn run(&self) -> &RunId {
        self.0.id()
    }

    pub(crate) async fn finish(self, failed: bool) -> Result<(), super::LedgerError> {
        self.0.settle(0, failed, Some(0), false).await
    }

    /// The daemon is closing: frees the slot and leaves the run open, for its incident to
    /// take back at the next start.
    pub(crate) fn leave_open(self) {
        self.0.leave_open();
    }
}

/// Sessions through the governor in two steps: object-safe, for the agent host.
pub trait Admit: Send + Sync {
    fn admit_incident(
        &self,
        _: IncidentTicket,
    ) -> BoxFuture<'_, Result<IncidentSlot, RuntimeError>> {
        Box::pin(async { Err(RuntimeError::Gone) })
    }

    /// The incident's run `run`, if the governor kept it open across the restart.
    fn reclaim_incident(&self, _: &IncidentTicket, _run: &RunId) -> Option<IncidentReclaim> {
        None
    }

    /// Charges every run kept open that no incident took back. Called once, after them.
    fn charge_left_open(&self) -> BoxFuture<'_, Result<(), RuntimeError>> {
        Box::pin(async { Ok(()) })
    }

    /// Build an interactive launch from this runtime's own program and
    /// environment. The app owns that process, outside headless admission.
    fn live_launch(&self, _spec: &SessionSpec) -> Result<crate::claude::LaunchSpec, RuntimeError> {
        Err(RuntimeError::Gone)
    }

    /// See [`AgentRuntime::forget`].
    fn forget(
        &self,
        _run: &crate::claude::leftovers::Run,
        _step: crate::fdtree::Step,
    ) -> Result<crate::fdtree::Progress, crate::claude::leftovers::Error> {
        Ok(crate::fdtree::Progress::Done)
    }

    /// Waits for the session's permit. Dropping the future at any point leaves nothing
    /// reserved and nothing charged.
    fn admit(&self, ticket: Ticket) -> BoxFuture<'_, Result<Admitted, RuntimeError>>;
    /// Why `session` waits for its permit, while it does.
    fn waiting(&self, session: &str) -> Option<Waiting>;
}

/// What a run's permit is for: the parts of its spec the governor reads. The rest of the spec
/// (its MCP config, its hook) is made once it is admitted, so a queued session holds no
/// endpoint whose deadline runs.
#[derive(Debug, Clone, PartialEq)]
pub struct Ticket {
    pub role: Role,
    pub session: SessionId,
    pub budget: Option<Budget>,
    pub resumed: bool,
}

impl Ticket {
    pub fn of(spec: &SessionSpec, resumed: bool) -> Self {
        Self {
            role: spec.role,
            session: spec.id.clone(),
            budget: spec.budget,
            resumed,
        }
    }
}

/// A session the governor has let start, holding its slot. [`start`](Self::start) it; dropped
/// unstarted, it gives the slot back charged nothing ([`Outcome::NothingRan`]).
pub struct Admitted {
    inner: Arc<dyn AgentRuntime>,
    ticket: Ticket,
    /// What the session had cost before this process: what a resume adds to.
    base: Micros,
    permit: Option<Permit>,
    totals: Arc<Mutex<HashMap<String, Micros>>>,
}

impl std::fmt::Debug for Admitted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Admitted")
            .field("ticket", &self.ticket)
            .finish_non_exhaustive()
    }
}

impl Admitted {
    /// The run's id in the ledger, which no other run ever had: `None` once started.
    pub fn run(&self) -> Option<&RunId> {
        self.permit.as_ref().map(Permit::id)
    }

    /// Starts (or resumes) the session, its permit held until it exits. A start that fails
    /// charges what ran: nothing for a spec or program that couldn't start, or for a spec that
    /// isn't the one the ticket admitted.
    pub async fn start(mut self, spec: SessionSpec) -> Result<SessionHandle, RuntimeError> {
        let Some(permit) = self.permit.take() else {
            return Err(RuntimeError::Other("admitted twice".into()));
        };
        if Ticket::of(&spec, self.ticket.resumed) != self.ticket {
            let _ = permit.finish(Outcome::NothingRan).await;
            return Err(RuntimeError::Other(
                "the session isn't the one admitted".into(),
            ));
        }
        let session = spec.id.as_str().to_owned();
        let started = if self.ticket.resumed {
            self.inner.resume(spec).await
        } else {
            self.inner.start(spec).await
        };
        self.forward_started(started, permit, session, false).await
    }

    /// The Coder driver retains the slot until the last writer is gone,
    /// even if the leader has already reported its cost and exited.
    pub(crate) fn start_coder(
        mut self,
        id: &RunId,
        spec: crate::runtime::AdmittedCoder,
    ) -> Option<(Permit, SessionHandle)> {
        if self.ticket.role != Role::Coder
            || self.ticket.resumed
            || self.ticket != spec.ticket
            || self.run() != Some(id)
        {
            return None;
        }
        let handle = self.inner.admitted_coder(spec)?;
        Some((self.permit.take()?, handle))
    }

    pub(crate) async fn start_review(
        mut self,
        guard: crate::runtime::ReviewGuard,
        model: armageddon_proto::local_api::ids::ModelName,
        system: String,
        tmp: std::path::PathBuf,
    ) -> Result<(SessionId, SessionHandle), RuntimeError> {
        let ledger = self.run().ok_or(RuntimeError::Gone)?;
        if self.ticket.role != Role::Reviewer
            || self.ticket.resumed
            || guard.lease.run().0
                != format!("{}/{}", guard.lease.binding().session, ledger.as_str())
        {
            return Err(RuntimeError::Gone);
        }
        let session = self.ticket.session.clone();
        let permit = self.permit.take().ok_or(RuntimeError::Gone)?;
        let started = self
            .inner
            .admitted_reviewer(crate::runtime::AdmittedReviewer {
                ticket: self.ticket.clone(),
                guard,
                model,
                system,
                tmp,
            })
            .await;
        let handle = self
            .forward_started(started, permit, session.as_str().into(), true)
            .await?;
        Ok((session, handle))
    }

    pub(crate) async fn start_assistant(
        mut self,
        cwd: std::path::PathBuf,
        model: String,
        system: String,
    ) -> Result<SessionHandle, RuntimeError> {
        if self.ticket.role != Role::Assistant || !cwd.is_absolute() {
            return Err(RuntimeError::Gone);
        }
        let permit = self.permit.take().ok_or(RuntimeError::Gone)?;
        let session = self.ticket.session.as_str().to_owned();
        let spec = crate::runtime::AdmittedAssistant {
            ticket: self.ticket.clone(),
            cwd,
            model,
            system,
        };
        let started = self.inner.admitted_assistant(spec).await;
        self.forward_started(started, permit, session, false).await
    }

    async fn forward_started(
        &self,
        started: Result<SessionHandle, RuntimeError>,
        permit: Permit,
        session: String,
        require_charge: bool,
    ) -> Result<SessionHandle, RuntimeError> {
        match started {
            Ok(h) => Ok(forward(
                h,
                permit,
                self.base,
                Arc::clone(&self.totals),
                session,
                require_charge,
            )),
            Err(e) => {
                let outcome = match e {
                    RuntimeError::Spec(_) | RuntimeError::Spawn(_) => Outcome::NothingRan,
                    _ => Outcome::Failed { cost: None },
                };
                let _ = permit.finish(outcome).await;
                Err(e)
            }
        }
    }
}

impl Drop for Admitted {
    fn drop(&mut self) {
        if let Some(p) = self.permit.take() {
            p.unused();
        }
    }
}

impl<R: AgentRuntime + 'static> Admit for GovernedRuntime<R> {
    fn admit_incident(
        &self,
        ticket: IncidentTicket,
    ) -> BoxFuture<'_, Result<IncidentSlot, RuntimeError>> {
        Box::pin(async move {
            self.governor
                .reserve_for(
                    Role::Investigator,
                    Some(0),
                    Some(ticket.0.as_str().to_owned()),
                )
                .await
                .map(IncidentSlot)
                .map_err(RuntimeError::Refused)
        })
    }

    fn reclaim_incident(&self, ticket: &IncidentTicket, run: &RunId) -> Option<IncidentReclaim> {
        self.governor
            .reclaim(run, ticket.0.as_str())
            .map(IncidentReclaim)
    }

    fn charge_left_open(&self) -> BoxFuture<'_, Result<(), RuntimeError>> {
        Box::pin(async move {
            self.governor
                .charge_left_open()
                .await
                .map_err(|e| RuntimeError::Refused(super::Refused::Ledger(e.0)))
        })
    }

    fn live_launch(&self, spec: &SessionSpec) -> Result<crate::claude::LaunchSpec, RuntimeError> {
        self.inner.live_launch(spec)
    }

    fn forget(
        &self,
        run: &crate::claude::leftovers::Run,
        step: crate::fdtree::Step,
    ) -> Result<crate::fdtree::Progress, crate::claude::leftovers::Error> {
        self.inner.forget(run, step)
    }

    fn admit(&self, ticket: Ticket) -> BoxFuture<'_, Result<Admitted, RuntimeError>> {
        Box::pin(self.admit_ticket(ticket))
    }

    fn waiting(&self, session: &str) -> Option<Waiting> {
        self.governor.waiting(session)
    }
}

impl<R: AgentRuntime + 'static> AgentRuntime for GovernedRuntime<R> {
    fn live_launch(&self, spec: &SessionSpec) -> Result<crate::claude::LaunchSpec, RuntimeError> {
        self.inner.live_launch(spec)
    }

    fn forget(
        &self,
        run: &crate::claude::leftovers::Run,
        step: crate::fdtree::Step,
    ) -> Result<crate::fdtree::Progress, crate::claude::leftovers::Error> {
        self.inner.forget(run, step)
    }

    fn capabilities(&self) -> RuntimeCaps {
        self.inner.capabilities()
    }

    fn start(&self, spec: SessionSpec) -> BoxFuture<'_, Result<SessionHandle, RuntimeError>> {
        Box::pin(self.open(spec, false))
    }

    fn resume(&self, spec: SessionSpec) -> BoxFuture<'_, Result<SessionHandle, RuntimeError>> {
        Box::pin(self.open(spec, true))
    }
}

impl<R: AgentRuntime + 'static> GovernedRuntime<R> {
    async fn open(&self, spec: SessionSpec, resumed: bool) -> Result<SessionHandle, RuntimeError> {
        // A spec that can't run never waits for a permit.
        spec.check()?;
        let ticket = Ticket::of(&spec, resumed);
        self.admit_ticket(ticket).await?.start(spec).await
    }

    async fn admit_ticket(&self, ticket: Ticket) -> Result<Admitted, RuntimeError> {
        let (session, resumed) = (ticket.session.as_str().to_owned(), ticket.resumed);
        // Claude Code's `total_cost_usd` is the session's, across resumes: a resumed
        // process is charged what it adds. Unknown, the whole total is charged.
        let known = self
            .totals
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&session)
            .copied();
        let base = match (resumed, known) {
            (false, _) => 0,
            (true, Some(t)) => t,
            (true, None) => self
                .governor
                .session_total(session.clone())
                .await
                .unwrap_or(0),
        };
        let permit = self
            .governor
            .permit_for(ticket.role, ticket.budget, Some(session))
            .await
            .map_err(RuntimeError::Refused)?;
        let inner: Arc<dyn AgentRuntime> = self.inner.clone();
        Ok(Admitted {
            inner,
            ticket,
            base,
            permit: Some(permit),
            totals: Arc::clone(&self.totals),
        })
    }
}

/// What a session's events say of its cost.
#[derive(Debug, Default)]
struct Seen {
    /// The last `Result`'s `total_cost_usd`; `Some(None)` for a `Result` with none.
    last: Option<Option<f64>>,
    /// The last `Result` said it failed (a spent budget, an error during the turn).
    last_failed: bool,
    /// Events came after the last `Result`: a turn was under way.
    in_flight: bool,
}

impl Seen {
    fn see(&mut self, ev: &AgentEvent) {
        match ev {
            AgentEvent::Result(r) => {
                self.last = Some(r.cost_usd);
                self.last_failed = r.is_error;
                self.in_flight = false;
            }
            // Not a turn's: a request withdrawn as a turn ends, a line of stderr.
            AgentEvent::PermissionCancelled { .. }
            | AgentEvent::Diagnostic { .. }
            | AgentEvent::Exited { .. } => {}
            _ => self.in_flight = self.last.is_some(),
        }
    }

    /// The charge, whether it failed, whether the charge is estimated, and the session's
    /// total to remember. `unknown` is what a cost not reported is charged (the run's most,
    /// or 0 with no budget).
    fn charge(&self, base: Micros, unknown: Micros) -> (Micros, bool, bool, Option<Micros>) {
        let Some(last) = self.last else {
            // No result: it never finished a turn.
            return (unknown, true, true, None);
        };
        let total = last.and_then(micros);
        // Claude Code's total is the session's, across turns and resumes (measured on
        // 2.1.348): what this process added is past `base`. A total below it means the
        // count started over, and is all this process's.
        let added = total.map(|t| if t >= base { t - base } else { t });
        match (added, self.in_flight) {
            (Some(a), false) => (a, self.last_failed, false, total),
            // Killed mid-turn: what that turn spent is unknown.
            (Some(a), true) => (a.max(unknown), true, true, total),
            (None, _) => (unknown, self.in_flight || self.last_failed, true, total),
        }
    }
}

/// Forwards a session's events, charging its permit when it exits, before `Exited` is
/// passed on.
fn forward(
    handle: SessionHandle,
    permit: Permit,
    base: Micros,
    totals: Arc<Mutex<HashMap<String, Micros>>>,
    session: String,
    require_charge: bool,
) -> SessionHandle {
    let (commands, mut inner, pid, on_drop) = handle.into_parts();
    let (tx, rx) = mpsc::channel(256);
    tokio::spawn(async move {
        let mut seen = Seen::default();
        let mut out = Some(tx);
        while let Some(ev) = inner.recv().await {
            if let AgentEvent::Exited { .. } = ev {
                let (usd, failed, estimated, total) = seen.charge(base, permit.unknown());
                if let Some(t) = total {
                    let mut m = totals.lock().unwrap_or_else(PoisonError::into_inner);
                    let e = m.entry(session.clone()).or_default();
                    *e = (*e).max(t);
                }
                let written = permit.settle(usd, failed, total, estimated).await;
                // A restricted review requires a durable charge before
                // its final batch may leave the driver. Ending the stream
                // without Exited makes that outcome explicitly uncertain.
                if require_charge && written.is_err() {
                    return;
                }
                if let Some(tx) = &out {
                    let _ = tx.send(ev).await;
                }
                return;
            }
            seen.see(&ev);
            if let Some(tx) = &out
                && tx.send(ev).await.is_err()
            {
                // The handle is gone, and its drop hook has ended the session: read on to
                // `Exited`, to charge what it cost.
                out = None;
            }
        }
        // The runtime ended without `Exited`: the permit's drop charges its most.
        drop(permit);
    });
    SessionHandle::new(commands, rx, pid, on_drop)
}
