//! The host with its runs' permission requests kept in a MemoryStore: the world the host's
//! ask tests share.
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
    Asked, FakeRuntime, Gate, HostAction, ManualWall, Record, Script, Step,
};
pub use armageddon_agents::governor::{GovernedRuntime, Governor, Limit, Limits, MemoryLedger};
pub use armageddon_agents::host::memory::{
    FakeLauncher, FakeRequests, FakeTools, MemoryStore, RunRow,
};
pub use armageddon_agents::host::{
    Backoff, Ends, Host, HostError, HostSessionId, HostStore, Parts, PermissionParts, Reasked,
    SessionRecord, SessionSetup, StoreError, Turn, TurnKind,
};
pub use armageddon_agents::mcp::Proposes;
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
    pub store: MemoryStore,
    pub record: Record,
    pub wall: ManualWall,
    /// The coder's worktree.
    pub dir: tempfile::TempDir,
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
    world_with(scripts, MemoryStore::default(), HOUR).await
}

pub async fn world_with(scripts: Vec<Script>, store: MemoryStore, expire_after: Duration) -> World {
    let backoff = Backoff {
        first: Duration::from_millis(20),
        most: Duration::from_millis(100),
    };
    world_backoff(scripts, store, expire_after, backoff).await
}

/// [`world_with`], with a backoff of its own for the run's store writes.
pub async fn world_backoff(
    scripts: Vec<Script>,
    store: MemoryStore,
    expire_after: Duration,
    backoff: Backoff,
) -> World {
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
    let dir = tempfile::tempdir().unwrap();
    let launcher = Arc::new(FakeLauncher::new(dir.path()));
    let mut config = PermissionConfig::new(expire_after);
    config.retry_first = Duration::from_millis(20);
    config.retry_most = Duration::from_millis(100);
    let host = w(Host::open(Parts {
        store: Arc::new(store.clone()),
        runtime: Arc::new(GovernedRuntime::new(fake, gov)),
        launcher,
        requests: Arc::new(FakeRequests::new(Reasked::Lost)),
        wall: Arc::new(wall.clone()),
        tools: Arc::new(FakeTools::new(store.clone())),
        permissions: PermissionParts {
            config,
            pre_allowed: Arc::new(PreAllowed::none),
            backoff,
        },
    }))
    .await
    .unwrap();
    World {
        host,
        store,
        record,
        wall,
        dir,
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
}
