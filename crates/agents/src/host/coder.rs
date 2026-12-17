//! Private host for a single local Coder job at a time. No ordinary session
//! records, public commands, tools, activation or automatic recovery.
mod editor;
mod sweep;
mod worker;

#[cfg(target_os = "linux")]
pub(crate) use editor::start_field;
pub use editor::{Editor, Seen};

pub use sweep::{RETAIN, Recovered, Swept};

use std::{
    borrow::Cow,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use armageddon_proto::{
    BridgeId, Ref, RequestCall, RequestOutcome, ScopeId, System, Timestamp, hello::Account,
    local_api::events::FoundEvent,
};
use tokio::sync::watch;

use super::{HostSessionId, StoreError};
use crate::{
    SessionId,
    git::coder::{Owner, Receipt, Source},
    governor::{Admit, Reservation, RunId, Wall},
    playbook::coder::{driver::Driver, plan::Binding, result::Review},
    runtime::BoxFuture,
};

/// Opaque generation of the exact observed failure, never inferred from text.
#[derive(Clone, PartialEq, Eq)]
pub struct Key {
    pub bridge: BridgeId,
    pub registration: [u8; 16],
    pub pipeline: Ref,
    pub change: Ref,
    pub generation: u64,
}

/// The writer reserves binding.setup.session exclusively for this job.
/// Never adopt an ordinary session, even one with the same role.
#[derive(Clone, PartialEq, Eq)]
pub struct Claim {
    pub key: Key,
    pub native: SessionId,
    pub binding: Binding,
}

impl Claim {
    pub fn session(&self) -> &HostSessionId {
        &self.binding.setup.session
    }
}

#[derive(Clone, PartialEq)]
pub struct Read {
    pub bridge: BridgeId,
    pub registration: [u8; 16],
    pub submitted_at: Timestamp,
    pub received_at: Timestamp,
    pub call: RequestCall,
    pub outcome: RequestOutcome,
}

/// The original committed reads and trigger, together with today's watch.
/// The writer separately checks supersession, membership and opt-in.
#[derive(Clone, PartialEq)]
pub struct Evidence {
    pub enabled: bool,
    pub system: System,
    pub project: Ref,
    pub scope: ScopeId,
    pub account: Account,
    pub watched_since: Timestamp,
    pub registration: [u8; 16],
    pub trigger_registration: [u8; 16],
    pub trigger: FoundEvent,
    pub change: Read,
    pub pipeline: Read,
}

#[derive(Clone)]
pub struct Job {
    pub claim: Claim,
    pub source: Source,
    pub evidence: Evidence,
}

pub enum Claimed {
    Refused,
    Existing(Box<Claim>),
    New(Box<Job>),
}

#[derive(Clone)]
pub enum Snapshot {
    Creating(Owner),
    Prepared(Receipt),
}

/// Always retain the snapshot. Only a confirmed, settled turn may supply
/// private observations. Even then no check, fix or file selection is verified.
pub enum Outcome {
    Unverified(Box<Review>),
    Failed,
    /// Claude Code refused to start without the sandbox the Coder requires
    /// (bubblewrap and socat on Linux). Certain; nothing ran.
    Unavailable,
    Stale,
    Stopped,
    /// Exit confirmed, charge unconfirmed. No review or retry.
    Unsettled,
    /// Keep the started record and the exclusive lease for reconciliation.
    UncertainExit,
}

pub struct Finish {
    pub claim: Claim,
    pub run: Option<RunId>,
    outcome: Outcome,
    stop: watch::Receiver<bool>,
}

impl Finish {
    /// Consume at the writer's commit point, after comparing the exact
    /// owner and phase. A stale or cancelled owner may only close its own
    /// record. Preserve uncertainty even when a cancellation also arrived.
    pub fn decide(self, current: bool, cancelled: bool) -> Outcome {
        match self.outcome {
            Outcome::Unsettled | Outcome::UncertainExit => self.outcome,
            _ if cancelled || *self.stop.borrow() => Outcome::Stopped,
            _ if !current => Outcome::Stale,
            outcome => outcome,
        }
    }
}

/// Where a job's private checkout stands, as the writer last committed it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// No finish yet. Started: begin committed, so an editor may have run.
    Open { started: bool },
    /// Finished. Uncertain: UncertainExit, an editor may still run.
    Finished { uncertain: bool },
    /// Retired: remove the checkout, then report it cleaned.
    Cleanup,
}

/// A job whose checkout was never reported cleaned.
#[derive(Clone)]
pub struct Kept {
    pub claim: Claim,
    pub snapshot: Option<Snapshot>,
    pub phase: Phase,
    /// A commit of this checkout is recorded for a push.
    pub commit: bool,
    /// The run begin committed, if it did.
    pub run: Option<RunId>,
    /// Who its editor was, recorded before it could exec.
    pub editor: Option<Editor>,
}

pub type Write<'a, T> = BoxFuture<'a, std::result::Result<T, StoreError>>;

/// Each write compares the complete immutable claim and expected phase in
/// one transaction. Lost replies may have committed. Never retry a start.
/// Keep Creating, Prepared and Started distinct across restart. A Started
/// row without a definitive finish is uncertain even after a ledger charge.
pub trait CoderStore: Send + Sync {
    /// Read only, including when there is no matching row.
    fn existing(&self, key: Key) -> Write<'_, Option<Claim>>;
    /// Reserve a fresh dedicated session and current approved setup or
    /// return the first owner's identity, including after termination.
    fn claim(&self, key: Key, native: SessionId) -> Write<'_, Claimed>;
    fn checkpoint(&self, claim: Claim, snapshot: Snapshot) -> Write<'_, bool>;
    /// None on cancellation, replacement, disabled role or supersession.
    fn fresh(&self, claim: Claim) -> Write<'_, Option<Job>>;
    /// Compare Prepared, current facts and this open Coder reservation.
    /// Return the committed reservation only on the first successful begin.
    fn begin(&self, claim: Claim, run: RunId) -> Write<'_, Option<Reservation>>;
    /// Set the cancellation bit unless already terminal.
    fn cancel(&self, claim: Claim) -> Write<'_, ()>;
    /// Recheck current evidence, authority, cancellation and durable charge.
    /// Call Finish::decide inside the transaction. Never expose a successor.
    fn finish(&self, finish: Finish) -> Write<'_, ()>;
    /// Jobs not yet cleaned, ordered by session after `after`, at most `limit`.
    fn kept(&self, after: Option<HostSessionId>, limit: usize) -> Write<'_, Vec<Kept>>;
    /// Restart only: close an open job that never began as interrupted.
    /// False when it began or changed meanwhile.
    fn interrupt(&self, claim: Claim) -> Write<'_, bool>;
    /// Move a finished, certain job to Cleanup when no proposal still needs
    /// its checkout, or when `retain` has passed since its finish at `now`.
    /// Withdraw a pending or approved push of it "Checkout gone" in the same
    /// transaction. A dispatched, unknown or sent push doesn't need it.
    /// True when the job is in Cleanup, now or already.
    fn retire(&self, claim: Claim, now: jiff::Timestamp, retain: Duration) -> Write<'_, bool>;
    /// The checkout is gone. Idempotent.
    fn cleaned(&self, claim: Claim) -> Write<'_, ()>;
    /// Record who the editor of this started run is, once, before it can
    /// exec. False when the job isn't that started run or already has one.
    fn spawned(&self, claim: Claim, run: RunId, editor: Editor) -> Write<'_, bool>;
    /// Restart only. Finish a started job whose editor is proven gone as
    /// Interrupted: certain, no review, no commit, no push. False when it
    /// moved meanwhile.
    fn settle(&self, claim: Claim, run: Option<RunId>) -> Write<'_, bool>;
}

pub struct Config {
    pub root: PathBuf,
    /// `<data>/claude-tmp`: each run's own `CLAUDE_CODE_TMPDIR` is made in
    /// it, named by its Claude Code session, and removed at cleanup.
    pub claude_tmp: PathBuf,
    pub git: PathBuf,
    pub mask: fn(&str) -> Cow<'_, str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("The local Coder is busy.")]
    Busy,
    #[error("The local Coder is closed.")]
    Closed,
    #[error("No matching local Coder job.")]
    Refused,
    #[error("The local Coder job needs reconciliation.")]
    Uncertain,
}

type Result<T> = std::result::Result<T, Error>;

#[derive(Clone)]
pub struct CoderHost(Arc<Shared>);

struct Shared {
    store: Arc<dyn CoderStore>,
    runtime: Arc<dyn Admit>,
    wall: Arc<dyn Wall>,
    config: Config,
    driver: Driver,
    state: Mutex<State>,
    sweep: sweep::Sweeper,
}

#[derive(Default)]
struct State {
    closing: bool,
    active: Option<Active>,
    uncertain: bool,
}

#[derive(Clone)]
struct Active {
    key: Key,
    offered: watch::Sender<Option<Result<HostSessionId>>>,
    stop: watch::Sender<bool>,
    done: watch::Sender<Option<Result<()>>>,
}

async fn answer<T: Clone>(
    mut rx: watch::Receiver<Option<Result<T>>>,
    bound: Duration,
) -> Result<T> {
    tokio::time::timeout(bound, rx.wait_for(Option::is_some))
        .await
        .ok()
        .and_then(|r| r.ok())
        .and_then(|r| r.clone())
        .unwrap_or(Err(Error::Uncertain))
}

impl CoderHost {
    pub fn new(
        store: Arc<dyn CoderStore>,
        runtime: Arc<dyn Admit>,
        wall: Arc<dyn Wall>,
        config: Config,
    ) -> Self {
        Self(Arc::new(Shared {
            store,
            runtime,
            wall,
            config,
            driver: Driver::default(),
            state: Mutex::default(),
            sweep: sweep::Sweeper::default(),
        }))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Caller loss discards only the acknowledgement. A saturated lookup
    /// cannot create a session, even if capacity returns while it waits.
    pub async fn offer(&self, key: Key) -> Result<HostSessionId> {
        let reply = {
            let mut state = self.state();
            if state.closing {
                return Err(Error::Closed);
            }
            if let Some(active) = &state.active {
                (active.key == key).then(|| active.offered.subscribe())
            } else if state.uncertain {
                None
            } else {
                let active = Active {
                    key: key.clone(),
                    offered: watch::channel(None).0,
                    stop: watch::channel(false).0,
                    done: watch::channel(None).0,
                };
                let reply = active.offered.subscribe();
                state.active = Some(active.clone());
                let host = self.clone();
                tokio::spawn(async move {
                    let result = worker::drive(&host.0, &active).await;
                    if active.offered.borrow().is_none() {
                        active.offered.send_replace(Some(Err(Error::Uncertain)));
                    }
                    let mut state = host.state();
                    state.uncertain = result.is_err();
                    state.active = None;
                    active.done.send_replace(Some(result));
                });
                Some(reply)
            }
        };
        if let Some(rx) = reply {
            return answer(rx, worker::WRITE).await;
        }
        let existing = worker::write(self.0.store.existing(key.clone()))
            .await?
            .ok_or(Error::Busy)?;
        existing.checked_id(&key)
    }

    pub async fn stop(&self, session: &HostSessionId) -> Result<()> {
        let active = self.state().active.clone().ok_or(Error::Refused)?;
        if active
            .offered
            .borrow()
            .as_ref()
            .and_then(|r| r.as_ref().ok())
            != Some(session)
        {
            return Err(Error::Refused);
        }
        active.stop.send_replace(true);
        answer(active.done.subscribe(), worker::DRAIN).await
    }

    /// Retain this host if shutdown reports uncertainty. A deadline never
    /// releases an outstanding driver or authorizes checkout recovery.
    pub async fn shutdown(&self) -> Result<()> {
        let active = {
            let mut state = self.state();
            state.closing = true;
            self.0.sweep.close();
            if state.uncertain {
                return Err(Error::Uncertain);
            }
            state.active.clone()
        };
        if let Some(active) = active {
            active.stop.send_replace(true);
            answer(active.done.subscribe(), worker::DRAIN).await?;
        }
        // A sweep ends within its current step.
        self.0.sweep.idle(worker::DRAIN).await
    }
}
