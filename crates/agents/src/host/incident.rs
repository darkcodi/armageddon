//! Private writer boundary for one automatic investigation. Nothing here
//! opens a model session, grants tools or sends a proposal.
mod worker;
pub(super) use worker::{Workers, interrupt};

use super::{Ends, HostSessionId, SessionRecord, SessionSetup, StoreError, Turn, TurnKind};
use crate::{
    Role, SessionId,
    mcp::RunRef,
    playbook::incident::{
        Channel, CheckedSearch, ConfiguredRoute, Destination, Incident, Observation, SavedSearch,
        SavedSeries, SeriesSpec, State, Unit,
        search::{Authorized, Decision, Investigation, Plan, Prepared},
    },
    runtime::BoxFuture,
};
use armageddon_proto::{
    BridgeId, Ref, RequestId, ScanStatus, Timestamp, Window,
    local_api::{
        WorkstreamId,
        agents::{
            Held, SessionState,
            asks::{AskRow, AskWhat, Call},
            settings::{AgentSettings, RoleSettings},
        },
        ids::AskId,
    },
};
use std::num::NonZeroU64;

#[derive(Clone, PartialEq, Eq)]
pub struct IncidentKey {
    pub bridge: BridgeId,
    pub subject: Ref,
    pub generation: u64,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Candidate {
    pub session: HostSessionId,
    /// Ledger correlation only. No process is started.
    pub claude: SessionId,
    pub role: RoleSettings,
    pub at: Timestamp,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Claim {
    pub key: IncidentKey,
    pub candidate: Candidate,
    pub workstream: WorkstreamId,
    pub source: SavedSearch,
    pub alert: Observation,
    pub settings_revision: u32,
    pub mapping_revision: Option<NonZeroU64>,
}

pub enum Claimed {
    Existing(HostSessionId),
    New(Box<Claim>),
}

pub struct Search {
    pub revision: NonZeroU64,
    pub source: SavedSearch,
    pub query: String,
    pub metric: String,
    pub unit: Unit,
    pub channel: Option<Channel>,
    pub request: RequestId,
    pub deadline: Timestamp,
}

/// Rebuild from the active watched source in each writer transaction.
/// Never use a missing or unreadable settings row to mean no search.
pub struct Snapshot {
    pub session: HostSessionId,
    pub workstream: WorkstreamId,
    pub current: Incident,
    pub settings: AgentSettings,
    pub search: Option<Search>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Run {
    pub claim: Claim,
    pub id: RunRef,
}

pub struct Begin {
    pub run: Run,
    pub record: SessionRecord,
}

pub struct Reservation {
    run: Run,
    ask: Option<AskId>,
    window: Window,
    prepared: Prepared,
}

pub enum Consent<'a> {
    Preallowed,
    You { key: &'a str, row: &'a AskRow },
    Rule,
}

/// Only Reservation::authorize can construct one. Persist the immutable
/// call, registration, key, window, run and time before returning it.
pub struct Dispatch {
    run: Run,
    ask: Option<AskId>,
    window: Window,
    key: String,
    authorized: Authorized,
}

pub enum Outcome {
    Observed,
    Denied,
    Expired,
    Searched(Box<Dispatch>),
    Failed,
    Stopped,
    Interrupted,
}

pub struct Finish {
    pub claim: Claim,
    pub run: Option<RunRef>,
    pub record: SessionRecord,
    pub outcome: Outcome,
}

pub struct Pending {
    pub claim: Claim,
    pub run: Option<RunRef>,
    pub record: SessionRecord,
    /// The sole waiting ask from this session's run, read independently
    /// of the host record. Refuse duplicate waits or an unrelated run.
    pub waiting: Option<Box<AskRow>>,
}

pub type Write<'a, T> = BoxFuture<'a, Result<T, StoreError>>;

/// What a begun run can be after a restart, as the writer found it.
pub enum Recovery {
    /// Nothing can resume it: it ends interrupted.
    Interrupted,
    /// The person's settings, route or saved search, or the deadline, no longer allow it.
    Failed,
    /// Its permission is unanswered past the deadline, or already expired.
    Expired(Box<AskRow>),
    /// The person declined before the restart.
    Denied,
    Resume(Box<Resumed>),
}

/// A begun run's frozen plan, with a snapshot rebuilt from current rows.
pub struct Resumed {
    pub snapshot: Snapshot,
    /// The run's original time, which its permission keeps as asked_at.
    pub at: Timestamp,
    /// The window and permission key frozen at begin, when it searches.
    pub plan: Option<(Window, String)>,
    /// Its permission, in the state the store holds.
    pub ask: Option<Box<AskRow>>,
    /// Its one read was reserved before the restart.
    pub reserved: bool,
}

/// Transactions compare the whole binding and the exact phase. Errors may
/// mean a reply was lost after commit. Never release a claim for retry.
pub trait IncidentStore: Send + Sync {
    /// Create claim.record() atomically with the generation's unique owner.
    fn claim(&self, key: IncidentKey, candidate: Candidate) -> Write<'_, Claimed>;
    /// Verify current settings, evidence, workstream and open zero ledger
    /// reservation, then create the single open run and working record.
    fn begin(&self, begin: Begin) -> Write<'_, Option<Snapshot>>;
    /// Call authorize with fresh rows. You requires answered_by = you,
    /// never a by-rule AllowOnce. Persist one request without dispatching.
    fn reserve(&self, reservation: Reservation) -> Write<'_, Option<Dispatch>>;
    /// Deliver only that reservation. Check Dispatch::current and the open
    /// reservation on every same-id transport attempt. True means the first
    /// resolution and exact hits are frozen.
    fn resolve<'a>(&'a self, dispatch: &'a Dispatch) -> Write<'a, bool>;
    /// Atomically close only the original session/run, withdrawing any open
    /// permission and appending the ended ask once at its original asked_at.
    /// For success require the exact confirmed zero settlement. For Searched
    /// call Dispatch::settle with fresh inputs and that frozen receipt in the
    /// writer, publishing only its report and eligible local draft. On stale
    /// or inconsistent evidence close as failed without publication.
    fn finish(&self, finish: Finish) -> Write<'_, ()>;
    /// Outstanding only, ascending exclusive session key, before generic recovery.
    fn pending(&self, after: Option<HostSessionId>, limit: usize) -> Write<'_, Vec<Pending>>;
    /// After a restart, for a begun run: take it over for this writer and rebuild its
    /// snapshot from the frozen plan with the current settings, route and source. A store
    /// that can't lets every run end interrupted.
    fn recover(&self, claim: Claim, run: RunRef) -> Write<'_, Recovery> {
        let _ = (claim, run);
        Box::pin(async { Ok(Recovery::Interrupted) })
    }
    /// After a restart: the dispatch of the read reserved before it, rebuilt with
    /// Reservation::recover from the persisted grant and compared with it whole. Never
    /// reserve or send here.
    fn redeliver(&self, reservation: Reservation) -> Write<'_, Option<Dispatch>> {
        let _ = reservation;
        Box::pin(async { Ok(None) })
    }
    /// After a restart: waits until the run's source is published again, which its
    /// bridge's next hello does, or until `until`. True once it is.
    fn published(&self, claim: Claim, until: Timestamp) -> Write<'_, bool> {
        let _ = (claim, until);
        Box::pin(async { Ok(true) })
    }
}

fn setup(workstream: WorkstreamId) -> SessionSetup {
    SessionSetup {
        role: Role::Investigator,
        cwd: "incident".into(),
        model: None,
        prompt: None,
        budget_usd: None,
        workstream: Some(workstream),
        first: Turn::of("", TurnKind::Incident),
        ends: Ends::Done,
        // Legacy storage encoding only. No MCP run is registered.
        proposes: crate::mcp::Proposes::Any,
        thread: None,
        nonce: None,
    }
}

/// Even a bound record cannot carry a generic turn, process or tool.
pub(super) fn valid_record(r: &SessionRecord) -> bool {
    let Some(workstream) = &r.setup.workstream else {
        return false;
    };
    let valid_state = match (&r.state, r.running_since) {
        (
            SessionState::Queued { .. }
            | SessionState::Done { .. }
            | SessionState::Stopped
            | SessionState::Failed { retry: false, .. },
            None,
        )
        | (SessionState::Working { doing: None }, Some(_)) => true,
        (SessionState::NeedsYou { ask }, Some(_)) => {
            let AskWhat::Permission(p) = &ask.what else {
                return false;
            };
            p.always_allow.is_none()
                && !p.tool.is_cut()
                && p.tool.text == crate::McpTool::BridgeRequest.rule()
                && matches!(&p.call, Call::Bridge { kind, .. }
                    if kind.standard() == Some(armageddon_proto::StandardRequestKind::Search))
        }
        _ => false,
    };
    valid_state
        && r.setup == setup(workstream.clone())
        && r.ended_at.is_some() == r.state.ended()
        && r.cost_micros.unwrap_or(0) == 0
        && !r.claude_started
        && !r.cut_mid_turn
        && !r.resumed_after_restart
        && r.queued_turn.is_none()
        && r.bridge_waits.is_empty()
        && r.question.is_none()
        && r.open_tools.is_empty()
        && r.given_through.is_none()
}

impl Claim {
    pub fn record(&self) -> SessionRecord {
        let c = &self.candidate;
        SessionRecord {
            id: c.session.clone(),
            claude: c.claude.clone(),
            setup: setup(self.workstream.clone()),
            model: c.role.model.as_str().into(),
            state: SessionState::Queued {
                why: Held::AtOnce,
                since: c.at,
            },
            started_at: c.at,
            ended_at: None,
            ran_ms: 0,
            running_since: None,
            cost_micros: None,
            claude_started: false,
            cut_mid_turn: false,
            resumed_after_restart: false,
            queued_turn: None,
            bridge_waits: vec![],
            question: None,
            open_tools: vec![],
            given_through: None,
            pressed_through: None,
            pending_guides: Vec::new(),
        }
    }

    fn valid(&self) -> bool {
        self.source.bridge == self.key.bridge
            && self.source.subject == self.key.subject
            && self.key.subject.system() == "splunk"
            && self.key.subject.ref_type() == "search"
            && self.alert.event.system() == "splunk"
            && self.alert.revision > 0
            && self.alert.at <= self.candidate.at
            && self.alert.revised_at <= self.candidate.at
            && (1..=armageddon_proto::local_api::agents::settings::MAX_ROLE_AT_ONCE)
                .contains(&self.candidate.role.at_once)
            && self.candidate.role.role == armageddon_proto::local_api::AgentRole::Investigator
    }

    /// The writer must also compare the generation and active workstream.
    pub fn matches(&self, snapshot: &Snapshot) -> bool {
        let i = &snapshot.current;
        let s = &snapshot.settings;
        self.valid()
            && snapshot.session == self.candidate.session
            && snapshot.workstream == self.workstream
            && i.state() == &State::Observed
            && i.alert() == &self.alert
            && i.as_of() >= self.candidate.at
            && i.bridge() == &self.source.bridge
            && i.registration() == &self.source.registration
            && i.scope() == &self.source.scope
            && i.subject() == &self.source.subject
            && s.revision == self.settings_revision
            && s.total.at_once > 0
            && s.roles
                .iter()
                .filter(|r| r.role == self.candidate.role.role)
                .eq([&self.candidate.role])
            && self.mapping_revision == snapshot.search.as_ref().map(|p| p.revision)
            && snapshot
                .search
                .as_ref()
                .is_none_or(|p| p.source == self.source)
    }
}

// Keep only the contiguous complete/partial scan intervals around the
// triggering observation. A gap or failed scan cannot extend this range.
fn covered(i: &Incident) -> Option<Window> {
    let mut start = None;
    let mut end = None;
    for span in i.scans() {
        if matches!(
            span.status,
            Some(ScanStatus::Complete | ScanStatus::Partial)
        ) {
            start.get_or_insert(span.window.from());
            end = Some(span.window.to());
        } else if span.window.to() <= i.alert().at {
            start = None;
            end = None;
        } else {
            break;
        }
    }
    Window::new(start?, end?)
        .ok()
        .filter(|w| w.contains(i.alert().at))
}

fn window(i: &Incident) -> Option<Window> {
    let w = covered(i)?;
    const MINUTE: i128 = 60_000_000_000;
    let end = w.to().as_jiff().as_nanosecond();
    let lower = w.from().as_jiff().as_nanosecond().max(end - 30 * MINUTE);
    // Round inward to a UTC minute so a fractional poll time never moves
    // the sampling grid outside the watched range.
    let from = lower + (-lower).rem_euclid(MINUTE);
    if end - from < MINUTE {
        return None;
    }
    let at = jiff::Timestamp::from_nanosecond(from).ok()?;
    Window::new(at.into(), w.to())
        .ok()
        .filter(|w| w.contains(i.alert().at))
}

impl Snapshot {
    fn plan<'a>(&'a self, run: &Run, window: Window) -> Option<Plan<'a>> {
        let c = &run.claim;
        let p = self.search.as_ref()?;
        let w = covered(&self.current)?;
        if !c.matches(self) || window.from() < w.from() || window.to() > w.to() {
            return None;
        }
        let unit = match p.unit {
            Unit::Milliseconds => "ms",
            Unit::Percent => "%",
        };
        Some(Plan {
            workstream: &self.workstream,
            settings: &self.settings,
            deadline: p.deadline,
            series: SavedSeries {
                source: &p.source,
                revision: p.revision,
                unit: p.unit,
                spec: SeriesSpec {
                    trigger: &self.current,
                    session: &self.session,
                    request: &p.request,
                    query: &p.query,
                    limit: 50,
                    window,
                    metric: &p.metric,
                    unit,
                    span_seconds: 60,
                },
            },
            route: p.channel.as_ref().map(|channel| ConfiguredRoute {
                source: &p.source,
                revision: p.revision,
                channel,
            }),
        })
    }
}

impl Reservation {
    pub fn run(&self) -> &Run {
        &self.run
    }
    pub fn ask(&self) -> Option<&AskId> {
        self.ask.as_ref()
    }
    pub fn key(&self) -> &str {
        self.prepared.key()
    }

    /// Consume once inside the writer. Read provenance alongside the ask.
    pub fn authorize(self, snapshot: &Snapshot, consent: Consent<'_>) -> Option<Dispatch> {
        let plan = snapshot.plan(&self.run, self.window)?;
        let decision = match consent {
            Consent::Preallowed => None,
            Consent::You { key, row } => Some(Decision { key, row }),
            Consent::Rule => return None,
        };
        let key = self.key().to_owned();
        let authorized = self.prepared.authorize(plan, decision).ok()?;
        Some(Dispatch {
            run: self.run,
            ask: self.ask,
            window: self.window,
            key,
            authorized,
        })
    }
}

impl Reservation {
    /// Consume once inside the writer, after a restart, with the persisted grant: the
    /// authorization the reservation made at `started_at`, rebuilt. The writer must
    /// compare the result with that grant before returning it.
    pub fn recover(
        self,
        snapshot: &Snapshot,
        consent: Consent<'_>,
        started_at: Timestamp,
    ) -> Option<Dispatch> {
        let plan = snapshot.plan(&self.run, self.window)?;
        let decision = match consent {
            Consent::Preallowed => None,
            Consent::You { key, row } => Some(Decision { key, row }),
            Consent::Rule => return None,
        };
        let key = self.key().to_owned();
        let authorized = self.prepared.reauthorize(plan, decision, started_at).ok()?;
        Some(Dispatch {
            run: self.run,
            ask: self.ask,
            window: self.window,
            key,
            authorized,
        })
    }
}

impl Dispatch {
    pub fn ask(&self) -> Option<&AskId> {
        self.ask.as_ref()
    }
    pub fn run(&self) -> &Run {
        &self.run
    }
    pub fn window(&self) -> Window {
        self.window
    }
    pub fn key(&self) -> &str {
        &self.key
    }
    pub fn authorized(&self) -> &Authorized {
        &self.authorized
    }

    /// Rebuild the saved facts without issuing a new authorization. The
    /// writer must also verify ownership, live phase and the persisted grant.
    pub fn current(&self, snapshot: &Snapshot) -> bool {
        snapshot.current.as_of() >= self.authorized.started_at()
            && snapshot
                .plan(&self.run, self.window)
                .and_then(|plan| plan.prepare(self.ask.clone()).ok())
                .is_some_and(|p| p.key() == self.key)
    }

    /// Consume only in the publication transaction. Report borrows the
    /// fresh incident, never the transient search parameters.
    pub fn settle<'a>(
        self,
        snapshot: &'a Snapshot,
        read: CheckedSearch<'_>,
        destination: Option<Destination<'_>>,
    ) -> Option<Investigation<'a>> {
        let plan = snapshot.plan(&self.run, self.window)?;
        self.authorized.settle(plan, read, destination).ok()
    }
}
