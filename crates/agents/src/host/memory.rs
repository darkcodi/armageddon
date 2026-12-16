//! The host's parts for tests: a store in memory that keeps every write in order (and the
//! intake's events, cursor and triages), a launcher that writes a real `--mcp-config` file
//! with a secret, the daemon's bridge requests, and its tools ([`FakeTools`]), whose
//! proposals make the store's cards.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use armageddon_proto::Event;
use armageddon_proto::hello::Account;
use armageddon_proto::ids::{BridgeId, Ref};
use armageddon_proto::time::Timestamp;
use serde_json::{Map, Value, json};

use super::launch::{Launch, LaunchFor, Launcher};
use super::restart::{Reasked, Requests};
use super::store::{
    BridgeWait, HostSessionId, HostStore, IntakeStore, MAX_EVENTS_AFTER, SessionRecord, StoreError,
    StoredEvent, ThreadKey, TriageWrite,
};
use super::tools::{DaemonTools, HostRun};
use crate::mcp::catalogue::{
    AskUser, BridgeRequest, EventsGet, EventsSearch, PinSet, ProposeAction, WorkstreamGet,
    WorkstreamNote,
};
use crate::mcp::endpoint::SECRET_ENV;
use crate::mcp::host::ToolResult;
use crate::mcp::{CallKey, Data, Done, DoneWords};
use crate::model::McpTool;
use crate::runtime::BoxFuture;
use crate::spec::{HookCommand, McpConfigFile, McpServer};
use armageddon_proto::local_api::agents::SessionState;
use armageddon_proto::local_api::agents::transcript::{Entry, EntryWhat};

/// A write the store took, in order.
#[derive(Debug, Clone, PartialEq)]
pub enum Write {
    Saved(Box<SessionRecord>),
    Appended(HostSessionId, Entry),
    Updated(HostSessionId, Entry),
}

#[derive(Clone, Default)]
struct Inner {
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
}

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
        let r = self.record(&id);
        Box::pin(async move { Ok(r) })
    }

    fn save(&self, record: SessionRecord) -> BoxFuture<'_, Result<(), StoreError>> {
        let r = self.writing().and_then(|mut g| {
            if let Some(thread) = &record.setup.thread {
                if let Some(current) = g.busy_once.take_if(|c| *c != record.id) {
                    return Err(StoreError::DrafterBusy { current });
                }
                // One current drafter per thread, as core's unique index keeps it.
                if g.current(&record)
                    && let Some(current) = g.drafter_of(thread)
                    && current != record.id
                {
                    return Err(StoreError::DrafterBusy { current });
                }
            }
            g.log.push(Write::Saved(Box::new(record.clone())));
            g.sessions.insert(record.id.clone(), record);
            Ok(())
        });
        Box::pin(async move { r })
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
}

/// The daemon's tools for tests: proposals make the store's cards (a revision while one is
/// pending), every other tool answers at once with nothing.
#[derive(Clone)]
pub struct FakeTools {
    store: MemoryStore,
    calls: Arc<Mutex<Vec<(HostRun, McpTool)>>>,
}

impl FakeTools {
    pub fn new(store: MemoryStore) -> Self {
        Self {
            store,
            calls: Arc::default(),
        }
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

    fn bridge_request(
        &self,
        run: &HostRun,
        _: CallKey,
        _: BridgeRequest,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        self.done(run, McpTool::BridgeRequest, DoneWords::RequestSent)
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

    fn ask_user(&self, run: &HostRun, _: CallKey, _: AskUser) -> BoxFuture<'_, ToolResult<Done>> {
        self.done(run, McpTool::AskUser, DoneWords::Asked)
    }

    fn dropped(&self, run: &HostRun, tool: McpTool, _: Option<CallKey>) {
        self.called(run, tool);
    }
}

/// A [`Launcher`] that writes each run's `--mcp-config` file, holding a secret of its own,
/// as the daemon's does; the file goes when the run's launch is dropped.
pub struct FakeLauncher {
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
                        Launch {
                            mcp_config: path,
                            hook: Some(HookCommand {
                                argv: vec![
                                    "/usr/bin/armctl".into(),
                                    "hook".into(),
                                    "--run".into(),
                                    run.session.to_string(),
                                ],
                            }),
                            parent: None,
                            keep: Box::new(file),
                        }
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
}

impl FakeRequests {
    pub fn new(answer: Reasked) -> Self {
        Self {
            answer,
            asked: Mutex::default(),
        }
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
            .push((session.id, wait));
        let a = self.answer;
        Box::pin(async move { a })
    }
}
