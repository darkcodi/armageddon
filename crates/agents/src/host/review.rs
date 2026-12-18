//! Private writer boundary for automatic reviews. No type here is a wire
//! request. Paths and full evidence only cross the in-process boundary.
mod worker;

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub(super) use worker::{Workers, interrupt, resume};

use armageddon_proto::{
    BridgeId, EventId, Ref, RequestCall, RequestId, RequestOutcome, Timestamp,
    local_api::{WorkstreamId, agents::settings::RoleSettings},
};

use super::{HostSessionId, SessionRecord, StoreError};
use crate::{
    SessionId,
    git::review::{Binding, CheckoutOwner, Mapping, Receipt},
    mcp::RunRef,
    playbook::review::{InlineCard, Mask, Review},
    runtime::BoxFuture,
    triage::TriageEvent,
};

/// The sequence is opaque. Never advance it locally or infer freshness from it.
#[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ReviewKey {
    pub bridge: BridgeId,
    pub change: Ref,
    pub sequence: u64,
}

#[derive(Clone)]
pub struct ReviewConfig {
    pub data: PathBuf,
    pub git: PathBuf,
    pub mask: Mask,
}

/// New identities chosen by the host. The writer supplies the workstream.
#[derive(Clone)]
pub struct ReviewCandidate {
    pub session: HostSessionId,
    pub claude: SessionId,
    pub settings: RoleSettings,
    pub at: Timestamp,
}

/// Compare every field against the original generation at each transition.
/// The binding includes the session, registration, project, mapping ID,
/// checked repository identity, subject and full commit. Source is opaque.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewClaim {
    pub key: ReviewKey,
    pub binding: Binding,
    pub claude: SessionId,
    pub source: Vec<u8>,
    pub trigger: EventId,
    pub workstream: Option<WorkstreamId>,
    pub object_read: RequestId,
    pub diff_read: RequestId,
}

#[derive(Clone, PartialEq, Eq)]
pub struct ReviewRead {
    pub bridge: BridgeId,
    pub call: RequestCall,
    pub outcome: RequestOutcome,
}

/// Both original committed reads, from the claimed bridge and sender.
/// Never reconstruct these from a later public outcome.
#[derive(Clone)]
pub struct ReviewJob {
    pub claim: ReviewClaim,
    pub record: SessionRecord,
    pub mapping: Mapping,
    pub trigger: TriageEvent,
    pub object: ReviewRead,
    pub diff: ReviewRead,
}

pub enum ReviewClaimed {
    Existing(HostSessionId),
    New(Box<ReviewJob>),
}

#[derive(Clone, Serialize, Deserialize)]
pub enum ReviewSnapshot {
    Creating(CheckoutOwner),
    Prepared(Receipt),
}

pub struct ReviewBegin {
    pub claim: ReviewClaim,
    pub run: RunRef,
    pub record: SessionRecord,
    pub settings: RoleSettings,
}

pub enum ReviewOutcome {
    Complete(Review<InlineCard>),
    Stopped,
    Failed,
    Interrupted,
    /// Never remove this checkout or submit another run.
    Uncertain,
}

pub struct ReviewFinish {
    pub claim: ReviewClaim,
    pub run: Option<RunRef>,
    pub record: SessionRecord,
    pub outcome: ReviewOutcome,
}

/// Private restart scan, ordered strictly by session ID. Only Queued is
/// affirmative proof that no begin was committed or is still in flight.
#[derive(Clone)]
pub enum ReviewPhase {
    Preparing(Option<CheckoutOwner>),
    Queued(Receipt),
    Started(RunRef),
    Cleanup(ReviewSnapshot),
}

#[derive(Clone)]
pub struct ReviewPending {
    pub claim: ReviewClaim,
    pub record: SessionRecord,
    pub phase: ReviewPhase,
}

pub type Write<'a, T> = BoxFuture<'a, Result<T, StoreError>>;

/// Each transition is one writer job. An error may mean the reply was
/// lost after commit. Only a definite refusal (false/None) allows closing
/// a superseded claim. A successor's row must never be touched.
pub trait ReviewStore: Send + Sync {
    fn config(&self) -> ReviewConfig;
    /// In the same transaction as creating the session, check that the
    /// requested generation is Ready and connected. A duplicate returns
    /// the original session, even if that review has since finished.
    fn claim_review(&self, key: ReviewKey, candidate: ReviewCandidate) -> Write<'_, ReviewClaimed>;
    /// Record Creating before any copying, then Prepared before admission.
    /// Neither may replace another claim, a started run or a terminal row.
    fn prepare_review(&self, claim: ReviewClaim, snapshot: ReviewSnapshot) -> Write<'_, bool>;
    /// Recovery only. Wait outside the writer for a fresh publication while
    /// this exact queued claim remains current. Safe to cancel at any point.
    fn await_review_publication(&self, claim: ReviewClaim) -> Write<'_, bool>;
    /// Re-read the original receipts and current registration after capacity.
    fn fresh_review(&self, claim: ReviewClaim) -> Write<'_, Option<ReviewJob>>;
    /// Compare Ready, model/limits, and the exact open ledger reservation.
    fn begin_review(&self, begin: ReviewBegin) -> Write<'_, bool>;
    /// Verify current generation and settled charge before publishing the
    /// whole group with the terminal record. For stale work close only the
    /// original job without cards. True certifies ownership for cleanup.
    fn finish_review(&self, finish: ReviewFinish) -> Write<'_, bool>;
    /// Keyset pagination, exclusive of after. Include only unclaimed
    /// cleanup and outstanding work, never retained uncertain receipts.
    fn pending_reviews(
        &self,
        after: Option<HostSessionId>,
        limit: usize,
    ) -> Write<'_, Vec<ReviewPending>>;
    /// Idempotent for the same claim, including after a lost reply.
    fn review_cleaned(&self, claim: ReviewClaim) -> Write<'_, ()>;
}

/// What a reviewer run leaves with Claude Code: its session, its cwd under
/// the canonical data folder (as Claude Code's slug sees it, even once the
/// checkout is gone), and its own `CLAUDE_CODE_TMPDIR`.
pub(crate) fn leftovers(
    data: &std::path::Path,
    claim: &ReviewClaim,
) -> crate::claude::leftovers::Run {
    let data = data.canonicalize().unwrap_or_else(|_| data.to_owned());
    crate::claude::leftovers::Run {
        session: claim.claude.clone(),
        cwd: crate::git::review::tree(&data, &claim.binding.session),
        tmp: data.join("claude-tmp").join(claim.claude.as_str()),
    }
}

impl ReviewCandidate {
    /// Build inside claim_review. Keep the private checkout out of the
    /// session record. The marker can never be used as a launch directory.
    pub fn record(&self, workstream: Option<WorkstreamId>) -> SessionRecord {
        use super::{Ends, SessionSetup, Turn, TurnKind};
        use armageddon_proto::local_api::agents::{Held, SessionState};
        SessionRecord {
            id: self.session.clone(),
            claude: self.claude.clone(),
            setup: SessionSetup {
                role: crate::Role::Reviewer,
                cwd: "review".into(),
                model: None,
                prompt: None,
                budget_usd: None,
                workstream,
                first: Turn::of("", TurnKind::Review),
                ends: Ends::Done,
                // Existing column encoding only. No MCP run is registered.
                proposes: crate::mcp::Proposes::Any,
                thread: None,
                nonce: None,
            },
            model: self.settings.model.as_str().to_owned(),
            state: SessionState::Queued {
                why: Held::AtOnce,
                since: self.at,
            },
            started_at: self.at,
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
