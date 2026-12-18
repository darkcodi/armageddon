//! The single read-only Ask panel. The store owns acceptance, identity and
//! completion. A task owned by the host drives the accepted turn even when
//! the submitting connection disappears.

mod run;

use std::{
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock, atomic::Ordering},
    time::Duration,
};

use armageddon_proto::{
    Timestamp,
    local_api::agents::{
        Held, SessionState,
        assistant::{Ask, AskCitation, AskReceipt, WalkthroughStep},
    },
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot};

use super::{
    Cmd, Ends, Host, HostError, HostSessionId, Reply, SessionRecord, SessionSetup, Shared,
    StoreError, Turn, TurnKind,
};
use crate::{
    Role, RoleSpec, SessionId,
    mcp::{Proposes, RunRef},
    playbook::ask::{self, Evidence, Mask, Prepared},
};

#[expect(
    clippy::large_enum_variant,
    reason = "one owned writer response per submission, consumed immediately"
)]
pub enum Submitted {
    Replay(AskReceipt),
    Accepted {
        receipt: AskReceipt,
        record: SessionRecord,
    },
}

#[derive(Clone)]
pub struct AssistantFinish {
    pub session: HostSessionId,
    pub question_n: u64,
    pub run: Option<RunRef>,
    pub words_n: Option<u64>,
    pub record: SessionRecord,
    pub at: Timestamp,
    pub outcome: AssistantOutcome,
}

#[derive(Clone)]
pub enum AssistantOutcome {
    Answer {
        text: String,
        citations: Vec<AskCitation>,
        steps: Vec<WalkthroughStep>,
    },
    Failed,
    Stopped,
    Interrupted,
}

pub struct AssistantPreview {
    pub session: HostSessionId,
    pub question_n: u64,
    pub run: RunRef,
    pub words_n: Option<u64>,
    pub at: Timestamp,
    pub text: String,
}

/// Read this before generic interruption. Only the writer can establish
/// that a queued question has never started.
pub struct AssistantPending {
    pub session: SessionRecord,
    pub question_n: u64,
    pub request_digest: [u8; 32],
    pub run: Option<RunRef>,
    pub words_n: Option<u64>,
    pub unstarted: bool,
    pub mask: Mask,
}

#[derive(Clone)]
pub struct AskAdapter {
    cwd: PathBuf,
    pub(super) mask: Mask,
}

impl AskAdapter {
    pub fn new(cwd: PathBuf, mask: Mask) -> Self {
        Self { cwd, mask }
    }

    /// Inside the writer's acceptance transaction. The store verifies the
    /// session, request, next entry number and evidence before calling this.
    pub fn prepare(
        &self,
        request: &Ask,
        session: HostSessionId,
        previous: Option<SessionRecord>,
        question_n: u64,
        evidence: Evidence<'_>,
        at: Timestamp,
    ) -> Result<SessionRecord, StoreError> {
        if question_n == 0
            || !self.cwd.is_absolute()
            || previous.as_ref().map(|r| &r.id) != request.expected_session.as_ref()
        {
            return Err(inconsistent());
        }
        let state = SessionState::Queued {
            why: Held::AtOnce,
            since: at,
        };
        let mut record = if let Some(r) = previous {
            if r.id != session || !at_rest(&r) || r.setup.cwd != self.cwd {
                return Err(inconsistent());
            }
            r
        } else {
            SessionRecord {
                id: session.clone(),
                claude: SessionId::random(),
                setup: SessionSetup {
                    role: Role::Assistant,
                    cwd: self.cwd.clone(),
                    model: None,
                    prompt: None,
                    budget_usd: None,
                    workstream: None,
                    first: Turn::of("", TurnKind::Panel),
                    ends: Ends::Idle,
                    // Existing column representation. No HostRun is ever
                    // registered and core refuses this origin independently.
                    proposes: Proposes::Any,
                    thread: None,
                    nonce: None,
                },
                model: RoleSpec::of(Role::Assistant).default_model.to_owned(),
                state: state.clone(),
                started_at: at,
                ended_at: None,
                ran_ms: 0,
                running_since: None,
                cost_micros: None,
                claude_started: false,
                cut_mid_turn: false,
                resumed_after_restart: false,
                queued_turn: None,
                bridge_waits: Vec::new(),
                question: None,
                open_tools: Vec::new(),
                given_through: None,
                pressed_through: None,
                pending_guides: Vec::new(),
            }
        };
        let prepared = ask::prepare(request, evidence, self.mask)
            .map_err(|_| StoreError::Invalid("Cannot prepare Ask evidence".into()))?;
        let packet = prepared.queued().map_err(|_| inconsistent())?;
        let queued = Queued {
            session,
            question_n,
            packet: STANDARD.encode(packet),
        };
        record.state = state;
        record.ended_at = None;
        record.cut_mid_turn = false;
        record.queued_turn = Some(Turn::of(
            serde_json::to_string(&queued).map_err(|_| inconsistent())?,
            TurnKind::Panel,
        ));
        Ok(record)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Queued {
    session: HostSessionId,
    question_n: u64,
    packet: String,
}

fn inconsistent() -> StoreError {
    StoreError::Failed("Inconsistent Ask session".into())
}

fn valid(r: &SessionRecord) -> bool {
    r.is_panel()
        && r.setup.role == Role::Assistant
        && r.setup.first.text.is_empty()
        && r.setup.cwd.is_absolute()
        && r.setup.thread.is_none()
        && r.setup.workstream.is_none()
        && r.setup.prompt.is_none()
        && r.setup.nonce.is_none()
        && r.setup.ends == Ends::Idle
        && r.setup.proposes == Proposes::Any
        && r.setup.model.is_none()
        && r.setup.budget_usd.is_none()
        && r.given_through.is_none()
        && r.bridge_waits.is_empty()
        && r.open_tools.is_empty()
        && r.question.is_none()
}

fn at_rest(r: &SessionRecord) -> bool {
    valid(r)
        && r.queued_turn.is_none()
        && r.running_since.is_none()
        && matches!(
            r.state,
            SessionState::Idle | SessionState::Failed { .. } | SessionState::Stopped
        )
}

fn restore(r: &SessionRecord, pending: &AssistantPending) -> Result<Prepared, StoreError> {
    let t = r
        .queued_turn
        .as_ref()
        .filter(|t| {
            t.kind == TurnKind::Panel && t.text.len() <= super::store::MAX_QUEUED_TURN_BYTES
        })
        .ok_or_else(inconsistent)?;
    let queued: Queued = serde_json::from_str(&t.text).map_err(|_| inconsistent())?;
    if queued.session != r.id || queued.question_n != pending.question_n || pending.question_n == 0
    {
        return Err(inconsistent());
    }
    let bytes = STANDARD.decode(queued.packet).map_err(|_| inconsistent())?;
    Prepared::recover(&bytes, pending.request_digest, pending.mask).map_err(|_| inconsistent())
}

#[derive(Default)]
pub(super) struct Panel {
    id: OnceLock<HostSessionId>,
    sender: Mutex<Option<mpsc::Sender<Message>>>,
}

enum Message {
    Submit(
        Ask,
        AskAdapter,
        oneshot::Sender<Result<AskReceipt, HostError>>,
    ),
    Stop(HostSessionId, Reply),
    Recover(Box<AssistantPending>),
}

struct Worker {
    shared: Arc<Shared>,
    rx: mpsc::Receiver<Message>,
}

impl Host {
    pub async fn submit_assistant(
        &self,
        request: Ask,
        adapter: AskAdapter,
    ) -> Result<AskReceipt, HostError> {
        request
            .check()
            .map_err(|_| HostError::Invalid("invalid Ask submission"))?;
        let (tx, rx) = oneshot::channel();
        enqueue(&self.0, Message::Submit(request, adapter, tx))?;
        rx.await.map_err(|_| HostError::Gone)?
    }
}

impl Panel {
    pub(super) fn owns(&self, id: &HostSessionId) -> bool {
        self.id.get() == Some(id)
    }

    fn bind(&self, id: &HostSessionId) -> Result<(), StoreError> {
        if self.id.get_or_init(|| id.clone()) != id {
            return Err(inconsistent());
        }
        Ok(())
    }
}

pub(super) fn command(shared: &Arc<Shared>, id: &HostSessionId, cmd: Cmd) -> Result<(), HostError> {
    match cmd {
        Cmd::Stop(reply) => enqueue(shared, Message::Stop(id.clone(), reply)),
        _ => Err(HostError::Conflict("use Ask for this session")),
    }
}

// The actor is reserved before acceptance, including the first submission
// where there is no session id yet. Its only sender is removed under the
// same lock used to enqueue, so a racing receipt can never lose its driver.
fn enqueue(shared: &Arc<Shared>, message: Message) -> Result<(), HostError> {
    let mut slot = shared
        .panel
        .sender
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if *shared.closing.borrow() {
        return Err(HostError::Gone);
    }
    let sender = slot.get_or_insert_with(|| {
        let (tx, rx) = mpsc::channel(16);
        shared.running.fetch_add(1, Ordering::SeqCst);
        let counted = super::session::Counted(shared.clone());
        let worker = Worker {
            shared: shared.clone(),
            rx,
        };
        let mut closing = shared.closing.subscribe();
        tokio::spawn(async move {
            let _counted = counted;
            let task = worker.work();
            tokio::pin!(task);
            tokio::select! {
                _ = &mut task => {}
                _ = async { let _ = closing.wait_for(|v| *v).await; } => {
                    let _ = tokio::time::timeout(Duration::from_secs(4), task).await;
                }
            }
        });
        tx
    });
    sender.try_send(message).map_err(|e| match e {
        mpsc::error::TrySendError::Closed(_) => HostError::Gone,
        mpsc::error::TrySendError::Full(_) => HostError::Busy,
    })
}

impl Worker {
    fn now(&self) -> Timestamp {
        self.shared.parts.wall.now().into()
    }

    async fn work(mut self) {
        loop {
            let msg = {
                let mut slot = self
                    .shared
                    .panel
                    .sender
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                match self.rx.try_recv() {
                    Ok(msg) if !*self.shared.closing.borrow() => msg,
                    _ => {
                        *slot = None;
                        return;
                    }
                }
            };
            if let Some(pending) = self.accept(msg).await {
                self.drive(pending).await;
            }
        }
    }

    async fn accept(&self, msg: Message) -> Option<AssistantPending> {
        match msg {
            Message::Recover(p) => Some(*p),
            Message::Stop(_, tx) => {
                let _ = tx.send(Err(HostError::Conflict("no active Ask turn")));
                None
            }
            Message::Submit(request, adapter, tx) => {
                let mask = adapter.mask;
                let Ok(request_digest) = ask::request_digest(&request) else {
                    let _ = tx.send(Err(HostError::Invalid("invalid Ask submission")));
                    return None;
                };
                let result = self
                    .shared
                    .parts
                    .store
                    .submit_assistant(request, adapter, self.now())
                    .await;
                match result {
                    Err(e) => {
                        let _ = tx.send(Err(e.into()));
                        None
                    }
                    Ok(Submitted::Replay(receipt)) => {
                        let _ = tx.send(Ok(receipt));
                        None
                    }
                    Ok(Submitted::Accepted { receipt, record }) => {
                        if receipt.session != record.id
                            || !valid(&record)
                            || self.shared.panel.bind(&record.id).is_err()
                        {
                            let _ = tx.send(Err(inconsistent().into()));
                            return None;
                        }
                        let question_n = receipt.entry.n;
                        let _ = tx.send(Ok(receipt));
                        Some(AssistantPending {
                            session: record,
                            question_n,
                            request_digest,
                            run: None,
                            words_n: None,
                            unstarted: true,
                            mask,
                        })
                    }
                }
            }
        }
    }
}

pub(super) async fn recover(shared: &Arc<Shared>) -> Result<Option<AssistantPending>, HostError> {
    let store = &shared.parts.store;
    if let Some(id) = store.assistant().await? {
        shared.panel.bind(&id)?;
    }
    let Some(p) = store.pending_assistant().await? else {
        // Ended sessions need not appear in open_sessions. Check the
        // durable panel identity even after a Stop or failure.
        if let Some(id) = shared.panel.id.get() {
            let record = store.session(id.clone()).await?.ok_or_else(inconsistent)?;
            if &record.id != id || !at_rest(&record) {
                return Err(inconsistent().into());
            }
        }
        return Ok(None);
    };
    if !shared.panel.owns(&p.session.id) || !valid(&p.session) || p.question_n == 0 {
        return Err(inconsistent().into());
    }
    if p.unstarted
        && p.run.is_none()
        && p.words_n.is_none()
        && p.session.running_since.is_none()
        && matches!(p.session.state, SessionState::Queued { .. })
        && restore(&p.session, &p).is_ok()
    {
        return Ok(Some(p));
    }
    let finish = run::completion(shared, p, AssistantOutcome::Interrupted, None);
    store.finish_assistant(finish).await?;
    Ok(None)
}

pub(super) fn resume(shared: &Arc<Shared>, p: AssistantPending) -> Result<(), HostError> {
    enqueue(shared, Message::Recover(Box::new(p)))
}

impl Panel {
    pub(super) fn close(&self) {
        self.sender
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
    }
}
