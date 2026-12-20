//! One tool-free redraft for a stale card. The API call owns the work, even
//! after EOF. Its last writer job takes the guard so an abandoned reply can
//! never open a second run while the first revision is waiting to commit.

use std::collections::{BTreeSet, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use armageddon_agents::Inference;
use armageddon_agents::host::{Host, HostError};
use armageddon_agents::mcp::{AgentPrecondition, Proposes};
use armageddon_agents::playbook::recheck::{StaleProposalContext, build_prompt};
use armageddon_agents::playbook::reply::{
    Basis, Config, PreflightError, RedraftError, redraft_with_guidance,
};
use armageddon_agents::prompt::{Guidance, Nonce};
use armageddon_core::store::{
    CallError, DrafterGuidance, MayPropose, PayloadCheck, RecheckBasis, RecheckReply, Store,
};
use armageddon_core::token::mask_all;
use armageddon_proto::local_api::agents::SessionState;
use armageddon_proto::local_api::agents::settings::{MAX_ROLE_AT_ONCE, RoleSettings};
use armageddon_proto::local_api::ids::SessionId;
use armageddon_proto::local_api::proposals::{AgentRole, GetProposal, MAX_PROPOSAL_RECHECKS};
use armageddon_proto::local_api::{
    ApiError, ApiErrorCode as Code, ProposalBrief, ProposalId, ProposalState, RuleId, What,
};
use armageddon_proto::{ActionKind, BridgeId, Event, EventId, Ref, StandardActionKind};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::sync::watch;
use tokio::time::Instant;

use super::Commands;
use crate::api::{Ctx, proposals::call_error};
use crate::store::StoreHandle;

const LIMIT: Duration = Duration::from_secs(120);

pub(crate) struct Rechecks {
    inference: Arc<dyn Inference>,
    // Bound the evidence held across *all* connections, including calls
    // queued for a permit. The governor decides how many can actually run.
    active: Mutex<HashSet<ProposalId>>,
    stopping: watch::Sender<bool>,
}

struct Ticket {
    owner: Arc<Rechecks>,
    id: ProposalId,
    deadline: Instant,
}

impl Drop for Ticket {
    fn drop(&mut self) {
        self.owner
            .active
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.id);
    }
}

pub(crate) struct Prepared {
    ticket: Arc<Ticket>,
    basis: Arc<RecheckBasis>,
    reply: RecheckReply,
    guides: Vec<RuleId>,
}

fn unavailable(message: &'static str) -> ApiError {
    ApiError::new(Code::Unavailable, message)
}

fn stopping() -> ApiError {
    unavailable("the daemon is stopping")
}

fn expired() -> ApiError {
    unavailable("rechecking the reply timed out")
}

pub(crate) enum Outcome {
    /// Legacy reply drafter fast path: caller finishes under the writer lock.
    Draft(Prepared),
    /// Generic agent re-check prompt sent to the owning session.
    Sent(Box<ProposalBrief>),
}

enum Route {
    LegacyDraft,
    GenericAgent,
}

fn max_rechecks_error() -> ApiError {
    ApiError::new(
        Code::Conflict,
        format!("changed {MAX_PROPOSAL_RECHECKS} times — needs your review"),
    )
}

fn host_error(e: HostError) -> ApiError {
    match e {
        HostError::NotFound => ApiError::new(Code::NotFound, "owning agent session not found"),
        HostError::Ended => ApiError::new(Code::Conflict, "owning agent session has ended"),
        HostError::Conflict(msg) => ApiError::new(Code::Conflict, msg),
        HostError::Refused(msg) => ApiError::new(Code::Conflict, msg),
        HostError::Invalid(msg) => ApiError::invalid_params(None, msg),
        HostError::Busy | HostError::Full | HostError::Gone | HostError::Store(_) => {
            unavailable("the owning agent session is unavailable right now")
        }
        HostError::AskEnded { .. } => ApiError::new(Code::Conflict, "ask already ended"),
        HostError::DrafterBusy { .. } => ApiError::new(Code::Conflict, "session is busy"),
    }
}

impl Rechecks {
    pub(super) fn new(inference: Arc<dyn Inference>) -> Self {
        Self {
            inference,
            active: Mutex::default(),
            stopping: watch::Sender::new(false),
        }
    }

    pub(crate) fn stop(&self) {
        self.stopping.send_replace(true);
    }

    fn admit(self: &Arc<Self>, id: ProposalId) -> Result<Ticket, ApiError> {
        let mut active = self.active.lock().unwrap_or_else(PoisonError::into_inner);
        if *self.stopping.borrow() {
            return Err(stopping());
        }
        if active.contains(&id) {
            return Err(ApiError::new(
                Code::Conflict,
                "this proposal is already being rechecked",
            ));
        }
        if active.len() >= MAX_ROLE_AT_ONCE as usize {
            return Err(unavailable("too many proposals are being rechecked"));
        }
        active.insert(id.clone());
        Ok(Ticket {
            owner: self.clone(),
            id,
            deadline: Instant::now() + LIMIT,
        })
    }

    pub(crate) async fn draft(
        self: &Arc<Self>,
        ctx: &Ctx,
        cwd: &Path,
        id: ProposalId,
    ) -> Result<Prepared, ApiError> {
        let ticket = Arc::new(self.admit(id)?);
        let mut stopped = self.stopping.subscribe();
        tokio::select! {
            biased;
            _ = stopped.wait_for(|s| *s) => Err(stopping()),
            _ = tokio::time::sleep_until(ticket.deadline) => Err(expired()),
            result = ticket.generate(ctx, cwd) => result,
        }
    }

    /// Re-checks a stale or not-sent proposal: keeps the fast tool-free redraft for eligible
    /// legacy reply drafter cards (`prepare_recheck`), and falls back to resuming the owning
    /// agent session with a generic `StaleProposalContext` prompt for all other action proposals.
    pub(crate) async fn recheck_or_draft(
        self: &Arc<Self>,
        ctx: &Ctx,
        commands: &Commands,
        id: ProposalId,
    ) -> Result<Outcome, ApiError> {
        let probe_id = id.clone();
        let route = ctx
            .store
            .call(move |s| Ok(classify_recheck(s, &probe_id)))
            .await
            .map_err(|_| unavailable("cannot read the proposal"))??;

        match route {
            Route::LegacyDraft => Ok(Outcome::Draft(self.draft(ctx, &commands.cwd, id).await?)),
            Route::GenericAgent => {
                let brief = self
                    .send_agent_recheck(&ctx.store, &commands.host, id, false)
                    .await?;
                Ok(Outcome::Sent(Box::new(brief)))
            }
        }
    }

    async fn send_agent_recheck(
        self: &Arc<Self>,
        store: &StoreHandle,
        host: &Host,
        id: ProposalId,
        background: bool,
    ) -> Result<ProposalBrief, ApiError> {
        let _ticket = self.admit(id.clone())?;
        let load_id = id.clone();
        let loaded = store
            .call(move |s| Ok(load_generic_recheck(s, &load_id, background)))
            .await
            .map_err(|_| unavailable("cannot read the proposal"))??;
        let nonce = Nonce::fresh().map_err(|_| unavailable("cannot create recheck nonce"))?;
        let prompt = build_prompt(&loaded.context, nonce)
            .map_err(|_| unavailable("cannot build recheck prompt"))?;
        host.message(&loaded.session, &prompt)
            .await
            .map_err(host_error)?;
        Ok(loaded.brief)
    }
}

struct LoadedRecheck {
    session: SessionId,
    brief: ProposalBrief,
    context: StaleProposalContext,
}

fn classify_recheck(s: &Store, id: &ProposalId) -> Result<Route, ApiError> {
    match s.prepare_recheck(id) {
        Ok(_) => Ok(Route::LegacyDraft),
        Err(err) => {
            let proposal = s
                .proposal(&GetProposal { id: id.clone() })
                .map_err(call_error)?;
            if proposal.brief.recheck_count >= MAX_PROPOSAL_RECHECKS {
                return Err(max_rechecks_error());
            }
            if !matches!(
                proposal.brief.state,
                ProposalState::Stale { .. } | ProposalState::NotSent { .. }
            ) {
                return Err(call_error(err));
            }
            let stale = s
                .stale_proposals_for_agent_recheck(10_000)
                .map_err(|_| unavailable("cannot read stale proposals"))?
                .into_iter()
                .find(|row| &row.proposal == id);
            let Some(stale) = stale else {
                return Err(call_error(err));
            };
            if matches!(proposal.brief.state, ProposalState::Stale { .. })
                && s.agent_session_record(&stale.session)
                    .map_err(|_| unavailable("cannot read owning session"))?
                    .is_some_and(|rec| matches!(rec.record.proposes, MayPropose::Reply { .. }))
            {
                return Err(call_error(err));
            }
            Ok(Route::GenericAgent)
        }
    }
}

fn load_generic_recheck(
    s: &Store,
    id: &ProposalId,
    background: bool,
) -> Result<LoadedRecheck, ApiError> {
    let proposal = s
        .proposal(&GetProposal { id: id.clone() })
        .map_err(call_error)?;
    let (What::Action(action_brief), Some(detail)) = (&proposal.brief.what, proposal.action) else {
        return Err(ApiError::new(
            Code::Conflict,
            "only action proposals can be rechecked",
        ));
    };
    if proposal.brief.recheck_count >= MAX_PROPOSAL_RECHECKS {
        return Err(max_rechecks_error());
    }
    if !matches!(
        proposal.brief.state,
        ProposalState::Stale { .. } | ProposalState::NotSent { .. }
    ) {
        return Err(ApiError::new(
            Code::Conflict,
            "this proposal is not stale or unsent",
        ));
    }
    let stale = s
        .stale_proposals_for_agent_recheck(10_000)
        .map_err(|_| unavailable("cannot read stale proposals"))?
        .into_iter()
        .find(|row| &row.proposal == id)
        .ok_or_else(|| {
            ApiError::new(
                Code::Conflict,
                "this proposal is not eligible for agent re-check",
            )
        })?;
    if background {
        let Some(rec) = s
            .agent_session_record(&stale.session)
            .map_err(|_| unavailable("cannot read owning session"))?
        else {
            return Err(ApiError::new(Code::NotFound, "owning session not found"));
        };
        if matches!(proposal.brief.state, ProposalState::Stale { .. })
            && matches!(rec.record.proposes, MayPropose::Reply { .. })
        {
            return Err(ApiError::new(
                Code::Conflict,
                "legacy reply drafter re-checks are user-triggered",
            ));
        }
        if matches!(
            rec.record.state,
            SessionState::Queued { .. }
                | SessionState::Working { .. }
                | SessionState::NeedsYou { .. }
                | SessionState::Live { .. }
        ) {
            return Err(ApiError::new(
                Code::Conflict,
                "owning session is currently active",
            ));
        }
    }

    let (failed_check, found, changed_ref) = match &proposal.brief.state {
        ProposalState::Stale { since, changed } => (
            "target_or_dependent_changed".to_owned(),
            format!("ref {} updated at {}", changed, since),
            Some(changed.clone()),
        ),
        ProposalState::NotSent {
            precondition,
            found,
            ..
        } => (
            precondition.as_str().to_owned(),
            found
                .clone()
                .unwrap_or_else(|| "precondition no longer holds".to_owned()),
            None,
        ),
        _ => {
            return Err(ApiError::new(
                Code::Conflict,
                "this proposal is not stale or unsent",
            ));
        }
    };

    let mut search_bridges: BTreeSet<BridgeId> = BTreeSet::new();
    search_bridges.insert(action_brief.bridge.clone());
    for pre in &detail.precondition_displays {
        search_bridges.insert(pre.bridge.clone());
    }
    let mut candidate_refs: Vec<Ref> = Vec::new();
    if let Some(r) = &changed_ref {
        candidate_refs.push(r.clone());
    }
    for r in &detail.depends_on {
        if !candidate_refs.contains(r) {
            candidate_refs.push(r.clone());
        }
    }
    for ev in &detail.context.events {
        if !candidate_refs.contains(&ev.event.subject) {
            candidate_refs.push(ev.event.subject.clone());
        }
    }

    let mut seen_events: HashSet<(EventId, u32)> = HashSet::new();
    let mut new_events: Vec<Event> = Vec::new();
    for bridge in &search_bridges {
        for r in candidate_refs.iter().take(6) {
            if let Ok(eid) = EventId::try_from(r.as_str())
                && let Ok(Some(row)) = s.event(bridge, &eid)
                && !row.event.deleted
                && seen_events.insert((row.event.id.clone(), row.revision))
            {
                new_events.push(row.event);
            }
            if let Ok(thread) = s.thread_events(bridge, r, 6) {
                for row in thread {
                    if !row.event.deleted
                        && seen_events.insert((row.event.id.clone(), row.revision))
                    {
                        new_events.push(row.event);
                    }
                }
            }
        }
    }
    new_events.sort_by_key(|e| e.occurred_at);
    if new_events.len() > 10 {
        let keep_from = new_events.len() - 10;
        new_events.drain(..keep_from);
    }

    let target = changed_ref
        .as_ref()
        .map(|r| r.as_str().to_owned())
        .or_else(|| {
            detail
                .context
                .events
                .first()
                .map(|e| e.event.id.as_str().to_owned())
        })
        .or_else(|| detail.depends_on.first().map(|r| r.as_str().to_owned()));

    let preconditions: Vec<AgentPrecondition> = detail
        .precondition_displays
        .into_iter()
        .map(|p| AgentPrecondition {
            bridge: (p.bridge != action_brief.bridge).then_some(p.bridge),
            name: p.name,
            value: p.value,
        })
        .collect();

    let payload = detail.payload.as_object().cloned().unwrap_or_default();

    let context = StaleProposalContext {
        proposal_id: id.clone(),
        bridge: action_brief.bridge.clone(),
        kind: action_brief.kind.clone(),
        target,
        payload,
        preconditions,
        failed_check,
        found,
        changed_ref,
        recheck_number: stale.recheck_count.saturating_add(1),
        max_rechecks: MAX_PROPOSAL_RECHECKS,
        new_events,
    };

    Ok(LoadedRecheck {
        session: stale.session,
        brief: proposal.brief,
        context,
    })
}

/// Non-blocking background worker that sends eligible stale / cross-bridge-failed proposals back
/// to their owning agent sessions without blocking the executor or ingest loop.
pub(super) async fn deliver(
    rechecks: Arc<Rechecks>,
    host: Host,
    store: StoreHandle,
    mut rx: UnboundedReceiver<ProposalId>,
) {
    let mut tasks = tokio::task::JoinSet::new();
    let mut stopped = rechecks.stopping.subscribe();
    loop {
        tokio::select! {
            _ = stopped.wait_for(|s| *s) => break,
            maybe = rx.recv() => {
                let Some(id) = maybe else { break };
                let rechecks = rechecks.clone();
                let host = host.clone();
                let store = store.clone();
                tasks.spawn(async move {
                    if let Err(err) = rechecks.send_agent_recheck(&store, &host, id.clone(), true).await {
                        tracing::debug!(
                            proposal = id.as_str(),
                            code = ?err.code,
                            reason = err.message.as_str(),
                            "automatic stale-proposal recheck skipped"
                        );
                    }
                });
            }
            Some(_) = tasks.join_next(), if !tasks.is_empty() => {}
        }
    }
    tasks.abort_all();
    while tasks.join_next().await.is_some() {}
}

#[derive(PartialEq)]
struct Source {
    basis: Arc<RecheckBasis>,
    revision: u32,
    settings: RoleSettings,
    guidance: DrafterGuidance,
}

impl Source {
    async fn read(store: &StoreHandle, id: ProposalId) -> Result<Self, ApiError> {
        store
            .call(move |s| Ok(Self::load(s, &id)))
            .await
            .map_err(|_| unavailable("cannot read the reply"))?
    }

    fn load(s: &Store, id: &ProposalId) -> Result<Self, ApiError> {
        let basis = Arc::new(s.prepare_recheck(id).map_err(call_error)?);
        let settings = s
            .agent_settings()
            .map_err(|_| unavailable("cannot read agent settings"))?;
        let revision = settings.revision;
        let settings = settings
            .roles
            .into_iter()
            .find(|r| r.role == AgentRole::Drafter)
            .ok_or_else(|| unavailable("drafter settings are missing"))?;
        let kind = ActionKind::from(StandardActionKind::MessageReply);
        let guidance = s
            .drafter_guidance(basis.bridge(), &kind)
            .map_err(|_| unavailable("cannot read drafter rules"))?;
        Ok(Self {
            basis,
            revision,
            settings,
            guidance,
        })
    }
}

// A day's budget or a busy role may have held up admission. Check the
// complete basis and settings again in one writer turn before any spend.
async fn preflight(
    store: StoreHandle,
    was: Source,
    ticket: Arc<Ticket>,
) -> Result<(), PreflightError> {
    match Source::read(&store, ticket.id.clone()).await {
        Ok(now) if now == was => ticket.current().map_err(|_| PreflightError::Unavailable),
        Err(e) if matches!(e.code, Code::Internal | Code::Unavailable) => {
            Err(PreflightError::Unavailable)
        }
        _ => Err(PreflightError::Changed),
    }
}

impl Ticket {
    fn current(&self) -> Result<(), ApiError> {
        if *self.owner.stopping.borrow() {
            return Err(stopping());
        }
        if Instant::now() >= self.deadline {
            return Err(expired());
        }
        Ok(())
    }

    async fn generate(self: Arc<Self>, ctx: &Ctx, cwd: &Path) -> Result<Prepared, ApiError> {
        let source = Source::read(&ctx.store, self.id.clone()).await?;
        let basis = source.basis.clone();
        let MayPropose::Reply { bridge, r#in } = basis.proposes() else {
            return Err(ApiError::new(
                Code::Conflict,
                "this session cannot redraft a reply",
            ));
        };
        let proposes = Proposes::Reply {
            bridge: bridge.clone(),
            r#in: r#in.clone(),
        };
        let input = Basis {
            original: basis.original(),
            session: basis.session(),
            proposes: &proposes,
            bridge: basis.bridge(),
            target: basis.target(),
            subject: basis.subject(),
            // Core rejects a broadcast before returning a basis.
            broadcast: false,
            events: basis.events(),
            now: ctx.timer.now().into(),
        };
        self.current()?;
        let (guides, rules): (Vec<RuleId>, Vec<String>) =
            source.guidance.rules.iter().cloned().unzip();
        let guidance = Guidance {
            rules,
            memories: source.guidance.memories.clone(),
        };
        let config = Config {
            cwd: cwd.to_owned(),
            settings: source.settings.clone(),
            timeout: self.deadline.saturating_duration_since(Instant::now()),
        };
        let store = ctx.store.clone();
        let ticket = self.clone();
        let draft = redraft_with_guidance(
            self.owner.inference.as_ref(),
            input,
            config,
            &guidance,
            mask_all,
            move || preflight(store, source, ticket),
        )
        .await
        .map_err(redraft_error)?
        .ok_or_else(|| unavailable("the drafter couldn't prepare a reply on this evidence"))?;
        self.current()?;
        Ok(Prepared {
            ticket: self,
            basis,
            reply: RecheckReply {
                text: draft.text,
                why_now: draft.why_now,
            },
            guides,
        })
    }
}

impl Prepared {
    pub(crate) fn finish(
        self,
        store: &mut Store,
        check: &dyn PayloadCheck,
        now: jiff::Timestamp,
    ) -> Result<ProposalBrief, CallError> {
        // The writer drains even after the calls are aborted at shutdown.
        self.ticket.current().map_err(CallError::Refused)?;
        store.finish_recheck_with_guides(&self.basis, &self.reply, &self.guides, check, now)
    }
}

fn redraft_error(e: RedraftError) -> ApiError {
    use RedraftError as E;
    match e {
        E::InvalidBasis | E::Preflight(PreflightError::Changed) => ApiError::new(
            Code::Conflict,
            "the evidence or settings changed. Check the reply again",
        ),
        E::TooLarge => unavailable("there is too much evidence to recheck this reply"),
        E::Refused => unavailable("the drafter cannot run under the current limits"),
        E::Timeout => expired(),
        E::Unavailable | E::Preflight(PreflightError::Unavailable) => {
            unavailable("the drafter is unavailable")
        }
        E::InvalidOutput => unavailable("the drafter returned an invalid reply"),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use armageddon_agents::fake::FakeInference;

    #[tokio::test(start_paused = true)]
    async fn recheck_bounds_held_cards_and_checks_the_deadline_even_after_generation() {
        let pool = Arc::new(Rechecks::new(Arc::new(FakeInference::default())));
        let id = || armageddon_core::ids::proposal_id(jiff::Timestamp::now()).unwrap();
        let mut held = (0..MAX_ROLE_AT_ONCE)
            .map(|_| pool.admit(id()).unwrap())
            .collect::<Vec<_>>();
        assert!(pool.admit(id()).is_err());
        let ticket = held.pop().unwrap();
        let card = ticket.id.clone();
        drop(ticket);
        let retry = pool.admit(card).unwrap();
        retry.current().unwrap();
        tokio::time::advance(LIMIT).await;
        assert_eq!(retry.current().unwrap_err().code, Code::Unavailable);

        drop(held);
        let ready = pool.admit(id()).unwrap();
        pool.stop();
        assert!(ready.current().is_err());
        assert!(pool.admit(id()).is_err());
    }
}
