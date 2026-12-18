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
    BranchName, BridgeId, Ref, RequestCall, RequestOutcome, ScopeId, System, Timestamp,
    hello::Account,
    local_action::{GitPush, RemoteUrl, Signature},
    local_api::{
        ProposalId,
        events::FoundEvent,
        proposals::{Packet, PushDiff},
    },
};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use super::{HostSessionId, StoreError};
use crate::{
    SessionId,
    git::coder::{Owner, Receipt, Source, commit::Commit, push::Transport},
    governor::{Admit, Reservation, RunId, Wall},
    playbook::coder::{
        self as coder,
        driver::Driver,
        plan::{self, Binding, Setup},
        result::{Assessment, Review},
    },
    runtime::BoxFuture,
};

/// Opaque generation of the exact observed failure, never inferred from text.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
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

    /// The reserved session's record, built inside claim_coder: queued, on the binding's
    /// workstream, marked [`TurnKind::Coder`](super::TurnKind::Coder) so nothing resumes it,
    /// opens it live or reruns it. The private checkout never becomes its folder.
    pub fn record(&self, at: Timestamp) -> super::SessionRecord {
        use super::{Ends, SessionRecord, SessionSetup, Turn, TurnKind};
        use armageddon_proto::local_api::agents::{Held, SessionState};
        let setup = &self.binding.setup;
        SessionRecord {
            id: setup.session.clone(),
            claude: self.native.clone(),
            setup: SessionSetup {
                role: crate::Role::Coder,
                cwd: "coder".into(),
                model: None,
                prompt: None,
                budget_usd: None,
                workstream: Some(setup.workstream.clone()),
                first: Turn::of("", TurnKind::Coder),
                ends: Ends::Done,
                // Existing column encoding only. No MCP run is registered.
                proposes: crate::mcp::Proposes::Any,
                thread: None,
                nonce: None,
            },
            model: setup.role.model.as_str().to_owned(),
            state: SessionState::Queued {
                why: Held::AtOnce,
                since: at,
            },
            started_at: at,
            ended_at: None,
            ran_ms: 0,
            running_since: None,
            cost_micros: None,
            claude_started: false,
            cut_mid_turn: false,
            resumed_after_restart: false,
            queued_turn: None,
            bridge_waits: Vec::new(),
            question: None,
            open_tools: Vec::new(),
            given_through: None,
            pressed_through: None,
            pending_guides: Vec::new(),
        }
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Read {
    pub bridge: BridgeId,
    pub registration: [u8; 16],
    pub submitted_at: Timestamp,
    pub received_at: Timestamp,
    pub call: RequestCall,
    pub outcome: RequestOutcome,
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

impl Evidence {
    /// The failure this evidence selects as of `as_of`, checked as the worker checks it.
    fn candidate(
        &self,
        bridge: &BridgeId,
        as_of: Timestamp,
    ) -> std::result::Result<coder::Candidate, coder::Error> {
        coder::select(
            coder::Watch {
                bridge,
                registration: &self.registration,
                enabled: self.enabled,
                system: &self.system,
                account: Some(&self.account),
                project: &self.project,
                scope: &self.scope,
                watched_since: self.watched_since,
            },
            coder::Trigger {
                registration: &self.trigger_registration,
                row: &self.trigger,
            },
            self.change.read(),
            self.pipeline.read(),
            as_of,
        )
    }

    /// The binding a claim keeps: the failure this evidence selects as of `as_of`, under
    /// today's `current` setup, on its checked local branch. None when it selects none.
    pub fn bind(&self, key: &Key, current: Setup, as_of: Timestamp) -> Option<Binding> {
        let candidate = self.candidate(&key.bridge, as_of).ok()?;
        if candidate.bridge != key.bridge
            || candidate.registration != key.registration
            || candidate.pipeline != key.pipeline
            || candidate.change != key.change
        {
            return None;
        }
        let branch = plan::checked_branch(&candidate, &current).ok()?;
        Some(Binding {
            candidate,
            setup: current,
            branch,
        })
    }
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
    /// What became of an Unverified job's edits. Only [`Finish::decided`] hands it out.
    fix: Option<Fix>,
    stop: watch::Receiver<bool>,
}

impl Finish {
    /// A finish as the worker hands it to the writer, for the daemon's tests of its writer.
    #[cfg(any(test, feature = "fake"))]
    pub fn fake(claim: Claim, run: Option<RunId>, outcome: Outcome, fix: Option<Fix>) -> Self {
        Self {
            claim,
            run,
            outcome,
            fix,
            stop: watch::channel(false).1,
        }
    }

    /// Consume at the writer's commit point, after comparing the exact
    /// owner and phase. A stale or cancelled owner may only close its own
    /// record. Preserve uncertainty even when a cancellation also arrived.
    pub fn decide(self, current: bool, cancelled: bool) -> Outcome {
        self.decided(current, cancelled).0
    }

    /// [`Finish::decide`], and the fix to record with it in the same
    /// transaction: present only when the outcome is Unverified.
    pub fn decided(self, current: bool, cancelled: bool) -> (Outcome, Option<Fix>) {
        let stopped = cancelled || *self.stop.borrow();
        decided(self.outcome, self.fix, current, stopped)
    }
}

/// Why no push will come of a finish, in a whole sentence for the person, when none will: the
/// fix was withheld, or the Coder left no edits to commit. None when a push may yet be drafted,
/// and for any end but Unverified, whose own words already say what happened. The editor's
/// report is its claim, never repeated as the Coder's word.
pub fn unproposed(outcome: &Outcome, fix: Option<&Fix>) -> Option<String> {
    let Outcome::Unverified(review) = outcome else {
        return None;
    };
    match fix {
        Some(Fix::Withheld(words)) => return Some(words.clone()),
        // Its draft is still to come: a card, or a refusal that says why.
        Some(Fix::Ready(_)) => return None,
        None => {}
    }
    Some(
        match review.assessment() {
            Assessment::Edits => return None,
            Assessment::NoEdits => "The Coder changed no files.",
            Assessment::ClaimedEditsOnly => "The Coder said it changed files, but none changed.",
            Assessment::EditsDespiteUnchanged => "The Coder changed files but reported no change.",
            Assessment::Blocked { .. } => "The Coder stopped before finishing the fix.",
            Assessment::NoReport { .. } => "The Coder ended without reporting what it did.",
            Assessment::Unavailable => "The Coder's work couldn't be checked.",
        }
        .into(),
    )
}

fn decided(
    outcome: Outcome,
    fix: Option<Fix>,
    current: bool,
    stopped: bool,
) -> (Outcome, Option<Fix>) {
    let outcome = match outcome {
        Outcome::Unsettled | Outcome::UncertainExit => outcome,
        _ if stopped => Outcome::Stopped,
        _ if !current => Outcome::Stale,
        outcome => outcome,
    };
    let fix = fix.filter(|_| matches!(outcome, Outcome::Unverified(_)));
    (outcome, fix)
}

/// What the worker made of an Unverified job's edits, before its finish.
/// The writer keeps it with the job as it is, and hands it back in [`Kept`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
pub enum Fix {
    /// Committed in the checkout's private store: a push can be drafted.
    Ready(Box<Ready>),
    /// No push, and why, in words the person reads.
    Withheld(String),
}

/// A committed fix and where it would go. The commit's own record names its
/// base, its author, committer, time and message, and its sealed store.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ready {
    pub commit: Commit,
    pub remote: RemoteUrl,
    /// The MR's own source branch, at the commit's base when it was made.
    pub branch: BranchName,
    pub author: Signature,
    pub committer: Signature,
    /// The earlier of the MR's and the pipeline's reads: older evidence never stales it.
    pub evidence_at: Timestamp,
}

/// A push for the person to approve, as agents build it. The writer adds the
/// bridge, coder project, session and workstream from the job itself.
#[derive(Clone, Debug, PartialEq)]
pub struct Draft {
    pub payload: GitPush,
    pub push: PushDiff,
    pub packet: Packet,
    /// The failed pipeline the fix answers.
    pub pipeline: Ref,
    pub evidence_at: Timestamp,
}

/// What became of a job's draft. Final: the same claim always gets this answer again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Proposed {
    /// The card, made now or before.
    Card(ProposalId),
    /// No card, now or ever, and why in words: the push was refused when proposed.
    Refused(String),
    /// The job isn't a finished, certain job with a ready fix: nothing was done.
    Gone,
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
    /// What its finish recorded of its edits, if anything.
    pub fix: Option<Box<Fix>>,
    /// Its fix was drafted: a card was made or finally refused.
    pub drafted: bool,
    /// Its source as approved, for checking the checkout and the commit's store again.
    pub source: Option<Source>,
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
    /// Propose the push of a finished, certain job's ready fix, once. In one
    /// transaction the card is made, or the push refused, and the job marked
    /// drafted with that answer. Every later call for the same claim, a
    /// redo after a lost reply or a crash included, returns that same answer
    /// and proposes nothing. Gone when the job isn't such a job: nothing changes.
    /// The bridge, coder project, session and workstream come from the job.
    fn propose_push(&self, claim: Claim, draft: Draft) -> Write<'_, Proposed>;
    /// Refuse the push of a finished, certain job's ready fix for good, in `why`, when it
    /// can't be drafted. In one transaction the job is marked drafted with that refusal and
    /// the Coder's note on its workstream says so. Every later call, and any propose_push,
    /// returns the first answer and writes nothing; a card already made stands. Gone when the
    /// job isn't such a job: nothing changes.
    fn refuse_draft(&self, claim: Claim, why: String) -> Write<'_, Proposed>;
}

pub struct Config {
    pub root: PathBuf,
    /// `<data>/claude-tmp`: each run's own `CLAUDE_CODE_TMPDIR` is made in
    /// it, named by its Claude Code session, and removed at cleanup.
    pub claude_tmp: PathBuf,
    pub git: PathBuf,
    pub mask: fn(&str) -> Cow<'_, str>,
    /// The person's own environment for git, as a push gets it: their
    /// identity and remote are read with it.
    pub transport: Transport,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_unverified_finish_hands_out_its_fix() {
        let fix = || Some(Fix::Withheld("Your git config has no user.name.".into()));
        for (outcome, current, stopped) in [
            (Outcome::Failed, true, false),
            (Outcome::Unavailable, true, false),
            (Outcome::UncertainExit, true, false),
            (Outcome::Unsettled, true, true),
            (Outcome::Failed, false, false),
            (Outcome::Failed, true, true),
        ] {
            let (decided, kept) = decided(outcome, fix(), current, stopped);
            assert!(!matches!(decided, Outcome::Unverified(_)));
            assert_eq!(kept, None);
        }
        // A current, unstopped Unverified finish keeps it; stale or stopped, it doesn't.
        let unverified = || Outcome::Unverified(Box::new(Review::empty()));
        let (outcome, kept) = decided(unverified(), fix(), true, false);
        assert!(matches!(outcome, Outcome::Unverified(_)));
        assert_eq!(kept, fix());
        for (current, stopped) in [(false, false), (true, true)] {
            let (outcome, kept) = decided(unverified(), fix(), current, stopped);
            assert!(!matches!(outcome, Outcome::Unverified(_)));
            assert_eq!(kept, None);
        }
    }

    #[test]
    fn only_an_unverified_end_with_no_ready_fix_says_why_no_push_comes() {
        let withheld = Fix::Withheld("Your git config has no user.name.".into());
        let unverified = || Outcome::Unverified(Box::new(Review::empty()));
        assert_eq!(
            unproposed(&unverified(), Some(&withheld)).as_deref(),
            Some("Your git config has no user.name.")
        );
        // Nothing observed, so nothing to commit: said in the person's terms.
        assert_eq!(
            unproposed(&unverified(), None).as_deref(),
            Some("The Coder's work couldn't be checked.")
        );
        // Every other end has its own words.
        for outcome in [Outcome::Failed, Outcome::Stale, Outcome::Stopped] {
            assert_eq!(unproposed(&outcome, Some(&withheld)), None);
        }
    }
}
