//! The host with its runs' asks kept in the store under test (`crate::store_under_test`): the
//! world the host's ask and question tests share, over the MemoryStore here and over core's
//! store in the daemon's tests.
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
pub use crate::store_under_test::TestStore;
pub use armageddon_agents::fake::{
    Asked, FakeRuntime, Gate, HostAction, ManualWall, Record, Script, Step,
};
pub use armageddon_agents::governor::{GovernedRuntime, Governor, Limit, Limits, MemoryLedger};
pub use armageddon_agents::host::memory::{
    FakeLauncher, FakeRequests, FakeTools, MemoryStore, RunRow, Watched,
};
pub use armageddon_agents::host::{
    ANSWER_TOO_LARGE, ANSWERS_WITHDRAWN, BRIDGE_ANSWERED, Backoff, BridgeWait, Ends, GO_ON, Host,
    HostError, HostSessionId, HostStore, MAX_BRIDGE_WAITS, MAX_HELD_ANSWER_BYTES,
    MAX_QUEUED_TURN_BYTES, NewAsk, ONE_QUESTION, Parts, PermissionParts, QUESTION_ANSWERED,
    QUESTION_WITHDRAWN, RESTARTED, Reasked, RunOutcome, SessionRecord, SessionSetup, StoreError,
    TOO_MANY_REQUESTS, TRY_AGAIN, Turn, TurnKind, WaitingQuestion,
};
pub use armageddon_agents::mcp::catalogue::{AskUser, BridgeRequest};
pub use armageddon_agents::mcp::{
    CallKey, Data, Done, DoneWords, Proposes, RunRef, ToolError, ToolHost,
};
pub use armageddon_agents::model::McpTool;
pub use armageddon_agents::permissions::{EXPIRED, NOT_SHOWN, PermissionConfig, PreAllowed};
pub use armageddon_agents::{AgentEvent, PermissionAnswer, RequestId, Role, RunResult};
pub use armageddon_proto::local_api::agents::asks::{
    Answer, AskRow, AskState, AskWhat, Call, PermissionChoice,
};
pub use armageddon_proto::local_api::agents::transcript::{EntryWhat, ToolCall};
pub use armageddon_proto::local_api::agents::{Failure, Held, SessionState};
pub use armageddon_proto::local_api::ids::{AskId, WorkstreamId};
pub use jiff::tz::TimeZone;
pub use serde_json::json;

pub struct World {
    pub host: Host,
    pub store: TestStore,
    pub record: Record,
    pub wall: ManualWall,
    pub launcher: Arc<FakeLauncher>,
    pub tools: FakeTools,
    pub requests: Arc<FakeRequests>,
    /// The coder's worktree.
    pub dir: Arc<tempfile::TempDir>,
}

/// How long a prompt waits for the person, unless a test says.
pub const HOUR: Duration = Duration::from_secs(3600);

pub fn roomy() -> Limits {
    Role::ALL
        .iter()
        .fold(Limits::new(Limit::new(6).per_day(25.0)), |l, r| {
            l.with(*r, Limit::new(2).per_day(10.0))
        })
}

pub fn ws() -> WorkstreamId {
    WorkstreamId::try_from("ws_01JFZ0000000000000000000WS").unwrap()
}

pub fn turns(turns: Vec<Vec<Step>>) -> Script {
    Script {
        on_start: vec![],
        turns,
    }
}

pub fn result(text: &str) -> Step {
    Step::Emit(AgentEvent::Result(RunResult {
        subtype: "success".into(),
        cost_usd: Some(0.01),
        result: Some(text.into()),
        ..RunResult::default()
    }))
}

/// A Bash call's row, then its permission request: as Claude Code sends them.
pub fn bash_call(n: u32, command: &str) -> Step {
    Step::Emit(AgentEvent::ToolCall {
        id: format!("toolu-{n}"),
        name: "Bash".into(),
        input: json!({ "command": command }),
    })
}

pub fn bash(command: &str) -> Step {
    Step::Request(Asked::new("Bash", json!({ "command": command })))
}

/// [`bash`], with the steps after it running at once.
pub fn bash_no_wait(command: &str) -> Step {
    let mut a = Asked::new("Bash", json!({ "command": command }));
    a.no_wait = true;
    Step::Request(a)
}

/// [`bash`], withdrawn by Claude Code when no answer has come in `after`.
pub fn bash_cancelled_after(command: &str, after: Duration) -> Step {
    let mut a = Asked::new("Bash", json!({ "command": command }));
    a.cancel_after = Some(after);
    Step::Request(a)
}

pub fn tool_done(n: u32, is_error: bool) -> Step {
    Step::Emit(AgentEvent::ToolResult {
        tool_use_id: format!("toolu-{n}"),
        content: json!("done"),
        is_error,
    })
}

/// The fake's id for its `n`th request.
pub fn request(n: u32) -> RequestId {
    RequestId(format!("fake-{n}"))
}

pub async fn world(scripts: Vec<Script>) -> World {
    world_with(scripts, TestStore::default(), HOUR).await
}

pub async fn world_with(scripts: Vec<Script>, store: TestStore, expire_after: Duration) -> World {
    let dir = Arc::new(tempfile::tempdir().unwrap());
    world_in(scripts, store, expire_after, dir).await
}

/// [`world_with`] in `dir`: a restart's, over a store seeded for it there.
pub async fn world_in(
    scripts: Vec<Script>,
    store: TestStore,
    expire_after: Duration,
    dir: Arc<tempfile::TempDir>,
) -> World {
    let backoff = Backoff {
        first: Duration::from_millis(20),
        most: Duration::from_millis(100),
    };
    let requests = Arc::new(FakeRequests::new(Reasked::Lost));
    world_at(scripts, store, expire_after, backoff, dir, requests)
        .await
        .unwrap()
}

/// [`world_with`], with a backoff of its own for the run's store writes.
pub async fn world_backoff(
    scripts: Vec<Script>,
    store: TestStore,
    expire_after: Duration,
    backoff: Backoff,
) -> World {
    let dir = Arc::new(tempfile::tempdir().unwrap());
    let requests = Arc::new(FakeRequests::new(Reasked::Lost));
    world_at(scripts, store, expire_after, backoff, dir, requests)
        .await
        .unwrap()
}

pub async fn world_at(
    scripts: Vec<Script>,
    store: TestStore,
    expire_after: Duration,
    backoff: Backoff,
    dir: Arc<tempfile::TempDir>,
    requests: Arc<FakeRequests>,
) -> Result<World, HostError> {
    let wall = ManualWall::new("2027-01-10T11:00:00Z".parse().unwrap(), TimeZone::UTC);
    let gov = Governor::open(
        roomy(),
        Arc::new(MemoryLedger::default()),
        Arc::new(wall.clone()),
    )
    .await
    .unwrap();
    let fake = FakeRuntime::new(scripts);
    let record = fake.record();
    let launcher = Arc::new(FakeLauncher::new(dir.path()));
    let tools = FakeTools::new(MemoryStore::default());
    let mut config = PermissionConfig::new(expire_after);
    config.retry_first = Duration::from_millis(20);
    config.retry_most = Duration::from_millis(100);
    let host = w(Host::open(Parts {
        store: Arc::new(store.clone()),
        runtime: Arc::new(GovernedRuntime::new(fake, gov)),
        launcher: launcher.clone(),
        requests: requests.clone(),
        wall: Arc::new(wall.clone()),
        tools: Arc::new(tools.clone()),
        permissions: PermissionParts {
            config,
            pre_allowed: Arc::new(|| Box::pin(async { PreAllowed::none() })),
            backoff,
        },
    }))
    .await?;
    Ok(World {
        host,
        store,
        record,
        wall,
        launcher,
        tools,
        requests,
        dir,
    })
}

/// The coder's session in the workstream, in its worktree `dir`.
pub fn coder_in(dir: &std::path::Path) -> SessionSetup {
    SessionSetup {
        role: Role::Coder,
        cwd: std::fs::canonicalize(dir).unwrap(),
        model: None,
        prompt: None,
        budget_usd: Some(0.5),
        workstream: Some(ws()),
        first: Turn {
            text: "FIRST".into(),
            kind: TurnKind::First,
        },
        ends: Ends::Idle,
        proposes: Proposes::Any,
        thread: None,
        nonce: None,
    }
}

impl World {
    /// The coder's session in the workstream, in its worktree.
    pub fn coder(&self) -> SessionSetup {
        SessionSetup {
            role: Role::Coder,
            cwd: std::fs::canonicalize(self.dir.path()).unwrap(),
            model: None,
            prompt: None,
            budget_usd: Some(0.5),
            workstream: Some(ws()),
            first: Turn {
                text: "FIRST".into(),
                kind: TurnKind::First,
            },
            ends: Ends::Idle,
            proposes: Proposes::Any,
            thread: None,
            nonce: None,
        }
    }

    pub async fn start(&self) -> HostSessionId {
        w(self.host.start(self.coder())).await.unwrap()
    }

    pub fn state(&self, id: &HostSessionId) -> SessionState {
        self.store.record(id).unwrap().state
    }

    /// Waits until the session's state passes `pred`.
    pub async fn until(
        &self,
        id: &HostSessionId,
        pred: impl Fn(&SessionState) -> bool,
    ) -> SessionRecord {
        within(BOUND, "the session's state", async {
            loop {
                if let Some(r) = self.store.record(id)
                    && pred(&r.state)
                {
                    return r;
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await
    }

    /// Waits until the session has needed you; answers the ask it first named. Read from
    /// the states written, so a NeedsYou shorter than a poll is found all the same.
    pub async fn needs_you(&self, id: &HostSessionId) -> AskId {
        within(BOUND, "the session to need you", async {
            loop {
                if let Some(SessionState::NeedsYou { ask }) = self
                    .store
                    .states(id)
                    .into_iter()
                    .find(|s| matches!(s, SessionState::NeedsYou { .. }))
                {
                    return ask.id;
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await
    }

    /// Waits until `f` holds.
    pub async fn waits_for(&self, what: &str, f: impl Fn() -> bool) {
        within(BOUND, what, async {
            while !f() {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await;
    }

    pub async fn at_rest(&self, id: &HostSessionId) -> SessionRecord {
        let r = self
            .until(id, |s| {
                matches!(
                    s,
                    SessionState::Idle
                        | SessionState::Done { .. }
                        | SessionState::Failed { .. }
                        | SessionState::Stopped
                )
            })
            .await;
        self.no_tasks().await;
        r
    }

    pub async fn no_tasks(&self) {
        within(BOUND, "every task to end", async {
            while self.host.tasks() != (0, 0) {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await;
    }

    pub fn actions(&self) -> Vec<HostAction> {
        self.record.actions()
    }

    /// What Claude Code was answered, in order.
    pub fn answered(&self) -> Vec<(RequestId, PermissionAnswer)> {
        self.actions()
            .into_iter()
            .filter_map(|a| match a {
                HostAction::Answered(id, answer) => Some((id, answer)),
                _ => None,
            })
            .collect()
    }

    pub fn entries(&self, id: &HostSessionId) -> Vec<EntryWhat> {
        self.store.entries(id).into_iter().map(|e| e.what).collect()
    }

    /// The transcript's ask entries, in order.
    pub fn ask_entries(&self, id: &HostSessionId) -> Vec<AskRow> {
        self.entries(id)
            .into_iter()
            .filter_map(|e| match e {
                EntryWhat::Ask { ask } => Some(*ask),
                _ => None,
            })
            .collect()
    }

    pub async fn row(&self, ask: &AskId) -> AskRow {
        self.store.ask_row(ask.clone()).await.unwrap().unwrap()
    }

    pub async fn answer(&self, ask: &AskId, choice: PermissionChoice) -> Result<(), HostError> {
        let at = self.wall_now();
        w(self.host.answer_permission(ask, choice, at)).await
    }

    pub fn wall_now(&self) -> armageddon_proto::time::Timestamp {
        use armageddon_agents::governor::Wall;
        self.wall.now().into()
    }

    /// The tool row of the `n`th call, with its outcome.
    pub fn tool_rows(&self, id: &HostSessionId) -> Vec<EntryWhat> {
        self.entries(id)
            .into_iter()
            .filter(|e| matches!(e, EntryWhat::Tool { .. }))
            .collect()
    }

    /// The `n`th run's tools, as Claude Code's MCP calls reach them.
    pub fn run_tools(&self, n: usize) -> (RunRef, Arc<dyn ToolHost>) {
        let l = &self.launcher.launched()[n].0;
        (l.run.clone(), Arc::clone(&l.tools))
    }

    /// Waits until the `n`th run is launched.
    pub async fn launched(&self, n: usize) {
        within(BOUND, "the run to launch", async {
            while self.launcher.launched().len() <= n {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await;
    }

    /// The `n`th run's agent calls `ask_user`.
    pub async fn ask_user(
        &self,
        n: usize,
        question: &str,
        choices: &[&str],
    ) -> Result<Done, ToolError> {
        self.launched(n).await;
        let (run, tools) = self.run_tools(n);
        let a = AskUser {
            question: question.into(),
            choices: (!choices.is_empty()).then(|| {
                choices
                    .iter()
                    .map(|c| armageddon_agents::mcp::catalogue::Choice {
                        title: (*c).to_owned(),
                        detail: None,
                    })
                    .collect()
            }),
            workstream: None,
        };
        let key = CallKey::of(&run, McpTool::AskUser, &serde_json::to_value(&a).unwrap()).unwrap();
        w(tools.ask_user(&run, key, a)).await
    }

    /// The `n`th run's agent calls `bridge_request` for `query`: its key, and its result.
    pub async fn bridge(&self, n: usize, query: &str) -> (CallKey, Result<Done, ToolError>) {
        self.launched(n).await;
        let (run, tools) = self.run_tools(n);
        let a = bridge_args(query);
        let key = CallKey::of(
            &run,
            McpTool::BridgeRequest,
            &serde_json::to_value(&a).unwrap(),
        )
        .unwrap();
        let done = w(tools.bridge_request(&run, key.clone(), a)).await;
        (key, done)
    }

    /// What the runs were sent, in order: each turn's text.
    pub fn sent(&self) -> Vec<String> {
        self.actions()
            .into_iter()
            .filter_map(|a| match a {
                HostAction::Sent(t) => Some(t),
                _ => None,
            })
            .collect()
    }

    /// Waits until the store has recorded the session needing you for a question: its ask.
    pub async fn needs_you_for_question(&self, id: &HostSessionId) -> AskId {
        within(BOUND, "the session to need you for a question", async {
            loop {
                if let Some(SessionState::NeedsYou { ask }) = self
                    .store
                    .states(id)
                    .into_iter()
                    .find(|s| matches!(s, SessionState::NeedsYou { ask } if matches!(ask.what, AskWhat::Question(_))))
                {
                    return ask.id;
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await
    }

    /// Waits until the session's task has kept your answer to `ask`, from the rows its writes
    /// recorded: from then the session has it, whatever its process does next. A store whose
    /// writes take time (core's, on its thread) would otherwise let a run's turn end first.
    pub async fn answer_kept(&self, ask: &AskId) {
        self.waits_for("the answer to be kept", || {
            self.store
                .asks()
                .iter()
                .any(|r| &r.id == ask && matches!(r.state, AskState::Answered { .. }))
        })
        .await;
    }

    /// Waits until the session's recorded history has a state `f` takes, after `from` states.
    pub async fn recorded(
        &self,
        id: &HostSessionId,
        what: &str,
        from: usize,
        f: impl Fn(&SessionState) -> bool,
    ) -> SessionState {
        within(BOUND, what, async {
            loop {
                if let Some(s) = self.store.states(id).into_iter().skip(from).find(|s| f(s)) {
                    return s;
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await
    }

    pub async fn answer_question(
        &self,
        ask: &AskId,
        a: armageddon_proto::local_api::agents::asks::QuestionAnswer,
    ) -> Result<(), HostError> {
        let at = self.wall_now();
        w(self.host.answer_question(ask, a, at)).await
    }
}

/// `bridge_request`'s arguments: a Jira search for `query`.
pub fn bridge_args(query: &str) -> BridgeRequest {
    serde_json::from_value(json!({
        "bridge": "jira",
        "kind": "search",
        "params": {"query": query},
        "why": "to read the ticket",
    }))
    .unwrap()
}

/// Your words, as an answer.
pub fn words(text: &str) -> armageddon_proto::local_api::agents::asks::QuestionAnswer {
    armageddon_proto::local_api::agents::asks::QuestionAnswer::Words { text: text.into() }
}
