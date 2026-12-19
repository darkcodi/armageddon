//! The host's parts for tests: a store in memory that keeps every write in order (and the
//! intake's events, cursor and triages), a launcher that writes a real `--mcp-config` file
//! with a secret, the daemon's bridge requests, and its tools ([`FakeTools`]), whose
//! proposals make the store's cards.

mod asks;
mod assistant;
use super::{AskAdapter, AssistantFinish, AssistantPending, AssistantPreview, Submitted};
use armageddon_proto::local_api::agents::assistant::Ask;
mod watched;

pub use asks::{RuleRow, RunRow};
pub use watched::{Base, Watched};

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use armageddon_proto::Event;
use armageddon_proto::hello::Account;
use armageddon_proto::ids::{BridgeId, EventId, Ref};
use armageddon_proto::time::Timestamp;
use serde_json::{Map, Value, json};

use super::launch::{Launch, LaunchFor, Launcher};
use super::restart::{Reasked, Requests};
use super::store::{
    AskChanges, AskSaved, BridgeWait, BudgetVerdict, Current, DrafterGuidance, HostSessionId,
    HostStore, IntakeStore, Interrupted, MAX_EVENTS_AFTER, NewAsk, RunOutcome, SessionRecord,
    StoreError, StoredEvent, ThreadKey, TriageWrite,
};
use super::tools::{DaemonTools, HostRun};
use crate::mcp::RunRef;
use crate::mcp::catalogue::{
    BridgeRequest, EventsGet, EventsSearch, PinSet, ProposeAction, WorkstreamGet, WorkstreamNote,
};
use crate::mcp::endpoint::SECRET_ENV;
use crate::mcp::host::ToolResult;
use crate::mcp::{CallKey, Data, Done, DoneWords, ToolError};
use crate::model::McpTool;
use crate::model::Role;
use crate::prompt::Guidance;
use crate::runtime::BoxFuture;
use crate::spec::{HookCommand, McpConfigFile, McpServer};
use armageddon_proto::local_api::agents::SessionState;
use armageddon_proto::local_api::agents::asks::{Answer, AskRow};
use armageddon_proto::local_api::agents::transcript::{Entry, EntryWhat};
use armageddon_proto::local_api::ids::{AskId, PlaybookId, RuleId, WorkstreamId};
use armageddon_proto::local_api::playbooks::Playbook;
use armageddon_proto::local_api::triage::WorkstreamDecision;

/// A write the store took, in order.
#[derive(Debug, Clone, PartialEq)]
pub enum Write {
    Saved(Box<SessionRecord>),
    Appended(HostSessionId, Entry),
    Updated(HostSessionId, Entry),
}

#[derive(Clone, Default)]
struct Inner {
    panel: assistant::State,
    incidents: BTreeSet<HostSessionId>,
    sessions: BTreeMap<HostSessionId, SessionRecord>,
    entries: BTreeMap<HostSessionId, Vec<Entry>>,
    next: u64,
    log: Vec<Write>,
    /// Writes refused from here on, with these words.
    refuse: Option<String>,
    /// The stored events, by seq.
    events: BTreeMap<i64, StoredEvent>,
    cursor: Option<i64>,
    triages: Vec<TriageWrite>,
    /// Each `events_after`: the cursor it read after, and the seqs it answered.
    reads: Vec<(i64, Vec<i64>)>,
    me: Vec<(BridgeId, Account)>,
    cards: Vec<Card>,
    /// The next save of a drafter not this one is refused as busy with it.
    busy_once: Option<HostSessionId>,
    /// Triage records refused: the daemon dies before it records.
    /// How many triage records are still refused.
    refuse_records: usize,
    /// When each triage record was tried, refused or not.
    record_attempts: Vec<tokio::time::Instant>,
    /// The next drafter_of answer waits for the second to be notified, once it has notified
    /// the first.
    hold_drafter_of: Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>,
    /// Each session's runs, in order.
    runs: Vec<RunRow>,
    asks: Vec<asks::AskRec>,
    rules: Vec<RuleRow>,
    next_ask: u64,
    /// The next calls of these names refused, so many times each.
    refusals: BTreeMap<&'static str, usize>,
    /// The next call of this name waits: `reached` is notified, and it goes on once `go` is.
    holds: BTreeMap<&'static str, Hold>,
    /// Every call of the asks and runs, refused or not, in order.
    calls: Vec<(&'static str, tokio::time::Instant)>,
    /// Enabled `guide` rules for drafter tests: `(id, bridge, name)`.
    guide_rules: Vec<(RuleId, Option<BridgeId>, String)>,
    /// Non-removed memories for drafter tests.
    memories: Vec<String>,
    /// How many times each `guide` rule was counted as applied.
    guide_applied: BTreeMap<RuleId, u32>,
    /// Enabled plain-English playbooks for two-stage intake tests.
    playbooks: Vec<Playbook>,
    /// Open work returned by `open_work` in tests.
    open_work: crate::triage::OpenWork,
    /// Counter for synthetic workstreams created by `apply_workstream_op`.
    next_workstream: u64,
    /// Recorded `apply_workstream_op` calls.
    workstream_ops: Vec<(BridgeId, EventId, crate::triage::WorkstreamOp)>,
    /// Per-playbook budget blocks configured by tests.
    playbook_budget_blocks: BTreeMap<PlaybookId, String>,
    /// Recorded `record_playbook_run` calls.
    playbook_runs: Vec<(HostSessionId, PlaybookId, String)>,
    /// Recorded `on_armageddon_sent` calls.
    armageddon_sent_calls: Vec<(BridgeId, EventId, Ref)>,
}

/// A call held for a test: (`reached`, `go`).
pub type Hold = (Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>);

/// A card in the Inbox: a session's proposal, revised by its next one of the same kind and
/// target while pending.
#[derive(Debug, Clone, PartialEq)]
pub struct Card {
    pub session: HostSessionId,
    pub kind: String,
    /// The payload's `in`.
    pub target: Option<String>,
    /// As filed: the run's.
    pub workstream: Option<String>,
    pub payload: Map<String, Value>,
    pub pending: bool,
    pub revisions: u32,
}

/// A [`HostStore`] in memory.
#[derive(Clone, Default)]
pub struct MemoryStore(Arc<Mutex<Inner>>);

impl MemoryStore {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Puts a session in as a daemon that stopped left it.
    pub fn seed(&self, record: SessionRecord) {
        self.lock().sessions.insert(record.id.clone(), record);
    }

    /// A store of its own holding what this one holds now: what a daemon that died here
    /// would find when it starts again.
    pub fn copy(&self) -> MemoryStore {
        let mut inner = self.lock().clone();
        // A daemon of its own: it records again.
        inner.refuse_records = 0;
        MemoryStore(Arc::new(Mutex::new(inner)))
    }

    pub fn record(&self, id: &HostSessionId) -> Option<SessionRecord> {
        self.lock().sessions.get(id).cloned()
    }

    pub fn entries(&self, id: &HostSessionId) -> Vec<Entry> {
        self.lock().entries.get(id).cloned().unwrap_or_default()
    }

    /// Every state written for the session, in order, a state written twice in a row once.
    pub fn states(&self, id: &HostSessionId) -> Vec<SessionState> {
        let mut out: Vec<SessionState> = Vec::new();
        for w in &self.lock().log {
            if let Write::Saved(r) = w
                && &r.id == id
                && out.last() != Some(&r.state)
            {
                out.push(r.state.clone());
            }
        }
        out
    }

    pub fn log(&self) -> Vec<Write> {
        self.lock().log.clone()
    }

    /// Refuses every write from now on.
    pub fn refuse(&self, why: &str) {
        self.lock().refuse = Some(why.to_owned());
    }

    /// Takes writes again.
    pub fn accept(&self) {
        self.lock().refuse = None;
    }

    fn writing(&self) -> Result<MutexGuard<'_, Inner>, StoreError> {
        let g = self.lock();
        match &g.refuse {
            Some(why) => Err(StoreError::Failed(why.clone())),
            None => Ok(g),
        }
    }

    /// Stores an event, as ingest does; answers its seq.
    pub fn store_event(&self, e: StoredEvent) -> i64 {
        let mut g = self.lock();
        let seq = g.events.keys().next_back().copied().unwrap_or(0) + 1;
        g.events.insert(seq, e);
        seq
    }

    /// One call of the asks and runs, refused or not; with the whole store refusing, or
    /// this call refused `refusals` times more, it fails. Otherwise `f` runs on a copy that
    /// is kept only if it succeeds: one write, all or nothing, as core's transactions.
    fn tx<T>(
        &self,
        call: &'static str,
        f: impl FnOnce(&mut Inner) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        let mut g = self.lock();
        g.calls.push((call, tokio::time::Instant::now()));
        if let Some(why) = &g.refuse {
            return Err(StoreError::Failed(why.clone()));
        }
        if let Some(n) = g.refusals.get_mut(call)
            && *n > 0
        {
            *n -= 1;
            return Err(StoreError::Failed(format!("the store refused {call}")));
        }
        let mut t = g.clone();
        let out = f(&mut t)?;
        *g = t;
        Ok(out)
    }

    /// `tx`, after the hold set for `call`, if any.
    fn held<'a, T: Send + 'a>(
        &'a self,
        call: &'static str,
        f: impl FnOnce(&mut Inner) -> Result<T, StoreError> + Send + 'a,
    ) -> BoxFuture<'a, Result<T, StoreError>> {
        let hold = self.lock().holds.remove(call);
        Box::pin(async move {
            if let Some((reached, go)) = hold {
                reached.notify_one();
                go.notified().await;
            }
            self.tx(call, f)
        })
    }

    /// Refuses the next `n` calls named `call` (`ask`, `answer_ask`, `withdraw_ask`,
    /// `expire_ask`, `start_run`, `end_run`, `save`, …), as a store that fails for a while.
    pub fn refuse_next(&self, call: &'static str, n: usize) {
        self.lock().refusals.insert(call, n);
    }

    /// The next call named `call` waits until `go` is notified, once it has notified
    /// `reached`: a test acts in between.
    pub fn hold_next(&self, call: &'static str) -> Hold {
        let hold: Hold = (
            Arc::new(tokio::sync::Notify::new()),
            Arc::new(tokio::sync::Notify::new()),
        );
        self.lock().holds.insert(call, hold.clone());
        hold
    }

    /// The calls of the asks and runs, refused or not, in order.
    pub fn calls(&self) -> Vec<&'static str> {
        self.lock().calls.iter().map(|c| c.0).collect()
    }

    /// When each call named `call` was made, refused or not.
    pub fn calls_at(&self, call: &str) -> Vec<tokio::time::Instant> {
        self.lock()
            .calls
            .iter()
            .filter(|c| c.0 == call)
            .map(|c| c.1)
            .collect()
    }

    pub fn runs(&self) -> Vec<RunRow> {
        self.lock().runs.clone()
    }

    pub fn rules(&self) -> Vec<RuleRow> {
        self.lock().rules.clone()
    }

    /// Every ask, in the order asked, as the Inbox shows it.
    pub fn asks(&self) -> Vec<AskRow> {
        let g = self.lock();
        g.asks.iter().map(|a| g.row(a)).collect()
    }

    /// Every session, by id.
    pub fn sessions(&self) -> Vec<SessionRecord> {
        self.lock().sessions.values().cloned().collect()
    }

    /// Refuses every triage record from now on, as a daemon that dies before it records.
    pub fn refuse_records(&self) {
        self.refuse_records_times(usize::MAX);
    }

    /// Refuses the next `n` triage records, as a store that fails for a while.
    pub fn refuse_records_times(&self, n: usize) {
        self.lock().refuse_records = n;
    }

    /// When each triage record was tried, on tokio's clock.
    pub fn record_attempts(&self) -> Vec<tokio::time::Instant> {
        self.lock().record_attempts.clone()
    }

    /// The next `drafter_of` answers, then waits: `reached` is notified, and the answer is
    /// given once `go` is. A test acts in between, as a person who presses Stop then.
    pub fn hold_drafter_of(&self) -> (Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>) {
        let reached = Arc::new(tokio::sync::Notify::new());
        let go = Arc::new(tokio::sync::Notify::new());
        self.lock().hold_drafter_of = Some((reached.clone(), go.clone()));
        (reached, go)
    }

    /// The newest stored event's seq: how far the daemon says the events go.
    pub fn store_event_count(&self) -> i64 {
        self.lock().events.keys().next_back().copied().unwrap_or(0)
    }

    pub fn cursor(&self) -> Option<i64> {
        self.lock().cursor
    }

    pub fn triages(&self) -> Vec<TriageWrite> {
        self.lock().triages.clone()
    }

    pub fn reads(&self) -> Vec<(i64, Vec<i64>)> {
        self.lock().reads.clone()
    }

    pub fn set_me(&self, me: Vec<(BridgeId, Account)>) {
        self.lock().me = me;
    }

    pub fn cards(&self) -> Vec<Card> {
        self.lock().cards.clone()
    }

    /// The person approves or dismisses card `i`: it no longer waits.
    pub fn settle(&self, i: usize) {
        if let Some(c) = self.lock().cards.get_mut(i) {
            c.pending = false;
        }
    }

    /// The next save of a drafter other than `current` is refused as busy with it: a
    /// person's Retry of `current` racing the intake.
    pub fn busy_once(&self, current: HostSessionId) {
        self.lock().busy_once = Some(current);
    }

    /// Adds an enabled `guide` rule for drafter intake tests.
    pub fn add_guide_rule(&self, id: RuleId, bridge: Option<BridgeId>, name: impl Into<String>) {
        self.lock().guide_rules.push((id, bridge, name.into()));
    }

    /// Adds a non-removed memory for drafter intake tests.
    pub fn add_memory(&self, text: impl Into<String>) {
        self.lock().memories.push(text.into());
    }

    /// How many times `guide` rule `id` was counted as applied.
    pub fn guide_applied(&self, id: &RuleId) -> u32 {
        self.lock().guide_applied.get(id).copied().unwrap_or(0)
    }

    pub fn add_playbook(&self, playbook: Playbook) {
        self.lock().playbooks.push(playbook);
    }

    pub fn set_open_work(&self, open_work: crate::triage::OpenWork) {
        self.lock().open_work = open_work;
    }

    pub fn block_playbook_budget(&self, id: PlaybookId, reason: impl Into<String>) {
        self.lock().playbook_budget_blocks.insert(id, reason.into());
    }

    pub fn workstream_ops(&self) -> Vec<(BridgeId, EventId, crate::triage::WorkstreamOp)> {
        self.lock().workstream_ops.clone()
    }

    pub fn playbook_runs(&self) -> Vec<(HostSessionId, PlaybookId, String)> {
        self.lock().playbook_runs.clone()
    }

    pub fn armageddon_sent_calls(&self) -> Vec<(BridgeId, EventId, Ref)> {
        self.lock().armageddon_sent_calls.clone()
    }
}

impl Inner {
    /// Whether `r` is its thread's current drafter: not ended, or Done with a card pending.
    fn current(&self, r: &SessionRecord) -> bool {
        !r.state.ended()
            || (matches!(r.state, SessionState::Done { .. })
                && self.cards.iter().any(|c| c.session == r.id && c.pending))
    }

    fn drafter_of(&self, thread: &ThreadKey) -> Option<HostSessionId> {
        self.sessions
            .values()
            .find(|r| r.setup.thread.as_ref() == Some(thread) && self.current(r))
            .map(|r| r.id.clone())
    }
}

impl HostStore for MemoryStore {
    fn submit_assistant(
        &self,
        request: Ask,
        adapter: AskAdapter,
        at: Timestamp,
    ) -> BoxFuture<'_, Result<Submitted, StoreError>> {
        self.held("submit_assistant", move |g| g.submit(request, adapter, at))
    }
    fn preview_assistant(&self, p: AssistantPreview) -> BoxFuture<'_, Result<u64, StoreError>> {
        self.held("preview_assistant", move |g| g.preview(p))
    }
    fn finish_assistant(&self, f: AssistantFinish) -> BoxFuture<'_, Result<(), StoreError>> {
        self.held("finish_assistant", move |g| g.finish(f))
    }
    fn pending_assistant(&self) -> BoxFuture<'_, Result<Option<AssistantPending>, StoreError>> {
        self.held("pending_assistant", |g| g.pending())
    }
    fn assistant(&self) -> BoxFuture<'_, Result<Option<HostSessionId>, StoreError>> {
        let id = self.lock().panel.id.clone();
        Box::pin(async move { Ok(id) })
    }

    fn new_id(&self) -> Result<HostSessionId, StoreError> {
        let mut g = self.lock();
        g.next += 1;
        HostSessionId::try_from(format!("ses_{:026}", g.next))
            .map_err(|e| StoreError::Failed(e.to_string()))
    }

    fn session(
        &self,
        id: HostSessionId,
    ) -> BoxFuture<'_, Result<Option<SessionRecord>, StoreError>> {
        let g = self.lock();
        let r = g
            .sessions
            .get(&id)
            .map(|r| {
                r.check_incident_marker(g.incidents.contains(&id))?;
                Ok(r.clone())
            })
            .transpose();
        Box::pin(async move { r })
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
        // A refused save still uses the busy answer up, as a person's Retry would have won.
        let busy = {
            let mut g = self.lock();
            match &record.setup.thread {
                Some(_) => g.busy_once.take_if(|c| *c != record.id),
                None => None,
            }
        };
        if let Some(current) = busy {
            return Box::pin(async move { Err(StoreError::DrafterBusy { current }) });
        }
        self.held("save", move |g| {
            let removed = g.save_in(&record, at)?;
            let mut seen = BTreeSet::new();
            for id in guides {
                if seen.insert(id.clone()) {
                    let count = g.guide_applied.entry(id).or_insert(0);
                    *count = count.saturating_add(1);
                }
            }
            Ok(AskChanges {
                asked: Vec::new(),
                removed,
            })
        })
    }

    fn append(
        &self,
        id: HostSessionId,
        at: Timestamp,
        what: EntryWhat,
    ) -> BoxFuture<'_, Result<u64, StoreError>> {
        let r = self.writing().map(|mut g| {
            let list = g.entries.entry(id.clone()).or_default();
            let n = list.len() as u64 + 1;
            let e = Entry { n, at, what };
            list.push(e.clone());
            g.log.push(Write::Appended(id, e));
            n
        });
        Box::pin(async move { r })
    }

    fn update(
        &self,
        id: HostSessionId,
        n: u64,
        what: EntryWhat,
    ) -> BoxFuture<'_, Result<(), StoreError>> {
        let r = self.writing().and_then(|mut g| {
            let e = g
                .entries
                .get_mut(&id)
                .and_then(|l| l.iter_mut().find(|e| e.n == n))
                .ok_or_else(|| StoreError::Failed(format!("no entry {n}")))?;
            e.what = what;
            let e = e.clone();
            g.log.push(Write::Updated(id, e));
            Ok(())
        });
        Box::pin(async move { r })
    }

    fn open_sessions(&self) -> BoxFuture<'_, Result<Vec<SessionRecord>, StoreError>> {
        let r = self
            .lock()
            .sessions
            .values()
            .filter(|r| !r.state.ended())
            .cloned()
            .collect();
        Box::pin(async move { Ok(r) })
    }

    fn drafter_of(
        &self,
        thread: ThreadKey,
    ) -> BoxFuture<'_, Result<Option<HostSessionId>, StoreError>> {
        let (r, hold) = {
            let mut g = self.lock();
            (g.drafter_of(&thread), g.hold_drafter_of.take())
        };
        Box::pin(async move {
            if let Some((reached, go)) = hold {
                reached.notify_one();
                go.notified().await;
            }
            Ok(r)
        })
    }

    fn start_run(
        &self,
        session: HostSessionId,
        run: RunRef,
        at: Timestamp,
    ) -> BoxFuture<'_, Result<u32, StoreError>> {
        self.held("start_run", move |g| g.start_run(&session, &run, at))
    }

    fn end_run(
        &self,
        session: HostSessionId,
        outcome: RunOutcome,
        at: Timestamp,
        next: Option<SessionRecord>,
    ) -> BoxFuture<'_, Result<AskChanges, StoreError>> {
        self.held("end_run", move |g| {
            g.end_run(&session, outcome, at, next.as_ref())
        })
    }

    fn interrupt_runs(&self) -> BoxFuture<'_, Result<Interrupted, StoreError>> {
        self.held("interrupt_runs", |g| {
            for r in g.sessions.values().filter(|r| !r.state.ended()) {
                if g.incidents.contains(&r.id) || r.is_incident() {
                    return Err(StoreError::Conflict("Unrecovered incident session".into()));
                }
            }
            Ok(g.interrupt_runs())
        })
    }

    fn new_ask_id(&self) -> Result<AskId, StoreError> {
        let mut g = self.lock();
        g.next_ask += 1;
        AskId::try_from(format!("ask_{:026}", g.next_ask))
            .map_err(|e| StoreError::Failed(e.to_string()))
    }

    fn ask(
        &self,
        a: NewAsk,
        next: Option<SessionRecord>,
    ) -> BoxFuture<'_, Result<AskSaved, StoreError>> {
        self.held("ask", move |g| g.ask(&a, next.as_ref()))
    }

    fn answer_ask(
        &self,
        id: AskId,
        answer: Answer,
        at: Timestamp,
        next: SessionRecord,
    ) -> BoxFuture<'_, Result<AskSaved, StoreError>> {
        self.held("answer_ask", move |g| g.answer_ask(&id, &answer, at, &next))
    }

    fn withdraw_ask(
        &self,
        id: AskId,
        at: Timestamp,
        next: Option<SessionRecord>,
    ) -> BoxFuture<'_, Result<AskSaved, StoreError>> {
        self.held("withdraw_ask", move |g| {
            g.end_ask(&id, false, at, next.as_ref())
        })
    }

    fn expire_ask(
        &self,
        id: AskId,
        at: Timestamp,
        next: Option<SessionRecord>,
    ) -> BoxFuture<'_, Result<AskSaved, StoreError>> {
        self.held("expire_ask", move |g| {
            g.end_ask(&id, true, at, next.as_ref())
        })
    }

    fn ask_row(&self, id: AskId) -> BoxFuture<'_, Result<Option<AskRow>, StoreError>> {
        let r = self.lock().ask_row(&id);
        Box::pin(async move { Ok(r) })
    }

    fn agent_rules(
        &self,
        workstream: WorkstreamId,
        role: Role,
    ) -> BoxFuture<'_, Result<Vec<String>, StoreError>> {
        let r = self.lock().agent_rules(&workstream, role);
        Box::pin(async move { Ok(r) })
    }
}

impl IntakeStore for MemoryStore {
    fn begin_intake(&self) -> BoxFuture<'_, Result<i64, StoreError>> {
        let r = self.writing().map(|mut g| {
            let newest = g.events.keys().next_back().copied().unwrap_or(0);
            *g.cursor.get_or_insert(newest)
        });
        Box::pin(async move { r })
    }

    fn events_after(
        &self,
        cursor: i64,
        limit: usize,
    ) -> BoxFuture<'_, Result<Vec<(i64, StoredEvent)>, StoreError>> {
        let mut g = self.lock();
        let got: Vec<(i64, StoredEvent)> = g
            .events
            .range(cursor + 1..)
            .take(limit.clamp(1, MAX_EVENTS_AFTER))
            .map(|(s, e)| (*s, e.clone()))
            .collect();
        g.reads
            .push((cursor, got.iter().map(|(s, _)| *s).collect()));
        Box::pin(async move { Ok(got) })
    }

    fn current(&self, seqs: Vec<i64>) -> BoxFuture<'_, Result<Vec<Current>, StoreError>> {
        let g = self.lock();
        let current = seqs
            .into_iter()
            .filter_map(|seq| {
                let e = g.events.get(&seq)?;
                if g.events
                    .range(seq + 1..)
                    .any(|(_, n)| n.bridge == e.bridge && n.event.id == e.event.id)
                {
                    return None;
                }
                let answered = e.answered
                    || g.events.values().any(|n| {
                        n.bridge == e.bridge
                            && n.event.subject == e.event.subject
                            && n.event.occurred_at > e.event.occurred_at
                            && !n.event.deleted
                            && n.event.actor.as_ref().is_some_and(|a| a.is_me)
                    });
                Some(Current {
                    seq,
                    answered,
                    history: e.history,
                    sent_by_armageddon: e.sent_by_armageddon,
                })
            })
            .collect();
        Box::pin(async move { Ok(current) })
    }

    fn record_triage(&self, write: TriageWrite) -> BoxFuture<'_, Result<(), StoreError>> {
        let r = self.writing().and_then(|mut g| {
            let refuse = |why: &str| Err(StoreError::Failed(why.to_owned()));
            g.record_attempts.push(tokio::time::Instant::now());
            if g.refuse_records > 0 {
                g.refuse_records -= 1;
                return refuse("the daemon died");
            }
            let Some(cursor) = g.cursor else {
                return refuse("no cursor");
            };
            if write.through <= cursor {
                return refuse("through is at or below the cursor");
            }
            if write
                .events
                .iter()
                .any(|s| *s <= cursor || *s > write.through)
            {
                return refuse("an event outside (cursor, through]");
            }
            g.cursor = Some(write.through);
            g.triages.push(write);
            Ok(())
        });
        Box::pin(async move { r })
    }

    fn thread(
        &self,
        bridge: BridgeId,
        subject: Ref,
    ) -> BoxFuture<'_, Result<Vec<Event>, StoreError>> {
        let r = self
            .lock()
            .events
            .values()
            .filter(|e| e.bridge == bridge && e.event.subject == subject)
            .map(|e| e.event.clone())
            .collect();
        Box::pin(async move { Ok(r) })
    }

    fn me(&self) -> BoxFuture<'_, Result<Vec<(BridgeId, Account)>, StoreError>> {
        let r = self.lock().me.clone();
        Box::pin(async move { Ok(r) })
    }

    fn drafter_guidance(
        &self,
        bridge: BridgeId,
    ) -> BoxFuture<'_, Result<DrafterGuidance, StoreError>> {
        let g = self.lock();
        let (guide_ids, rules) = g
            .guide_rules
            .iter()
            .filter(|(_, b, _)| b.is_none() || b.as_ref() == Some(&bridge))
            .map(|(id, _, name)| (id.clone(), name.clone()))
            .unzip();
        let out = DrafterGuidance {
            guide_ids,
            guidance: Guidance {
                rules,
                memories: g.memories.clone(),
            },
        };
        Box::pin(async move { Ok(out) })
    }

    fn enabled_playbooks(&self) -> BoxFuture<'_, Result<Vec<Playbook>, StoreError>> {
        let out = self
            .lock()
            .playbooks
            .iter()
            .filter(|p| p.enabled)
            .cloned()
            .collect();
        Box::pin(async move { Ok(out) })
    }

    fn open_work(
        &self,
        _bridge: BridgeId,
        _subject: Ref,
        _refs: Vec<Ref>,
    ) -> BoxFuture<'_, Result<crate::triage::OpenWork, StoreError>> {
        let out = self.lock().open_work.clone();
        Box::pin(async move { Ok(out) })
    }

    fn apply_workstream_op(
        &self,
        bridge: BridgeId,
        event_id: EventId,
        _subject: Ref,
        _refs: Vec<Ref>,
        op: crate::triage::WorkstreamOp,
    ) -> BoxFuture<'_, Result<WorkstreamDecision, StoreError>> {
        let decision = {
            let mut g = self.lock();
            g.workstream_ops.push((bridge, event_id, op.clone()));
            match op {
                crate::triage::WorkstreamOp::None | crate::triage::WorkstreamOp::Hide => {
                    Ok(WorkstreamDecision::None)
                }
                crate::triage::WorkstreamOp::Link { workstream } => {
                    Ok(WorkstreamDecision::Linked { workstream })
                }
                crate::triage::WorkstreamOp::Create { .. } => {
                    g.next_workstream += 1;
                    WorkstreamId::try_from(format!("ws_{:026}", g.next_workstream))
                        .map(|workstream| WorkstreamDecision::Created { workstream })
                        .map_err(|e| StoreError::Failed(e.to_string()))
                }
            }
        };
        Box::pin(async move { decision })
    }

    fn check_playbook_budget(
        &self,
        playbook_id: PlaybookId,
        _subject_key: String,
        _now: Timestamp,
    ) -> BoxFuture<'_, Result<BudgetVerdict, StoreError>> {
        let verdict = match self
            .lock()
            .playbook_budget_blocks
            .get(&playbook_id)
            .cloned()
        {
            Some(reason) => BudgetVerdict::Blocked { reason },
            None => BudgetVerdict::Allowed,
        };
        Box::pin(async move { Ok(verdict) })
    }

    fn record_playbook_run(
        &self,
        session_id: HostSessionId,
        playbook_id: PlaybookId,
        subject_key: String,
        _now: Timestamp,
    ) -> BoxFuture<'_, Result<(), StoreError>> {
        self.lock()
            .playbook_runs
            .push((session_id, playbook_id, subject_key));
        Box::pin(async move { Ok(()) })
    }

    fn on_armageddon_sent(
        &self,
        bridge: BridgeId,
        event_id: EventId,
        subject: Ref,
    ) -> BoxFuture<'_, Result<(), StoreError>> {
        self.lock()
            .armageddon_sent_calls
            .push((bridge, event_id, subject));
        Box::pin(async move { Ok(()) })
    }
}

/// The daemon's tools for tests: proposals make the store's cards (a revision while one is
/// pending), every other tool answers at once with nothing.
#[derive(Clone)]
pub struct FakeTools {
    store: MemoryStore,
    calls: Arc<Mutex<Vec<(HostRun, McpTool)>>>,
    bridge: Arc<Mutex<FakeBridge>>,
}

/// What the next `bridge_request`s do, and the keys asked.
#[derive(Default)]
struct FakeBridge {
    hold: Option<Hold>,
    fail: usize,
    keys: Vec<CallKey>,
}

impl FakeTools {
    pub fn new(store: MemoryStore) -> Self {
        Self {
            store,
            calls: Arc::default(),
            bridge: Arc::default(),
        }
    }

    fn bridge(&self) -> std::sync::MutexGuard<'_, FakeBridge> {
        self.bridge.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The next `bridge_request` waits: the first notify is told once it has begun, and it
    /// goes on once the second is.
    pub fn hold_bridge(&self) -> Hold {
        let hold: Hold = (Arc::default(), Arc::default());
        self.bridge().hold = Some(hold.clone());
        hold
    }

    /// The next `n` `bridge_request`s fail, `Unavailable`.
    pub fn fail_bridge(&self, n: usize) {
        self.bridge().fail = n;
    }

    /// Each `bridge_request`'s key, in order, failed ones too.
    pub fn bridge_keys(&self) -> Vec<CallKey> {
        self.bridge().keys.clone()
    }

    /// Each call, with the run as the host gave it.
    pub fn calls(&self) -> Vec<(HostRun, McpTool)> {
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn called(&self, run: &HostRun, tool: McpTool) {
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((run.clone(), tool));
    }

    fn data(&self, run: &HostRun, tool: McpTool) -> BoxFuture<'_, ToolResult<Data>> {
        self.called(run, tool);
        Box::pin(async { Ok(Data::from(json!({}))) })
    }

    fn done(
        &self,
        run: &HostRun,
        tool: McpTool,
        words: DoneWords,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        self.called(run, tool);
        Box::pin(async move {
            Ok(Done {
                words,
                data: Data::from(json!({})),
            })
        })
    }
}

impl DaemonTools for FakeTools {
    fn events_search(&self, run: &HostRun, _: EventsSearch) -> BoxFuture<'_, ToolResult<Data>> {
        self.data(run, McpTool::EventsSearch)
    }

    fn events_get(&self, run: &HostRun, _: EventsGet) -> BoxFuture<'_, ToolResult<Data>> {
        self.data(run, McpTool::EventsGet)
    }

    fn workstream_get(&self, run: &HostRun, _: WorkstreamGet) -> BoxFuture<'_, ToolResult<Data>> {
        self.data(run, McpTool::WorkstreamGet)
    }

    fn workstream_note(
        &self,
        run: &HostRun,
        _: CallKey,
        _: WorkstreamNote,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        self.done(run, McpTool::WorkstreamNote, DoneWords::NoteAdded)
    }

    fn new_request(&self) -> ToolResult<armageddon_proto::RequestId> {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(1);
        format!("req_{:026}", NEXT.fetch_add(1, Ordering::Relaxed))
            .try_into()
            .map_err(|_| ToolError::Unavailable)
    }

    fn bridge_request(
        &self,
        run: &HostRun,
        key: CallKey,
        _: armageddon_proto::RequestId,
        _: BridgeRequest,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        self.called(run, McpTool::BridgeRequest);
        let (hold, failed) = {
            let mut b = self.bridge();
            b.keys.push(key);
            let failed = b.fail > 0;
            b.fail = b.fail.saturating_sub(1);
            (b.hold.take(), failed)
        };
        Box::pin(async move {
            if let Some((reached, go)) = hold {
                reached.notify_one();
                go.notified().await;
            }
            if failed {
                return Err(ToolError::Unavailable);
            }
            Ok(Done {
                words: DoneWords::RequestSent,
                data: Data::from(json!({})),
            })
        })
    }

    fn pin_set(&self, run: &HostRun, _: CallKey, _: PinSet) -> BoxFuture<'_, ToolResult<Done>> {
        self.done(run, McpTool::PinSet, DoneWords::Pinned)
    }

    fn propose_action(
        &self,
        run: &HostRun,
        _: CallKey,
        a: ProposeAction,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        self.called(run, McpTool::ProposeAction);
        let kind = serde_json::to_value(&a.kind)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_default();
        let target = a
            .payload
            .get("in")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let mut g = self.store.lock();
        let words =
            match g.cards.iter_mut().find(|c| {
                c.pending && c.session == run.session && c.kind == kind && c.target == target
            }) {
                Some(c) => {
                    c.payload = a.payload;
                    c.workstream = a.workstream;
                    c.revisions += 1;
                    DoneWords::ProposalRevised
                }
                None => {
                    g.cards.push(Card {
                        session: run.session.clone(),
                        kind,
                        target,
                        workstream: a.workstream,
                        payload: a.payload,
                        pending: true,
                        revisions: 0,
                    });
                    DoneWords::ProposalSaved
                }
            };
        drop(g);
        Box::pin(async move {
            Ok(Done {
                words,
                data: Data::from(json!({})),
            })
        })
    }

    fn dropped(&self, run: &HostRun, tool: McpTool, _: Option<CallKey>) {
        self.called(run, tool);
    }
}

struct TerminalSignals {
    connected: tokio::sync::oneshot::Receiver<()>,
    ended: tokio::sync::oneshot::Receiver<crate::mcp::endpoint::End>,
}

/// A [`Launcher`] that writes each run's `--mcp-config` file, holding a secret of its own,
/// as the daemon's does; the file goes when the run's launch is dropped.
pub struct FakeLauncher {
    terminal: Mutex<Option<TerminalSignals>>,
    end: Mutex<Option<crate::mcp::endpoint::End>>,
    dir: PathBuf,
    secret: String,
    launched: Mutex<Vec<(LaunchFor, PathBuf)>>,
    fail: Mutex<Option<String>>,
}

impl FakeLauncher {
    /// Writes its files in `dir`, which must exist.
    pub fn new(dir: &Path) -> Self {
        let mut b = [0u8; 16];
        let _ = getrandom::fill(&mut b);
        Self {
            dir: dir.to_owned(),
            terminal: Mutex::default(),
            end: Mutex::default(),
            secret: b.iter().map(|x| format!("{x:02x}")).collect(),
            launched: Mutex::default(),
            fail: Mutex::default(),
        }
    }

    pub fn secret(&self) -> &str {
        &self.secret
    }

    /// Each launch, with its config file's path.
    pub fn launched(&self) -> Vec<(LaunchFor, PathBuf)> {
        self.launched
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Give the next endpoint independent connect and disconnect gates.
    pub fn terminal_next(
        &self,
    ) -> (
        tokio::sync::oneshot::Sender<()>,
        tokio::sync::oneshot::Sender<crate::mcp::endpoint::End>,
    ) {
        let (connect, connected) = tokio::sync::oneshot::channel();
        let (end, ended) = tokio::sync::oneshot::channel();
        *self.terminal.lock().unwrap_or_else(PoisonError::into_inner) =
            Some(TerminalSignals { connected, ended });
        (connect, end)
    }

    /// The next endpoint ends while its process is working.
    pub fn end_next(&self, end: crate::mcp::endpoint::End) {
        *self.end.lock().unwrap_or_else(PoisonError::into_inner) = Some(end);
    }

    /// The next launch fails with these words.
    pub fn fail_next(&self, why: &str) {
        *self.fail.lock().unwrap_or_else(PoisonError::into_inner) = Some(why.to_owned());
    }
}

impl Launcher for FakeLauncher {
    fn launch(&self, run: LaunchFor) -> BoxFuture<'_, Result<Launch, String>> {
        let failed = self
            .fail
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let made = match failed {
            Some(why) => Err(why),
            None => {
                let server = McpServer {
                    command: "/usr/bin/armctl".into(),
                    args: vec![
                        "mcp".into(),
                        "--socket".into(),
                        self.dir.join("ep.sock").display().to_string(),
                    ],
                    env: vec![(SECRET_ENV.to_owned(), self.secret.clone())],
                };
                McpConfigFile::write(&self.dir, &server)
                    .map_err(|e| e.to_string())
                    .map(|file| {
                        let path = file.path().to_owned();
                        self.launched
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .push((run.clone(), path.clone()));
                        let mut launch=Launch {
                            mcp_config: path,
                            hook: Some(HookCommand {
                                argv: vec![
                                    "/usr/bin/armctl".into(),
                                    "hook".into(),
                                    "--run".into(),
                                    run.session.to_string(),
                                ],
                            }),
                            worktree: (crate::roles::RoleSpec::of(run.role).dir
                                == crate::roles::DirKind::Worktree)
                                .then(|| {
                                    std::fs::canonicalize(&run.cwd)
                                        .unwrap_or_else(|_| run.cwd.clone())
                                }),
                            api_socket: None,
                            parent: Some(crate::mcp::endpoint::ParentPid::simulated()),
                            ended: match self
                                .end
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .take()
                            {
                                Some(end) => Box::pin(std::future::ready(end)),
                                None => Box::pin(std::future::pending()),
                            },
                            keep: Box::new(()),
                        };
                        if let Some(mut signals)=self.terminal.lock().unwrap_or_else(PoisonError::into_inner).take(){
                            launch.ended=Box::pin(async move{
                                use crate::mcp::endpoint::End;
                                tokio::select!{
                                    _=&mut signals.connected=>{drop(file); signals.ended.await.unwrap_or(End::Closed)}
                                    end=&mut signals.ended=>{drop(file);end.unwrap_or(End::NeverConnected)}
                                }
                            });
                        }else{
                            launch.keep=Box::new(file);
                        }
                        launch
                    })
            }
        };
        Box::pin(async move { made })
    }
}

/// The daemon's bridge requests: each asked again answers as set.
pub struct FakeRequests {
    answer: Reasked,
    asked: Mutex<Vec<(HostSessionId, BridgeWait)>>,
    /// Keys asked again that answer [`Reasked::Lost`], whatever `answer` is.
    lost: Mutex<Vec<String>>,
}

impl FakeRequests {
    pub fn new(answer: Reasked) -> Self {
        Self {
            answer,
            asked: Mutex::default(),
            lost: Mutex::default(),
        }
    }

    /// The wait with this key can't be asked again.
    pub fn lose(&self, key: &str) {
        self.lost
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(key.to_owned());
    }

    pub fn asked(&self) -> Vec<(HostSessionId, BridgeWait)> {
        self.asked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl Requests for FakeRequests {
    fn reask(&self, session: SessionRecord, wait: BridgeWait) -> BoxFuture<'_, Reasked> {
        self.asked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((session.id, wait.clone()));
        let lost = self
            .lost
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&wait.key);
        let a = if lost { Reasked::Lost } else { self.answer };
        Box::pin(async move { a })
    }
}
