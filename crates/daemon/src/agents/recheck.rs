//! One tool-free redraft for a stale card. The API call owns the work, even
//! after EOF. Its last writer job takes the guard so an abandoned reply can
//! never open a second run while the first revision is waiting to commit.

use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use armageddon_agents::Inference;
use armageddon_agents::mcp::Proposes;
use armageddon_agents::playbook::reply::{
    Basis, Config, PreflightError, RedraftError, redraft_with_guidance,
};
use armageddon_agents::prompt::Guidance;
use armageddon_core::store::{
    CallError, DrafterGuidance, MayPropose, PayloadCheck, RecheckBasis, RecheckReply, Store,
};
use armageddon_core::token::mask_all;
use armageddon_proto::local_api::agents::settings::{MAX_ROLE_AT_ONCE, RoleSettings};
use armageddon_proto::local_api::proposals::AgentRole;
use armageddon_proto::local_api::{
    ApiError, ApiErrorCode as Code, ProposalBrief, ProposalId, RuleId,
};
use armageddon_proto::{ActionKind, StandardActionKind};
use tokio::sync::watch;
use tokio::time::Instant;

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
                "this reply is already being rechecked",
            ));
        }
        if active.len() >= MAX_ROLE_AT_ONCE as usize {
            return Err(unavailable("too many replies are being rechecked"));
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
