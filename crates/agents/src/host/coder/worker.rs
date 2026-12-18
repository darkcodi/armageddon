//! One task owns the offer through final acknowledgement. Cancellation
//! signals the driver and fences the writer, never drops a possible start.
use super::*;
use crate::{
    Budget, Role,
    git::coder as git,
    governor::{Ticket, day},
    mcp::RunRef,
    playbook::coder::{self, driver, plan, result},
};
use tokio::{sync::oneshot, time::timeout};

pub(super) const WRITE: Duration = Duration::from_secs(10);
pub(super) const DRAIN: Duration = Duration::from_secs(90);
const QUEUE: Duration = Duration::from_secs(60);

pub(super) async fn write<T>(call: Write<'_, T>) -> Result<T> {
    timeout(WRITE, call)
        .await
        .map_err(|_| Error::Uncertain)?
        .map_err(|_| Error::Uncertain)
}

impl Claim {
    pub(super) fn checked_id(&self, key: &Key) -> Result<HostSessionId> {
        let b = &self.binding;
        let c = &b.candidate;
        if &self.key != key
            || c.bridge != key.bridge
            || c.registration != key.registration
            || c.pipeline != key.pipeline
            || c.change != key.change
            || plan::checked_branch(c, &b.setup).as_ref() != Ok(&b.branch)
        {
            return Err(Error::Refused);
        }
        Ok(self.session().clone())
    }
}

impl Read {
    fn read(&self) -> coder::Read<'_> {
        coder::Read {
            bridge: &self.bridge,
            registration: &self.registration,
            submitted_at: self.submitted_at,
            received_at: self.received_at,
            call: &self.call,
            outcome: &self.outcome,
        }
    }
}

impl Job {
    fn selected(&self, shared: &Shared) -> Option<plan::Prepared> {
        let e = &self.evidence;
        let b = &self.claim.binding;
        let candidate = coder::select(
            coder::Watch {
                bridge: &self.claim.key.bridge,
                registration: &e.registration,
                enabled: e.enabled,
                system: &e.system,
                account: Some(&e.account),
                project: &e.project,
                scope: &e.scope,
                watched_since: e.watched_since,
            },
            coder::Trigger {
                registration: &e.trigger_registration,
                row: &e.trigger,
            },
            e.change.read(),
            e.pipeline.read(),
            shared.wall.now().into(),
        )
        .ok()?;
        let prepared = plan::prepare(
            candidate,
            plan::Approved {
                candidate: &b.candidate,
                setup: &b.setup,
            },
            self.source.current.clone(),
            shared.config.mask,
        )
        .ok()?;
        (prepared.binding() == b).then_some(prepared)
    }

    async fn fresh(&self, shared: &Shared) -> Result<Option<plan::Prepared>> {
        let Some(job) = write(shared.store.fresh(self.claim.clone())).await? else {
            return Ok(None);
        };
        if job.claim != self.claim
            || job.evidence != self.evidence
            || job.source.directory != self.source.directory
        {
            return Ok(None);
        }
        Ok(job.selected(shared))
    }
}

pub(super) async fn drive(shared: &Arc<Shared>, active: &Active) -> Result<()> {
    let native = SessionId::random();
    let job = match write(shared.store.claim(active.key.clone(), native.clone())).await? {
        Claimed::Refused => {
            active.offered.send_replace(Some(Err(Error::Refused)));
            return Ok(());
        }
        Claimed::Existing(claim) => {
            active
                .offered
                .send_replace(Some(claim.checked_id(&active.key)));
            return Ok(());
        }
        Claimed::New(job) => job,
    };
    let id = job.claim.checked_id(&active.key);
    if id.is_err() || job.claim.native != native {
        // The writer bound something else. Only it can reconcile that row.
        active.offered.send_replace(Some(Err(Error::Refused)));
        return Err(Error::Uncertain);
    }
    if job.selected(shared).is_none() {
        // Claimed, nothing prepared or admitted: close it as stale.
        active.offered.send_replace(Some(Err(Error::Refused)));
        return close(
            shared,
            job.claim,
            None,
            Outcome::Stale,
            None,
            active.stop.subscribe(),
        )
        .await;
    }
    active.offered.send_replace(Some(id));
    let (tx, rx) = oneshot::channel();
    let mut interrupt = Some(tx);
    let mut stop = active.stop.subscribe();
    let mut run = None;
    let mut fix = None;
    let work = execute(shared, &job, &mut run, &mut fix, stop.clone(), rx);
    let outcome = {
        tokio::pin!(work);
        tokio::select! {
            biased;
            // Drop the watch guard before awaiting the writer and the run.
            () = async { let _ = stop.wait_for(|v| *v).await; } => {
                if let Some(tx) = interrupt.take() { let _ = tx.send(()); }
                // Keep driving even if cancellation could not be recorded.
                let (cancel, end) = tokio::join!(write(shared.store.cancel(job.claim.clone())), work);
                cancel?;
                end?
            }
            result = &mut work => result?,
        }
    };
    drop(interrupt);
    close(shared, job.claim, run, outcome, fix, stop).await
}

async fn close(
    shared: &Shared,
    claim: Claim,
    run: Option<RunId>,
    outcome: Outcome,
    fix: Option<Fix>,
    stop: watch::Receiver<bool>,
) -> Result<()> {
    let uncertain = matches!(outcome, Outcome::UncertainExit | Outcome::Unsettled);
    write(shared.store.finish(Finish {
        claim,
        run,
        outcome,
        fix,
        stop,
    }))
    .await?;
    shared.sweep.poke();
    if uncertain {
        Err(Error::Uncertain)
    } else {
        Ok(())
    }
}

/// What became of the Creating checkpoint. A write that started and never
/// answered may have committed, so it is never a definite failure.
enum Mark {
    Untouched,
    Writing,
    Written(bool),
    Lost,
    Fenced,
}

#[derive(Clone)]
struct Fence(Arc<Mutex<Mark>>);

impl Fence {
    fn mark(&self) -> MutexGuard<'_, Mark> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
    /// False once the caller has given up on the preparation.
    fn begin(&self) -> bool {
        let mut mark = self.mark();
        if matches!(*mark, Mark::Fenced) {
            return false;
        }
        *mark = Mark::Writing;
        true
    }
    fn set(&self, mark: Mark) {
        *self.mark() = mark;
    }
    /// After a failed preparation. No checkpoint can begin afterwards.
    fn fence(&self) -> Result<Outcome> {
        match std::mem::replace(&mut *self.mark(), Mark::Fenced) {
            Mark::Untouched => Ok(Outcome::Failed),
            Mark::Written(false) => Ok(Outcome::Stale),
            Mark::Written(true) => Ok(Outcome::Failed),
            Mark::Writing | Mark::Lost | Mark::Fenced => Err(Error::Uncertain),
        }
    }
}

struct Checkout {
    shared: Arc<Shared>,
    job: Job,
    receipt: Receipt,
    id: RunId,
}

impl Checkout {
    fn current(&self) -> result::Current<'_> {
        result::Current {
            root: &self.shared.config.root,
            git: &self.shared.config.git,
            source: &self.job.source,
            binding: &self.job.claim.binding,
            receipt: &self.receipt,
            run: &self.id,
        }
    }
}

async fn execute(
    shared: &Arc<Shared>,
    job: &Job,
    started: &mut Option<RunId>,
    fix: &mut Option<Fix>,
    mut stop: watch::Receiver<bool>,
    signal: oneshot::Receiver<()>,
) -> Result<Outcome> {
    if *stop.borrow() {
        return Ok(Outcome::Stopped);
    }
    let claim = &job.claim;
    let settings = &claim.binding.setup.role;
    // Before any checkout exists. A budget the governor can't take ends
    // the job as Failed through close(), never as an open Prepared row.
    let Ok(budget) = settings
        .per_run_micros
        .map(|v| Budget::usd(day::usd(v)))
        .transpose()
    else {
        return Ok(Outcome::Failed);
    };
    let store = shared.store.clone();
    let creating = claim.clone();
    let cancelled = stop.clone();
    // A lost checkpoint reply must not become a definite failure or retry.
    let fence = Fence(Arc::new(Mutex::new(Mark::Untouched)));
    let mark = fence.clone();
    let tree = git::create(
        &shared.config.root,
        &shared.config.git,
        job.source.clone(),
        &claim.binding,
        move |owner| async move {
            if !mark.begin() {
                return false;
            }
            let result = write(store.checkpoint(creating, Snapshot::Creating(owner))).await;
            mark.set(match result {
                Ok(accepted) => Mark::Written(accepted),
                Err(_) => Mark::Lost,
            });
            result == Ok(true) && !*cancelled.borrow()
        },
    )
    .await;
    let receipt = match tree {
        Ok(receipt) => receipt,
        Err(_) => return fence.fence(),
    };
    if !write(
        shared
            .store
            .checkpoint(claim.clone(), Snapshot::Prepared(receipt.clone())),
    )
    .await?
    {
        return Ok(Outcome::Stale);
    }
    let ticket = Ticket {
        role: Role::Coder,
        session: claim.native.clone(),
        budget,
        resumed: false,
    };
    let admitted = tokio::select! {
        biased;
        _ = stop.wait_for(|v| *v) => return Ok(Outcome::Stopped),
        result = timeout(QUEUE,shared.runtime.admit(ticket)) => match result {
            Ok(Ok(a)) => a,
            _ => return Ok(Outcome::Failed),
        }
    };
    let id = admitted.run().ok_or(Error::Uncertain)?.clone();
    let Some(prepared) = job.fresh(shared).await? else {
        return Ok(Outcome::Stale);
    };
    if *stop.borrow() {
        return Ok(Outcome::Stopped);
    }
    let checkout = Arc::new(Checkout {
        shared: shared.clone(),
        job: job.clone(),
        receipt,
        id: id.clone(),
    });
    let tree = checkout.clone();
    let bound = tokio::task::spawn_blocking(move || {
        let c = tree.current();
        let name = RunRef(format!("{}/{}", c.binding.setup.session, c.run.as_str()));
        let lease = c.receipt.acquire(c.root, c.source, c.binding, name).ok()?;
        result::bind(prepared, lease, c).ok()
    });
    let Some((run, editor)) = timeout(DRAIN, bound)
        .await
        .map_err(|_| Error::Uncertain)?
        .map_err(|_| Error::Uncertain)?
    else {
        return Ok(Outcome::Failed);
    };
    if *stop.borrow() {
        return Ok(Outcome::Stopped);
    }
    let Some(reservation) = write(shared.store.begin(claim.clone(), id.clone())).await? else {
        return Ok(Outcome::Stale);
    };
    if reservation.id != id
        || reservation.role != Role::Coder
        || reservation.session.as_deref() != Some(claim.native.as_str())
        || reservation.most != settings.per_run_micros
    {
        return Err(Error::Uncertain);
    }
    *started = Some(id.clone());
    if *stop.borrow() {
        return Ok(Outcome::Stopped);
    }
    if job.fresh(shared).await?.is_none() {
        return Ok(Outcome::Stale);
    }
    let tree = checkout.clone();
    if *stop.borrow() {
        return Ok(Outcome::Stopped);
    }
    let launch = tokio::task::spawn_blocking(move || {
        tree.shared.driver.start(
            admitted,
            tree.job.claim.native.clone(),
            editor,
            tree.current(),
            tree.shared
                .config
                .claude_tmp
                .join(tree.job.claim.native.as_str()),
            signal,
        )
    });
    let mut waiter = match timeout(DRAIN, launch).await {
        Ok(Ok(Ok(waiter))) => waiter,
        Ok(Ok(Err(driver::Error::Refused))) => return Ok(Outcome::Failed),
        _ => return Ok(Outcome::UncertainExit),
    };
    // The editor execs only once the writer holds who it is. Otherwise it
    // never runs: its stub exits, and the job is a definite failure.
    let editor = waiter.leader().and_then(|pid| Editor::observe(pid).ok());
    let released = match editor {
        Some(editor) => {
            write(shared.store.spawned(claim.clone(), id.clone(), editor)).await == Ok(true)
                && waiter.release().is_ok()
        }
        None => false,
    };
    if !released {
        return Ok(match waiter.wait().await {
            Err(driver::Error::Settlement) => Outcome::Unsettled,
            Err(_) => Outcome::UncertainExit,
            Ok(_) => Outcome::Failed,
        });
    }
    match waiter.wait().await {
        Err(driver::Error::Settlement) => return Ok(Outcome::Unsettled),
        Err(_) => return Ok(Outcome::UncertainExit),
        Ok(driver::End::Stopped) => return Ok(Outcome::Stopped),
        Ok(driver::End::Unavailable) => return Ok(Outcome::Unavailable),
        Ok(_) => {}
    }
    if *stop.borrow() {
        return Ok(Outcome::Stopped);
    }
    if job.fresh(shared).await?.is_none() {
        return Ok(Outcome::Stale);
    }
    let Ok(review) = run.finish(checkout.current()).await else {
        return Ok(Outcome::Failed);
    };
    *fix = fixed(&checkout, &review).await;
    Ok(Outcome::Unverified(Box::new(review)))
}

/// Before the finish, while the review is in hand: the person's identity and remote from
/// their mirror, the branch rules, then the commit of exactly the reviewed edits, and the
/// push it would be, checked whole. None when there were no edits to push.
async fn fixed(checkout: &Checkout, review: &result::Review) -> Option<Fix> {
    if review.assessment() != result::Assessment::Edits {
        return None;
    }
    Some(match ready(checkout, review).await {
        Ok(ready) => Fix::Ready(Box::new(ready)),
        Err(words) => Fix::Withheld(words),
    })
}

async fn ready(checkout: &Checkout, review: &result::Review) -> std::result::Result<Ready, String> {
    let shared = &checkout.shared;
    let job = &checkout.job;
    let binding = &job.claim.binding;
    let config = &shared.config;
    let mirror = std::path::Path::new(job.source.directory.as_str());
    let seen = crate::git::mirror::read(
        &config.transport,
        &config.git,
        mirror,
        &binding.candidate.source,
    )
    .await?;
    let identity = coder::draft::identity(&seen)?;
    let remote = coder::draft::remote(&seen, &binding.candidate.project)?;
    let branch = coder::draft::branch(binding, &seen)?;
    let (receipt, root, source, held) = (
        checkout.receipt.clone(),
        config.root.clone(),
        job.source.clone(),
        binding.clone(),
    );
    let parked = tokio::task::spawn_blocking(move || receipt.recover(&root, &source, &held))
        .await
        .ok()
        .and_then(|p| p.ok())
        .ok_or("The fix's checkout couldn't be held to commit it.")?;
    let at = shared.wall.now().as_second();
    let committed = review
        .commit(checkout.current(), &parked, &identity, at, config.mask)
        .await;
    drop(parked);
    let (commit, preview) = match committed {
        Ok(Some(made)) => made,
        Ok(None) => {
            return Err(
                "Only files your ignore rules leave out changed, so there's nothing to push."
                    .into(),
            );
        }
        // Its own words: nothing went wrong, the fix can't go this way.
        Err(e @ result::Error::Lfs) => return Err(e.to_string()),
        Err(e) => return Err(format!("The fix couldn't be committed: {e}")),
    };
    let e = &job.evidence;
    let ready = Ready {
        author: who(&identity.author),
        committer: who(&identity.committer),
        commit,
        remote,
        branch,
        evidence_at: e.change.received_at.min(e.pipeline.received_at),
    };
    // Checked whole now, so the draft after the finish can only fail on the disk.
    coder::draft::draft(binding, &ready, &preview)?;
    Ok(ready)
}

fn who(s: &git::commit::Signature) -> armageddon_proto::local_action::Signature {
    armageddon_proto::local_action::Signature {
        name: s.name().to_owned(),
        email: s.email().to_owned(),
    }
}
