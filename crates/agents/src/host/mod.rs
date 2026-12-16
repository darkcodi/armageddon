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

pub mod launch;
#[cfg(any(test, feature = "fake"))]
pub mod memory;
mod restart;
mod session;
pub mod store;
pub mod transcript;

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{mpsc, oneshot};

pub use launch::{Launch, LaunchFor, Launcher};
pub use restart::{Reasked, Requests};
pub use store::{
    ANSWER_LOST, BridgeWait, Ends, GO_ON, HostSessionId, HostStore, OpenTool, RESTARTED,
    SessionRecord, SessionSetup, StoreError, TRY_AGAIN, Turn, TurnKind,
};

use armageddon_proto::local_api::agents::transcript::MAX_MESSAGE_CHARS;
use armageddon_proto::local_api::agents::{Held, SessionState};

use crate::governor::{Admit, Wall};

/// What the host is made of: the daemon's parts.
pub struct Parts {
    pub store: Arc<dyn HostStore>,
    /// The governed runtime: every run waits for its permit here.
    pub runtime: Arc<dyn Admit>,
    pub launcher: Arc<dyn Launcher>,
    pub requests: Arc<dyn Requests>,
    pub wall: Arc<dyn Wall>,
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
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("the session's task ended before it answered")]
    Gone,
}

/// The agent host: a cheap handle to clone.
#[derive(Clone)]
pub struct Host(Arc<Shared>);

pub(crate) struct Shared {
    parts: Parts,
    tasks: Mutex<HashMap<HostSessionId, mpsc::Sender<Cmd>>>,
    running: AtomicUsize,
}

pub(crate) type Reply = oneshot::Sender<Result<(), HostError>>;

pub(crate) enum Cmd {
    Stop(Reply),
    Retry(Reply),
    Message(String, Reply),
}

impl Cmd {
    fn reply(self, r: Result<(), HostError>) {
        let tx = match self {
            Cmd::Stop(tx) | Cmd::Retry(tx) | Cmd::Message(_, tx) => tx,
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
    fn tasks(&self) -> MutexGuard<'_, HashMap<HostSessionId, mpsc::Sender<Cmd>>> {
        self.tasks.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Host {
    /// The host, after the restart rule has run over every session left open.
    pub async fn open(parts: Parts) -> Result<Self, HostError> {
        let host = Host(Arc::new(Shared {
            parts,
            tasks: Mutex::default(),
            running: AtomicUsize::new(0),
        }));
        restart::run(&host.0).await?;
        Ok(host)
    }

    /// Starts a session: Queued (written before this answers), then its first run.
    pub async fn start(&self, setup: SessionSetup) -> Result<HostSessionId, HostError> {
        let p = &self.0.parts;
        let at = p.wall.now();
        let model = setup.model.clone().unwrap_or_default();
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
            bridge_wait: None,
            open_tools: Vec::new(),
        };
        p.store.save(record.clone()).await?;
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
        if text.trim().is_empty() {
            return Err(HostError::Invalid("a message has words"));
        }
        if text.chars().nth(MAX_MESSAGE_CHARS).is_some() {
            return Err(HostError::Invalid("a message is at most 20,000 characters"));
        }
        let text = text.to_owned();
        self.command(id, |r| Cmd::Message(text, r)).await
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
        let mut cmd = make(tx);
        // A task that ended without taking its sender out (it panicked) is replaced once.
        for _ in 0..2 {
            let mut tasks = self.0.tasks();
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
                Ok(()) => break,
                Err(TrySendError::Full(_)) => return Err(HostError::Busy),
                Err(TrySendError::Closed(c)) => {
                    tasks.remove(id);
                    cmd = c;
                }
            }
        }
        rx.await.map_err(|_| HostError::Gone)?
    }
}

impl Shared {
    /// Starts the task that runs `record`'s queued run.
    fn begin(self: &Arc<Self>, record: SessionRecord) {
        let mut tasks = self.tasks();
        if tasks.contains_key(&record.id) {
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
