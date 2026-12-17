//! One host-owned task per durable review. A lost writer reply is never a
//! reason to start, retry, or discard a checkout.

use super::*;
use crate::{
    Budget, Role,
    fdtree::{Progress, Step},
    git::review as git,
    governor::{Admit, Ticket, day},
    host::{Cmd, Host, HostError, Shared, session::Counted},
    playbook::review::{self, Prepared, Read, ReviewFailure},
};
use armageddon_proto::local_api::{
    AgentRole,
    agents::{Failure, SessionState, settings::MAX_ROLE_AT_ONCE},
};
use std::{
    sync::{Arc, atomic::Ordering},
    time::Duration,
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot};

const WRITE: Duration = Duration::from_secs(10);
const PUBLICATION: Duration = Duration::from_secs(60);
const PAGE: usize = 8;

pub(in crate::host) struct Workers(Arc<Semaphore>);

impl Default for Workers {
    fn default() -> Self {
        Self(Arc::new(Semaphore::new(MAX_ROLE_AT_ONCE as usize)))
    }
}

fn unavailable() -> HostError {
    HostError::Store(StoreError::Failed("Review unavailable".into()))
}

async fn write<T>(call: Write<'_, T>) -> Result<T, HostError> {
    tokio::time::timeout(WRITE, call)
        .await
        .map_err(|_| unavailable())?
        .map_err(|_| unavailable())
}

fn settings(shared: &Shared) -> Result<RoleSettings, HostError> {
    (shared.settings)(Role::Reviewer)
        .filter(|s| s.role == AgentRole::Reviewer && (1..=MAX_ROLE_AT_ONCE).contains(&s.at_once))
        .ok_or(HostError::Conflict("Reviewer is unavailable"))
}

enum Start {
    New(
        ReviewKey,
        ReviewCandidate,
        oneshot::Sender<Result<HostSessionId, HostError>>,
    ),
    Resume(Box<ReviewPending>),
}

impl Host {
    /// Called by the daemon after committing Ready. Cancellation of the
    /// caller drops only its answer. The writer owns deduplication.
    pub async fn start_review(&self, key: ReviewKey) -> Result<HostSessionId, HostError> {
        let shared = &self.0;
        shared.parts.store.reviews().ok_or_else(unavailable)?;
        let slot = shared
            .reviews
            .0
            .clone()
            .try_acquire_owned()
            .map_err(|_| HostError::Busy)?;
        let candidate = ReviewCandidate {
            settings: settings(shared)?,
            session: shared.parts.store.new_id().map_err(|_| unavailable())?,
            claude: SessionId::random(),
            at: shared.parts.wall.now().into(),
        };
        let (tx, rx) = oneshot::channel();
        spawn(
            shared,
            candidate.session.clone(),
            slot,
            Start::New(key, candidate, tx),
        )?;
        rx.await.map_err(|_| unavailable())?
    }
}

struct Active(Arc<Shared>, HostSessionId);

impl Drop for Active {
    fn drop(&mut self) {
        self.0.tasks().remove(&self.1);
    }
}

fn spawn(
    shared: &Arc<Shared>,
    id: HostSessionId,
    slot: OwnedSemaphorePermit,
    start: Start,
) -> Result<(), HostError> {
    let (sender, mut commands) = mpsc::channel(16);
    let mut tasks = shared.tasks();
    if *shared.closing.borrow() {
        return Err(HostError::Gone);
    }
    if tasks.contains_key(&id) {
        return Err(HostError::Busy);
    }
    tasks.insert(id.clone(), sender);
    shared.running.fetch_add(1, Ordering::SeqCst);
    let counted = Counted(shared.clone());
    let active = Active(shared.clone(), id);
    tokio::spawn(async move {
        let _counted = counted;
        let slot = Arc::new(slot);
        let shared = &active.0;
        let mut closing = shared.closing.subscribe();
        let (tx, stop) = oneshot::channel();
        let work = drive(shared, start, stop, slot);
        tokio::pin!(work);
        let reply = loop {
            tokio::select! {
                biased;
                _ = closing.wait_for(|v| *v) => break None,
                command = commands.recv() => match command {
                    Some(Cmd::Stop(reply)) => break Some(reply),
                    Some(other) => other.reply(Err(HostError::Conflict("automatic review in progress"))),
                    None => break None,
                },
                _ = &mut work => return,
            }
        };
        let _ = tx.send(());
        // Dropping a driver on timeout leaves its guard with the process
        // and the open run in storage for conservative recovery.
        let result = tokio::time::timeout(WRITE + WRITE, work)
            .await
            .unwrap_or_else(|_| Err(unavailable()));
        if let Some(tx) = reply {
            let _ = tx.send(result);
        }
    });
    Ok(())
}

fn valid(claim: &ReviewClaim, record: &SessionRecord) -> bool {
    let b = &claim.binding;
    let key = &claim.key;
    let r = &record.setup;
    key.bridge == b.bridge
        && key.change == b.change
        && record.id == b.session
        && record.claude == claim.claude
        && r.workstream == claim.workstream
        && r.role == Role::Reviewer
        && r.first.kind == crate::host::TurnKind::Review
        && r.first.text.is_empty()
        && r.cwd == std::path::Path::new("review")
        && r.ends == crate::host::Ends::Done
        && r.proposes == crate::mcp::Proposes::Any
        && r.prompt.is_none()
        && r.model.is_none()
        && r.budget_usd.is_none()
        && r.nonce.is_none()
        && r.thread.is_none()
        && record.question.is_none()
        && record.bridge_waits.is_empty()
        && record.queued_turn.is_none()
        && record.open_tools.is_empty()
        && record.given_through.is_none()
}

impl ReviewRead {
    fn read(&self) -> Read<'_> {
        Read {
            bridge: &self.bridge,
            call: &self.call,
            outcome: &self.outcome,
        }
    }
}

impl ReviewJob {
    fn verify(&self, c: &ReviewClaim, record: &SessionRecord, mask: Mask) -> Option<Prepared> {
        if &self.claim != c
            || self.record != *record
            || !valid(c, record)
            || !matches!(record.state, SessionState::Queued { .. })
            || record.claude_started
            || record.running_since.is_some()
            || record.ended_at.is_some()
            || self.trigger.bridge.as_ref() != Some(&c.key.bridge)
            || self.trigger.event.id != c.trigger
            || self.trigger.event.subject != c.key.change
            || self.object.call.request_id != c.object_read
            || self.diff.call.request_id != c.diff_read
        {
            return None;
        }
        review::prepare(
            &self.trigger,
            &c.binding.head,
            self.object.read(),
            self.diff.read(),
            mask,
        )
        .ok()
    }
}

async fn drive(
    shared: &Arc<Shared>,
    start: Start,
    stop: oneshot::Receiver<()>,
    slot: Arc<OwnedSemaphorePermit>,
) -> Result<(), HostError> {
    let store = shared.parts.store.reviews().ok_or_else(unavailable)?;
    let config = store.config();
    if !config.data.is_absolute() || !config.git.is_absolute() {
        return Err(unavailable());
    }
    let (claim, record, receipt, original) = match start {
        Start::New(key, candidate, tx) => {
            if *shared.closing.borrow() {
                let _ = tx.send(Err(HostError::Gone));
                return Err(HostError::Gone);
            }
            let job = match write(store.claim_review(key.clone(), candidate.clone())).await? {
                ReviewClaimed::Existing(id) => {
                    let _ = tx.send(Ok(id));
                    return Err(HostError::Ended);
                }
                ReviewClaimed::New(job) => job,
            };
            let c = &job.claim;
            if c.key != key
                || job.record != candidate.record(c.workstream.clone())
                || !valid(c, &job.record)
            {
                return Err(unavailable());
            }
            let _ = tx.send(Ok(candidate.session));
            (c.clone(), job.record.clone(), None, Some(job))
        }
        Start::Resume(p) => {
            let ReviewPhase::Queued(receipt) = p.phase else {
                return Err(unavailable());
            };
            (p.claim, p.record, Some(receipt), None)
        }
    };
    let mut state = State {
        shared,
        slot,
        store,
        config,
        claim,
        record,
        run: None,
        receipt,
    };
    let outcome = state.execute(original, stop).await?;
    state.finish(outcome).await
}

struct State<'a> {
    slot: Arc<OwnedSemaphorePermit>,
    shared: &'a Arc<Shared>,
    store: &'a dyn ReviewStore,
    config: ReviewConfig,
    claim: ReviewClaim,
    record: SessionRecord,
    run: Option<RunRef>,
    receipt: Option<Receipt>,
}

impl State<'_> {
    async fn execute(
        &mut self,
        original: Option<Box<ReviewJob>>,
        mut stop: oneshot::Receiver<()>,
    ) -> Result<ReviewOutcome, HostError> {
        use ReviewOutcome::{Failed, Stopped, Uncertain};
        if !matches!(stop.try_recv(), Err(oneshot::error::TryRecvError::Empty)) {
            return Ok(Stopped);
        }
        if let Some(job) = &original {
            if job
                .verify(&self.claim, &self.record, self.config.mask)
                .is_none()
            {
                return Ok(Failed);
            }
            let host = self.shared.clone();
            let claim = self.claim.clone();
            let (guard, drained) = oneshot::channel::<()>();
            let creating = git::create_tracked(
                &self.config.data,
                &self.config.git,
                job.mapping.clone(),
                (self.slot.clone(), guard),
                self.claim.binding.clone(),
                move |owner| async move {
                    let Some(store) = host.parts.store.reviews() else {
                        return false;
                    };
                    matches!(
                        write(store.prepare_review(claim, ReviewSnapshot::Creating(owner))).await,
                        Ok(true)
                    )
                },
            );
            let created = tokio::select! {
                biased;
                _ = &mut stop => None,
                r = creating => Some(r),
            };
            let receipt = match created {
                Some(Ok(receipt)) => receipt,
                Some(Err(_)) => return Ok(Failed),
                None => {
                    // Dropping create requests cancellation. The blocking
                    // worker owns staging until it releases this guard.
                    let _ = drained.await;
                    return Ok(Stopped);
                }
            };
            self.receipt = Some(receipt.clone());
            if !write(
                self.store
                    .prepare_review(self.claim.clone(), ReviewSnapshot::Prepared(receipt)),
            )
            .await?
            {
                return Ok(Failed);
            }
        } else {
            // Recovery starts before ingest. Give the bridge one window to
            // publish, without reserving budget or leasing the checkout.
            let deadline = tokio::time::Instant::now() + PUBLICATION;
            tokio::select! {
                biased;
                _ = &mut stop => return Ok(Stopped),
                _ = tokio::time::sleep_until(deadline) => return Ok(Failed),
                result = self.store.await_review_publication(self.claim.clone()) => {
                    if !matches!(result, Ok(true)) || tokio::time::Instant::now() >= deadline {
                        return Ok(Failed);
                    }
                }
            }
        }
        let Ok(role) = settings(self.shared) else {
            return Ok(Failed);
        };
        let Ok(budget) = role
            .per_run_micros
            .map(|n| Budget::usd(day::usd(n)))
            .transpose()
        else {
            return Ok(Failed);
        };
        let ticket = Ticket {
            role: Role::Reviewer,
            session: self.claim.claude.clone(),
            budget,
            resumed: false,
        };
        let admitted = tokio::select! {
            biased;
            _ = &mut stop => return Ok(Stopped),
            a = self.shared.parts.runtime.admit(ticket) => match a {
                Ok(a) => a,
                Err(_) => return Ok(Failed),
            }
        };
        let Some(fresh) = write(self.store.fresh_review(self.claim.clone())).await? else {
            return Ok(Failed);
        };
        if original.is_some_and(|old| {
            old.trigger != fresh.trigger
                || old.object != fresh.object
                || old.diff != fresh.diff
                || old.mapping.project != fresh.mapping.project
        }) {
            return Ok(Failed);
        }
        let Some(prepared) = fresh.verify(&self.claim, &self.record, self.config.mask) else {
            return Ok(Failed);
        };
        let ledger = admitted.run().ok_or_else(unavailable)?;
        let run = RunRef(format!("{}/{}", self.record.id, ledger.as_str()));
        let receipt = self.receipt.clone().ok_or_else(unavailable)?;
        let data = self.config.data.clone();
        let binding = self.claim.binding.clone();
        let name = run.clone();
        let slot = self.slot.clone();
        let mapping = fresh.mapping;
        let lease = tokio::task::spawn_blocking(move || {
            let _slot = slot;
            receipt
                .acquire(&data, &mapping, &binding, name)
                .map(|lease| (lease, receipt, data, mapping))
        })
        .await;
        let Ok(Ok((lease, receipt, data, mapping))) = lease else {
            return Ok(Failed);
        };
        if !matches!(stop.try_recv(), Err(oneshot::error::TryRecvError::Empty)) {
            return Ok(Stopped);
        }
        if settings(self.shared).as_ref() != Ok(&role) {
            return Ok(Failed);
        }
        let mut record = self.record.clone();
        record.model = role.model.as_str().into();
        record.running_since = Some(self.shared.parts.wall.now().into());
        record.state = SessionState::Working { doing: None };
        // An unanswered begin may have committed. Do not close, clean up,
        // or submit a second start. Recovery sees the writer's actual phase.
        if !write(self.store.begin_review(ReviewBegin {
            claim: self.claim.clone(),
            run: run.clone(),
            record: record.clone(),
            settings: role.clone(),
        }))
        .await?
        {
            return Ok(Failed);
        }
        self.record = record;
        self.run = Some(run.clone());
        if !matches!(stop.try_recv(), Err(oneshot::error::TryRecvError::Empty)) {
            return Ok(Stopped);
        }
        let slot = self.slot.clone();
        let checked = tokio::task::spawn_blocking(move || {
            let _slot = slot;
            receipt.recheck(&data, &mapping, &lease).map(|()| lease)
        })
        .await;
        let Ok(Ok(lease)) = checked else {
            return Ok(Failed);
        };
        if settings(self.shared).as_ref() != Ok(&role) {
            return Ok(Failed);
        }
        let exit = prepared
            .run(
                admitted,
                lease,
                role.model,
                super::leftovers(&self.config.data, &self.claim).tmp,
                self.shared.parts.wall.as_ref(),
                stop,
            )
            .await;
        if exit.binding != self.claim.binding || exit.run != run {
            return Ok(Uncertain);
        }
        self.record.cost_micros = exit.cost_usd.and_then(day::micros);
        Ok(match exit.outcome {
            Ok(cards) => ReviewOutcome::Complete(cards),
            Err(ReviewFailure::Stopped) => Stopped,
            Err(ReviewFailure::Uncertain) => Uncertain,
            Err(_) => Failed,
        })
    }

    async fn finish(self, outcome: ReviewOutcome) -> Result<(), HostError> {
        let uncertain = matches!(outcome, ReviewOutcome::Uncertain);
        let cleanup = commit(
            self.shared,
            self.store,
            self.claim.clone(),
            self.record,
            self.run,
            outcome,
        )
        .await?;
        if uncertain {
            return Err(unavailable());
        }
        if cleanup && let Some(receipt) = self.receipt {
            remove(
                &self.shared.parts.runtime,
                self.store,
                self.config.data,
                self.claim,
                ReviewSnapshot::Prepared(receipt),
                Some(self.slot),
            )
            .await?;
        }
        Ok(())
    }
}

async fn commit(
    shared: &Shared,
    store: &dyn ReviewStore,
    claim: ReviewClaim,
    mut record: SessionRecord,
    run: Option<RunRef>,
    outcome: ReviewOutcome,
) -> Result<bool, HostError> {
    let now = shared.parts.wall.now();
    if let Some(since) = record.running_since.take() {
        let ms = now
            .as_millisecond()
            .saturating_sub(since.as_jiff().as_millisecond());
        record.ran_ms = record.ran_ms.saturating_add(ms.try_into().unwrap_or(0));
    }
    record.ended_at = Some(now.into());
    record.state = match &outcome {
        ReviewOutcome::Complete(cards) => SessionState::Done {
            summary: Some(cards.summary()),
        },
        ReviewOutcome::Stopped => SessionState::Stopped,
        ReviewOutcome::Failed => SessionState::Failed {
            why: Failure::Error {
                text: "Could not complete this review.".into(),
            },
            retry: false,
        },
        ReviewOutcome::Interrupted | ReviewOutcome::Uncertain => SessionState::Failed {
            why: Failure::Interrupted,
            retry: false,
        },
    };
    write(store.finish_review(ReviewFinish {
        claim,
        run,
        record,
        outcome,
    }))
    .await
}

async fn remove(
    runtime: &Arc<dyn Admit>,
    store: &dyn ReviewStore,
    data: PathBuf,
    claim: ReviewClaim,
    snapshot: ReviewSnapshot,
    slot: Option<Arc<OwnedSemaphorePermit>>,
) -> Result<(), HostError> {
    let binding = claim.binding.clone();
    let run = super::leftovers(&data, &claim);
    let runtime = runtime.clone();
    let removed = tokio::task::spawn_blocking(move || {
        let _slot = slot;
        // Claude Code's copy first: the checkout names its folder. Busy or
        // changed, the run stays in the cleanup queue with its checkout.
        while runtime
            .forget(&run, Step::DEFAULT)
            .map_err(|_| git::Error::Directory)?
            == Progress::More
        {}
        if git::absent(&data, &binding.session)? {
            return Ok(());
        }
        match snapshot {
            ReviewSnapshot::Creating(owner) => owner.remove(&data, &binding.session),
            ReviewSnapshot::Prepared(receipt) if receipt.binding == binding => {
                receipt.remove(&data)
            }
            _ => Err(git::Error::Mapping),
        }
    })
    .await;
    if matches!(removed, Ok(Ok(()))) {
        write(store.review_cleaned(claim)).await?;
    }
    // Busy or changed directories remain in the private cleanup queue.
    Ok(())
}

async fn page(
    store: &dyn ReviewStore,
    after: &mut Option<HostSessionId>,
) -> Result<Vec<ReviewPending>, HostError> {
    let rows = write(store.pending_reviews(after.clone(), PAGE)).await?;
    if rows.len() > PAGE {
        return Err(unavailable());
    }
    for p in &rows {
        if !valid(&p.claim, &p.record) || after.as_ref().is_some_and(|id| id >= &p.record.id) {
            return Err(unavailable());
        }
        *after = Some(p.record.id.clone());
    }
    Ok(rows)
}

pub(in crate::host) struct Recovery {
    queued: Vec<ReviewPending>,
    cleanup: bool,
}

/// Freeze the restart set before the host accepts submissions. A scan after
/// open could mistake a lost acknowledgement on a new job for a restart.
pub(in crate::host) async fn interrupt(shared: &Shared) -> Result<Recovery, HostError> {
    let mut recovery = Recovery {
        queued: Vec::new(),
        cleanup: false,
    };
    let Some(store) = shared.parts.store.reviews() else {
        return Ok(recovery);
    };
    let mut after = None;
    loop {
        let rows = page(store, &mut after).await?;
        if rows.is_empty() {
            return Ok(recovery);
        }
        for p in rows {
            let (run, outcome) = match p.phase {
                ReviewPhase::Started(run) => (Some(run), ReviewOutcome::Uncertain),
                ReviewPhase::Cleanup(_) => {
                    recovery.cleanup = true;
                    continue;
                }
                ReviewPhase::Queued(_) if recovery.queued.len() < MAX_ROLE_AT_ONCE as usize => {
                    recovery.queued.push(p);
                    continue;
                }
                // More than a full set of workers can survive only after
                // lost replies. Close the excess unstarted claims safely.
                ReviewPhase::Preparing(_) | ReviewPhase::Queued(_) => {
                    (None, ReviewOutcome::Interrupted)
                }
            };
            recovery.cleanup |= commit(shared, store, p.claim, p.record, run, outcome).await?;
        }
    }
}

pub(in crate::host) fn resume(shared: &Arc<Shared>, recovery: Recovery) -> Result<(), HostError> {
    for p in recovery.queued {
        let slot = shared
            .reviews
            .0
            .clone()
            .try_acquire_owned()
            .map_err(|_| unavailable())?;
        spawn(
            shared,
            p.record.id.clone(),
            slot,
            Start::Resume(Box::new(p)),
        )?;
    }
    if recovery.cleanup {
        shared.running.fetch_add(1, Ordering::SeqCst);
        let counted = Counted(shared.clone());
        let mut closing = shared.closing.subscribe();
        let shared = shared.clone();
        tokio::spawn(async move {
            let _counted = counted;
            tokio::select! {
                biased;
                _ = closing.wait_for(|v| *v) => {},
                _ = cleanup_pages(&shared) => {},
            }
        });
    }
    Ok(())
}

async fn cleanup_pages(shared: &Shared) -> Result<(), HostError> {
    let store = shared.parts.store.reviews().ok_or_else(unavailable)?;
    let mut after = None;
    loop {
        let rows = page(store, &mut after).await?;
        if rows.is_empty() {
            return Ok(());
        }
        for p in rows {
            if let ReviewPhase::Cleanup(snapshot) = p.phase {
                remove(
                    &shared.parts.runtime,
                    store,
                    store.config().data,
                    p.claim,
                    snapshot,
                    None,
                )
                .await?;
            }
        }
    }
}
