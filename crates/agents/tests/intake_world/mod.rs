//! The intake's test world, shared by the intake's test binaries: a daemon's host and intake
//! on a MemoryStore, with FakeRuntime drafters, FakeInference and FakeTools.
#![allow(
    dead_code,
    unused_imports,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic
)]

pub use std::sync::Arc;
pub use std::time::Duration;

pub use crate::common::*;
pub use armageddon_agents::fake::{
    FakeInference, FakeRuntime, Gate, HostAction, ManualWall, Record, Script, Step,
};
pub use armageddon_agents::governor::{GovernedRuntime, Governor, Limit, Limits, MemoryLedger};
pub use armageddon_agents::host::memory::{FakeLauncher, FakeRequests, FakeTools, MemoryStore};
pub use armageddon_agents::host::{Backoff, PermissionParts, SettingsSource};
pub use armageddon_agents::host::{
    BudgetVerdict, DrafterConfig, EventWorkstream, Host, HostError, HostSessionId, Intake,
    IntakeParts, Parts, Reasked, RecordedDecision, SessionRecord, StoredEvent, ThreadKey, Turn,
};
pub use armageddon_agents::mcp::catalogue::ProposeAction;
pub use armageddon_agents::mcp::{CallKey, DoneWords, Proposes, RunRef, ToolHost};
pub use armageddon_agents::model::McpTool;
pub use armageddon_agents::permissions::{PermissionConfig, PreAllowed};
pub use armageddon_agents::triage::{CollectorTiming, OpenWork, OpenWorkstream, TriageConfig};
pub use armageddon_agents::{AgentEvent, Role, RunResult};
pub use armageddon_proto::Event;
pub use armageddon_proto::ids::{BridgeId, Ref};
pub use armageddon_proto::local_api::agents::SessionState;
pub use armageddon_proto::local_api::ids::{ModelName, PlaybookId, WorkstreamId};
pub use armageddon_proto::local_api::playbooks::{Playbook, PlaybookBudget};
pub use armageddon_proto::local_api::triage::{TriageOutcome, WorkstreamDecision};
pub use jiff::tz::TimeZone;
pub use serde_json::{Value, json};

pub const PAUSED_BOUND: Duration = Duration::from_secs(600);
pub const WS: &str = "ws_01JFZ0000000000000000000WS";
pub const PB_REPLY: &str = "pb_01JFQ000000000000000000001";
pub const PB_TRIAGE_ONLY: &str = "pb_01JFQ000000000000000000002";
pub const THREAD_A: &str = "slack:thread:C0123:1734259000.000050";
pub const THREAD_B: &str = "slack:thread:C0123:1734260000.000050";

pub struct World {
    pub host: Host,
    pub intake: Intake,
    pub store: MemoryStore,
    pub record: Record,
    pub ledger: MemoryLedger,
    pub launcher: Arc<FakeLauncher>,
    pub inference: FakeInference,
    pub tools: FakeTools,
    pub _dir: tempfile::TempDir,
}

pub fn roomy() -> Limits {
    Role::ALL
        .iter()
        .fold(Limits::new(Limit::new(6).per_day(25.0)), |l, r| {
            l.with(*r, Limit::new(3).per_day(10.0))
        })
}

/// A daemon on `store`: its host (the restart rule run) and its intake, told how far the
/// store's events go.
pub async fn world(store: MemoryStore, scripts: Vec<Script>, answers: Vec<Value>) -> World {
    configured(
        store,
        scripts,
        answers,
        None,
        armageddon_agents::triage::MAX_EVENTS,
    )
    .await
}

pub async fn configured(
    store: MemoryStore,
    scripts: Vec<Script>,
    answers: Vec<Value>,
    settings: Option<SettingsSource>,
    max_events: usize,
) -> World {
    configured_with_timing(store, scripts, answers, settings, max_events, None).await
}

pub async fn world_with_timing(
    store: MemoryStore,
    scripts: Vec<Script>,
    answers: Vec<Value>,
    timing: tokio::sync::watch::Receiver<CollectorTiming>,
) -> World {
    configured_with_timing(
        store,
        scripts,
        answers,
        None,
        armageddon_agents::triage::MAX_EVENTS,
        Some(timing),
    )
    .await
}

pub async fn configured_with_timing(
    store: MemoryStore,
    scripts: Vec<Script>,
    answers: Vec<Value>,
    settings: Option<SettingsSource>,
    max_events: usize,
    timing: Option<tokio::sync::watch::Receiver<CollectorTiming>>,
) -> World {
    configured_full(
        store,
        scripts,
        answers,
        settings,
        max_events,
        timing,
        roomy(),
    )
    .await
}

pub async fn world_with_limits(
    store: MemoryStore,
    scripts: Vec<Script>,
    answers: Vec<Value>,
    limits: Limits,
) -> World {
    configured_full(
        store,
        scripts,
        answers,
        None,
        armageddon_agents::triage::MAX_EVENTS,
        None,
        limits,
    )
    .await
}

pub async fn configured_full(
    store: MemoryStore,
    scripts: Vec<Script>,
    answers: Vec<Value>,
    settings: Option<SettingsSource>,
    max_events: usize,
    timing: Option<tokio::sync::watch::Receiver<CollectorTiming>>,
    limits: Limits,
) -> World {
    let wall = ManualWall::new("2026-12-15T09:30:00Z".parse().unwrap(), TimeZone::UTC);
    let ledger = MemoryLedger::default();
    let gov = Governor::open(limits, Arc::new(ledger.clone()), Arc::new(wall.clone()))
        .await
        .unwrap();
    let fake = FakeRuntime::new(scripts);
    let record = fake.record();
    let dir = tempfile::tempdir().unwrap();
    let launcher = Arc::new(FakeLauncher::new(dir.path()));
    let tools = FakeTools::new(store.clone());
    let parts = Parts {
        store: Arc::new(store.clone()),
        runtime: Arc::new(GovernedRuntime::new(fake, gov)),
        launcher: launcher.clone(),
        requests: Arc::new(FakeRequests::new(Reasked::Lost)),
        wall: Arc::new(wall.clone()),
        tools: Arc::new(tools.clone()),
        permissions: PermissionParts {
            config: PermissionConfig::new(std::time::Duration::from_secs(3600)),
            pre_allowed: Arc::new(|| Box::pin(async { PreAllowed::none() })),
            backoff: Backoff {
                first: Duration::from_millis(20),
                most: Duration::from_millis(100),
            },
        },
    };
    let host = w(async {
        match settings {
            Some(s) => Host::open_with_settings(parts, s).await,
            None => Host::open(parts).await,
        }
    })
    .await
    .unwrap();
    let inference = FakeInference::new(answers.into_iter().map(FakeInference::value));
    let intake = Intake::start_with_timing(
        host.clone(),
        IntakeParts {
            store: Arc::new(store.clone()),
            inference: Arc::new(inference.clone()),
            triage: TriageConfig {
                max_events,
                ..TriageConfig::new(dir.path().to_owned())
            },
            drafter: DrafterConfig {
                cwd: "/data/drafters".into(),
                model: None,
                budget_usd: Some(0.5),
            },
            wall: Arc::new(wall),
        },
        timing,
    );
    // Its cursor set: events stored from here on are after it.
    within(BOUND, "the intake to begin", async {
        while store.cursor().is_none() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await;
    let x = World {
        host,
        intake,
        store,
        record,
        ledger,
        launcher,
        inference,
        tools,
        _dir: dir,
    };
    x.signal();
    x
}

impl World {
    /// The daemon says how far the stored events go.
    pub fn signal(&self) {
        let newest = self.store.store_event_count();
        self.intake.stored(newest);
    }

    pub fn add(&self, e: StoredEvent) -> i64 {
        let seq = self.store.store_event(e);
        self.intake.stored(seq);
        seq
    }

    pub fn sent(&self) -> Vec<String> {
        self.record
            .actions()
            .into_iter()
            .filter_map(|a| match a {
                HostAction::Sent(t) => Some(t),
                _ => None,
            })
            .collect()
    }

    pub fn starts(&self) -> Vec<bool> {
        self.record
            .actions()
            .into_iter()
            .filter_map(|a| match a {
                HostAction::Started { resumed, .. } => Some(resumed),
                _ => None,
            })
            .collect()
    }

    pub fn drafters(&self) -> Vec<SessionRecord> {
        self.store.sessions()
    }

    /// Waits for `done`, up to ten minutes of the paused clock: past the collector's debounce
    /// and cooldown, and still a few milliseconds of real time.
    pub async fn until(&self, what: &str, done: impl Fn(&World) -> bool) {
        within(PAUSED_BOUND, what, async {
            while !done(self) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
    }

    /// The `n`th run's tools, as its endpoint's server would call them.
    pub fn run_tools(&self, n: usize) -> (RunRef, Arc<dyn ToolHost>) {
        let l = &self.launcher.launched()[n].0;
        (l.run.clone(), Arc::clone(&l.tools))
    }

    /// Run `n` proposes a reply in `in_`, naming a workstream of the model's own.
    pub async fn propose(&self, n: usize, in_: &str, text: &str) -> DoneWords {
        let (run, tools) = self.run_tools(n);
        let a: ProposeAction = serde_json::from_value(json!({
            "bridge": "slack",
            "kind": "message.reply",
            "payload": {"in": in_, "text": text},
            "why_now": "Dana asked.",
            "sources": [{"bridge": "slack", "id": in_}],
            "workstream": "elsewhere",
        }))
        .unwrap();
        let key = CallKey::of(&run, McpTool::ProposeAction, &json!({"text": text})).unwrap();
        w(tools.propose_action(&run, key, a)).await.unwrap().words
    }
}

pub fn slack() -> BridgeId {
    BridgeId::try_from("slack").unwrap()
}

pub fn ws() -> WorkstreamId {
    WorkstreamId::try_from(WS).unwrap()
}

/// A message in `thread`, `n` minutes after 09:00.
pub fn message(n: u32, thread: &str, kind: &str, text: &str) -> Event {
    serde_json::from_value(json!({
        "id": format!("slack:msg:C0123:17342590{n:02}.000100"),
        "kind": kind,
        "occurred_at": format!("2026-12-15T09:{n:02}:00Z"),
        "scope": "channel:C0123",
        "subject": thread,
        "text": text,
        "actor": {"id": "U0D", "name": "dana"},
        "mentions_me": true,
    }))
    .unwrap()
}

pub fn stored(event: Event) -> StoredEvent {
    StoredEvent {
        bridge: slack(),
        event,
        revision: 1,
        workstream: Some(EventWorkstream {
            id: ws(),
            title: "Release 2.31".into(),
        }),
        answered: false,
        history: false,
        sent_by_armageddon: false,
    }
}

pub fn reply_playbook() -> Playbook {
    Playbook {
        id: PlaybookId::try_from(PB_REPLY).unwrap(),
        name: "Reply".into(),
        enabled: true,
        when: "Someone asks you a question that needs a reply.".into(),
        do_instructions: "Draft a concise reply and propose it using a write tool.".into(),
        model: ModelName::try_from("sonnet").unwrap(),
        budget: PlaybookBudget {
            per_run_micros: Some(500_000),
            max_runs_per_hour: 10,
            max_open_per_subject: 1,
        },
        preset: None,
        created_at: "2026-12-15T00:00:00Z".parse().unwrap(),
        updated_at: "2026-12-15T00:00:00Z".parse().unwrap(),
    }
}

pub fn triage_only_playbook() -> Playbook {
    Playbook {
        id: PlaybookId::try_from(PB_TRIAGE_ONLY).unwrap(),
        name: "Track only".into(),
        enabled: true,
        when: "Worth tracking as a workstream without starting an agent run.".into(),
        do_instructions: String::new(),
        model: ModelName::try_from("haiku").unwrap(),
        budget: PlaybookBudget::default(),
        preset: None,
        created_at: "2026-12-15T00:00:00Z".parse().unwrap(),
        updated_at: "2026-12-15T00:00:00Z".parse().unwrap(),
    }
}

pub fn store_with_reply_playbook() -> MemoryStore {
    let store = MemoryStore::default();
    store.add_playbook(reply_playbook());
    store
}

pub fn ask(n: u32, thread: &str) -> StoredEvent {
    stored(message(
        n,
        thread,
        "message.mention",
        &format!("question {n}?"),
    ))
}

/// Triage's answer: every ref selects the Reply playbook (`PB_REPLY`) with `needs_you: true`.
pub fn asks(refs: usize) -> Value {
    let verdicts: Vec<Value> = (1..=refs)
        .map(|i| {
            json!({
                "event": format!("e{i}"),
                "playbook": PB_REPLY,
                "workstream_action": "none",
                "workstream_id": null,
                "workstream_title": null,
                "workstream_state": null,
                "needs_you": true,
                "why": "asked"
            })
        })
        .collect();
    json!({ "verdicts": verdicts })
}

/// A drafter's run: it waits at `gate` (where the test proposes), then ends its turn.
pub fn drafter(gate: &Gate) -> Script {
    Script {
        on_start: vec![],
        turns: vec![vec![
            Step::Gate(gate.clone()),
            Step::Emit(AgentEvent::Result(RunResult {
                subtype: "success".into(),
                cost_usd: Some(0.02),
                result: Some("Drafted the reply.".into()),
                ..RunResult::default()
            })),
        ]],
    }
}

pub fn thread(subject: &str) -> ThreadKey {
    ThreadKey {
        bridge: slack(),
        subject: Ref::try_from(subject).unwrap(),
    }
}

pub fn working(r: &SessionRecord) -> bool {
    matches!(r.state, SessionState::Working { .. })
}
