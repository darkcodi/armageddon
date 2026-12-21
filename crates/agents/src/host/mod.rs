//! The agent host: the sessions the daemon runs, each through the governor, its transcript
//! and its states kept in the daemon's store.

mod asks;
pub use asks::Backoff;
pub mod intake;
pub mod launch;
mod live;
#[cfg(any(test, feature = "fake"))]
pub mod memory;
mod pins;
mod restart;
mod sealed;
mod session;
pub mod store;
pub mod tools;
pub mod transcript;

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use armageddon_proto::local_api::agents::asks::{
    Answer, AskState, PermissionChoice, QuestionAnswer,
};
use armageddon_proto::local_api::agents::transcript::{Entry, MAX_MESSAGE_CHARS};
use armageddon_proto::local_api::agents::{Held, SessionState};
use armageddon_proto::local_api::ids::AskId;
use armageddon_proto::time::Timestamp;
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{mpsc, oneshot};

pub use intake::{Intake, IntakeParts};
pub use launch::{Launch, LaunchFor, Launcher};
pub use pins::{PinTold, words as press_words};
pub use restart::{Reasked, Requests};
pub use store::{
    ANSWER_LOST, ANSWER_TOO_LARGE, ANSWERS_WITHDRAWN, AskChanges, AskSaved, BRIDGE_ANSWERED,
    BridgeWait, COMPACT_CMD, CategorizeWrite, Ends, EventWorkstream, FastLinkRule,
    FastLinkRuleKind, FastLinkRuleTargetInput, FastLinkTarget, FastLinkWrite, GO_ON, HostSessionId,
    HostStore, IntakeStore, Interrupted, LiveSessionConfig, MAX_ASK_KEY_BYTES,
    MAX_BRIDGE_ANSWER_BYTES, MAX_BRIDGE_TURN_BYTES, MAX_BRIDGE_WAITS, MAX_EVENTS_AFTER,
    MAX_HELD_ANSWER_BYTES, MAX_QUEUED_TURN_BYTES, MAX_RULE_BYTES, NewAsk, ONE_QUESTION, OpenTool,
    QUESTION_ANSWERED, QUESTION_WITHDRAWN, RESTARTED, RunOutcome, SessionRecord, SessionSetup,
    StoreError, StoredEvent, TOO_MANY_REQUESTS, TRY_AGAIN, Turn, TurnKind, UpsertFastLinkRule,
    WaitingQuestion,
};
pub use tools::{DaemonTools, HostRun, HostTools};

use crate::governor::{Admit, Wall};
use crate::mcp::Data;
use crate::model::AgentKind;
use crate::permissions::{PermissionConfig, PreAllowed};

/// Snapshot of model and optional per-run budget for one agent kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KindSettings {
    pub model: String,
    pub per_run_micros: Option<u64>,
}

/// Read synchronously once per reservation, including each categorizer call.
pub type SettingsSource = Arc<dyn Fn(AgentKind) -> Option<KindSettings> + Send + Sync>;

/// What the host is made of: the daemon's parts.
pub struct Parts {
    pub store: Arc<dyn HostStore>,
    pub runtime: Arc<dyn Admit>,
    pub launcher: Arc<dyn Launcher>,
    pub requests: Arc<dyn Requests>,
    pub wall: Arc<dyn Wall>,
    pub tools: Arc<dyn DaemonTools>,
    pub permissions: PermissionParts,
}

/// What a run's permission requests are answered with.
pub struct PermissionParts {
    pub config: PermissionConfig,
    pub pre_allowed: Arc<dyn Fn() -> crate::runtime::BoxFuture<'static, PreAllowed> + Send + Sync>,
    pub backoff: Backoff,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HostError {
    #[error("no such session")]
    NotFound,
    #[error("{0}")]
    Conflict(&'static str),
    #[error("{0}")]
    Invalid(&'static str),
    #[error("the session has too many commands waiting")]
    Busy,
    #[error(transparent)]
    Store(StoreError),
    #[error("the session's task ended before it answered")]
    Gone,
    #[error("the session has ended")]
    Ended,
    #[error("the ask no longer waits")]
    AskEnded { state: AskState },
    #[error("{0}")]
    Refused(String),
    #[error("the session holds as much as it can until you answer")]
    Full,
}

impl From<StoreError> for HostError {
    fn from(e: StoreError) -> Self {
        match e {
            StoreError::AskEnded { state } => Self::AskEnded { state },
            StoreError::NotFound(_) => Self::NotFound,
            e => Self::Store(e),
        }
    }
}

pub fn sealed(store: Arc<dyn HostStore>) -> Arc<dyn HostStore> {
    Arc::new(sealed::Sealed(store))
}

/// The agent host: a cheap handle to clone.
#[derive(Clone)]
pub struct Host(Arc<Shared>);

pub(crate) struct Shared {
    settings: SettingsSource,
    live_pids: Arc<Mutex<std::collections::HashSet<u32>>>,
    parts: Parts,
    tasks: Mutex<HashMap<HostSessionId, mpsc::Sender<Cmd>>>,
    submissions: Mutex<HashMap<armageddon_proto::RequestId, usize>>,
    sending: AtomicUsize,
    running: AtomicUsize,
    closing: tokio::sync::watch::Sender<bool>,
    drained: tokio::sync::Notify,
    tools: Arc<HostTools>,
    show_failing: asks::SharedEpisode,
}

pub(crate) type Reply = oneshot::Sender<Result<(), HostError>>;

pub(crate) enum Cmd {
    Live(live::Command),
    Stop(Reply),
    Retry(Reply),
    /// Queues a `/compact` turn (waking the session if idle).
    Compact(Reply),
    Message(String, oneshot::Sender<Entry>, Reply),
    /// Additional event-driven turn (`More`).
    More(Turn, i64, Reply),
    /// The person's answer to an ask of the session, at a time.
    Answer(AskId, Answer, Timestamp, Reply),
    /// None withdraws an unsubmitted wait without waking the agent.
    Bridge(BridgeWait, Option<Data>, Reply),
    /// The person's press on one of the session's pins.
    Press(Box<PinTold>, Reply),
}

impl Cmd {
    fn reply(self, r: Result<(), HostError>) {
        let tx = match self {
            Cmd::Live(c) => return c.reject(r.err().unwrap_or(HostError::Gone)),
            Cmd::Stop(tx)
            | Cmd::Retry(tx)
            | Cmd::Compact(tx)
            | Cmd::Message(_, _, tx)
            | Cmd::More(_, _, tx)
            | Cmd::Answer(_, _, _, tx)
            | Cmd::Bridge(_, _, tx)
            | Cmd::Press(_, tx) => tx,
        };
        let _ = tx.send(r);
    }
}

pub(crate) enum Begin {
    Load,
    Run(Box<SessionRecord>),
}

impl Shared {
    fn snapshot(&self, kind: AgentKind) -> Option<(String, Option<f64>)> {
        (self.settings)(kind).map(|s| (s.model, s.per_run_micros.map(crate::governor::day::usd)))
    }

    fn submissions(&self) -> MutexGuard<'_, HashMap<armageddon_proto::RequestId, usize>> {
        self.submissions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn tasks(&self) -> MutexGuard<'_, HashMap<HostSessionId, mpsc::Sender<Cmd>>> {
        self.tasks.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Host {
    pub async fn open(parts: Parts) -> Result<Self, HostError> {
        Self::open_with_settings(parts, Arc::new(|_| None)).await
    }

    pub async fn open_with_settings(
        mut parts: Parts,
        settings: SettingsSource,
    ) -> Result<Self, HostError> {
        parts.store = sealed(parts.store);
        let tools = Arc::new(HostTools::new(Arc::clone(&parts.tools)));
        let host = Host(Arc::new(Shared {
            settings,
            live_pids: Default::default(),
            parts,
            tasks: Mutex::default(),
            submissions: Mutex::default(),
            sending: AtomicUsize::new(0),
            running: AtomicUsize::new(0),
            closing: tokio::sync::watch::channel(false).0,
            drained: tokio::sync::Notify::new(),
            tools,
            show_failing: asks::SharedEpisode::new(),
        }));
        if let Err(e) = restart::run(&host.0).await {
            host.close().await;
            return Err(e);
        }
        Ok(host)
    }

    /// Starts a session: Queued (written before this answers), then its first run.
    pub async fn start(&self, setup: SessionSetup) -> Result<HostSessionId, HostError> {
        if *self.0.closing.borrow() {
            return Err(HostError::Gone);
        }
        let p = &self.0.parts;
        let at = p.wall.now();
        let model = setup.model.clone().unwrap_or_else(|| {
            crate::roles::RoleSpec::of(setup.kind, setup.capability)
                .default_model
                .to_owned()
        });
        let turn_source = setup.first.source();
        let record = SessionRecord {
            id: p.store.new_id()?,
            claude: crate::model::SessionId::random(),
            queued_turn: Some(setup.first.clone()),
            turn_source,
            setup,
            model,
            state: SessionState::Queued {
                why: Held::AtOnce,
                since: at.into(),
            },
            started_at: at.into(),
            ended_at: None,
            ran_ms: 0,
            running_since: None,
            cost_micros: None,
            claude_started: false,
            cut_mid_turn: false,
            resumed_after_restart: false,
            bridge_waits: Vec::new(),
            question: None,
            open_tools: Vec::new(),
            given_through: None,
            pressed_through: None,
        };
        p.store.save(record.clone(), at.into()).await?;
        let id = record.id.clone();
        self.0.begin(record);
        Ok(id)
    }

    /// `agents.stop`.
    pub async fn stop(&self, id: &HostSessionId) -> Result<(), HostError> {
        self.command(id, Cmd::Stop).await
    }

    /// `agents.retry`.
    pub async fn retry(&self, id: &HostSessionId) -> Result<(), HostError> {
        self.command(id, Cmd::Retry).await
    }

    /// `agents.compact`: queues a `/compact` turn (waking the session if idle).
    pub async fn compact(&self, id: &HostSessionId) -> Result<(), HostError> {
        self.command(id, Cmd::Compact).await
    }

    /// `agents.message`.
    pub async fn message(&self, id: &HostSessionId, text: &str) -> Result<(), HostError> {
        self.message_entry(id, text).await.map(|_| ())
    }

    pub async fn message_entry(&self, id: &HostSessionId, text: &str) -> Result<Entry, HostError> {
        if text.trim().is_empty() {
            return Err(HostError::Invalid("a message has words"));
        }
        if text.chars().nth(MAX_MESSAGE_CHARS).is_some() {
            return Err(HostError::Invalid("a message is at most 20,000 characters"));
        }
        let text = text.to_owned();
        let (tx, entry) = oneshot::channel();
        self.command(id, |r| Cmd::Message(text, tx, r)).await?;
        entry.await.map_err(|_| HostError::Gone)
    }

    /// Delivers additional event-driven context (`More`) to a session.
    pub async fn more(
        &self,
        id: &HostSessionId,
        turn: Turn,
        given_through: i64,
    ) -> Result<(), HostError> {
        self.command(id, |r| Cmd::More(turn, given_through, r))
            .await
    }

    pub async fn answer_permission(
        &self,
        ask: &AskId,
        choice: PermissionChoice,
        at: Timestamp,
    ) -> Result<(), HostError> {
        self.answer(ask, Answer::Permission(choice), at).await
    }

    pub async fn answer_question(
        &self,
        ask: &AskId,
        answer: QuestionAnswer,
        at: Timestamp,
    ) -> Result<(), HostError> {
        self.answer(ask, Answer::Question(answer), at).await
    }

    pub async fn bridge_answered(
        &self,
        session: &HostSessionId,
        wait: BridgeWait,
        answer: Data,
    ) -> Result<(), HostError> {
        self.command(session, |r| Cmd::Bridge(wait, Some(answer), r))
            .await
    }

    pub async fn pin_pressed(
        &self,
        session: &HostSessionId,
        told: PinTold,
    ) -> Result<(), HostError> {
        self.command(session, |r| Cmd::Press(Box::new(told), r))
            .await
    }

    async fn answer(&self, ask: &AskId, answer: Answer, at: Timestamp) -> Result<(), HostError> {
        let row = self
            .0
            .parts
            .store
            .ask_row(ask.clone())
            .await?
            .ok_or(HostError::NotFound)?;
        if !row.state.needs_you() {
            return Err(HostError::AskEnded { state: row.state });
        }
        let ask = ask.clone();
        self.command(&row.session, |r| Cmd::Answer(ask, answer, at, r))
            .await
    }

    pub async fn close(&self) {
        self.0.closing.send_replace(true);
        self.0.tasks().clear();
        loop {
            let drained = self.0.drained.notified();
            if self.0.running.load(Ordering::SeqCst) == 0
                && self.0.sending.load(Ordering::SeqCst) == 0
            {
                return;
            }
            drained.await;
        }
    }

    pub fn tasks(&self) -> (usize, usize) {
        (self.0.running.load(Ordering::SeqCst), self.0.tasks().len())
    }

    async fn command(
        &self,
        id: &HostSessionId,
        make: impl FnOnce(Reply) -> Cmd,
    ) -> Result<(), HostError> {
        let (tx, rx) = oneshot::channel();
        self.dispatch(id, make(tx))?;
        rx.await.map_err(|_| HostError::Gone)?
    }

    fn dispatch(&self, id: &HostSessionId, mut cmd: Cmd) -> Result<(), HostError> {
        for _ in 0..2 {
            let mut tasks = self.0.tasks();
            if *self.0.closing.borrow() {
                return Err(HostError::Gone);
            }
            let sender = match tasks.get(id) {
                Some(s) => s.clone(),
                None => {
                    let (s, r) = mpsc::channel(16);
                    tasks.insert(id.clone(), s.clone());
                    session::spawn(Arc::clone(&self.0), id.clone(), r, Begin::Load);
                    s
                }
            };
            match sender.try_send(cmd) {
                Ok(()) => return Ok(()),
                Err(TrySendError::Full(_)) => return Err(HostError::Busy),
                Err(TrySendError::Closed(c)) => {
                    tasks.remove(id);
                    cmd = c;
                }
            }
        }
        Err(HostError::Gone)
    }
}

impl Shared {
    fn begin(self: &Arc<Self>, record: SessionRecord) {
        let mut tasks = self.tasks();
        if *self.closing.borrow() || tasks.contains_key(&record.id) {
            return;
        }
        let (s, r) = mpsc::channel(16);
        tasks.insert(record.id.clone(), s);
        session::spawn(
            Arc::clone(self),
            record.id.clone(),
            r,
            Begin::Run(Box::new(record)),
        );
    }
}
