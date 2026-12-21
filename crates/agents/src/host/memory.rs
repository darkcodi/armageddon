//! The host's parts for tests: an in-memory store, launcher, requests, and tools.

mod asks;
mod watched;

pub use asks::{RuleRow, RunRow};
pub use watched::{Base, Watched};

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use armageddon_proto::ids::{BridgeId, EventId, Ref};
use armageddon_proto::local_api::agents::asks::{Answer, AskRow};
use armageddon_proto::local_api::agents::transcript::{Entry, EntryWhat};
use armageddon_proto::local_api::ids::{AskId, PlaybookId, WorkstreamId, WorkstreamProposalId};
use armageddon_proto::time::Timestamp;
use serde_json::{Value, json};

use super::launch::{Launch, LaunchFor, Launcher};
use super::restart::{Reasked, Requests};
use super::store::{
    AskChanges, AskSaved, BridgeWait, CategorizeWrite, Current, FastLinkRule,
    FastLinkRuleTargetInput, FastLinkTarget, FastLinkWrite, HostSessionId, HostStore, IntakeStore,
    Interrupted, LiveSessionConfig, MAX_EVENTS_AFTER, NewAsk, RunOutcome, SessionRecord,
    StoreError, StoredEvent, UpsertFastLinkRule,
};
use super::tools::{DaemonTools, HostRun};
use crate::categorizer::{ActiveWorkstream, CategorizeAction, CategorizedEvent, PendingProposal};
use crate::mcp::catalogue::{
    BridgeRequest, EventsGet, EventsSearch, PinSet, ProposeAction, WorkstreamGet, WorkstreamNote,
};
use crate::mcp::endpoint::SECRET_ENV;
use crate::mcp::host::{PlaybookPermission, ToolResult};
use crate::mcp::{CallKey, Data, Done, DoneWords, RunRef, ToolError};
use crate::model::{AgentKind, McpTool};
use crate::runtime::BoxFuture;
use crate::spec::{McpConfigFile, McpServer};
use armageddon_proto::local_api::agents::SessionState;

/// A write the store took, in order.
#[derive(Debug, Clone, PartialEq)]
pub enum Write {
    Saved(Box<SessionRecord>),
    Appended(HostSessionId, Entry),
    Updated(HostSessionId, Entry),
}

/// A call held for a test: (`reached`, `go`).
pub type Hold = (Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>);

#[derive(Clone, Default)]
struct Inner {
    sessions: BTreeMap<HostSessionId, SessionRecord>,
    entries: BTreeMap<HostSessionId, Vec<Entry>>,
    next: u64,
    log: Vec<Write>,
    refuse: Option<String>,
    events: BTreeMap<i64, StoredEvent>,
    cursor: Option<i64>,
    categorize_writes: Vec<CategorizeWrite>,
    fast_link_rules: BTreeMap<String, FastLinkRule>,
    fast_link_writes: Vec<FastLinkWrite>,
    next_proposal: u64,
    events_after_calls: usize,
    active_workstreams: Vec<ActiveWorkstream>,
    pending_proposals: Vec<PendingProposal>,
    categorizer_notes: String,
    notified_workstreams: Vec<WorkstreamId>,
    armageddon_sent_calls: Vec<(BridgeId, EventId, Ref)>,
    live_configs: BTreeMap<HostSessionId, LiveSessionConfig>,
    runs: Vec<RunRow>,
    asks: Vec<asks::AskRec>,
    rules: Vec<RuleRow>,
    next_ask: u64,
    refusals: BTreeMap<&'static str, usize>,
    calls: Vec<(&'static str, tokio::time::Instant)>,
    _seen_ids: BTreeSet<String>,
}

/// An in-memory implementation of [`HostStore`] and [`IntakeStore`] for tests.
#[derive(Clone, Default)]
pub struct MemoryStore(Arc<Mutex<Inner>>);

impl MemoryStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn copy(&self) -> Self {
        Self(Arc::new(Mutex::new(self.lock().clone())))
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn log(&self) -> Vec<Write> {
        self.lock().log.clone()
    }

    pub fn record(&self, id: &HostSessionId) -> Option<SessionRecord> {
        self.lock().sessions.get(id).cloned()
    }

    pub fn entries(&self, id: &HostSessionId) -> Vec<Entry> {
        self.lock().entries.get(id).cloned().unwrap_or_default()
    }

    pub fn runs(&self) -> Vec<RunRow> {
        self.lock().runs.clone()
    }

    pub fn rules(&self) -> Vec<RuleRow> {
        self.lock().rules.clone()
    }

    pub fn asks(&self) -> Vec<AskRow> {
        let g = self.lock();
        g.asks.iter().map(|a| g.row(a)).collect()
    }

    pub fn set_live_config(&self, id: HostSessionId, cfg: LiveSessionConfig) {
        self.lock().live_configs.insert(id, cfg);
    }

    pub fn push_event(&self, seq: i64, ev: StoredEvent) {
        self.lock().events.insert(seq, ev);
    }

    pub fn set_cursor(&self, cursor: i64) {
        self.lock().cursor = Some(cursor);
    }

    pub fn cursor(&self) -> Option<i64> {
        self.lock().cursor
    }

    pub fn events_after_calls(&self) -> usize {
        self.lock().events_after_calls
    }

    pub fn seed_fast_link_rule(&self, rule: FastLinkRule) {
        self.lock()
            .fast_link_rules
            .insert(rule.rule_key.clone(), rule);
    }

    pub fn fast_link_rules(&self) -> Vec<FastLinkRule> {
        self.lock().fast_link_rules.values().cloned().collect()
    }

    pub fn fast_link_writes(&self) -> Vec<FastLinkWrite> {
        self.lock().fast_link_writes.clone()
    }

    pub fn set_active_workstreams(&self, ws: Vec<ActiveWorkstream>) {
        self.lock().active_workstreams = ws;
    }

    pub fn set_pending_proposals(&self, props: Vec<PendingProposal>) {
        self.lock().pending_proposals = props;
    }

    pub fn set_categorizer_notes(&self, notes: impl Into<String>) {
        self.lock().categorizer_notes = notes.into();
    }

    pub fn categorize_writes(&self) -> Vec<CategorizeWrite> {
        self.lock().categorize_writes.clone()
    }

    pub fn notified_workstreams(&self) -> Vec<WorkstreamId> {
        self.lock().notified_workstreams.clone()
    }

    pub fn refuse_all(&self, msg: impl Into<String>) {
        self.lock().refuse = Some(msg.into());
    }

    /// Puts a session in as a daemon that stopped left it.
    pub fn seed(&self, record: SessionRecord) {
        self.lock().sessions.insert(record.id.clone(), record);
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

    /// Refuses every write from now on.
    pub fn refuse(&self, why: &str) {
        self.lock().refuse = Some(why.to_owned());
    }

    /// Takes writes again.
    pub fn accept(&self) {
        self.lock().refuse = None;
    }

    fn tx<T>(
        &self,
        call: &'static str,
        f: impl FnOnce(&mut Inner) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        let mut g = self.lock();
        g.calls.push((call, tokio::time::Instant::now()));
        if let Some(msg) = &g.refuse {
            return Err(StoreError::Failed(msg.clone()));
        }
        if let Some(n) = g.refusals.get_mut(call)
            && *n > 0
        {
            *n -= 1;
            return Err(StoreError::Failed(format!("refused {call}")));
        }
        let mut t = g.clone();
        let out = f(&mut t)?;
        *g = t;
        Ok(out)
    }

    fn err_if_refused(&self, name: &'static str) -> Result<(), StoreError> {
        self.tx(name, |_| Ok(()))
    }
}

fn next_ulid_id(prefix: &str, n: u64) -> String {
    let body = format!("{n:026}");
    format!("{prefix}{body}")
}

impl HostStore for MemoryStore {
    fn new_id(&self) -> Result<HostSessionId, StoreError> {
        let mut g = self.lock();
        g.next += 1;
        let s = next_ulid_id("ses_", g.next);
        s.parse().map_err(|e| StoreError::Failed(format!("{e}")))
    }

    fn session(
        &self,
        id: HostSessionId,
    ) -> BoxFuture<'_, Result<Option<SessionRecord>, StoreError>> {
        let got = self.lock().sessions.get(&id).cloned();
        Box::pin(async move { Ok(got) })
    }

    fn save(
        &self,
        record: SessionRecord,
        at: Timestamp,
    ) -> BoxFuture<'_, Result<AskChanges, StoreError>> {
        let r = self.tx("save", |g| g.save(record, at));
        Box::pin(async move { r })
    }

    fn append(
        &self,
        id: HostSessionId,
        at: Timestamp,
        what: EntryWhat,
    ) -> BoxFuture<'_, Result<u64, StoreError>> {
        let r = self.err_if_refused("append").map(|()| {
            let mut g = self.lock();
            let list = g.entries.entry(id.clone()).or_default();
            let n = list.len() as u64 + 1;
            let entry = Entry { n, at, what };
            list.push(entry.clone());
            g.log.push(Write::Appended(id, entry));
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
        let r = self.err_if_refused("update").and_then(|()| {
            let mut g = self.lock();
            let list = g
                .entries
                .get_mut(&id)
                .ok_or_else(|| StoreError::NotFound(id.as_str().to_owned()))?;
            let entry = list
                .iter_mut()
                .find(|e| e.n == n)
                .ok_or_else(|| StoreError::NotFound(format!("entry {n}")))?;
            entry.what = what;
            let cloned = entry.clone();
            g.log.push(Write::Updated(id, cloned));
            Ok(())
        });
        Box::pin(async move { r })
    }

    fn open_sessions(&self) -> BoxFuture<'_, Result<Vec<SessionRecord>, StoreError>> {
        let open: Vec<SessionRecord> = self
            .lock()
            .sessions
            .values()
            .filter(|r| !r.state.ended())
            .cloned()
            .collect();
        Box::pin(async move { Ok(open) })
    }

    fn live_session_config(
        &self,
        id: HostSessionId,
    ) -> BoxFuture<'_, Result<Option<LiveSessionConfig>, StoreError>> {
        let cfg = self.lock().live_configs.get(&id).cloned();
        Box::pin(async move { Ok(cfg) })
    }

    fn start_run(
        &self,
        session: HostSessionId,
        run: RunRef,
        at: Timestamp,
    ) -> BoxFuture<'_, Result<u32, StoreError>> {
        let r = self.tx("start_run", |g| g.start_run(&session, &run, at));
        Box::pin(async move { r })
    }

    fn end_run(
        &self,
        session: HostSessionId,
        outcome: RunOutcome,
        at: Timestamp,
        next: Option<SessionRecord>,
    ) -> BoxFuture<'_, Result<AskChanges, StoreError>> {
        let r = self.tx("end_run", |g| {
            g.end_run(&session, outcome, at, next.as_ref())
        });
        Box::pin(async move { r })
    }

    fn interrupt_runs(&self) -> BoxFuture<'_, Result<Interrupted, StoreError>> {
        let r = self.tx("interrupt_runs", |g| Ok(g.interrupt_runs()));
        Box::pin(async move { r })
    }

    fn new_ask_id(&self) -> Result<AskId, StoreError> {
        let mut g = self.lock();
        g.next_ask += 1;
        let s = next_ulid_id("ask_", g.next_ask);
        s.parse().map_err(|e| StoreError::Failed(format!("{e}")))
    }

    fn ask(
        &self,
        a: NewAsk,
        next: Option<SessionRecord>,
    ) -> BoxFuture<'_, Result<AskSaved, StoreError>> {
        let r = self.tx("ask", |g| g.ask(&a, next.as_ref()));
        Box::pin(async move { r })
    }

    fn answer_ask(
        &self,
        id: AskId,
        answer: Answer,
        at: Timestamp,
        next: SessionRecord,
    ) -> BoxFuture<'_, Result<AskSaved, StoreError>> {
        let r = self.tx("answer_ask", |g| g.answer_ask(&id, &answer, at, &next));
        Box::pin(async move { r })
    }

    fn withdraw_ask(
        &self,
        id: AskId,
        at: Timestamp,
        next: Option<SessionRecord>,
    ) -> BoxFuture<'_, Result<AskSaved, StoreError>> {
        let r = self.tx("withdraw_ask", |g| g.end_ask(&id, false, at, next.as_ref()));
        Box::pin(async move { r })
    }

    fn expire_ask(
        &self,
        id: AskId,
        at: Timestamp,
        next: Option<SessionRecord>,
    ) -> BoxFuture<'_, Result<AskSaved, StoreError>> {
        let r = self.tx("expire_ask", |g| g.end_ask(&id, true, at, next.as_ref()));
        Box::pin(async move { r })
    }

    fn ask_row(&self, id: AskId) -> BoxFuture<'_, Result<Option<AskRow>, StoreError>> {
        let row = self.lock().ask_row(&id);
        Box::pin(async move { Ok(row) })
    }

    fn agent_rules(
        &self,
        workstream: WorkstreamId,
        kind: AgentKind,
    ) -> BoxFuture<'_, Result<Vec<String>, StoreError>> {
        let rules = self.lock().agent_rules(&workstream, kind);
        Box::pin(async move { Ok(rules) })
    }
}

impl Inner {
    fn apply_decisions(&mut self, decisions: &[CategorizedEvent]) {
        if decisions.is_empty() {
            return;
        }
        let mut by_key: BTreeMap<(&BridgeId, &EventId), &CategorizedEvent> = BTreeMap::new();
        for d in decisions {
            by_key.insert((&d.key.bridge, &d.key.id), d);
        }
        for ev in self.events.values_mut() {
            if let Some(d) = by_key.get(&(&ev.bridge, &ev.event.id)) {
                ev.already_categorized = true;
                if d.action == CategorizeAction::Link {
                    for raw in &d.workstream_ids {
                        if let Ok(ws_id) = raw.parse::<WorkstreamId>()
                            && !ev.workstreams.contains(&ws_id)
                        {
                            ev.workstreams.push(ws_id);
                        }
                    }
                }
            }
        }
    }

    fn apply_fast_link_rules(
        &mut self,
        rules: &[UpsertFastLinkRule],
        allow_new_proposals: bool,
    ) -> Result<(), StoreError> {
        let mut temp_map: BTreeMap<String, WorkstreamProposalId> = BTreeMap::new();
        let mut resolved: Vec<FastLinkRule> = Vec::with_capacity(rules.len());
        let mut next_prop = self.next_proposal;
        for rule in rules {
            if !crate::categorizer::cluster::is_splunk_subject(&rule.subject) {
                continue;
            }
            let target = match &rule.target {
                FastLinkRuleTargetInput::Workstreams(ids) => {
                    if ids.is_empty() {
                        continue;
                    }
                    FastLinkTarget::Workstreams(ids.clone())
                }
                FastLinkRuleTargetInput::Proposal(pid) => FastLinkTarget::Proposal(pid.clone()),
                FastLinkRuleTargetInput::NewProposal { temp_key } => {
                    if !allow_new_proposals {
                        return Err(StoreError::Failed(
                            "fast links cannot create new proposals".into(),
                        ));
                    }
                    let pid = match temp_map.get(temp_key) {
                        Some(existing) => existing.clone(),
                        None => {
                            next_prop += 1;
                            let raw = format!("wsp_01JFW{next_prop:021}");
                            let created: WorkstreamProposalId = raw
                                .parse()
                                .map_err(|e| StoreError::Failed(format!("{e}")))?;
                            temp_map.insert(temp_key.clone(), created.clone());
                            created
                        }
                    };
                    FastLinkTarget::Proposal(pid)
                }
                FastLinkRuleTargetInput::Discard => FastLinkTarget::Discard,
            };
            resolved.push(FastLinkRule {
                rule_key: rule.rule_key.clone(),
                bridge: rule.bridge.clone(),
                event_kind: rule.event_kind.clone(),
                subject: rule.subject.clone(),
                meta_key: rule.meta_key.clone(),
                token_len: rule.token_len,
                template: rule.template.clone(),
                target,
            });
        }
        self.next_proposal = next_prop;
        for rule in resolved {
            self.fast_link_rules.insert(rule.rule_key.clone(), rule);
        }
        Ok(())
    }
}

impl IntakeStore for MemoryStore {
    fn begin_intake(&self) -> BoxFuture<'_, Result<i64, StoreError>> {
        let cursor = {
            let mut g = self.lock();
            match g.cursor {
                Some(c) => c,
                None => {
                    let newest = g.events.keys().next_back().copied().unwrap_or(0);
                    g.cursor = Some(newest);
                    newest
                }
            }
        };
        Box::pin(async move { Ok(cursor) })
    }

    fn events_after(
        &self,
        cursor: i64,
        limit: usize,
    ) -> BoxFuture<'_, Result<Vec<(i64, StoredEvent)>, StoreError>> {
        let take = limit.min(MAX_EVENTS_AFTER);
        let items: Vec<(i64, StoredEvent)> = {
            let mut g = self.lock();
            g.events_after_calls += 1;
            g.events
                .range((cursor + 1)..)
                .take(take)
                .map(|(k, v)| (*k, v.clone()))
                .collect()
        };
        Box::pin(async move { Ok(items) })
    }

    fn current(&self, seqs: Vec<i64>) -> BoxFuture<'_, Result<Vec<Current>, StoreError>> {
        let g = self.lock();
        let out = seqs
            .into_iter()
            .filter_map(|seq| {
                g.events.get(&seq).map(|e| Current {
                    seq,
                    answered: e.answered,
                    history: e.history,
                    sent_by_armageddon: e.sent_by_armageddon,
                })
            })
            .collect();
        Box::pin(async move { Ok(out) })
    }

    fn active_workstreams(&self) -> BoxFuture<'_, Result<Vec<ActiveWorkstream>, StoreError>> {
        let ws = self.lock().active_workstreams.clone();
        Box::pin(async move { Ok(ws) })
    }

    fn pending_proposals(&self) -> BoxFuture<'_, Result<Vec<PendingProposal>, StoreError>> {
        let p = self.lock().pending_proposals.clone();
        Box::pin(async move { Ok(p) })
    }

    fn categorizer_notes(&self) -> BoxFuture<'_, Result<String, StoreError>> {
        let notes = self.lock().categorizer_notes.clone();
        Box::pin(async move { Ok(notes) })
    }

    fn active_fast_link_rules(
        &self,
        _at: Timestamp,
    ) -> BoxFuture<'_, Result<Vec<FastLinkRule>, StoreError>> {
        let rules = self
            .lock()
            .fast_link_rules
            .values()
            .filter(|r| crate::categorizer::cluster::is_splunk_subject(&r.subject))
            .cloned()
            .collect();
        Box::pin(async move { Ok(rules) })
    }

    fn apply_fast_links(&self, write: FastLinkWrite) -> BoxFuture<'_, Result<(), StoreError>> {
        let mut g = self.lock();
        if let Some(through) = write.through
            && let Some(c) = g.cursor
            && through <= c
        {
            return Box::pin(async move {
                Err(StoreError::Conflict("cursor would not advance".into()))
            });
        }
        if let Err(e) = g.apply_fast_link_rules(&write.rules, false) {
            return Box::pin(async move { Err(e) });
        }
        g.apply_decisions(&write.decisions);
        if let Some(through) = write.through {
            g.cursor = Some(through);
        }
        g.fast_link_writes.push(write);
        Box::pin(async { Ok(()) })
    }

    fn record_categorize(&self, write: CategorizeWrite) -> BoxFuture<'_, Result<(), StoreError>> {
        let mut g = self.lock();
        if let Some(c) = g.cursor
            && write.through <= c
        {
            return Box::pin(async move {
                Err(StoreError::Conflict("cursor would not advance".into()))
            });
        }
        if let Err(e) = g.apply_fast_link_rules(&write.fast_link_rules, true) {
            return Box::pin(async move { Err(e) });
        }
        g.apply_decisions(&write.decisions);
        g.cursor = Some(write.through);
        g.categorize_writes.push(write);
        Box::pin(async { Ok(()) })
    }

    fn notify_linked_workstreams(
        &self,
        workstreams: Vec<WorkstreamId>,
    ) -> BoxFuture<'_, Result<(), StoreError>> {
        self.lock().notified_workstreams.extend(workstreams);
        Box::pin(async { Ok(()) })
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
        Box::pin(async { Ok(()) })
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
                        let write_dirs = run.write_dirs.clone();
                        let deny_read = run.deny_read.clone();
                        let effective = crate::roles::EffectiveTools::resolve(
                            run.kind,
                            run.capability,
                            &run.tool_policy,
                            &run.active_mcps,
                        );
                        let mut launch = Launch {
                            mcp_config: path,
                            hook: Some(crate::mcp::hook::command_with_extras(
                                "armctl",
                                run.kind,
                                run.capability,
                                &write_dirs,
                                &deny_read,
                                None,
                                &effective.extra_builtins(),
                                &effective.extra_mcp_names(),
                            )),
                            write_dirs,
                            deny_read,
                            tool_policy: run.tool_policy.clone(),
                            active_mcps: run.active_mcps.clone(),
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
                        if let Some(mut signals) = self
                            .terminal
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .take()
                        {
                            launch.ended = Box::pin(async move {
                                use crate::mcp::endpoint::End;
                                tokio::select! {
                                    _ = &mut signals.connected => {
                                        drop(file);
                                        signals.ended.await.unwrap_or(End::Closed)
                                    }
                                    end = &mut signals.ended => {
                                        drop(file);
                                        end.unwrap_or(End::NeverConnected)
                                    }
                                }
                            });
                        } else {
                            launch.keep = Box::new(file);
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
            .iter()
            .any(|k| k == &wait.key);
        let answer = if lost { Reasked::Lost } else { self.answer };
        Box::pin(async move { answer })
    }
}

#[derive(Default)]
struct FakeBridge {
    hold: Option<Hold>,
    fail: usize,
    keys: Vec<CallKey>,
}

/// A fake `DaemonTools` implementation for tests.
#[derive(Clone)]
pub struct FakeTools {
    _store: MemoryStore,
    playbooks: Arc<Mutex<BTreeMap<PlaybookId, PlaybookPermission>>>,
    next_req: Arc<Mutex<u64>>,
    calls: Arc<Mutex<Vec<(HostRun, McpTool)>>>,
    bridge: Arc<Mutex<FakeBridge>>,
}

impl FakeTools {
    pub fn new(store: MemoryStore) -> Self {
        Self {
            _store: store,
            playbooks: Arc::default(),
            next_req: Arc::default(),
            calls: Arc::default(),
            bridge: Arc::default(),
        }
    }

    pub fn set_playbook(&self, id: PlaybookId, perm: PlaybookPermission) {
        self.playbooks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id, perm);
    }

    fn bridge(&self) -> MutexGuard<'_, FakeBridge> {
        self.bridge.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn hold_bridge(&self) -> Hold {
        let hold: Hold = (Arc::default(), Arc::default());
        self.bridge().hold = Some(hold.clone());
        hold
    }

    pub fn fail_bridge(&self, n: usize) {
        self.bridge().fail = n;
    }

    pub fn bridge_keys(&self) -> Vec<CallKey> {
        self.bridge().keys.clone()
    }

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
}

impl DaemonTools for FakeTools {
    fn playbook_permission(
        &self,
        playbook_id: PlaybookId,
    ) -> BoxFuture<'_, Option<PlaybookPermission>> {
        let p = self
            .playbooks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&playbook_id)
            .copied();
        Box::pin(async move { p })
    }

    fn events_search(&self, run: &HostRun, _a: EventsSearch) -> BoxFuture<'_, ToolResult<Data>> {
        self.called(run, McpTool::EventsSearch);
        Box::pin(async { Ok(Data::from(json!({"events": [], "more": false}))) })
    }

    fn events_get(&self, run: &HostRun, _a: EventsGet) -> BoxFuture<'_, ToolResult<Data>> {
        self.called(run, McpTool::EventsGet);
        Box::pin(async { Ok(Data::from(json!({"events": [], "missing": []}))) })
    }

    fn workstream_get(&self, run: &HostRun, _a: WorkstreamGet) -> BoxFuture<'_, ToolResult<Data>> {
        self.called(run, McpTool::WorkstreamGet);
        Box::pin(async { Ok(Data::from(json!({"workstream": null}))) })
    }

    fn workstream_note(
        &self,
        run: &HostRun,
        key: CallKey,
        _a: WorkstreamNote,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        self.called(run, McpTool::WorkstreamNote);
        let r = run.once(key, || {
            Ok(Done {
                words: DoneWords::NoteAdded,
                data: Data::from(json!({})),
            })
        });
        Box::pin(async move { r })
    }

    fn new_request(&self) -> ToolResult<armageddon_proto::RequestId> {
        let mut n = self.next_req.lock().unwrap_or_else(PoisonError::into_inner);
        *n += 1;
        format!("req_{n:026}")
            .parse()
            .map_err(|_| ToolError::Unavailable)
    }

    fn bridge_request(
        &self,
        run: &HostRun,
        key: CallKey,
        request: armageddon_proto::RequestId,
        _a: BridgeRequest,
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
                data: Data::from(json!({"request": request.as_str()})),
            })
        })
    }

    fn pin_set(&self, run: &HostRun, key: CallKey, _a: PinSet) -> BoxFuture<'_, ToolResult<Done>> {
        self.called(run, McpTool::PinSet);
        let r = run.once(key, || {
            Ok(Done {
                words: DoneWords::Pinned,
                data: Data::from(json!({})),
            })
        });
        Box::pin(async move { r })
    }

    fn propose_action(
        &self,
        run: &HostRun,
        key: CallKey,
        _a: ProposeAction,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        self.called(run, McpTool::ProposeAction);
        let r = run.once(key, || {
            Ok(Done {
                words: DoneWords::ProposalSaved,
                data: Data::from(Value::Object(Default::default())),
            })
        });
        Box::pin(async move { r })
    }

    fn dropped(&self, run: &HostRun, tool: McpTool, _key: Option<CallKey>) {
        self.called(run, tool);
    }
}
