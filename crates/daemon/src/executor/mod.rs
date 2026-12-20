//! The executor's async half (plan §3.4, SPEC §9.4, §12.6, §21.4): core decides, this carries
//! it out. Every core call that returns an [`Executed`] runs in a store job of its own, and
//! hands what it returned to [`Executor::carry`] **inside that same job**, so an effect core
//! has recorded is always carried, whoever was waiting for the job and whenever they stopped.
//! Carrying never awaits: it spawns calls, pokes the waker, logs, and sends on a channel.
//!
//! - **Post and Get:** one call task each, one call each (`post_action`, `get_action`), never
//!   retried here: a retry is a new effect from core. A Post sends exactly the stored bytes.
//!   The task takes one of the bridge's permits (SPEC §8.1 `limits.max_in_flight`, 4 unless its
//!   hello says), waiting at most a call's time (SPEC §17.3, 10 s); the client's own limits
//!   are SPEC §17.3's 2 s to connect and 10 s to answer, and §18's 1 MiB answer.
//!   After the permit wait, the writer checks the exact outstanding call. A
//!   sender change or command exit wakes a waiter and prevents the first
//!   HTTP poll even if it races that check. Calls already begun keep their
//!   answers. Core decides whether a later effect can still be issued.
//! - **Exactly one answer per call.** Each task holds an [`Answer`] guard. Its answer goes on
//!   a queue, synchronously, so no cancellation can cut it halfway; a guard dropped unanswered
//!   (a panic, an abort, the daemon stopping) queues `NoAnswer` once its call began, and
//!   `NotDelivered` for a Post whose call never began. One answerer task records the queue in
//!   order through `post_answered` and `get_answered`, and carries what they return.
//! - **Push and RemoteRef** (SPEC §15.2): one local task each, answered through the same guard
//!   and answerer ([`local`]). A Push runs `git push` from its Coder job's checkout, once,
//!   after `push_call_current` said it may; a read runs `git ls-remote`. Neither is retried
//!   here, and a Push cut before its answer is `Lost`: core settles it with a read.
//! - **WakeAt:** one timer for every action. The waker reads `next_wake()`, sleeps on the
//!   daemon's [`Timer`] until then or until any carry pokes it, and runs `wake(now)`, at once
//!   for a time already past.
//! - **Anomaly:** an error in the daemon's log and in the bridge's (`bridges.log`).
//! - **Changed:** marked for the topics task in [`Changes`], with a notice queued for each
//!   proposal that started a countdown or ended its send (sent, failed, unknown), in order;
//!   any workstream, watch or returned deferral marks the workstreams too. The task reads the
//!   store again, so nothing marked is ever lost. Each is also sent on a broadcast channel
//!   ([`Executor::changes`]), for tests and logs: a receiver that lags skips.
//!
//! **Check** ([`Executor::check_action`]): the bridge must be callable, or nothing is asked and
//! nothing recorded. Core's `check_action` gives a Get, carried as any other; the method waits
//! for its answer to be recorded, at most [`ExecutorConfig::check_wait`], then reads the action
//! as Recent shows it. A wait ends when its answer is recorded, at its deadline, or when the
//! executor stops; its entry in [`Checks`] goes with it, whichever comes first.
//!
//! **Stop** ([`Executor::shutdown`], before Links' and the store's): no call starts any more;
//! every call in flight is cut, and its guard answers; the answerer records the queue within
//! [`ExecutorConfig::drain`]. A Post or a Get core returns after that is left with its call
//! open, which the next start's `resume` takes up: that is core's own rule for a call never
//! answered, and it spends none of the action's rounds on a call that was never made.

mod local;
mod pins;
mod rules;
mod wire;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use armageddon_bridge::PreparedAction;
use armageddon_core::effects::{
    Changed, Effect, Executed, GetAnswer, PostAnswer, PushAnswer, Pushed, RefAnswer,
};
use armageddon_core::store::{
    BridgeLag, CallError, Mode, PayloadCheck, Store, StoreError, StoredHello,
};
use armageddon_proto::local_api::autonomy::{AppliedAutonomy, ApplyAutonomy, AutonomyChange};
use armageddon_proto::local_api::bridges::DaemonEvent;
use armageddon_proto::local_api::dev::{DevPropose, Proposed};
use armageddon_proto::local_api::proposals::{
    AcceptSuggestion, Author, DeferProposal, DeferSuggestions, GetProposal, SuggestionReceipt,
    UndoDefer, Watch,
};
use armageddon_proto::local_api::proposals::{
    AnswerUnknown, Approve, ApproveGroup, ApproveWorkstream, EditAndApprove, GroupApproved,
};
use armageddon_proto::local_api::recent::{CheckAction, RecentCall, RecentItem};
use armageddon_proto::local_api::workstreams::{AddWatch, CreateWorkstream, WorkstreamHead};
use armageddon_proto::local_api::{
    ApiError, ApiErrorCode, HelloFacts, NoticeKind, ProposalBrief, ProposalId, StateName, What,
};
use armageddon_proto::{
    ActionOutcome, BridgeId, CheckRequest, CheckResponse, IdempotencyKey, Preconditions, Ref,
};
use tokio::runtime::Handle;
use tokio::sync::{Notify, broadcast, mpsc, oneshot, watch};
use tokio::task::{JoinHandle, JoinSet};

pub use wire::{get_answer, post_answer};

use local::{Local, LocalTask};

use crate::changes::{Changes, Queued};
use crate::links::{ActionCaller, Known, Links};
use crate::pause::{self, PausePoint};
use crate::registry::Registry;
use crate::store::{StoreCallError, StoreHandle};
use crate::supervisor::Supervisor;
use crate::timer::{RECHECK, Timer};

/// The executor's limits.
#[derive(Clone, Debug)]
pub struct ExecutorConfig {
    /// How long a call waits for one of its bridge's permits: a call's time (SPEC §17.3).
    pub permit_wait: Duration,
    /// How long a stop gives the answerer to record the answers queued.
    pub drain: Duration,
    /// How many [`Changed`] a receiver may fall behind before it skips.
    pub changes: usize,
    /// How long `check_action` waits for its Get's answer to be recorded: a permit's wait, a
    /// call's connect and answer (SPEC §17.3), and some to record it. Past it, the action is
    /// answered as it stands, and the call goes on.
    pub check_wait: Duration,
}

impl Default for ExecutorConfig {
    fn default() -> Self {
        Self {
            permit_wait: Duration::from_secs(10),
            drain: Duration::from_secs(2),
            changes: 256,
            check_wait: Duration::from_secs(27),
        }
    }
}

/// Why an executor call didn't do what it asked.
#[derive(Debug, thiserror::Error)]
pub enum ExecutorError {
    /// Core's answer: refused, or its database failed.
    #[error(transparent)]
    Call(#[from] CallError),
    #[error(transparent)]
    Store(#[from] StoreCallError),
    /// The bridge can't be called, with links' refusal and its code: `not_found` for a bridge
    /// the daemon doesn't have, `unavailable` for one it can't call now. Nothing was asked or
    /// recorded.
    #[error("{}", .0.message)]
    Uncallable(ApiError),
}

/// The driver. Made with [`Executor::start`], inside the runtime; stopped with
/// [`Executor::shutdown`].
pub struct Executor {
    store: StoreHandle,
    links: Arc<Links>,
    supervisor: Arc<Supervisor>,
    timer: Arc<dyn Timer>,
    changes: Arc<Changes>,
    config: ExecutorConfig,
    runtime: Handle,
    changed: broadcast::Sender<Changed>,
    answers: Answers,
    /// The call tasks. Locked only to spawn, to close and to take them; never across an await.
    calls: Mutex<JoinSet<()>>,
    closed: AtomicBool,
    poke: Arc<Notify>,
    /// How many times the waker has been poked.
    pokes: AtomicU64,
    /// What the one timer is set to, and how many pokes it had read when it was set.
    armed: watch::Sender<(u64, Option<jiff::Timestamp>)>,
    waker: Mutex<Option<JoinHandle<()>>>,
    answerer: Mutex<Option<JoinHandle<()>>>,
    checks: Arc<Checks>,
    unreached: Arc<Unreached>,
    me: Weak<Executor>,
}

pub(crate) fn facts_match(known: &Known, row: &StoredHello) -> bool {
    known.facts == HelloFacts::from_hello(&row.hello, row.received_at.into())
}

/// The account and labels in bridges.list must describe the declarations
/// behind the revision. A token switch can interrupt publication of a hello
/// after its database commit. A reset link with no published facts may still
/// be listed, but must not authorize an edit (even removing an exception).
/// Check in the writer job, without holding a link lock across a store call.
pub(crate) fn autonomy_published(
    s: &Store,
    links: &Links,
    editing: Option<&BridgeId>,
) -> Result<bool, StoreError> {
    for row in s.hellos()? {
        if editing.is_some_and(|id| id != &row.bridge) {
            continue;
        }
        match links.known(&row.bridge) {
            Some(known) => {
                if (editing.is_some() && !links.sender_published(&row.bridge))
                    || !facts_match(&known, &row)
                {
                    return Ok(false);
                }
            }
            None if editing.is_some() => return Ok(false),
            None => {}
        }
    }
    Ok(true)
}

/// Core owns the revision, eligibility and missing-hello errors. Also
/// refuse a declaration not published by the daemon (including a command
/// which restarted since its last hello).
fn require_publication<'a>(
    s: &Store,
    links: &Links,
    ids: impl IntoIterator<Item = &'a ProposalId>,
) -> Result<(), CallError> {
    let mut participants = BTreeSet::new();
    for id in ids {
        let proposal = s.proposal(&GetProposal { id: id.clone() })?;
        if let What::Action(action) = proposal.brief.what {
            participants.insert(action.bridge);
        }
    }
    for row in s.hellos()? {
        if participants.contains(&row.bridge)
            && (!links.sender_published(&row.bridge)
                || links
                    .known(&row.bridge)
                    .is_none_or(|k| !facts_match(&k, &row) || k.base_url != row.hello.base_url))
        {
            return Err(CallError::Refused(ApiError::new(
                ApiErrorCode::Unavailable,
                "Wait for the bridge to reconnect and review the action again.",
            )));
        }
    }
    Ok(())
}

/// Only the bridges behind the reviewed actions matter. Each must have a
/// registration and a hello on both sides of publication. HelloFacts omits
/// the endpoint. Check the registered URL against the live client too.
pub(crate) fn participants_published(
    s: &Store,
    registry: &Registry,
    participants: &[BridgeId],
) -> Result<bool, StoreError> {
    let registrations = s.bridges()?;
    let hellos = s.hellos()?;
    for id in participants {
        let Some(registration) = registrations.iter().find(|r| &r.id == id) else {
            return Ok(false);
        };
        if registry
            .get(id)
            .is_none_or(|b| b.registration != *registration)
        {
            return Ok(false);
        }
        let Some(row) = hellos.iter().find(|h| &h.bridge == id) else {
            return Ok(false);
        };
        let Some(known) = registry.links().approval_hello(registration) else {
            return Ok(false);
        };
        if !facts_match(&known, row) || known.base_url != row.hello.base_url {
            return Ok(false);
        }
        // As on ingest, a trailing slash doesn't change the registered endpoint.
        if let Mode::Url(url) = &registration.mode
            && url.endpoint("") != known.base_url.endpoint("")
        {
            return Ok(false);
        }
    }
    Ok(true)
}

impl Executor {
    /// Starts the answerer and the waker, so the first answers have somewhere to go. Call
    /// [`resume`](Self::resume) next, before the bridges' API serves.
    pub fn start(
        store: StoreHandle,
        links: Arc<Links>,
        supervisor: Arc<Supervisor>,
        timer: Arc<dyn Timer>,
        changes: Arc<Changes>,
        config: ExecutorConfig,
    ) -> Arc<Self> {
        let (tx, rx) = mpsc::unbounded_channel();
        let (open, _) = watch::channel(0);
        let (changed, _) = broadcast::channel(config.changes.max(1));
        let executor = Arc::new_cyclic(|me| Self {
            store,
            links,
            supervisor,
            timer,
            changes,
            config,
            runtime: Handle::current(),
            changed,
            answers: Answers {
                tx,
                open: Arc::new(open),
            },
            calls: Mutex::new(JoinSet::new()),
            closed: AtomicBool::new(false),
            poke: Arc::new(Notify::new()),
            pokes: AtomicU64::new(0),
            armed: watch::channel((0, None)).0,
            waker: Mutex::new(None),
            answerer: Mutex::new(None),
            checks: Arc::default(),
            unreached: Arc::default(),
            me: me.clone(),
        });
        *lock(&executor.answerer) = Some(tokio::spawn(answerer(executor.me.clone(), rx)));
        *lock(&executor.waker) = Some(tokio::spawn(waker(executor.me.clone())));
        executor
    }

    /// What changed, for tests and logs: the topics read [`Changes`]. A receiver that falls
    /// behind skips.
    pub fn changes(&self) -> broadcast::Receiver<Changed> {
        self.changed.subscribe()
    }

    /// At start: every action left open is taken up again (core's `resume`).
    pub async fn resume(&self) -> Result<(), StoreCallError> {
        self.run(|s, now| Ok(((), s.resume(now)?))).await
    }

    /// A bridge's hello was accepted: what waited for it goes now. The ingest calls
    /// [`Executor::carry`] itself, inside the hello's own store job; this is for the rest.
    pub async fn bridge_hello(&self, bridge: BridgeId) -> Result<(), StoreCallError> {
        self.run(move |s, now| Ok(((), s.bridge_hello(&bridge, now)?)))
            .await
    }

    /// A bridge's pushed action outcome (SPEC §8.4, §12.5): how to answer it for that item.
    pub async fn outcome_pushed(
        &self,
        bridge: BridgeId,
        outcome: ActionOutcome,
    ) -> Result<Pushed, StoreCallError> {
        self.run(move |s, now| s.outcome_pushed(&bridge, outcome, now))
            .await
    }

    /// The timer's run, now.
    pub async fn wake(&self) -> Result<(), ExecutorError> {
        self.refusable(|s, now| Ok(((), s.wake(now)?))).await
    }

    /// `proposals.approve`.
    pub async fn approve(&self, params: Approve) -> Result<ProposalBrief, ExecutorError> {
        let links = self.links.clone();
        self.approving(move |s, now| {
            require_publication(s, &links, [&params.id])?;
            s.approve(&params, now)
        })
        .await
    }

    /// `proposals.edit_and_approve`, its payload checked by `check`.
    pub async fn edit_and_approve(
        &self,
        params: EditAndApprove,
        check: Arc<dyn PayloadCheck + Send + Sync>,
    ) -> Result<ProposalBrief, ExecutorError> {
        let links = self.links.clone();
        self.approving(move |s, now| {
            require_publication(s, &links, [&params.id])?;
            s.edit_and_approve(&params, check.as_ref(), now)
        })
        .await
    }

    /// `proposals.approve_group`.
    pub async fn approve_group(
        &self,
        params: ApproveGroup,
    ) -> Result<GroupApproved, ExecutorError> {
        let links = self.links.clone();
        self.approving(move |s, now| {
            if params.check().is_ok() {
                require_publication(s, &links, params.items.iter().map(|i| &i.id))?;
            }
            s.approve_group(&params, now)
        })
        .await
    }

    /// Check publication in the writer job that commits the whole review.
    /// Core checks the revision before this guard and repeats its checks
    /// under the write transaction. Carry all effects even if the app left.
    pub(crate) async fn approve_workstream(
        &self,
        params: ApproveWorkstream,
        registry: Arc<Registry>,
    ) -> Result<GroupApproved, ExecutorError> {
        self.approving(move |s, now| {
            let participants = s.approval_bridges(&params)?;
            if !participants_published(s, &registry, &participants)? {
                return Err(CallError::Refused(ApiError::new(
                    ApiErrorCode::Unavailable,
                    "Wait for the bridge to reconnect and review the workstream again.",
                )));
            }
            s.approve_workstream(&params, now)
        })
        .await
    }

    /// `proposals.answer_unknown`.
    pub async fn answer_unknown(
        &self,
        params: AnswerUnknown,
    ) -> Result<ProposalBrief, ExecutorError> {
        self.on_proposal(move |s, now| s.answer_unknown(&params, now))
            .await
    }

    /// `proposals.defer`.
    pub async fn defer(&self, params: DeferProposal) -> Result<ProposalBrief, ExecutorError> {
        self.on_proposal(move |s, now| s.defer(&params, now)).await
    }

    /// Commit the complete review before publishing its Activity and wake.
    pub async fn defer_suggestions(
        &self,
        params: DeferSuggestions,
    ) -> Result<SuggestionReceipt, ExecutorError> {
        self.deferral(move |s, now| {
            s.defer_suggestions(&params, now, &jiff::tz::TimeZone::system())
        })
        .await
    }

    /// Restore all members of an active deferral together.
    pub async fn undo_defer(&self, params: UndoDefer) -> Result<SuggestionReceipt, ExecutorError> {
        self.deferral(move |s, now| s.undo_defer(&params, now))
            .await
    }

    /// Defer names Activity items and a wake, without a proposal transition.
    /// Mark the Inbox too. Replays and inactive Undo carry no changes at all.
    async fn deferral<F>(&self, job: F) -> Result<SuggestionReceipt, ExecutorError>
    where
        F: FnOnce(&mut Store, jiff::Timestamp) -> Result<(SuggestionReceipt, Executed), CallError>
            + Send
            + 'static,
    {
        let me = self.me.clone();
        let timer = self.timer.clone();
        let answer = self
            .store
            .call(move |s| {
                let now = timer.now();
                Ok(job(s, now).map(|(receipt, out)| {
                    if out != Executed::default()
                        && let Some(me) = me.upgrade()
                    {
                        // Undo already marks the Inbox via returned.
                        if out.returned.is_empty() {
                            me.changes.proposals();
                        }
                        me.carry_at(out, now);
                    }
                    receipt
                }))
            })
            .await?;
        Ok(answer?)
    }

    /// `workstreams.create`. Linking local subjects can withdraw suggestions.
    /// Publish those withdrawals and the new head together in the writer job.
    pub async fn create_workstream(
        &self,
        params: CreateWorkstream,
    ) -> Result<WorkstreamHead, ExecutorError> {
        // Creation names every change. Skip the unconditional refresh in
        // refusable so a replay leaves even the topic marks alone.
        let me = self.me.clone();
        let timer = self.timer.clone();
        let result = self
            .store
            .call(move |s| {
                Ok(s.create_workstream(&params, timer.now())
                    .map(|(head, out)| {
                        if out != Executed::default()
                            && let Some(me) = me.upgrade()
                        {
                            me.carry(out);
                        }
                        head
                    }))
            })
            .await?;
        Ok(result?)
    }

    /// `workstreams.watch`.
    pub async fn add_watch(&self, params: AddWatch) -> Result<Watch, ExecutorError> {
        self.refusable(move |s, now| s.add_watch(&params, now))
            .await
    }

    /// Apply one reviewed change and carry any countdown withdrawals in the same job.
    pub async fn apply_autonomy(
        &self,
        params: ApplyAutonomy,
    ) -> Result<AppliedAutonomy, ExecutorError> {
        let links = self.links.clone();
        self.refusable(move |s, now| {
            let id = match &params.change {
                AutonomyChange::Set { bridge, .. }
                | AutonomyChange::Remove { bridge, .. }
                | AutonomyChange::SetRequest { bridge, .. } => bridge,
            };
            if !autonomy_published(s, &links, Some(id))? {
                // A stale revision still takes precedence.
                let code = if s.autonomy()?.revision.as_ref() == Some(&params.revision) {
                    ApiErrorCode::Unavailable
                } else {
                    ApiErrorCode::Conflict
                };
                return Err(CallError::Refused(ApiError::new(
                    code,
                    "Wait for the bridge to reconnect and review Autonomy again.",
                )));
            }
            s.apply_autonomy(&params, now)
        })
        .await
    }

    /// `dev.propose`, its payload checked by `check`.
    pub async fn propose(
        &self,
        params: DevPropose,
        check: Arc<dyn PayloadCheck + Send + Sync>,
    ) -> Result<Proposed, ExecutorError> {
        let changes = self.changes.clone();
        self.refusable(move |s, now| {
            let (proposed, executed) = s.propose(&params, &Author::Dev, check.as_ref(), now)?;
            // One made counting down has no transition into it for the carry to see.
            if proposed.created {
                let get = GetProposal {
                    id: proposed.proposal.clone(),
                };
                if s.proposal(&get)
                    .is_ok_and(|p| p.brief.state.name() == StateName::CountingDown)
                {
                    changes.notice(Queued {
                        at: now.into(),
                        what: NoticeKind::CountdownStarted,
                        proposal: proposed.proposal.clone(),
                    });
                }
            }
            Ok((proposed, executed))
        })
        .await
    }

    /// `bridges.check_action`: asks the bridge about the key through the one road, waits for
    /// the answer to be recorded (at most [`ExecutorConfig::check_wait`]), and gives the action
    /// as Recent shows it now: `None` if Recent has no such action. A bridge that can't be called
    /// is [`ExecutorError::Uncallable`] (`not_found` for one the daemon doesn't have,
    /// `unavailable` otherwise), with nothing asked or recorded.
    pub async fn check_action(
        &self,
        params: CheckAction,
    ) -> Result<Option<RecentItem>, ExecutorError> {
        if let Err(refused) = self.links.action_caller(&params.bridge) {
            return Err(ExecutorError::Uncallable(refused));
        }
        let bridge = params.bridge.clone();
        let key = params.idempotency_key.clone();
        let checks = self.checks.clone();
        let wait = self
            .refusable(move |s, now| {
                let executed = s.check_action(&params, now)?;
                // Before the carry starts the call, so its answer can't come first. None when
                // a call for the key was already in flight: core asked nothing.
                let wait = executed.effects.iter().find_map(|e| match e {
                    Effect::Get { key, call, .. } if *key == params.idempotency_key => {
                        Some(checks.wait(key.clone(), *call))
                    }
                    _ => None,
                });
                Ok((wait, executed))
            })
            .await?;
        if let Some(mut wait) = wait {
            // Ends when the answer is recorded, when the executor stops, or at the deadline.
            let _ = tokio::time::timeout(self.config.check_wait, wait.done()).await;
        }
        Ok(self
            .store
            .call(move |s| Ok(s.recent_action(&bridge, &key)))
            .await??)
    }

    /// How many checks wait for their answer: for tests and logs.
    pub fn checks_waiting(&self) -> usize {
        self.checks.len()
    }

    /// `suggestions.accept`.
    pub async fn accept_suggestion(
        &self,
        params: AcceptSuggestion,
    ) -> Result<ProposalBrief, ExecutorError> {
        self.on_proposal(move |s, now| s.accept_suggestion(&params, now))
            .await
    }

    /// The daemon saw `bridge`'s status settle in `needs_settings` (`needs`), or elsewhere:
    /// core's suggestion to finish setting it up, made or withdrawn, carried.
    pub async fn bridge_needs_settings(
        &self,
        bridge: BridgeId,
        needs: bool,
    ) -> Result<(), StoreCallError> {
        self.run(move |s, now| Ok(((), s.bridge_needs_settings(&bridge, needs, now)?)))
            .await
    }

    /// The daemon saw `bridge`'s status settle behind, `lag` since `since`, or not (`None`):
    /// Activity's lapse of the bridge itself opened, moved on or ended, carried.
    pub async fn bridge_behind(
        &self,
        bridge: BridgeId,
        lag: Option<BridgeLag>,
        since: jiff::Timestamp,
    ) -> Result<(), StoreCallError> {
        self.run(move |s, now| Ok(((), s.bridge_behind(&bridge, lag, since, now)?)))
            .await
    }

    /// Carries out what core returned. Call it inside the store job that made `executed`, as
    /// every method here does, so that what core recorded is carried even if nobody waits for
    /// the job any more. Never awaits.
    pub fn carry(&self, executed: Executed) {
        self.carry_at(executed, self.timer.now());
    }

    fn carry_at(&self, executed: Executed, now: jiff::Timestamp) {
        let Executed {
            effects,
            changed,
            workstreams,
            watches,
            returned,
            stale,
            activity,
            suggested,
            withdrawn,
            unread,
            board,
            pins,
        } = executed;
        self.changes.pins(pins);
        for line in unread {
            tracing::warn!("{}", crate::log::masked_line(&line));
        }
        // Activity: the items of every proposal named, and those core names apart.
        for proposal in changed
            .iter()
            .map(|c| &c.proposal)
            .chain(&returned)
            .chain(&stale)
            .chain(&suggested)
            .chain(&withdrawn)
        {
            self.changes.activity_of(proposal.clone());
        }
        for item in activity {
            self.changes.activity(item);
        }
        for proposal in &stale {
            self.changes.trigger_recheck(proposal.clone());
        }
        // The topics read the store again: marked first, in the store's own job. A suggestion
        // is in no workstream: made or withdrawn, it changes the Inbox alone.
        if !changed.is_empty()
            || !returned.is_empty()
            || !stale.is_empty()
            || !suggested.is_empty()
            || !withdrawn.is_empty()
        {
            self.changes.proposals();
        }
        if !changed.is_empty()
            || !returned.is_empty()
            || !stale.is_empty()
            || !workstreams.is_empty()
            || !watches.is_empty()
        {
            self.changes.touch_workstreams(&workstreams);
        } else if board {
            // A new week for the done count: the list reads again, with no workstream changed.
            self.changes.workstreams();
        }
        let at = now.into();
        for change in &changed {
            let what = match change.to {
                StateName::CountingDown => NoticeKind::CountdownStarted,
                StateName::Sent => NoticeKind::Sent,
                StateName::Failed => NoticeKind::Failed,
                StateName::Unknown => NoticeKind::Unknown,
                _ => continue,
            };
            self.changes.notice(Queued {
                at,
                what,
                proposal: change.proposal.clone(),
            });
        }
        for effect in effects {
            match effect {
                Effect::Post {
                    bridge,
                    key,
                    body,
                    call,
                } => self.call(bridge, key, call, Call::Post(body)),
                Effect::Get { bridge, key, call } => self.call(bridge, key, call, Call::Get),
                Effect::Push { key, call, .. } => self.local(key, call, Local::Push),
                Effect::RemoteRef { key, call, .. } => self.local(key, call, Local::Ref),
                // Nothing to arm here: the poke below has the waker read `next_wake()` again,
                // which `at` (an action's or a countdown's) is among.
                Effect::WakeAt { at } => {
                    tracing::debug!(%at, "a wake is due");
                }
                // `what` can quote the bridge: cleaned and masked once, before any log has it.
                // A field's Debug would escape a character the cleaning drops, splitting a token
                // where the log writer's mask can't see it whole.
                Effect::Anomaly { bridge, key, what } => {
                    let what = crate::log::masked_line(&what);
                    tracing::error!(
                        bridge = bridge.as_str(),
                        key = key.as_str(),
                        what = what.as_str(),
                        "an action's anomaly"
                    );
                    self.supervisor
                        .log_event(&bridge, DaemonEvent::anomaly(key, &what));
                }
            }
        }
        for change in changed {
            // No receiver yet is no error.
            let _ = self.changed.send(change);
        }
        self.rearm();
    }

    /// A committed authority change can queue stale proposals even when
    /// its store method returns no Executed. Re-read next_wake in that case.
    pub(crate) fn rearm(&self) {
        self.pokes.fetch_add(1, Ordering::SeqCst);
        self.poke.notify_one();
    }

    /// Stops: no call starts any more, the calls in flight are cut and answered, and the
    /// answers queued are recorded within [`ExecutorConfig::drain`].
    pub async fn shutdown(&self) {
        let mut calls = {
            let mut calls = lock(&self.calls);
            self.closed.store(true, Ordering::SeqCst);
            std::mem::take(&mut *calls)
        };
        let waker = lock(&self.waker).take();
        if let Some(waker) = waker {
            waker.abort();
        }
        calls.abort_all();
        while calls.join_next().await.is_some() {}
        if tokio::time::timeout(self.config.drain, self.idle())
            .await
            .is_err()
        {
            tracing::error!(
                left = *self.answers.open.borrow(),
                "answers not recorded at stop: their actions are taken up at the next start"
            );
        }
        // Taken first: the lock is never held across the await.
        let answerer = lock(&self.answerer).take();
        if let Some(answerer) = answerer {
            answerer.abort();
            let _ = answerer.await;
        }
        // Nothing records an answer any more: every check still waiting ends now.
        self.checks.clear();
    }

    /// What the one timer is set to (`None`: no action waits for a time), once the waker has
    /// read every change carried so far and its time is one `wanted` takes.
    pub async fn armed_when(
        &self,
        wanted: impl Fn(Option<jiff::Timestamp>) -> bool,
    ) -> Option<jiff::Timestamp> {
        let mut armed = self.armed.subscribe();
        armed
            .wait_for(|(read, at)| *read >= self.pokes.load(Ordering::SeqCst) && wanted(*at))
            .await
            .map_or(None, |armed| armed.1)
    }

    /// Returns once every call started has been answered and its answer recorded, with
    /// whatever calls those answers started in turn.
    pub async fn idle(&self) {
        let mut open = self.answers.open.subscribe();
        let _ = open.wait_for(|n| *n == 0).await;
    }

    fn closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// Runs `job` in the store with the time, and carries what it returned in the same job.
    async fn run<T, F>(&self, job: F) -> Result<T, StoreCallError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Store, jiff::Timestamp) -> Result<(T, Executed), StoreError>
            + Send
            + 'static,
    {
        let me = self.me.clone();
        let timer = self.timer.clone();
        self.store
            .call(move |s| {
                let (answer, executed) = job(s, timer.now())?;
                if let Some(me) = me.upgrade() {
                    me.carry(executed);
                }
                Ok(answer)
            })
            .await
    }

    /// As [`run`](Self::run), for a call core may refuse. One that succeeds marks the proposals
    /// and the workstreams, inside its job: what core changed may have no transition to carry
    /// (a proposal made, a watch added).
    async fn refusable<T, F>(&self, job: F) -> Result<T, ExecutorError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Store, jiff::Timestamp) -> Result<(T, Executed), CallError> + Send + 'static,
    {
        let me = self.me.clone();
        let timer = self.timer.clone();
        let answer = self
            .store
            .call(move |s| {
                Ok(job(s, timer.now()).map(|(answer, executed)| {
                    if let Some(me) = me.upgrade() {
                        me.carry(executed);
                        me.changes.proposals();
                        me.changes.workstreams();
                    }
                    answer
                }))
            })
            .await?;
        Ok(answer?)
    }

    /// As [`refusable`](Self::refusable), for a call on one proposal, which it answers: its
    /// Activity items are read again.
    async fn on_proposal<F>(&self, job: F) -> Result<ProposalBrief, ExecutorError>
    where
        F: FnOnce(&mut Store, jiff::Timestamp) -> Result<(ProposalBrief, Executed), CallError>
            + Send
            + 'static,
    {
        let changes = self.changes.clone();
        self.refusable(move |s, now| {
            job(s, now).inspect(|(brief, _)| changes.activity_of(brief.id.clone()))
        })
        .await
    }

    /// As [`refusable`](Self::refusable), for an approval: its first Posts, its proposals'
    /// Activity items read again, and the pause point after its commit.
    async fn approving<T, F>(&self, job: F) -> Result<T, ExecutorError>
    where
        T: ApprovedRows + Send + 'static,
        F: FnOnce(
                &mut Store,
                jiff::Timestamp,
            ) -> Result<armageddon_core::store::Approved<T>, CallError>
            + Send
            + 'static,
    {
        let changes = self.changes.clone();
        self.refusable(move |s, now| {
            let approved = job(s, now)?;
            // Approved: its proposal is sending, or counting down. Core names no `Changed` for
            // the approval itself, which the call's own answer carries: a countdown it started
            // is told from there.
            for row in approved.answer.rows() {
                changes.activity_of(row.id.clone());
                if row.state.name() == StateName::CountingDown {
                    changes.notice(Queued {
                        at: now.into(),
                        what: NoticeKind::CountdownStarted,
                        proposal: row.id.clone(),
                    });
                }
            }
            if approved
                .effects
                .iter()
                .any(|e| matches!(e, Effect::Post { .. }))
            {
                pause::at(PausePoint::Approved);
            }
            Ok((
                approved.answer,
                Executed {
                    effects: approved.effects,
                    changed: Vec::new(),
                    workstreams: Vec::new(),
                    watches: Vec::new(),
                    returned: Vec::new(),
                    stale: Vec::new(),
                    activity: Vec::new(),
                    suggested: Vec::new(),
                    withdrawn: Vec::new(),
                    unread: Vec::new(),
                    board: false,
                    pins: Vec::new(),
                },
            ))
        })
        .await
    }

    /// Starts one local git call (SPEC §15.2). Once stopped, none starts: core's call stays
    /// open for `resume`, which turns a Push into a read and never pushes again.
    fn local(&self, key: IdempotencyKey, call: u32, what: Local) {
        let mut calls = lock(&self.calls);
        if self.closed() {
            tracing::info!(
                key = key.as_str(),
                "the daemon is stopping: this local call is left to the next start"
            );
            return;
        }
        let kind = match what {
            Local::Push => Kind::Push,
            Local::Ref => Kind::Ref,
        };
        let task = LocalTask {
            what,
            guard: Answer::with(key, call, kind, &self.answers),
        };
        while calls.try_join_next().is_some() {}
        calls.spawn_on(task.run(), &self.runtime);
    }

    /// Starts one call. Once stopped, none starts: core's call stays open for `resume`.
    fn call(&self, bridge: BridgeId, key: IdempotencyKey, call: u32, what: Call) {
        // Still in the store job that chose the call: the registration can't have
        // been replaced yet. Look it up before locking the set of tasks.
        let caller = self.links.action_caller(&bridge);
        let mut calls = lock(&self.calls);
        if self.closed() {
            tracing::info!(
                bridge = bridge.as_str(),
                key = key.as_str(),
                "the daemon is stopping: this call is left to the next start"
            );
            return;
        }
        let guard = Answer::new(key, call, matches!(what, Call::Post(_)), &self.answers);
        let task = CallTask {
            store: self.store.clone(),
            timer: self.timer.clone(),
            bridge,
            what,
            guard,
            caller,
            links: self.links.clone(),
            changes: self.changes.clone(),
            permit_wait: self.config.permit_wait,
            unreached: self.unreached.clone(),
        };
        while calls.try_join_next().is_some() {}
        calls.spawn_on(task.run(), &self.runtime);
    }
}

impl Drop for Executor {
    fn drop(&mut self) {
        for task in [&self.waker, &self.answerer] {
            if let Some(task) = lock(task).take() {
                task.abort();
            }
        }
    }
}

/// What a call does.
enum Call {
    /// `POST /v1/actions` with these bytes.
    Post(Vec<u8>),
    /// `GET /v1/actions/{key}`.
    Get,
}

/// One call, carried out once.
struct CallTask {
    store: StoreHandle,
    timer: Arc<dyn Timer>,
    bridge: BridgeId,
    what: Call,
    guard: Answer,
    caller: Result<ActionCaller, ApiError>,
    links: Arc<Links>,
    changes: Arc<Changes>,
    permit_wait: Duration,
    unreached: Arc<Unreached>,
}

struct PostCrossChecks {
    proposal_id: ProposalId,
    checks: Vec<(BridgeId, CheckRequest)>,
}

impl CallTask {
    async fn run(self) {
        let Self {
            store,
            timer,
            bridge,
            what,
            mut guard,
            caller,
            links,
            changes,
            permit_wait,
            unreached,
        } = self;
        let key = guard.key.clone();
        let caller = match caller {
            Ok(caller) => caller,
            Err(refused) => {
                unreached.missed(&bridge, &refused.message);
                return guard.unreached(refused.message);
            }
        };
        let prepared = match &what {
            Call::Post(body) => match PreparedAction::stored(key.clone(), body.clone()) {
                Ok(prepared) => Some(prepared),
                Err(e) => return guard.answer(Reply::Post(post_answer(Err(e)))),
            },
            Call::Get => None,
        };
        let changed = "the bridge changed before the call began";
        let permit = tokio::select! {
            () = caller.sender.retired() => return guard.unreached(changed.into()),
            result = tokio::time::timeout(permit_wait, caller.permits.clone().acquire_owned()) => match result {
                Ok(Ok(permit)) => permit,
                _ => {
                    let why = format!(
                        "all of {bridge}'s calls stayed in use for {} s",
                        permit_wait.as_secs()
                    );
                    unreached.missed(&bridge, &why);
                    return guard.unreached(why);
                }
            }
        };
        // A delayed carry can see a new caller even at issue. Recheck the
        // durable call after the wait. The captured sender covers the gap
        // from that writer job through the first synchronous HTTP poll.
        let target = bridge.clone();
        let recorded = key.clone();
        let call = guard.call;
        let post = prepared.is_some();
        let timer_for_check = timer.clone();
        let current = tokio::select! {
            () = caller.sender.retired() => return guard.unreached(changed.into()),
            // Capacity and the writer queue can both outlast the incident.
            // Sample the daemon clock only once this job owns the store.
            result = store.call(move |s| {
                let ok = s.action_call_current_at(&target, &recorded, call, post, timer_for_check.now())?;
                if !ok || !post {
                    return Ok((ok, None));
                }
                let cross = load_cross_bridge_checks(s, &target, &recorded)?;
                Ok((true, cross))
            }) => result,
        };
        let cross_checks = match current {
            Ok((true, cross)) => cross,
            _ => return guard.unreached("the action call could not be confirmed".into()),
        };

        // Evaluate cross-bridge preconditions LAST, right before acting (Proposal §12).
        if let Some(PostCrossChecks {
            proposal_id,
            checks,
        }) = cross_checks
        {
            for (other_bridge, req) in checks {
                let other_caller = match links.action_caller(&other_bridge) {
                    Ok(c) => c,
                    Err(err) => {
                        return guard.unreached(format!(
                            "cross-bridge check on {other_bridge} unavailable: {}",
                            err.message
                        ));
                    }
                };
                match other_caller.client.check_preconditions(&req).await {
                    Ok(CheckResponse::Ok) => {}
                    Ok(CheckResponse::Failed {
                        precondition,
                        found,
                        message,
                    }) => {
                        let found_text = match (found.trim(), message.as_deref().map(str::trim)) {
                            ("", Some(m)) if !m.is_empty() => m.to_owned(),
                            (f, Some(m)) if !m.is_empty() && f != m => format!("{f} ({m})"),
                            (f, _) => f.to_owned(),
                        };
                        let pid = proposal_id.clone();
                        let ch = changes.clone();
                        let now_ts = timer.now().into();
                        let marked = store
                            .call(move |s| {
                                let res = s.mark_proposal_not_sent_from_check(
                                    &pid,
                                    &precondition,
                                    &found_text,
                                    now_ts,
                                );
                                if res.is_ok() {
                                    ch.proposals();
                                    ch.workstreams();
                                    ch.activity_of(pid.clone());
                                    ch.trigger_recheck(pid);
                                }
                                Ok(res)
                            })
                            .await;
                        drop(permit);
                        if matches!(marked, Ok(Ok(()))) {
                            guard.disarm();
                            return;
                        }
                        return guard.unreached(format!(
                            "cross-bridge precondition check failed on {other_bridge}"
                        ));
                    }
                    Ok(CheckResponse::Unsupported {
                        precondition,
                        message,
                    }) => {
                        let reason = if message.trim().is_empty() {
                            "unsupported by bridge".to_owned()
                        } else {
                            format!("unsupported by bridge: {}", message.trim())
                        };
                        let pid = proposal_id.clone();
                        let ch = changes.clone();
                        let now_ts = timer.now().into();
                        let marked = store
                            .call(move |s| {
                                let res = s.mark_proposal_not_sent_from_check(
                                    &pid,
                                    &precondition,
                                    &reason,
                                    now_ts,
                                );
                                if res.is_ok() {
                                    ch.proposals();
                                    ch.workstreams();
                                    ch.activity_of(pid);
                                }
                                Ok(res)
                            })
                            .await;
                        drop(permit);
                        if matches!(marked, Ok(Ok(()))) {
                            guard.disarm();
                            return;
                        }
                        return guard.unreached(format!(
                            "cross-bridge precondition unsupported on {other_bridge}"
                        ));
                    }
                    Err(err) => {
                        return guard.unreached(format!(
                            "cross-bridge check on {other_bridge} failed: {err}"
                        ));
                    }
                }
            }
        }

        // The bridge could have gone before our first poll or during the wait. Even
        // the same URL can now be a different process. Only begin a request with
        // the very client the store job saw, still current after taking the permit.
        if !links
            .action_caller(&bridge)
            .is_ok_and(|live| Arc::ptr_eq(&live.client, &caller.client))
        {
            return guard.unreached(changed.into());
        }
        unreached.reached(&bridge);
        let reply = match prepared {
            Some(prepared) => {
                let posting = caller.client.post_action(&prepared);
                let Some(result) = caller.sender.start(&mut guard.began, posting).await else {
                    return guard.unreached(changed.into());
                };
                let answer = post_answer(result);
                pause::at(PausePoint::PostAnswered);
                Reply::Post(answer)
            }
            None => {
                let asking = caller.client.get_action(&key);
                let Some(result) = caller.sender.start(&mut guard.began, asking).await else {
                    return guard.unreached(changed.into());
                };
                Reply::Get(get_answer(result))
            }
        };
        drop(permit);
        tracing::debug!(
            bridge = bridge.as_str(),
            key = key.as_str(),
            ?reply,
            "an action call"
        );
        guard.answer(reply);
    }
}

fn load_cross_bridge_checks(
    s: &Store,
    action_bridge: &BridgeId,
    key: &IdempotencyKey,
) -> Result<Option<PostCrossChecks>, StoreError> {
    let recent = match s.recent_action(action_bridge, key) {
        Ok(Some(item)) => item,
        Ok(None) | Err(CallError::Refused(_) | CallError::Random(_)) => return Ok(None),
        Err(CallError::Store(e)) => return Err(e),
    };
    let RecentCall::Action { proposal, .. } = recent.call else {
        return Ok(None);
    };
    let displays = s.proposal_preconditions_for_check(&proposal)?;
    let mut grouped: BTreeMap<BridgeId, serde_json::Map<String, serde_json::Value>> =
        BTreeMap::new();
    for pre in displays {
        if &pre.bridge != action_bridge {
            grouped
                .entry(pre.bridge)
                .or_default()
                .insert(pre.name.as_str().to_owned(), pre.value);
        }
    }
    if grouped.is_empty() {
        return Ok(None);
    }
    let mut checks = Vec::with_capacity(grouped.len());
    for (other_bridge, map) in grouped {
        let preconditions = Preconditions::try_from(map).map_err(|e| StoreError::Decode {
            what: "cross-bridge preconditions",
            message: e.to_string(),
        })?;
        let ignore_receipts: Vec<Ref> = s.recent_action_receipts_for_bridge(&other_bridge, 50)?;
        checks.push((
            other_bridge,
            CheckRequest {
                preconditions,
                ignore_receipts,
            },
        ));
    }
    Ok(Some(PostCrossChecks {
        proposal_id: proposal,
        checks,
    }))
}

/// The bridges whose actions' calls couldn't be made: no caller (removed, stopped, blocked,
/// no hello), or no permit in time. Each episode is logged once, as it starts and as it ends,
/// so a send that can't reach its bridge is never silent and never logged per retry.
#[derive(Default)]
struct Unreached(Mutex<BTreeSet<BridgeId>>);

impl Unreached {
    fn missed(&self, bridge: &BridgeId, why: &str) {
        if lock(&self.0).insert(bridge.clone()) {
            tracing::warn!(
                bridge = bridge.as_str(),
                why,
                "an action's call can't reach its bridge; it is tried again until its deadline"
            );
        }
    }

    fn reached(&self, bridge: &BridgeId) {
        if lock(&self.0).remove(bridge) {
            tracing::info!(
                bridge = bridge.as_str(),
                "an action's call reaches its bridge again"
            );
        }
    }
}

/// A call's answer, for core.
#[derive(Debug)]
enum Reply {
    Post(PostAnswer),
    Get(GetAnswer),
    Push(PushAnswer),
    Ref(RefAnswer),
}

struct Answered {
    key: IdempotencyKey,
    call: u32,
    reply: Reply,
}

/// The answer queue: the guards' end, and how many calls are open: started, and their answer
/// not yet recorded.
struct Answers {
    tx: mpsc::UnboundedSender<Answered>,
    open: Arc<watch::Sender<usize>>,
}

impl Answers {
    fn push(&self, answered: Answered) {
        if self.tx.send(answered).is_err() {
            // The answerer has ended: the store is closing, and `resume` takes it up.
            self.open.send_modify(|n| *n = n.saturating_sub(1));
        }
    }
}

/// What a guarded call is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Post,
    Get,
    /// A local `git push`.
    Push,
    /// A local read of the remote's branch.
    Ref,
}

/// The guard that answers a call exactly once: by [`Answer::answer`], or, dropped unanswered,
/// with `NoAnswer` once the call began and `NotDelivered` for a Post that never began. A local
/// Push dropped unanswered is `Lost`, whether or not git had started: only a read settles it.
struct Answer {
    key: IdempotencyKey,
    call: u32,
    kind: Kind,
    /// Set just before the call's future is first polled: from then on, the bridge may have
    /// had it.
    began: bool,
    to: Option<(mpsc::UnboundedSender<Answered>, Arc<watch::Sender<usize>>)>,
}

impl Answer {
    /// Counts the call open until the answerer has recorded its answer.
    fn new(key: IdempotencyKey, call: u32, post: bool, answers: &Answers) -> Self {
        let kind = if post { Kind::Post } else { Kind::Get };
        Self::with(key, call, kind, answers)
    }

    fn with(key: IdempotencyKey, call: u32, kind: Kind, answers: &Answers) -> Self {
        answers.open.send_modify(|n| *n += 1);
        Self {
            key,
            call,
            kind,
            began: false,
            to: Some((answers.tx.clone(), answers.open.clone())),
        }
    }

    fn answer(mut self, reply: Reply) {
        self.give(reply);
    }

    /// Disarms the guard after the store has already settled the action directly
    /// (for example when a cross-bridge `POST /v1/check` moved the proposal to `NotSent`).
    fn disarm(mut self) {
        if let Some((_, open)) = self.to.take() {
            open.send_modify(|n| *n = n.saturating_sub(1));
        }
    }

    /// No call was made: nothing reached the bridge.
    fn unreached(self, why: String) {
        let reply = match self.kind {
            Kind::Post => Reply::Post(PostAnswer::NotDelivered(why)),
            Kind::Get => Reply::Get(GetAnswer::NoAnswer(why)),
            Kind::Push => Reply::Push(PushAnswer::Refused(why)),
            Kind::Ref => Reply::Ref(RefAnswer::NoAnswer(why)),
        };
        self.answer(reply);
    }

    fn give(&mut self, reply: Reply) {
        if let Some((tx, open)) = self.to.take() {
            Answers { tx, open }.push(Answered {
                key: self.key.clone(),
                call: self.call,
                reply,
            });
        }
    }
}

impl Drop for Answer {
    fn drop(&mut self) {
        let cut = || "the call was cut before its answer".to_owned();
        let reply = match (self.kind, self.began) {
            (Kind::Post, false) => Reply::Post(PostAnswer::NotDelivered(
                "the call was cut before it began".into(),
            )),
            (Kind::Post, true) => Reply::Post(PostAnswer::NoAnswer(cut())),
            (Kind::Get, _) => Reply::Get(GetAnswer::NoAnswer(cut())),
            (Kind::Push, _) => Reply::Push(PushAnswer::Lost(cut())),
            (Kind::Ref, _) => Reply::Ref(RefAnswer::NoAnswer(cut())),
        };
        self.give(reply);
    }
}

/// Records each answer, in order, and carries what core returns. An answer the store fails to
/// record leaves its action's call open until the next start's `resume`, since core gives no
/// wake to an action with a call open: a gap in liveness for this run, never in safety.
async fn answerer(me: Weak<Executor>, mut rx: mpsc::UnboundedReceiver<Answered>) {
    while let Some(first) = rx.recv().await {
        let mut batch = vec![first];
        while let Ok(more) = rx.try_recv() {
            batch.push(more);
        }
        let Some(this) = me.upgrade() else { return };
        let count = batch.len();
        let checks = this.checks.clone();
        let asked: Vec<(IdempotencyKey, u32)> = batch
            .iter()
            .filter(|a| matches!(a.reply, Reply::Get(_)))
            .map(|a| (a.key.clone(), a.call))
            .collect();
        let open = this.answers.open.clone();
        let carrier = this.me.clone();
        let timer = this.timer.clone();
        let store = this.store.clone();
        drop(this);
        let recorded = store
            .call(move |s| {
                for Answered { key, call, reply } in batch {
                    let now = timer.now();
                    let replied = matches!(reply, Reply::Post(PostAnswer::Reply(_)));
                    let executed = match reply {
                        Reply::Post(answer) => s.post_answered(&key, call, answer, now),
                        Reply::Get(answer) => s.get_answered(&key, call, answer, now),
                        Reply::Push(answer) => s.push_answered(&key, call, answer, now),
                        Reply::Ref(answer) => s.remote_ref_answered(&key, call, answer, now),
                    };
                    match executed {
                        Ok(executed) => {
                            if replied {
                                pause::at(PausePoint::AnswerRecorded);
                            }
                            if let Some(me) = carrier.upgrade() {
                                me.carry(executed);
                            }
                        }
                        Err(e) => tracing::error!(
                            key = key.as_str(),
                            call,
                            error = %e,
                            "an action's answer wasn't recorded: it is taken up at the next start"
                        ),
                    }
                }
                Ok(())
            })
            .await;
        // After the job, so the calls its answers started are counted before these end.
        open.send_modify(|n| *n = n.saturating_sub(count));
        // Recorded or not, nothing more comes for these calls: their checks stop waiting.
        for (key, call) in asked {
            checks.recorded(&key, call);
        }
        match recorded {
            Ok(()) => {}
            Err(StoreCallError::Closed) => {
                checks.clear();
                return;
            }
            Err(e) => tracing::error!(error = %e, "action answers weren't recorded"),
        }
    }
    if let Some(this) = me.upgrade() {
        this.checks.clear();
    }
}

/// What carries an `Executed`: the executor, or a test's stand-in.
pub trait Carry: Send + Sync {
    /// As [`Executor::carry`]: never awaits.
    fn carry(&self, executed: Executed);
}

impl Carry for Executor {
    fn carry(&self, executed: Executed) {
        Self::carry(self, executed);
    }
}

/// Carries what core returns to a part of the daemon made before the executor: the registry,
/// whose load can finish a removal the last run left. Until [`Carrier::set`], what it is given
/// waits, in order; `set` carries it, then every carry goes straight through, inside the job
/// that made it. What waits is a load's alone: nobody is connected yet, and a removal's result
/// holds no call.
#[derive(Default)]
pub struct Carrier {
    inner: Mutex<CarrierInner>,
}

#[derive(Default)]
struct CarrierInner {
    /// `Some` once set, and for good: past it, nothing waits.
    to: Option<Weak<dyn Carry>>,
    waiting: Vec<Executed>,
}

impl Carrier {
    /// Carries `executed`, or keeps it until [`set`](Self::set). Past `set`, it never waits: an
    /// executor gone (the daemon stopped) drops it.
    pub fn carry(&self, executed: Executed) {
        let to = {
            let mut inner = lock(&self.inner);
            match &inner.to {
                Some(to) => to.clone(),
                None => {
                    inner.waiting.push(executed);
                    return;
                }
            }
        };
        if let Some(to) = to.upgrade() {
            to.carry(executed);
        }
    }

    /// From now on, carries through `to`: first what waited, oldest first.
    pub fn set(&self, to: &Arc<dyn Carry>) {
        let mut inner = lock(&self.inner);
        // Carried under the lock, so a carry made meanwhile comes after these. Nothing carried
        // here may reach this Carrier again: the executor's carry marks the topics and starts
        // calls, and never comes back to the registry. One that did would deadlock.
        for executed in inner.waiting.drain(..) {
            to.carry(executed);
        }
        inner.to = Some(Arc::downgrade(to));
    }

    /// How many results wait for [`set`](Self::set): for tests.
    pub fn waiting(&self) -> usize {
        lock(&self.inner).waiting.len()
    }
}

/// The checks waiting for their Get's answer to be recorded, by key and call. An entry lives
/// as long as its [`CheckWait`]: it goes when its answer is recorded, when the wait is dropped
/// (its deadline, or its caller gone), or when every wait ends at a stop.
#[derive(Default)]
struct Checks(Mutex<HashMap<(IdempotencyKey, u32), oneshot::Sender<()>>>);

impl Checks {
    fn wait(self: &Arc<Self>, key: IdempotencyKey, call: u32) -> CheckWait {
        let (tx, rx) = oneshot::channel();
        lock(&self.0).insert((key.clone(), call), tx);
        CheckWait {
            checks: Arc::downgrade(self),
            key,
            call,
            rx,
        }
    }

    /// The answer to `key`'s call `call` is recorded, or never will be.
    fn recorded(&self, key: &IdempotencyKey, call: u32) {
        if let Some(tx) = lock(&self.0).remove(&(key.clone(), call)) {
            let _ = tx.send(());
        }
    }

    /// Ends every wait: their senders dropped.
    fn clear(&self) {
        lock(&self.0).clear();
    }

    fn len(&self) -> usize {
        lock(&self.0).len()
    }
}

/// One check's wait. Dropped, it takes its entry with it.
struct CheckWait {
    checks: Weak<Checks>,
    key: IdempotencyKey,
    call: u32,
    rx: oneshot::Receiver<()>,
}

impl CheckWait {
    /// Until the answer is recorded, or every wait is ended.
    async fn done(&mut self) {
        let _ = (&mut self.rx).await;
    }
}

impl Drop for CheckWait {
    fn drop(&mut self) {
        if let Some(checks) = self.checks.upgrade() {
            lock(&checks.0).remove(&(self.key.clone(), self.call));
        }
    }
}

/// The one timer: sleeps until `next_wake()` or a poke, then runs `wake(now)`.
///
/// After a wake that fails, nothing runs again before [`RECHECK`] has passed on the timer,
/// unless a poke brings new work, which may succeed: one row core can't read fails every wake,
/// and the timer would otherwise spin on a time already past.
async fn waker(me: Weak<Executor>) {
    let mut held_until: Option<jiff::Timestamp> = None;
    loop {
        let Some(this) = me.upgrade() else { return };
        let poke = this.poke.clone();
        let timer = this.timer.clone();
        let read = this.pokes.load(Ordering::SeqCst);
        let at = match this.store.call(|s| s.next_wake()).await {
            Ok(next) => next.map(|next| {
                let next = next.as_jiff();
                held_until.map_or(next, |held| next.max(held))
            }),
            Err(StoreCallError::Closed) => return,
            Err(e) => {
                tracing::error!(error = %e, "the next wake couldn't be read");
                Some(after_recheck(timer.now()))
            }
        };
        // Made before it is told: the wait is the timer's from here.
        let sleep = at.map(|at| timer.sleep_until(at));
        this.armed.send_replace((read, at));
        drop(this);
        let due = async {
            match sleep {
                Some(sleep) => sleep.await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            () = poke.notified() => {
                held_until = None;
                continue;
            }
            () = due => {}
        }
        let Some(this) = me.upgrade() else { return };
        match this.wake().await {
            Ok(()) => held_until = None,
            Err(ExecutorError::Store(StoreCallError::Closed)) => return,
            Err(e) => {
                tracing::error!(error = %e, "the executor's wake failed; tried again in 60 s");
                held_until = Some(after_recheck(this.timer.now()));
            }
        }
    }
}

/// `now` plus [`RECHECK`].
fn after_recheck(now: jiff::Timestamp) -> jiff::Timestamp {
    jiff::SignedDuration::try_from(RECHECK)
        .ok()
        .and_then(|d| now.checked_add(d).ok())
        .unwrap_or(jiff::Timestamp::MAX)
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The proposals an approval's answer holds, each as it is after it.
pub trait ApprovedRows {
    fn rows(&self) -> Vec<&ProposalBrief>;
}

impl ApprovedRows for ProposalBrief {
    fn rows(&self) -> Vec<&ProposalBrief> {
        vec![self]
    }
}

impl ApprovedRows for GroupApproved {
    fn rows(&self) -> Vec<&ProposalBrief> {
        self.rows.iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a stand-in executor was given.
    #[derive(Default)]
    struct Carried(Mutex<Vec<Executed>>);

    impl Carry for Carried {
        fn carry(&self, executed: Executed) {
            lock(&self.0).push(executed);
        }
    }

    /// An `Executed` told apart by its one `stale` proposal, `n`.
    fn numbered(n: usize) -> Executed {
        Executed {
            stale: vec![
                armageddon_proto::local_api::ProposalId::try_from(format!("prop_{n:026}").as_str())
                    .unwrap(),
            ],
            ..Executed::default()
        }
    }

    #[test]
    fn a_carrier_keeps_what_comes_before_it_is_set_and_never_after() {
        let carrier = Carrier::default();
        carrier.carry(numbered(1));
        carrier.carry(numbered(2));
        assert_eq!(carrier.waiting(), 2);
        let carried = Arc::new(Carried::default());
        let to: Arc<dyn Carry> = carried.clone();
        carrier.set(&to);
        assert_eq!(*lock(&carried.0), [numbered(1), numbered(2)]);
        // Past set: straight through, never kept.
        carrier.carry(numbered(3));
        assert_eq!(carrier.waiting(), 0);
        assert_eq!(lock(&carried.0).len(), 3);
        // The executor gone: dropped, never kept either.
        drop((to, carried));
        carrier.carry(numbered(4));
        assert_eq!(carrier.waiting(), 0);
    }

    fn key() -> IdempotencyKey {
        IdempotencyKey::try_from("act_01JFAX3K6Q0W8M9V2B7N4C5D1E").unwrap()
    }

    fn answers() -> (Answers, mpsc::UnboundedReceiver<Answered>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (
            Answers {
                tx,
                open: Arc::new(watch::channel(0).0),
            },
            rx,
        )
    }

    fn drained(rx: &mut mpsc::UnboundedReceiver<Answered>) -> Vec<Answered> {
        let mut all = Vec::new();
        while let Ok(a) = rx.try_recv() {
            all.push(a);
        }
        all
    }

    #[tokio::test]
    async fn a_call_task_that_panics_answers_no_answer_once() {
        let (answers, mut rx) = answers();
        let mut guard = Answer::new(key(), 7, true, &answers);
        let task = tokio::spawn(async move {
            guard.began = true;
            let _guard = guard;
            panic!("the call's own code failed");
        });
        assert!(task.await.unwrap_err().is_panic());
        let all = drained(&mut rx);
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].call, 7);
        assert!(matches!(all[0].reply, Reply::Post(PostAnswer::NoAnswer(_))));
        assert_eq!(*answers.open.borrow(), 1);
    }

    #[tokio::test]
    async fn a_call_cut_before_it_began_was_not_delivered_and_one_cut_during_had_no_answer() {
        let (answers, mut rx) = answers();
        let waiting = Answer::new(key(), 1, true, &answers);
        let task = tokio::spawn(async move {
            let _guard = waiting;
            std::future::pending::<()>().await;
        });
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        let mut calling = Answer::new(key(), 2, true, &answers);
        let (began, has_begun) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            calling.began = true;
            let _guard = calling;
            let _ = began.send(());
            std::future::pending::<()>().await;
        });
        has_begun.await.unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        let asking = Answer::new(key(), 3, false, &answers);
        drop(asking);
        let all = drained(&mut rx);
        assert_eq!(all.len(), 3);
        assert!(matches!(
            all[0].reply,
            Reply::Post(PostAnswer::NotDelivered(_))
        ));
        assert!(matches!(all[1].reply, Reply::Post(PostAnswer::NoAnswer(_))));
        assert!(matches!(all[2].reply, Reply::Get(GetAnswer::NoAnswer(_))));
    }

    /// A local Push cut at any point is Lost once, never NotRun: git may have started, so only
    /// a read settles it. A read cut has no answer.
    #[tokio::test]
    async fn a_local_push_cut_is_lost_once_and_a_cut_read_has_no_answer() {
        let (answers, mut rx) = answers();
        let pushing = Answer::with(key(), 1, Kind::Push, &answers);
        let task = tokio::spawn(async move {
            let _guard = pushing;
            std::future::pending::<()>().await;
        });
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        drop(Answer::with(key(), 2, Kind::Ref, &answers));
        let all = drained(&mut rx);
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].call, 1);
        assert!(matches!(all[0].reply, Reply::Push(PushAnswer::Lost(_))));
        assert!(matches!(all[1].reply, Reply::Ref(RefAnswer::NoAnswer(_))));
        assert_eq!(*answers.open.borrow(), 2);
    }

    fn waited(checks: &Arc<Checks>, call: u32) -> CheckWait {
        checks.wait(key(), call)
    }

    /// A wait ends when its answer is recorded, or when every wait is ended; dropped, it leaves
    /// nothing behind.
    #[tokio::test]
    async fn a_check_s_wait_ends_once_and_leaves_nothing() {
        let checks = Arc::new(Checks::default());
        let mut recorded = waited(&checks, 1);
        let mut cleared = waited(&checks, 2);
        let dropped = waited(&checks, 3);
        assert_eq!(checks.len(), 3);
        drop(dropped);
        assert_eq!(checks.len(), 2);
        checks.recorded(&key(), 1);
        tokio::time::timeout(Duration::from_secs(1), recorded.done())
            .await
            .unwrap();
        checks.clear();
        tokio::time::timeout(Duration::from_secs(1), cleared.done())
            .await
            .unwrap();
        assert_eq!(checks.len(), 0);
        drop((recorded, cleared));
        // Another call's answer ends nothing.
        let mut other = waited(&checks, 4);
        checks.recorded(&key(), 5);
        assert!(
            tokio::time::timeout(Duration::from_millis(50), other.done())
                .await
                .is_err()
        );
    }

    #[test]
    fn an_answered_call_is_never_answered_again() {
        let (answers, mut rx) = answers();
        let guard = Answer::new(key(), 4, false, &answers);
        guard.answer(Reply::Get(GetAnswer::NotFound));
        let all = drained(&mut rx);
        assert_eq!(all.len(), 1);
        assert!(matches!(all[0].reply, Reply::Get(GetAnswer::NotFound)));
        assert_eq!(*answers.open.borrow(), 1);
    }
}
