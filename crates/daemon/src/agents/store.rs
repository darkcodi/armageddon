//! The agent host's stores over core's: [`CoreStore`] is the host's [`HostStore`] and the
//! intake's [`IntakeStore`]. Each call is one job on the store's thread, so a write is one of
//! core's transactions; once queued, it runs to its end whether or not its caller still waits.
//!
//! Core keeps the host's record as JSON it never reads, so one rule of the host's is kept here,
//! in the job that writes: a record's question is a waiting ask of its own session, named only
//! while the session needs you. The store's thread runs one job at a time, so nothing comes
//! between the check and the write.

use armageddon_agents::host::store::Current;
use std::sync::Arc;

use armageddon_agents::host::{
    AskAdapter, AskChanges, AskSaved, AssistantFinish, AssistantPending, AssistantPreview,
    BudgetVerdict, DrafterGuidance, EventWorkstream, HostSessionId, HostStore, IntakeStore,
    Interrupted, NewAsk, RunOutcome, SessionRecord, StoreError, StoredEvent, Submitted, ThreadKey,
    TriageWrite, WaitingQuestion, agent_role,
};
use armageddon_agents::mcp::RunRef;
use armageddon_agents::model::Role;
use armageddon_agents::prompt::Guidance;
use armageddon_agents::runtime::BoxFuture;
use armageddon_agents::triage::{OpenProposal, OpenRun, OpenWork, OpenWorkstream, WorkstreamOp};
use armageddon_core::store::{
    AgentsError, AskChanges as CoreChanges, AskSaved as CoreSaved, NewAsk as CoreAsk,
    NewEventDecision, OpenWorkContext, PlaybookBudgetCheck, RunOutcome as CoreOutcome,
    SessionRecord as CoreRecord, Store, StoreError as CoreError, TriageWrite as CoreTriage,
};
use armageddon_proto::Event;
use armageddon_proto::hello::Account;
use armageddon_proto::ids::{BridgeId, EventId, OpaqueId, Ref};
use armageddon_proto::local_api::agents::SessionState;
use armageddon_proto::local_api::agents::asks::{Answer, AskRow, AskState};
use armageddon_proto::local_api::agents::assistant::Ask;
use armageddon_proto::local_api::agents::transcript::{Entry, EntryWhat};
use armageddon_proto::local_api::bounds::MAX_LABEL_CHARS;
use armageddon_proto::local_api::ids::{AskId, PlaybookId, RuleId, WorkstreamId};
use armageddon_proto::local_api::playbooks::Playbook;
use armageddon_proto::local_api::triage::WorkstreamDecision;
use armageddon_proto::local_api::workstreams::{
    CreateWorkstream, Priority, SetWorkstreamState, WorkstreamState,
};
use armageddon_proto::text::cleaned;
use armageddon_proto::time::Timestamp;
use armageddon_proto::{ActionKind, StandardActionKind};

use super::record::{from_core, thread_key, to_core};
use super::{assistant, errors};
use crate::changes::Changes;
use crate::store::StoreHandle;

/// Core's store, for the host and its intake.
#[derive(Clone)]
pub struct CoreStore {
    store: StoreHandle,
    changes: Arc<Changes>,
}

/// Why a write's job refused: core's refusal, or the host's rule.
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

    /// Mark commits on the store thread, even if the host drops the waiting future.
    pub fn with_changes(store: StoreHandle, changes: Arc<Changes>) -> Self {
        Self { store, changes }
    }

    /// One read: core's own error, as the host's.
    async fn read<T, F>(&self, f: F) -> Result<T, StoreError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Store) -> Result<T, CoreError> + Send + 'static,
    {
        self.store.call(f).await.map_err(errors::call)
    }

    /// One write: its refusal carried out of the job inside its answer, since the job's own
    /// error is the store's.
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

/// Automatic review and Coder records are created by claim_review and claim_coder only. A
/// marker in host JSON alone cannot turn an ordinary session into a private job.
fn ordinary(record: &SessionRecord) -> Result<(), StoreError> {
    record.check_incident_marker(false)?;
    if record.setup.first.kind == armageddon_agents::host::TurnKind::Review {
        return Err(StoreError::Conflict("Reserved review session.".into()));
    }
    if record.is_coder() {
        return Err(StoreError::Conflict("Reserved coder session.".into()));
    }
    Ok(())
}

fn conflict(why: String) -> Refused {
    Refused::Host(StoreError::Conflict(why))
}

/// A record on its way to core, with what the host's rule reads of it.
struct Next {
    core: CoreRecord,
    question: Option<WaitingQuestion>,
    needs_you: bool,
}

impl Next {
    fn of(r: &SessionRecord) -> Result<Self, StoreError> {
        ordinary(r)?;
        Ok(Self {
            core: to_core(r)?,
            question: r.question.clone(),
            needs_you: matches!(r.state, SessionState::NeedsYou { .. }),
        })
    }

    fn of_some(r: Option<SessionRecord>) -> Result<Option<Self>, StoreError> {
        r.as_ref().map(Self::of).transpose()
    }

    /// A question must match its whole ask, including the call key. A permission can be
    /// first in the brief and will be withdrawn at run end, so never use the brief here.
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

/// Before a call that ends `ask` with no next record: the session's record doesn't name it
/// as its question.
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

impl HostStore for CoreStore {
    fn assistant(&self) -> BoxFuture<'_, Result<Option<HostSessionId>, StoreError>> {
        Box::pin(self.read(|s| Ok(s.assistant()?.session)))
    }

    fn pending_assistant(&self) -> BoxFuture<'_, Result<Option<AssistantPending>, StoreError>> {
        Box::pin(self.write(|s, _| Ok(assistant::pending(s)?)))
    }

    fn submit_assistant(
        &self,
        request: Ask,
        adapter: AskAdapter,
        at: Timestamp,
    ) -> BoxFuture<'_, Result<Submitted, StoreError>> {
        Box::pin(self.write(move |s, c| Ok(assistant::submit(s, c, request, adapter, at)?)))
    }

    fn preview_assistant(
        &self,
        preview: AssistantPreview,
    ) -> BoxFuture<'_, Result<u64, StoreError>> {
        Box::pin(self.write(move |s, c| Ok(assistant::preview(s, c, preview)?)))
    }

    fn finish_assistant(&self, finish: AssistantFinish) -> BoxFuture<'_, Result<(), StoreError>> {
        Box::pin(self.write(move |s, c| Ok(assistant::finish(s, c, finish)?)))
    }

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
            let record = from_core(stored).map_err(Refused::Host)?;
            assistant::check_marker(&record, s.assistant()?.session.as_ref() == Some(&id))?;
            ordinary(&record).map_err(Refused::Host)?;
            Ok(Some(record))
        }))
    }

    fn save(
        &self,
        record: SessionRecord,
        at: Timestamp,
    ) -> BoxFuture<'_, Result<AskChanges, StoreError>> {
        self.save_with_guides(record, Vec::new(), at)
    }

    fn save_with_guides(
        &self,
        record: SessionRecord,
        guides: Vec<RuleId>,
        at: Timestamp,
    ) -> BoxFuture<'_, Result<AskChanges, StoreError>> {
        Box::pin(async move {
            let next = Next::of(&record)?;
            let panel = record.is_panel();
            let check = super::investigate::first_save().map(|check| (check, record.setup));
            let saved = self
                .write(move |s, c| {
                    if panel != (s.assistant()?.session.as_ref() == Some(&next.core.id)) {
                        return Err(conflict("inconsistent panel identity".into()));
                    }
                    if let Some((check, setup)) = check {
                        check.validate(s, &setup)?;
                    }
                    next.check(s, None, None)?;
                    Ok(s.save_session_with_guides(&next.core, &guides, at)
                        .inspect(|r| {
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
                .map(|row| {
                    let record = from_core(row)?;
                    ordinary(&record)?;
                    Ok(record)
                })
                .collect()
        })
    }

    fn drafter_of(
        &self,
        thread: ThreadKey,
    ) -> BoxFuture<'_, Result<Option<HostSessionId>, StoreError>> {
        Box::pin(async move {
            let key = thread_key(&thread);
            self.read(move |s| s.drafter_of(&key)).await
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
                runs: i.runs,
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
        role: Role,
    ) -> BoxFuture<'_, Result<Vec<String>, StoreError>> {
        Box::pin(async move {
            let role = agent_role(role);
            self.read(move |s| s.agent_rules(&workstream, role)).await
        })
    }
}

fn ws_state_label(state: WorkstreamState) -> &'static str {
    match state {
        WorkstreamState::Next => "next",
        WorkstreamState::Doing => "doing",
        WorkstreamState::Waiting => "waiting",
        WorkstreamState::Done => "done",
        WorkstreamState::Archived => "archived",
    }
}

/// Converts core's [`OpenWorkContext`] into the agent triage/playbook [`OpenWork`] view.
pub(crate) fn open_work_from_core(ctx: OpenWorkContext) -> OpenWork {
    OpenWork {
        workstreams: ctx
            .workstreams
            .into_iter()
            .map(|w| OpenWorkstream {
                id: w.id,
                title: w.title,
                state: ws_state_label(w.state).to_owned(),
                goal: w.goal,
                latest_note: w.latest_note,
            })
            .collect(),
        runs: ctx
            .runs
            .into_iter()
            .map(|r| OpenRun {
                id: r.id,
                playbook: r.playbook,
                workstream: r.workstream,
                state: r.state,
                started_at: r.started_at,
            })
            .collect(),
        proposals: ctx
            .proposals
            .into_iter()
            .map(|p| OpenProposal {
                id: p.id,
                bridge: p.bridge,
                kind: p.kind,
                state: p.state,
                summary: p.summary,
                workstream: p.workstream,
            })
            .collect(),
    }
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
            let limit = u32::try_from(limit).unwrap_or(u32::MAX);
            let events = self.read(move |s| s.events_after(cursor, limit)).await?;
            Ok(events
                .into_iter()
                .map(|e| {
                    (
                        e.seq,
                        StoredEvent {
                            bridge: e.event.bridge,
                            event: e.event.event,
                            revision: e.event.revision,
                            workstream: e.workstream.map(|w| EventWorkstream {
                                id: w.id,
                                title: w.title,
                            }),
                            answered: e.answered,
                            history: e.history,
                            sent_by_armageddon: e.sent_by_armageddon,
                        },
                    )
                })
                .collect())
        })
    }

    fn current(&self, seqs: Vec<i64>) -> BoxFuture<'_, Result<Vec<Current>, StoreError>> {
        Box::pin(async move {
            let flags = self.read(move |s| s.event_current_flags(&seqs)).await?;
            Ok(flags
                .into_iter()
                .map(|(seq, answered, history, sent_by_armageddon)| Current {
                    seq,
                    answered,
                    history,
                    sent_by_armageddon,
                })
                .collect())
        })
    }

    fn record_triage(&self, write: TriageWrite) -> BoxFuture<'_, Result<(), StoreError>> {
        Box::pin(async move {
            let decisions: Vec<NewEventDecision> = write
                .decisions
                .into_iter()
                .map(|d| NewEventDecision {
                    bridge: d.bridge,
                    event_id: d.event_id,
                    event_revision: d.event_revision,
                    outcome: d.outcome,
                    playbook: d.playbook,
                    workstream: d.workstream,
                    needs_you: d.needs_you,
                    reason: d.reason,
                    runs: d.runs,
                })
                .collect();
            let has_decisions = !decisions.is_empty();
            let w = CoreTriage {
                at: write.at,
                through: write.through,
                events: write.events,
                record: write.record,
                decisions,
            };
            self.write(move |s, changes| {
                s.record_triage(&w)?;
                if has_decisions {
                    changes.proposals();
                }
                Ok(())
            })
            .await
        })
    }

    fn thread(
        &self,
        bridge: BridgeId,
        subject: Ref,
    ) -> BoxFuture<'_, Result<Vec<Event>, StoreError>> {
        Box::pin(async move {
            let events = self
                .read(move |s| {
                    s.thread_events(
                        &bridge,
                        &subject,
                        armageddon_agents::playbook::reply::THREAD_KEPT,
                    )
                })
                .await?;
            Ok(events.into_iter().map(|e| e.event).collect())
        })
    }

    fn me(&self) -> BoxFuture<'_, Result<Vec<(BridgeId, Account)>, StoreError>> {
        Box::pin(async move {
            let hellos = self.read(|s| s.hellos()).await?;
            Ok(hellos
                .into_iter()
                .filter_map(|h| h.hello.account.map(|a| (h.bridge, a)))
                .collect())
        })
    }

    fn drafter_guidance(
        &self,
        bridge: BridgeId,
    ) -> BoxFuture<'_, Result<DrafterGuidance, StoreError>> {
        Box::pin(async move {
            let kind = ActionKind::from(StandardActionKind::MessageReply);
            let got = self
                .read(move |s| s.drafter_guidance(&bridge, &kind))
                .await?;
            let (guide_ids, rules) = got.rules.into_iter().unzip();
            Ok(DrafterGuidance {
                guide_ids,
                guidance: Guidance {
                    rules,
                    memories: got.memories,
                },
            })
        })
    }

    fn enabled_playbooks(&self) -> BoxFuture<'_, Result<Vec<Playbook>, StoreError>> {
        Box::pin(async move { self.read(|s| s.enabled_playbooks()).await })
    }

    fn open_work(
        &self,
        bridge: BridgeId,
        subject: Ref,
        refs: Vec<Ref>,
    ) -> BoxFuture<'_, Result<OpenWork, StoreError>> {
        Box::pin(async move {
            let ctx = self
                .read(move |s| s.open_work_for_event(&bridge, &subject, &refs, None))
                .await?;
            Ok(open_work_from_core(ctx))
        })
    }

    fn apply_workstream_op(
        &self,
        _bridge: BridgeId,
        _event_id: EventId,
        subject: Ref,
        refs: Vec<Ref>,
        op: WorkstreamOp,
    ) -> BoxFuture<'_, Result<WorkstreamDecision, StoreError>> {
        Box::pin(async move {
            let mut all_refs = Vec::with_capacity(refs.len() + 1);
            all_refs.push(subject);
            for r in refs {
                if !all_refs.contains(&r) {
                    all_refs.push(r);
                }
            }
            match op {
                WorkstreamOp::None | WorkstreamOp::Hide => Ok(WorkstreamDecision::None),
                WorkstreamOp::Link { workstream } => {
                    self.write(move |s, changes| {
                        let at: Timestamp = now().into();
                        if s.link_workstream_refs(&workstream, &all_refs, at)? {
                            changes.touch_workstreams(std::slice::from_ref(&workstream));
                            Ok(WorkstreamDecision::Linked { workstream })
                        } else {
                            Ok(WorkstreamDecision::None)
                        }
                    })
                    .await
                }
                WorkstreamOp::Create { title, doing } => {
                    let clean_title = cleaned(&title, MAX_LABEL_CHARS);
                    if clean_title.is_empty() {
                        return Ok(WorkstreamDecision::None);
                    }
                    self.write(move |s, changes| {
                        let at = now();
                        let req_id = armageddon_core::ids::request_id(at)
                            .map_err(|e| Refused::Host(StoreError::Failed(e.to_string())))?;
                        let key = OpaqueId::try_from(req_id.as_str())
                            .map_err(|e| Refused::Host(StoreError::Failed(e.to_string())))?;
                        let params = CreateWorkstream {
                            key,
                            title: clean_title,
                            goal: None,
                            priority: Priority::Normal,
                            links: Vec::new(),
                        };
                        let Ok((head, _)) = s.create_workstream(&params, at) else {
                            return Ok(WorkstreamDecision::None);
                        };
                        let ws_id = head.id;
                        s.link_workstream_refs(&ws_id, &all_refs, at.into())?;
                        if doing {
                            let _ = s.set_workstream_state(
                                &SetWorkstreamState {
                                    id: ws_id.clone(),
                                    state: WorkstreamState::Doing,
                                },
                                at,
                            );
                        }
                        changes.touch_workstreams(std::slice::from_ref(&ws_id));
                        Ok(WorkstreamDecision::Created { workstream: ws_id })
                    })
                    .await
                }
            }
        })
    }

    fn check_playbook_budget(
        &self,
        playbook_id: PlaybookId,
        subject_key: String,
        now: Timestamp,
    ) -> BoxFuture<'_, Result<BudgetVerdict, StoreError>> {
        Box::pin(async move {
            let check = self
                .read(move |s| s.check_playbook_budget(&playbook_id, &subject_key, now))
                .await?;
            Ok(match check {
                PlaybookBudgetCheck::Allowed => BudgetVerdict::Allowed,
                PlaybookBudgetCheck::Blocked { reason } => BudgetVerdict::Blocked { reason },
            })
        })
    }

    fn record_playbook_run(
        &self,
        session_id: HostSessionId,
        playbook_id: PlaybookId,
        subject_key: String,
        now: Timestamp,
    ) -> BoxFuture<'_, Result<(), StoreError>> {
        Box::pin(async move {
            self.write(move |s, _| {
                s.record_playbook_run(&session_id, &playbook_id, &subject_key, now)?;
                Ok(())
            })
            .await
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
