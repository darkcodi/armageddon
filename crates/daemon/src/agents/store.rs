//! The agent host's stores over core's: [`CoreStore`] is the host's [`HostStore`] and the
//! intake's [`IntakeStore`]. Each call is one job on the store's thread, so a write is one of
//! core's transactions; once queued, it runs to its end whether or not its caller still waits.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use armageddon_agents::EffectiveTools;
use armageddon_agents::categorizer::{ActiveWorkstream, PendingProposal};
use armageddon_agents::claude::user_mcp::discover_user_mcps;
use armageddon_agents::host::store::Current;
use armageddon_agents::host::{
    AskChanges, AskSaved, CategorizeWrite, EventWorkstream, FastLinkRule as HostFastLinkRule,
    FastLinkRuleKind as HostFastLinkRuleKind, FastLinkRuleTargetInput as HostFastLinkTargetInput,
    FastLinkTarget as HostFastLinkTarget, FastLinkWrite, HostSessionId, HostStore, IntakeStore,
    Interrupted, LiveSessionConfig, MAX_EVENTS_AFTER, NewAsk, RunOutcome, SessionRecord,
    StoreError, StoredEvent, UpsertFastLinkRule as HostUpsertFastLinkRule, WaitingQuestion,
};
use armageddon_agents::mcp::RunRef;
use armageddon_agents::model::AgentKind;
use armageddon_agents::runtime::BoxFuture;
use armageddon_agents::sandbox::{canonical_existing, default_deny_read_with_socket};
use armageddon_core::store::{
    AgentsError, AskChanges as CoreChanges, AskSaved as CoreSaved, CategorizationBatch,
    CategorizeAction as CoreCatAction, CategorizeItem, FastLinkBatch,
    FastLinkRuleKind as CoreFastLinkRuleKind, FastLinkRuleRecord as CoreFastLinkRuleRecord,
    FastLinkRuleTargetInput as CoreFastLinkTargetInput, FastLinkTarget as CoreFastLinkTarget,
    NewAsk as CoreAsk, NewWorkstreamProposal, OpenWorkContext, RunOutcome as CoreOutcome,
    SessionRecord as CoreRecord, Store, StoreError as CoreError,
    UpsertFastLinkRule as CoreUpsertFastLinkRule,
};
use armageddon_proto::ids::{BridgeId, EventId, Ref};
use armageddon_proto::local_api::agents::SessionState;
use armageddon_proto::local_api::agents::asks::{Answer, AskRow, AskState};
use armageddon_proto::local_api::agents::transcript::{Entry, EntryWhat};
use armageddon_proto::local_api::ids::{AskId, WorkstreamId, WorkstreamProposalId};
use armageddon_proto::local_api::workstreams::{
    GetWorkstream, ListWorkstreams, Priority, WorkstreamState,
};
use armageddon_proto::time::Timestamp;

use super::errors;
use super::record::{from_core, to_core};
use crate::changes::{Changes, LeadWake};
use crate::store::StoreHandle;

/// Runtime paths used by [`CoreStore::live_session_config`] to build dynamic sandboxes.
#[derive(Clone, Debug, Default)]
pub struct SandboxPaths {
    pub home: Option<PathBuf>,
    pub data_dir: Option<PathBuf>,
    pub runtime_dir: Option<PathBuf>,
    pub api_socket: Option<PathBuf>,
    /// Resolved path to the user's Claude Code config (`~/.claude.json`).
    pub claude_json: Option<PathBuf>,
}

impl SandboxPaths {
    /// Returns the resolved user `.claude.json` path (explicit override first, else
    /// `$CLAUDE_CONFIG_DIR/.claude.json`, else `self.home/.claude.json`).
    pub fn claude_json_path(&self) -> Option<PathBuf> {
        if self.claude_json.is_some() {
            return self.claude_json.clone();
        }
        armageddon_agents::claude::user_mcp::user_claude_json_from_paths(None, self.home.as_deref())
    }
}

/// Core's store, for the host and its Categorizer intake.
#[derive(Clone)]
pub struct CoreStore {
    store: StoreHandle,
    changes: Arc<Changes>,
    sandbox: SandboxPaths,
}

enum Refused {
    Core(AgentsError),
    Host(StoreError),
}

impl From<AgentsError> for Refused {
    fn from(e: AgentsError) -> Self {
        Self::Core(e)
    }
}

impl From<CoreError> for Refused {
    fn from(e: CoreError) -> Self {
        Self::Core(AgentsError::Store(e))
    }
}

impl CoreStore {
    pub fn new(store: StoreHandle) -> Self {
        Self::with_changes(store, Arc::default())
    }

    pub fn with_changes(store: StoreHandle, changes: Arc<Changes>) -> Self {
        Self {
            store,
            changes,
            sandbox: SandboxPaths::default(),
        }
    }

    pub fn with_sandbox(mut self, sandbox: SandboxPaths) -> Self {
        self.sandbox = sandbox;
        self
    }

    async fn read<T, F>(&self, f: F) -> Result<T, StoreError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Store) -> Result<T, CoreError> + Send + 'static,
    {
        self.store.call(f).await.map_err(errors::call)
    }

    async fn write<T, F>(&self, f: F) -> Result<T, StoreError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Store, &Changes) -> Result<T, Refused> + Send + 'static,
    {
        let changes = self.changes.clone();
        match self.store.call(move |s| Ok(f(s, &changes))).await {
            Ok(Ok(t)) => Ok(t),
            Ok(Err(Refused::Core(e))) => Err(errors::agents(e)),
            Ok(Err(Refused::Host(e))) => Err(e),
            Err(e) => Err(errors::call(e)),
        }
    }
}

fn conflict(why: String) -> Refused {
    Refused::Host(StoreError::Conflict(why))
}

struct Next {
    core: CoreRecord,
    question: Option<WaitingQuestion>,
    needs_you: bool,
}

impl Next {
    fn of(r: &SessionRecord) -> Result<Self, StoreError> {
        Ok(Self {
            core: to_core(r)?,
            question: r.question.clone(),
            needs_you: matches!(r.state, SessionState::NeedsYou { .. }),
        })
    }

    fn of_some(r: Option<SessionRecord>) -> Result<Option<Self>, StoreError> {
        r.as_ref().map(Self::of).transpose()
    }

    fn check(
        &self,
        s: &Store,
        asked: Option<&CoreAsk>,
        ending: Option<&AskId>,
    ) -> Result<(), Refused> {
        let Some(q) = &self.question else {
            return Ok(());
        };
        let waits = if let Some(a) = asked.filter(|a| a.id == q.id) {
            a.session == self.core.id && !a.by_rule && q.matches(&a.key, &a.what, a.asked_at)
        } else {
            s.ask_row_with_key(&q.id)?.is_some_and(|(row, key)| {
                row.session == self.core.id
                    && row.state == AskState::Waiting
                    && q.matches(&key, &row.what, row.asked_at)
            })
        };
        if !self.needs_you || ending == Some(&q.id) || !waits {
            return Err(conflict(
                "the record's question must match a waiting question of a session that needs you"
                    .into(),
            ));
        }
        Ok(())
    }
}

fn not_its_question(s: &Store, ask: &AskId) -> Result<(), Refused> {
    let Some(row) = s.ask_row(ask)? else {
        return Ok(());
    };
    let Some(stored) = s.agent_session_record(&row.session)? else {
        return Ok(());
    };
    let named = from_core(stored)
        .map_err(Refused::Host)?
        .question
        .is_some_and(|q| &q.id == ask);
    if named && row.state == AskState::Waiting {
        return Err(conflict(format!(
            "the record's question {ask} would end: move the session in the same call"
        )));
    }
    Ok(())
}

fn changes(c: CoreChanges) -> AskChanges {
    AskChanges {
        asked: c.asked,
        removed: c.removed,
    }
}

fn saved(s: CoreSaved) -> AskSaved {
    AskSaved {
        ask: s.ask,
        changes: changes(s.changes),
    }
}

fn outcome(o: RunOutcome) -> CoreOutcome {
    match o {
        RunOutcome::Rested => CoreOutcome::Rested,
        RunOutcome::Failed => CoreOutcome::Failed,
        RunOutcome::Stopped => CoreOutcome::Stopped,
        RunOutcome::Parked => CoreOutcome::Parked,
        RunOutcome::Interrupted => CoreOutcome::Interrupted,
    }
}

fn new_ask(a: NewAsk) -> CoreAsk {
    CoreAsk {
        id: a.id,
        session: a.session,
        key: a.key,
        what: a.what,
        rule: a.rule,
        asked_at: a.asked_at,
        by_rule: a.by_rule,
    }
}

fn now() -> jiff::Timestamp {
    jiff::Timestamp::now()
}

fn usd(micros: u64) -> f64 {
    armageddon_agents::governor::day::usd(micros)
}

impl HostStore for CoreStore {
    fn new_id(&self) -> Result<HostSessionId, StoreError> {
        armageddon_core::ids::session_id(now()).map_err(|e| StoreError::Failed(e.to_string()))
    }

    fn session(
        &self,
        id: HostSessionId,
    ) -> BoxFuture<'_, Result<Option<SessionRecord>, StoreError>> {
        Box::pin(self.write(move |s, _| {
            let Some(stored) = s.agent_session_record(&id)? else {
                return Ok(None);
            };
            Ok(Some(from_core(stored).map_err(Refused::Host)?))
        }))
    }

    fn save(
        &self,
        record: SessionRecord,
        at: Timestamp,
    ) -> BoxFuture<'_, Result<AskChanges, StoreError>> {
        Box::pin(async move {
            let next = Next::of(&record)?;
            let saved = self
                .write(move |s, c| {
                    next.check(s, None, None)?;
                    Ok(s.save_session(&next.core, at).inspect(|r| {
                        c.session(&r.asks);
                        c.pins(r.pins.iter().cloned());
                    })?)
                })
                .await?;
            Ok(changes(saved.asks))
        })
    }

    fn append(
        &self,
        id: HostSessionId,
        at: Timestamp,
        what: EntryWhat,
    ) -> BoxFuture<'_, Result<u64, StoreError>> {
        Box::pin(async move {
            self.write(move |s, c| {
                let n = s.append_entry(&id, at, &what)?;
                c.entry(&id, Entry { n, at, what });
                Ok(n)
            })
            .await
        })
    }

    fn update(
        &self,
        id: HostSessionId,
        n: u64,
        what: EntryWhat,
    ) -> BoxFuture<'_, Result<(), StoreError>> {
        Box::pin(async move {
            self.write(move |s, c| {
                c.entry(&id, s.replace_entry(&id, n, &what)?);
                Ok(())
            })
            .await
        })
    }

    fn open_sessions(&self) -> BoxFuture<'_, Result<Vec<SessionRecord>, StoreError>> {
        Box::pin(async move {
            self.read(|s| s.open_agent_sessions())
                .await?
                .into_iter()
                .map(from_core)
                .collect()
        })
    }

    fn live_session_config(
        &self,
        id: HostSessionId,
    ) -> BoxFuture<'_, Result<Option<LiveSessionConfig>, StoreError>> {
        let sandbox = self.sandbox.clone();
        Box::pin(async move {
            self.read(move |s| {
                let Some(stored) = s.agent_session_record(&id)? else {
                    return Ok(None);
                };
                let rec = stored.record;
                let tool_policy = s
                    .effective_tool_policy(rec.workstream.as_ref())
                    .unwrap_or_default();
                let active_mcps = {
                    let enabled = tool_policy.enabled_mcps();
                    if enabled.is_empty() {
                        Vec::new()
                    } else {
                        let (_, discovered) =
                            discover_user_mcps(sandbox.claude_json_path().as_deref());
                        enabled
                            .into_iter()
                            .filter(|name| discovered.iter().any(|d| d.name == *name))
                            .collect()
                    }
                };
                let effective =
                    EffectiveTools::resolve(rec.kind, rec.capability, &tool_policy, &active_mcps);
                let write_dirs = match (effective.needs_write_dirs(), rec.workstream.as_ref()) {
                    (true, Some(ws_id)) => {
                        match s.workstream(&GetWorkstream { id: ws_id.clone() }) {
                            Ok(ws) => {
                                let raw: Vec<PathBuf> =
                                    ws.head.folders.into_iter().map(PathBuf::from).collect();
                                canonical_existing(&raw)
                            }
                            Err(_) => Vec::new(),
                        }
                    }
                    _ => Vec::new(),
                };
                let deny_read = default_deny_read_with_socket(
                    sandbox.home.as_deref(),
                    sandbox.data_dir.as_deref(),
                    sandbox.runtime_dir.as_deref(),
                    sandbox.api_socket.as_deref(),
                );
                let sandbox_dir = sandbox.data_dir.as_ref().map(|d| d.join("run"));
                if let Some(dir) = &sandbox_dir {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
                        let _ = std::fs::DirBuilder::new()
                            .recursive(true)
                            .mode(0o700)
                            .create(dir);
                        let _ =
                            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
                    }
                }
                let (model, budget_usd) = match s.agent_settings() {
                    Ok(settings) => match rec.kind {
                        AgentKind::Lead => (
                            Some(settings.lead.default_model.as_str().to_owned()),
                            settings.lead.per_run_micros.map(usd),
                        ),
                        AgentKind::Subagent => {
                            let model = rec
                                .playbook
                                .as_ref()
                                .and_then(|pb| s.get_playbook(pb).ok())
                                .and_then(|pb| pb.model.map(|m| m.as_str().to_owned()))
                                .unwrap_or_else(|| {
                                    settings.subagent.default_model.as_str().to_owned()
                                });
                            (Some(model), settings.subagent.per_run_micros.map(usd))
                        }
                        AgentKind::Categorizer => {
                            (Some(settings.categorizer.model.as_str().to_owned()), None)
                        }
                    },
                    Err(_) => (None, None),
                };
                Ok(Some(LiveSessionConfig {
                    write_dirs,
                    deny_read,
                    model,
                    budget_usd,
                    sandbox_dir,
                    tool_policy,
                    active_mcps,
                }))
            })
            .await
        })
    }

    fn start_run(
        &self,
        session: HostSessionId,
        run: RunRef,
        at: Timestamp,
    ) -> BoxFuture<'_, Result<u32, StoreError>> {
        Box::pin(async move {
            self.write(move |s, c| {
                Ok(s.start_run(&session, &run.0, at)
                    .inspect(|_| c.session(&CoreChanges::default()))?)
            })
            .await
        })
    }

    fn end_run(
        &self,
        session: HostSessionId,
        o: RunOutcome,
        at: Timestamp,
        next: Option<SessionRecord>,
    ) -> BoxFuture<'_, Result<AskChanges, StoreError>> {
        Box::pin(async move {
            let notify_parent = next.as_ref().and_then(|r| {
                if r.setup.kind == AgentKind::Subagent
                    && let Some(ws) = r.setup.workstream.clone()
                {
                    let (status, summary) = match &r.state {
                        SessionState::Done { summary } => ("done".to_owned(), summary.clone()),
                        SessionState::Failed { why, .. } => {
                            ("failed".to_owned(), Some(format!("{why:?}")))
                        }
                        SessionState::NeedsYou { .. } => ("needs_you".to_owned(), None),
                        SessionState::Stopped => ("stopped".to_owned(), None),
                        _ => return None,
                    };
                    return Some((
                        ws,
                        r.id.clone(),
                        r.setup
                            .label
                            .clone()
                            .unwrap_or_else(|| "Subagent".to_owned()),
                        status,
                        summary,
                    ));
                }
                None
            });
            let next = Next::of_some(next)?;
            let ended = self
                .write(move |s, c| {
                    if let Some(n) = &next {
                        n.check(s, None, None)?;
                    }
                    Ok(
                        s.end_run(&session, outcome(o), at, next.as_ref().map(|n| &n.core))
                            .inspect(|r| {
                                c.session(&r.asks);
                                c.pins(r.pins.iter().cloned());
                                for id in &r.activity {
                                    c.activity(id.clone());
                                }
                                if let Some((ws, sid, label, status, summary)) = notify_parent {
                                    c.lead_wake(LeadWake::SubagentEnded {
                                        workstream: ws,
                                        session: sid,
                                        label,
                                        status,
                                        summary,
                                    });
                                }
                            })?,
                    )
                })
                .await?;
            Ok(changes(ended.asks))
        })
    }

    fn interrupt_runs(&self) -> BoxFuture<'_, Result<Interrupted, StoreError>> {
        Box::pin(async move {
            let i = self
                .write(|s, c| {
                    Ok(s.interrupt_runs().inspect(|r| {
                        c.session(&r.asks);
                        for id in &r.activity {
                            c.activity(id.clone());
                        }
                    })?)
                })
                .await?;
            Ok(Interrupted {
                runs: u32::try_from(i.runs).unwrap_or(u32::MAX),
                asks: changes(i.asks),
            })
        })
    }

    fn new_ask_id(&self) -> Result<AskId, StoreError> {
        armageddon_core::ids::ask_id(now()).map_err(|e| StoreError::Failed(e.to_string()))
    }

    fn ask(
        &self,
        a: NewAsk,
        next: Option<SessionRecord>,
    ) -> BoxFuture<'_, Result<AskSaved, StoreError>> {
        Box::pin(async move {
            if let Some(rule) = &a.rule
                && rule.len() > armageddon_agents::host::MAX_RULE_BYTES
            {
                return Err(StoreError::Failed(format!(
                    "rule: at most {} bytes",
                    armageddon_agents::host::MAX_RULE_BYTES
                )));
            }
            let next = Next::of_some(next)?;
            let a = new_ask(a);
            self.write(move |s, c| {
                if let Some(n) = &next {
                    n.check(s, Some(&a), None)?;
                }
                Ok(s.ask(&a, next.as_ref().map(|n| &n.core)).inspect(|r| {
                    c.session(&r.changes);
                    c.pins(r.pins.iter().cloned());
                })?)
            })
            .await
            .map(saved)
        })
    }

    fn answer_ask(
        &self,
        id: AskId,
        answer: Answer,
        at: Timestamp,
        next: SessionRecord,
    ) -> BoxFuture<'_, Result<AskSaved, StoreError>> {
        Box::pin(async move {
            let next = Next::of(&next)?;
            self.write(move |s, c| {
                next.check(s, None, Some(&id))?;
                Ok(s.answer_ask(&id, &answer, at, &next.core).inspect(|r| {
                    c.session(&r.changes);
                    c.pins(r.pins.iter().cloned());
                })?)
            })
            .await
            .map(saved)
        })
    }

    fn withdraw_ask(
        &self,
        id: AskId,
        at: Timestamp,
        next: Option<SessionRecord>,
    ) -> BoxFuture<'_, Result<AskSaved, StoreError>> {
        Box::pin(async move {
            let next = Next::of_some(next)?;
            self.write(move |s, c| {
                match &next {
                    Some(n) => n.check(s, None, Some(&id))?,
                    None => not_its_question(s, &id)?,
                }
                Ok(s.withdraw_ask(&id, at, next.as_ref().map(|n| &n.core))
                    .inspect(|r| {
                        c.session(&r.changes);
                        c.pins(r.pins.iter().cloned());
                    })?)
            })
            .await
            .map(saved)
        })
    }

    fn expire_ask(
        &self,
        id: AskId,
        at: Timestamp,
        next: Option<SessionRecord>,
    ) -> BoxFuture<'_, Result<AskSaved, StoreError>> {
        Box::pin(async move {
            let next = Next::of_some(next)?;
            self.write(move |s, c| {
                match &next {
                    Some(n) => n.check(s, None, Some(&id))?,
                    None => not_its_question(s, &id)?,
                }
                Ok(s.expire_ask(&id, at, next.as_ref().map(|n| &n.core))
                    .inspect(|r| {
                        c.session(&r.changes);
                        c.pins(r.pins.iter().cloned());
                    })?)
            })
            .await
            .map(saved)
        })
    }

    fn ask_row(&self, id: AskId) -> BoxFuture<'_, Result<Option<AskRow>, StoreError>> {
        Box::pin(async move { self.read(move |s| s.ask_row(&id)).await })
    }

    fn agent_rules(
        &self,
        workstream: WorkstreamId,
        kind: AgentKind,
    ) -> BoxFuture<'_, Result<Vec<String>, StoreError>> {
        Box::pin(async move { self.read(move |s| s.agent_rules(&workstream, kind)).await })
    }
}

fn to_core_rule_kind(kind: HostFastLinkRuleKind) -> CoreFastLinkRuleKind {
    match kind {
        HostFastLinkRuleKind::Subject => CoreFastLinkRuleKind::Subject,
        HostFastLinkRuleKind::Template => CoreFastLinkRuleKind::Template,
    }
}

fn from_core_rule_kind(kind: CoreFastLinkRuleKind) -> HostFastLinkRuleKind {
    match kind {
        CoreFastLinkRuleKind::Subject => HostFastLinkRuleKind::Subject,
        CoreFastLinkRuleKind::Template => HostFastLinkRuleKind::Template,
    }
}

fn from_core_rule_target(target: CoreFastLinkTarget) -> HostFastLinkTarget {
    match target {
        CoreFastLinkTarget::Workstreams(ids) => HostFastLinkTarget::Workstreams(ids),
        CoreFastLinkTarget::Proposal(pid) => HostFastLinkTarget::Proposal(pid),
        CoreFastLinkTarget::Discard => HostFastLinkTarget::Discard,
    }
}

fn to_core_rule_target(target: HostFastLinkTargetInput) -> CoreFastLinkTargetInput {
    match target {
        HostFastLinkTargetInput::Workstreams(ids) => CoreFastLinkTargetInput::Workstreams(ids),
        HostFastLinkTargetInput::Proposal(pid) => CoreFastLinkTargetInput::Proposal(pid),
        HostFastLinkTargetInput::NewProposal { temp_key } => {
            CoreFastLinkTargetInput::NewProposal { temp_key }
        }
        HostFastLinkTargetInput::Discard => CoreFastLinkTargetInput::Discard,
    }
}

fn to_core_upsert_rule(rule: HostUpsertFastLinkRule) -> CoreUpsertFastLinkRule {
    CoreUpsertFastLinkRule {
        rule_key: rule.rule_key,
        rule_kind: to_core_rule_kind(rule.rule_kind),
        bridge: rule.bridge,
        event_kind: rule.event_kind,
        subject: rule.subject,
        meta_key: rule.meta_key,
        token_len: rule.token_len,
        template: rule.template,
        target: to_core_rule_target(rule.target),
        hits_delta: rule.hits_delta,
    }
}

fn from_core_rule(rule: CoreFastLinkRuleRecord) -> HostFastLinkRule {
    HostFastLinkRule {
        rule_key: rule.rule_key,
        rule_kind: from_core_rule_kind(rule.rule_kind),
        bridge: rule.bridge,
        event_kind: rule.event_kind,
        subject: rule.subject,
        meta_key: rule.meta_key,
        token_len: rule.token_len,
        template: rule.template,
        target: from_core_rule_target(rule.target),
    }
}

fn build_batch(write: CategorizeWrite) -> CategorizationBatch {
    let mut new_props: BTreeMap<String, NewWorkstreamProposal> = BTreeMap::new();
    let mut items: Vec<CategorizeItem> = Vec::with_capacity(write.decisions.len());
    for d in write.decisions {
        let action = match d.action {
            armageddon_agents::categorizer::CategorizeAction::Link => {
                let workstream_ids: Vec<WorkstreamId> = d
                    .workstream_ids
                    .into_iter()
                    .filter_map(|id| id.parse::<WorkstreamId>().ok())
                    .collect();
                CoreCatAction::Link { workstream_ids }
            }
            armageddon_agents::categorizer::CategorizeAction::ProposeWorkstream => {
                let key = d.proposal_key.unwrap_or_else(|| "new_1".to_owned());
                if let Ok(pid) = key.parse::<WorkstreamProposalId>() {
                    CoreCatAction::AttachProposal { proposal_id: pid }
                } else {
                    new_props
                        .entry(key.clone())
                        .and_modify(|np| {
                            if np.title.is_empty()
                                && let Some(t) = &d.proposal_title
                            {
                                np.title = t.clone();
                            }
                            if np.goal.is_none() && d.proposal_goal.is_some() {
                                np.goal = d.proposal_goal.clone();
                            }
                            if np.folders.is_empty() && !d.proposal_folders.is_empty() {
                                np.folders = d.proposal_folders.clone();
                            }
                        })
                        .or_insert_with(|| NewWorkstreamProposal {
                            temp_key: key.clone(),
                            title: d.proposal_title.unwrap_or_else(|| "Untitled".to_owned()),
                            goal: d.proposal_goal,
                            priority: d.proposal_priority.unwrap_or(Priority::Normal),
                            folders: d.proposal_folders,
                            why: d.why.clone(),
                        });
                    CoreCatAction::ProposeNew { temp_key: key }
                }
            }
            armageddon_agents::categorizer::CategorizeAction::Discard => CoreCatAction::Discard,
        };
        items.push(CategorizeItem {
            bridge: d.key.bridge,
            event_id: d.key.id,
            why: (!d.why.is_empty()).then_some(d.why),
            action,
            fast_link_key: d.fast_link_key,
        });
    }
    CategorizationBatch {
        at: write.at,
        through: write.through,
        new_proposals: new_props.into_values().collect(),
        items,
        fast_link_rules: write
            .fast_link_rules
            .into_iter()
            .map(to_core_upsert_rule)
            .collect(),
    }
}

fn build_fast_link_batch(write: FastLinkWrite) -> Result<FastLinkBatch, StoreError> {
    let mut items: Vec<CategorizeItem> = Vec::with_capacity(write.decisions.len());
    for d in write.decisions {
        let action = match d.action {
            armageddon_agents::categorizer::CategorizeAction::Link => {
                let workstream_ids: Vec<WorkstreamId> = d
                    .workstream_ids
                    .into_iter()
                    .filter_map(|id| id.parse::<WorkstreamId>().ok())
                    .collect();
                CoreCatAction::Link { workstream_ids }
            }
            armageddon_agents::categorizer::CategorizeAction::ProposeWorkstream => {
                let Some(key) = d.proposal_key else {
                    return Err(StoreError::Failed(
                        "fast-link proposal decision missing proposal_key".into(),
                    ));
                };
                let pid = key.parse::<WorkstreamProposalId>().map_err(|e| {
                    StoreError::Failed(format!("invalid proposal_id in fast link '{key}': {e}"))
                })?;
                CoreCatAction::AttachProposal { proposal_id: pid }
            }
            armageddon_agents::categorizer::CategorizeAction::Discard => CoreCatAction::Discard,
        };
        items.push(CategorizeItem {
            bridge: d.key.bridge,
            event_id: d.key.id,
            why: (!d.why.is_empty()).then_some(d.why),
            action,
            fast_link_key: d.fast_link_key,
        });
    }
    Ok(FastLinkBatch {
        at: write.at,
        through: write.through,
        items,
        rules: write.rules.into_iter().map(to_core_upsert_rule).collect(),
    })
}

impl IntakeStore for CoreStore {
    fn begin_intake(&self) -> BoxFuture<'_, Result<i64, StoreError>> {
        Box::pin(async move { self.read(|s| s.begin_intake()).await })
    }

    fn events_after(
        &self,
        cursor: i64,
        limit: usize,
    ) -> BoxFuture<'_, Result<Vec<(i64, StoredEvent)>, StoreError>> {
        Box::pin(async move {
            let clamped = u32::try_from(limit.min(MAX_EVENTS_AFTER)).unwrap_or(500);
            let events = self
                .read(move |s| {
                    s.intake_after(cursor, clamped, armageddon_core::store::MAX_INTAKE_BYTES)
                })
                .await?;
            Ok(events
                .into_iter()
                .map(|e| {
                    let workstreams: Vec<WorkstreamId> =
                        e.workstreams.iter().map(|w| w.id.clone()).collect();
                    let workstream = e.workstreams.into_iter().next().map(|w| EventWorkstream {
                        id: w.id,
                        title: w.title,
                    });
                    (
                        e.seq,
                        StoredEvent {
                            bridge: e.event.bridge,
                            event: e.event.event,
                            revision: e.event.revision,
                            workstream,
                            workstreams,
                            answered: e.answered,
                            history: e.history,
                            sent_by_armageddon: e.sent_by_armageddon,
                            already_categorized: e.already_categorized,
                        },
                    )
                })
                .collect())
        })
    }

    fn current(&self, seqs: Vec<i64>) -> BoxFuture<'_, Result<Vec<Current>, StoreError>> {
        Box::pin(async move {
            let Some(&min_seq) = seqs.iter().min() else {
                return Ok(Vec::new());
            };
            let after = min_seq.saturating_sub(1);
            let wanted: std::collections::BTreeSet<i64> = seqs.into_iter().collect();
            let events = self
                .read(move |s| {
                    s.intake_after(
                        after,
                        armageddon_core::store::MAX_INTAKE_BATCH,
                        armageddon_core::store::MAX_INTAKE_BYTES,
                    )
                })
                .await?;
            Ok(events
                .into_iter()
                .filter(|e| wanted.contains(&e.seq))
                .map(|e| Current {
                    seq: e.seq,
                    answered: e.answered,
                    history: e.history,
                    sent_by_armageddon: e.sent_by_armageddon,
                })
                .collect())
        })
    }

    fn active_workstreams(&self) -> BoxFuture<'_, Result<Vec<ActiveWorkstream>, StoreError>> {
        Box::pin(async move {
            self.read(|s| {
                let list = s.workstreams(&ListWorkstreams::default())?;
                let mut out = Vec::with_capacity(list.workstreams.len());
                for head in list.workstreams {
                    if matches!(
                        head.state,
                        WorkstreamState::Done | WorkstreamState::Archived
                    ) {
                        continue;
                    }
                    let (goal, linked_refs) = match s.workstream(&GetWorkstream {
                        id: head.id.clone(),
                    }) {
                        Ok(ws) => (
                            ws.goal,
                            ws.links
                                .into_iter()
                                .map(|l| l.r#ref.as_str().to_owned())
                                .collect(),
                        ),
                        Err(_) => (None, Vec::new()),
                    };
                    out.push(ActiveWorkstream {
                        id: head.id.as_str().to_owned(),
                        title: head.title,
                        goal,
                        priority: head.priority,
                        folders: head.folders,
                        linked_refs,
                    });
                }
                Ok(out)
            })
            .await
        })
    }

    fn pending_proposals(&self) -> BoxFuture<'_, Result<Vec<PendingProposal>, StoreError>> {
        Box::pin(async move {
            self.read(|s| {
                let list = s.list_workstream_proposals()?;
                Ok(list
                    .proposals
                    .into_iter()
                    .map(|p| PendingProposal {
                        id: p.id.as_str().to_owned(),
                        title: p.title,
                        goal: p.goal,
                        priority: p.priority,
                        folders: p.folders,
                        event_snippets: p
                            .events
                            .into_iter()
                            .take(5)
                            .map(|ev| {
                                ev.event
                                    .title
                                    .or_else(|| {
                                        ev.event
                                            .text
                                            .map(|t| t.as_str().chars().take(160).collect())
                                    })
                                    .unwrap_or_else(|| ev.event.subject.as_str().to_owned())
                            })
                            .collect(),
                    })
                    .collect())
            })
            .await
        })
    }

    fn categorizer_notes(&self) -> BoxFuture<'_, Result<String, StoreError>> {
        Box::pin(async move {
            self.write(|s, _| Ok(s.agent_settings()?.categorizer.notes))
                .await
        })
    }

    fn active_fast_link_rules(
        &self,
        at: Timestamp,
    ) -> BoxFuture<'_, Result<Vec<HostFastLinkRule>, StoreError>> {
        Box::pin(async move {
            let rules = self.read(move |s| s.active_fast_link_rules(at)).await?;
            Ok(rules.into_iter().map(from_core_rule).collect())
        })
    }

    fn apply_fast_links(&self, write: FastLinkWrite) -> BoxFuture<'_, Result<(), StoreError>> {
        Box::pin(async move {
            let batch = build_fast_link_batch(write)?;
            self.write(move |s, changes| {
                let res = s.apply_fast_links(&batch)?;
                if res.proposals_changed {
                    changes.home();
                }
                if !res.wake_workstreams.is_empty() {
                    changes.touch_workstreams(&res.wake_workstreams);
                }
                Ok(())
            })
            .await
        })
    }

    fn record_categorize(&self, write: CategorizeWrite) -> BoxFuture<'_, Result<(), StoreError>> {
        Box::pin(async move {
            let batch = build_batch(write);
            self.write(move |s, changes| {
                let res = s.apply_categorization_batch(&batch)?;
                if res.proposals_changed {
                    changes.home();
                }
                if !res.wake_workstreams.is_empty() {
                    changes.touch_workstreams(&res.wake_workstreams);
                }
                Ok(())
            })
            .await
        })
    }

    fn notify_linked_workstreams(
        &self,
        workstreams: Vec<WorkstreamId>,
    ) -> BoxFuture<'_, Result<(), StoreError>> {
        let changes = self.changes.clone();
        Box::pin(async move {
            for ws in workstreams {
                changes.lead_wake(LeadWake::Events(ws));
            }
            Ok(())
        })
    }

    fn on_armageddon_sent(
        &self,
        bridge: BridgeId,
        _event_id: EventId,
        subject: Ref,
    ) -> BoxFuture<'_, Result<(), StoreError>> {
        Box::pin(async move {
            self.write(move |s, changes| {
                if let Ok(ow) = s.open_work_for_event(&bridge, &subject, &[], None)
                    && !ow.workstreams.is_empty()
                {
                    let ids: Vec<WorkstreamId> = ow.workstreams.into_iter().map(|w| w.id).collect();
                    changes.touch_workstreams(&ids);
                }
                Ok(())
            })
            .await
        })
    }
}

/// Unused helper kept only if needed by callers checking `OpenWorkContext` conversion.
#[allow(dead_code)]
pub(crate) fn open_work_summary_len(ctx: &OpenWorkContext) -> usize {
    ctx.workstreams.len() + ctx.runs.len() + ctx.proposals.len()
}
