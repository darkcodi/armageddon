//! The agent host (plan §3.5): the sessions the daemon runs, each through the governor, its
//! transcript and its states kept in the daemon's store.
//!
//! - **One task per session**, while it has a process or a wait (its admit): the single owner
//!   of its `SessionHandle`. Idle, done, failed, stopped and a question waiting for you have
//!   no task, and the host's map holds a session's sender only while its task runs.
//! - **Commands** reach a task through a channel of 16, each with its reply. The map's lock
//!   is held only to find or start the task and to hand it the command (`try_send`), and a
//!   task ends under the same lock once its channel is empty, so no command is lost between
//!   a task's end and the next. No lock is held across an await.
//! - **Every state is written before it is shown** (I5): a reply comes after the write.

mod asks;
mod assistant;
pub use assistant::{
    AskAdapter, AssistantFinish, AssistantOutcome, AssistantPending, AssistantPreview, Submitted,
};

pub use asks::Backoff;
pub mod coder;
pub mod incident;
pub mod intake;
pub mod launch;
mod live;
#[cfg(any(test, feature = "fake"))]
pub mod memory;
mod pins;
mod restart;
pub mod review;
mod sealed;
mod session;
pub mod store;
pub mod tools;
pub mod transcript;

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{mpsc, oneshot};

pub use intake::{DrafterConfig, Intake, IntakeParts};
pub use launch::{Launch, LaunchFor, Launcher};
pub use pins::{PinTold, words as press_words};
pub use restart::{Reasked, Requests};
pub use store::{
    ANSWER_LOST, BridgeWait, DrafterGuidance, Ends, EventWorkstream, GO_ON, HostSessionId,
    HostStore, IntakeStore, MAX_EVENTS_AFTER, OpenTool, RESTARTED, RecordedDecision, SessionRecord,
    SessionSetup, StoreError, StoredEvent, TRY_AGAIN, ThreadKey, TriageWrite, Turn, TurnKind,
};
pub use store::{
    ANSWER_TOO_LARGE, ANSWERS_WITHDRAWN, AskChanges, AskSaved, BRIDGE_ANSWERED, Interrupted,
    MAX_ASK_KEY_BYTES, MAX_BRIDGE_ANSWER_BYTES, MAX_BRIDGE_TURN_BYTES, MAX_BRIDGE_WAITS,
    MAX_HELD_ANSWER_BYTES, MAX_QUEUED_TURN_BYTES, MAX_RULE_BYTES, NewAsk, ONE_QUESTION,
    QUESTION_ANSWERED, QUESTION_WITHDRAWN, RunOutcome, TOO_MANY_REQUESTS, WaitingQuestion,
    agent_role,
};
pub use tools::{DaemonTools, HostRun, HostTools};

use crate::model::Role;
use armageddon_proto::local_api::agents::asks::{
    Answer, AskState, PermissionChoice, QuestionAnswer,
};
use armageddon_proto::local_api::agents::settings::RoleSettings;
use armageddon_proto::local_api::agents::transcript::{Entry, MAX_MESSAGE_CHARS};
use armageddon_proto::local_api::agents::{Held, SessionState};
use armageddon_proto::local_api::ids::{AskId, RuleId};
use armageddon_proto::time::Timestamp;

use crate::governor::{Admit, Wall};
use crate::mcp::Data;
use crate::permissions::{PermissionConfig, PreAllowed};

/// What the host is made of: the daemon's parts.
pub struct Parts {
    pub store: Arc<dyn HostStore>,
    /// The governed runtime: every run waits for its permit here.
    pub runtime: Arc<dyn Admit>,
    pub launcher: Arc<dyn Launcher>,
    pub requests: Arc<dyn Requests>,
    pub wall: Arc<dyn Wall>,
    /// What the daemon does for a run's tools.
    pub tools: Arc<dyn DaemonTools>,
    pub permissions: PermissionParts,
}

/// What a run's permission requests are answered with.
pub struct PermissionParts {
    /// How long a prompt waits for the person, and the clock it is asked by.
    pub config: PermissionConfig,
    /// The investigator's requests the person allows without asking: read at each request.
    pub pre_allowed: Arc<dyn Fn() -> crate::runtime::BoxFuture<'static, PreAllowed> + Send + Sync>,
    /// How a run's store write that fails (a withdrawal, the run's end) is tried again.
    pub backoff: Backoff,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HostError {
    #[error("no such session")]
    NotFound,
    /// The local API's `conflict`: the session's state doesn't allow it.
    #[error("{0}")]
    Conflict(&'static str),
    #[error("{0}")]
    Invalid(&'static str),
    #[error("the session has too many commands waiting")]
    Busy,
    /// The thread has a current drafter: a second can't run.
    #[error("the thread already has a drafter")]
    DrafterBusy { current: HostSessionId },
    #[error(transparent)]
    Store(StoreError),
    #[error("the session's task ended before it answered")]
    Gone,
    /// The intake's new asks for a drafter that has failed or been stopped: they are for a
    /// new one, never a reason to run it again.
    #[error("the session has ended")]
    Ended,
    /// The ask no longer waits: `state` says how it ended, and when.
    #[error("the ask no longer waits")]
    AskEnded { state: AskState },
    /// The session's held turn is full while it waits for you: what would join it isn't
    /// taken.
    #[error("the session holds as much as it can until you answer")]
    Full,
}

impl From<StoreError> for HostError {
    fn from(e: StoreError) -> Self {
        match e {
            StoreError::DrafterBusy { current } => Self::DrafterBusy { current },
            StoreError::AskEnded { state } => Self::AskEnded { state },
            StoreError::NotFound(_) => Self::NotFound,
            e => Self::Store(e),
        }
    }
}

/// `store` as the host writes to it: each session record sealed first, so a record off
/// NeedsYou names no question ([`SessionRecord::sealed`]). [`Host::open`] wraps its store so.
pub fn sealed(store: Arc<dyn HostStore>) -> Arc<dyn HostStore> {
    Arc::new(sealed::Sealed(store))
}

/// The agent host: a cheap handle to clone.
#[derive(Clone)]
pub struct Host(Arc<Shared>);

/// Read synchronously once per reservation, including each triage call.
pub type SettingsSource = Arc<dyn Fn(Role) -> Option<RoleSettings> + Send + Sync>;

pub(crate) struct Shared {
    settings: SettingsSource,
    panel: assistant::Panel,
    reviews: review::Workers,
    incidents: incident::Workers,
    live_pids: Arc<Mutex<std::collections::HashSet<u32>>>,
    parts: Parts,
    tasks: Mutex<HashMap<HostSessionId, mpsc::Sender<Cmd>>>,
    // Only submissions with no successful acknowledgement yet. Sessions
    // may end and restart while the daemon checks the request parameters.
    submissions: Mutex<HashMap<armageddon_proto::RequestId, usize>>,
    sending: AtomicUsize,
    running: AtomicUsize,
    closing: tokio::sync::watch::Sender<bool>,
    drained: tokio::sync::Notify,
    /// The ToolHost every run is served by.
    tools: Arc<HostTools>,
    /// Whether keeping a prompt fails: said once for every run.
    show_failing: asks::SharedEpisode,
}

pub(crate) type Reply = oneshot::Sender<Result<(), HostError>>;

pub(crate) enum Cmd {
    Live(live::Command),
    Stop(Reply),
    Retry(Reply),
    Message(String, oneshot::Sender<Entry>, Reply),
    /// A drafter's thread has new events: the turn, and the last seq it gives.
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
            | Cmd::Message(_, _, tx)
            | Cmd::More(_, _, tx)
            | Cmd::Answer(_, _, _, tx)
            | Cmd::Bridge(_, _, tx)
            | Cmd::Press(_, tx) => tx,
        };
        let _ = tx.send(r);
    }
}

/// How a task begins.
pub(crate) enum Begin {
    /// With a command waiting: it reads the session from the store.
    Load,
    /// With the session's run: the record says Queued, and holds its turn.
    Run(Box<SessionRecord>),
}

impl Shared {
    fn snapshot(&self, role: Role) -> Option<(String, Option<f64>)> {
        (self.settings)(role).map(|s| {
            (
                s.model.as_str().to_owned(),
                s.per_run_micros.map(crate::governor::day::usd),
            )
        })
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
    /// The host, after the restart rule has run over every session left open.
    pub async fn open(parts: Parts) -> Result<Self, HostError> {
        Self::open_with_settings(parts, Arc::new(|_| None)).await
    }

    /// Some replaces both model and per-run budget. None uses the original
    /// setup. The governor owns concurrency and daily limits separately.
    pub async fn open_with_settings(
        mut parts: Parts,
        settings: SettingsSource,
    ) -> Result<Self, HostError> {
        parts.store = sealed(parts.store);
        let tools = Arc::new(HostTools::new(Arc::clone(&parts.tools)));
        let host = Host(Arc::new(Shared {
            settings,
            panel: Default::default(),
            reviews: Default::default(),
            incidents: Default::default(),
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
        self.start_given(setup, None).await
    }

    /// [`Self::start`] for a drafter given the events up to seq `given_through`: its record
    /// keeps that, with its thread, before its run is admitted.
    pub async fn start_given(
        &self,
        setup: SessionSetup,
        given_through: Option<i64>,
    ) -> Result<HostSessionId, HostError> {
        self.start_given_with_guides(setup, given_through, Vec::new())
            .await
    }

    /// As [`Self::start_given`], carrying `pending_guides` on the queued record so each guide
    /// rule's `applied` count increments atomically once when the draft run actually launches.
    pub async fn start_given_with_guides(
        &self,
        setup: SessionSetup,
        given_through: Option<i64>,
        pending_guides: Vec<RuleId>,
    ) -> Result<HostSessionId, HostError> {
        if *self.0.closing.borrow() {
            return Err(HostError::Gone);
        }
        if setup.first.kind == TurnKind::Incident {
            return Err(HostError::Conflict("use the incident playbook"));
        }
        if setup.first.kind == TurnKind::Review {
            return Err(HostError::Conflict("use the review playbook"));
        }
        if setup.first.kind == TurnKind::Coder {
            return Err(HostError::Conflict("use the coder playbook"));
        }
        if setup.first.kind == TurnKind::Panel {
            return Err(HostError::Conflict("use Ask for this session"));
        }
        let p = &self.0.parts;
        let at = p.wall.now();
        // The role's model unless the setup names one: never empty, which the store refuses.
        let model = setup.model.clone().unwrap_or_else(|| {
            crate::roles::RoleSpec::of(setup.role)
                .default_model
                .to_owned()
        });
        let record = SessionRecord {
            id: p.store.new_id()?,
            claude: crate::model::SessionId::random(),
            queued_turn: Some(setup.first.clone()),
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
            given_through,
            pressed_through: None,
            pending_guides,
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

    /// `agents.message`: the next turn while it works; a new run, resumed, once it rests.
    pub async fn message(&self, id: &HostSessionId, text: &str) -> Result<(), HostError> {
        self.message_entry(id, text).await.map(|_| ())
    }

    /// Return this command's exact transcript row, even when another
    /// identical message has already landed by the time the caller wakes.
    pub async fn message_entry(&self, id: &HostSessionId, text: &str) -> Result<Entry, HostError> {
        if text.trim().is_empty() {
            return Err(HostError::Invalid("a message has words"));
        }
        if text.chars().nth(MAX_MESSAGE_CHARS).is_some() {
            return Err(HostError::Invalid("a message is at most 20,000 characters"));
        }
        let text = text.to_owned();
        // The row is ready at append. Wait for the ordinary command
        // acknowledgement first, so later send/save errors still win.
        let (tx, entry) = oneshot::channel();
        self.command(id, |r| Cmd::Message(text, tx, r)).await?;
        entry.await.map_err(|_| HostError::Gone)
    }

    /// A drafter's thread has new events, up to seq `given_through`: `turn` goes to its
    /// process, joins its queued turn, or resumes it.
    pub async fn more(
        &self,
        id: &HostSessionId,
        turn: Turn,
        given_through: i64,
    ) -> Result<(), HostError> {
        if turn.kind == TurnKind::Incident {
            return Err(HostError::Conflict("use the incident playbook"));
        }
        self.command(id, |r| Cmd::More(turn, given_through, r))
            .await
    }

    /// `agents.answer_permission`: kept with the session's next state before
    /// the waiting driver proceeds. An incident can authorize only its saved
    /// search. [`HostError::AskEnded`] once it no longer waits, and nothing is
    /// sent.
    pub async fn answer_permission(
        &self,
        ask: &AskId,
        choice: PermissionChoice,
        at: Timestamp,
    ) -> Result<(), HostError> {
        self.answer(ask, Answer::Permission(choice), at).await
    }

    /// `agents.answer_question`: kept in the store with the session's next state. Its run
    /// under way takes it as its next message; a run that has ended is run again, queued at
    /// once, with it as its turn. [`HostError::AskEnded`] once it no longer waits, and
    /// nothing runs.
    pub async fn answer_question(
        &self,
        ask: &AskId,
        answer: QuestionAnswer,
        at: Timestamp,
    ) -> Result<(), HostError> {
        self.answer(ask, Answer::Question(answer), at).await
    }

    /// A `bridge_request`'s answer, by the exact wait: the session runs again
    /// with it as data, or it joins the session's next turn. A key the session doesn't wait
    /// on changes nothing.
    pub async fn bridge_answered(
        &self,
        session: &HostSessionId,
        wait: BridgeWait,
        answer: Data,
    ) -> Result<(), HostError> {
        self.command(session, |r| Cmd::Bridge(wait, Some(answer), r))
            .await
    }

    /// The person's press on one of the session's pins, told once by its seq: the run under
    /// way takes it as its next message, or it joins the turn held for the next run; at rest,
    /// the session runs again with it. A press it was given already changes nothing. `Ended`
    /// for a session that has ended: the press isn't told.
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

    /// Stop processes without marking the sessions Stopped. The next open
    /// reconciles interrupted runs, their permissions and their ledger rows.
    pub async fn close(&self) {
        self.0.closing.send_replace(true);
        self.0.tasks().clear();
        self.0.panel.close();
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

    /// How many session tasks run, and how many senders the map holds.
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
        if self.0.panel.owns(id) {
            return assistant::command(&self.0, id, cmd);
        }
        // A task that ended without taking its sender out (it panicked) is replaced once.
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
    /// Starts the task that runs `record`'s queued run.
    fn begin(self: &Arc<Self>, record: SessionRecord) {
        let mut tasks = self.tasks();
        if *self.closing.borrow() || tasks.contains_key(&record.id) {
            // Not reached: a session begins a run only from its own task, or before it has one.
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
