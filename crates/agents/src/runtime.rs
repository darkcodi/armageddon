//! The two abstractions (vision §Agents): sessions with tools, and single structured calls.

use std::future::Future;
use std::pin::Pin;

use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};

use crate::model::{AgentEvent, PermissionAnswer, RequestId, RuntimeCaps, Usage};
use crate::playbook::commitments::{
    AdmittedCommitments, CommitmentRequest, Completed, ExtractError,
};
use crate::playbook::reply::{AdmittedRedraft, RedraftError, RedraftRequest};
use crate::spec::{InferenceRequest, SessionSpec, SpecError};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Only the governor constructs this launch. There is no tool, hook,
/// endpoint, or interactive variant.
pub struct AdmittedAssistant {
    pub(crate) ticket: crate::governor::Ticket,
    pub(crate) cwd: std::path::PathBuf,
    pub(crate) model: String,
    pub(crate) system: String,
}

impl AdmittedAssistant {
    pub fn session(&self) -> &crate::SessionId {
        &self.ticket.session
    }
    pub fn resumed(&self) -> bool {
        self.ticket.resumed
    }
    pub fn model(&self) -> &str {
        &self.model
    }
    pub fn budget(&self) -> Option<crate::Budget> {
        self.ticket.budget
    }
}

/// A single admitted review. The process driver owns the checkout even
/// if the consumer disappears. No caller-supplied command or tool list.
pub struct AdmittedReviewer {
    pub(crate) ticket: crate::governor::Ticket,
    pub(crate) model: armageddon_proto::local_api::ids::ModelName,
    pub(crate) system: String,
    pub(crate) guard: ReviewGuard,
    /// The run's own `CLAUDE_CODE_TMPDIR`, made by the launcher.
    pub(crate) tmp: std::path::PathBuf,
}

impl AdmittedReviewer {
    pub fn ticket(&self) -> &crate::governor::Ticket {
        &self.ticket
    }
    pub fn cwd(&self) -> &std::path::Path {
        self.guard.lease.cwd()
    }
    pub fn tmp(&self) -> &std::path::Path {
        &self.tmp
    }
}

pub(crate) struct ReviewGuard {
    pub lease: crate::git::review::Lease,
    pub gone: oneshot::Sender<()>,
}

/// A one-turn Coder. No tool dispatcher, endpoint or launch command.
/// Only the supervised backend can attest that every writer has exited.
pub struct AdmittedCoder {
    pub(crate) ticket: crate::governor::Ticket,
    pub(crate) model: armageddon_proto::local_api::ids::ModelName,
    pub(crate) cwd: std::path::PathBuf,
    pub(crate) system: String,
    pub(crate) gone: oneshot::Sender<()>,
    pub(crate) gate: Option<crate::playbook::coder::gate::Gate>,
    /// The run's own `CLAUDE_CODE_TMPDIR`, made by the launcher.
    pub(crate) tmp: std::path::PathBuf,
}

impl AdmittedCoder {
    /// The launcher must start the editor through this gate
    /// (Gate::command), in a process group of its own, and report its pid.
    /// The editor execs only once the host has recorded who it is.
    pub fn take_gate(&mut self) -> Option<crate::playbook::coder::gate::Gate> {
        self.gate.take()
    }
    pub fn ticket(&self) -> &crate::governor::Ticket {
        &self.ticket
    }
    pub fn model(&self) -> &str {
        self.model.as_str()
    }
    pub fn cwd(&self) -> &std::path::Path {
        &self.cwd
    }
    pub fn tmp(&self) -> &std::path::Path {
        &self.tmp
    }
    pub fn system(&self) -> &str {
        &self.system
    }
    /// Independent of the event stream, including its leader's Exited event.
    pub fn writers_gone(self) {
        let _ = self.gone.send(());
    }
}

/// Sessions with tools: Claude Code now, others later. Object-safe, for `dyn`.
pub trait AgentRuntime: Send + Sync {
    /// Nonblocking handoff. None means nothing started. Claude Code's runtime
    /// and private scripts implement this. There is no fallback to the
    /// ordinary session launcher.
    fn admitted_coder(&self, _spec: AdmittedCoder) -> Option<SessionHandle> {
        None
    }

    fn admitted_reviewer(
        &self,
        _spec: AdmittedReviewer,
    ) -> BoxFuture<'_, Result<SessionHandle, RuntimeError>> {
        Box::pin(async { Err(RuntimeError::Gone) })
    }

    fn admitted_assistant(
        &self,
        _spec: AdmittedAssistant,
    ) -> BoxFuture<'_, Result<SessionHandle, RuntimeError>> {
        Box::pin(async { Err(RuntimeError::Gone) })
    }

    /// Build an interactive launch from this runtime's own program and
    /// environment. The app owns that process, outside headless admission.
    fn live_launch(&self, _spec: &SessionSpec) -> Result<crate::claude::LaunchSpec, RuntimeError> {
        Err(RuntimeError::Gone)
    }

    /// One bounded step of removing what an admitted run left with this
    /// runtime outside the daemon's record: Claude Code's transcript and
    /// scratch ([`crate::claude::leftovers`]). Blocking. Done once nothing is
    /// left, or when the runtime keeps nothing.
    fn forget(
        &self,
        _run: &crate::claude::leftovers::Run,
        _step: crate::fdtree::Step,
    ) -> Result<crate::fdtree::Progress, crate::claude::leftovers::Error> {
        Ok(crate::fdtree::Progress::Done)
    }

    fn capabilities(&self) -> RuntimeCaps;
    /// Starts a new session with `spec.id`.
    fn start(&self, spec: SessionSpec) -> BoxFuture<'_, Result<SessionHandle, RuntimeError>>;
    /// Picks up the session `spec.id`, with the role's flags again.
    fn resume(&self, spec: SessionSpec) -> BoxFuture<'_, Result<SessionHandle, RuntimeError>>;
}

/// One structured call: Claude now, others later. Object-safe; [`generate`] is the typed
/// way in.
pub trait Inference: Send + Sync {
    /// Only the governor can forward a selection after its durable claim.
    fn commitments(
        &self,
        _request: CommitmentRequest,
    ) -> BoxFuture<'_, Result<Completed, ExtractError>> {
        Box::pin(async { Err(ExtractError::Refused) })
    }

    fn admitted_commitments(
        &self,
        _request: AdmittedCommitments,
    ) -> BoxFuture<'_, Result<Generated<Value>, InferenceError>> {
        Box::pin(async {
            Err(InferenceError::Spawn(
                "commitment backend unavailable".into(),
            ))
        })
    }

    /// Only a governed inference accepts a playbook's redraft request.
    fn redraft_json(
        &self,
        _request: RedraftRequest,
    ) -> BoxFuture<'_, Result<Generated<Value>, RedraftError>> {
        Box::pin(async { Err(RedraftError::Refused) })
    }

    /// Backend entry point. Only an admitted, preflighted request can reach it.
    fn admitted_redraft(
        &self,
        _request: AdmittedRedraft,
    ) -> BoxFuture<'_, Result<Generated<Value>, InferenceError>> {
        Box::pin(async { Err(SpecError::NotInference(crate::Role::Drafter).into()) })
    }

    /// Runs `req` and returns the output, which the runtime has checked against `schema`.
    fn generate_json(
        &self,
        req: InferenceRequest,
        schema: Value,
    ) -> BoxFuture<'_, Result<Generated<Value>, InferenceError>>;
}

/// A call's answer, with what it cost and what answered it.
#[derive(Debug, Clone, PartialEq)]
pub struct Generated<T> {
    pub value: T,
    pub cost_usd: Option<f64>,
    pub usage: Usage,
    /// The model that answered, as the runtime names it (`claude-haiku-5-5`).
    pub model: Option<String>,
    /// The runtime's version at the time of the call (`2.1.348 (Claude Code)`).
    pub version: Option<String>,
}

/// The JSON Schema `T` is asked for in.
pub fn schema_for<T: JsonSchema>() -> Value {
    schemars::schema_for!(T).to_value()
}

/// One structured call, read into `T`.
pub async fn generate<T>(
    inference: &dyn Inference,
    req: InferenceRequest,
) -> Result<Generated<T>, InferenceError>
where
    T: JsonSchema + DeserializeOwned,
{
    let g = inference.generate_json(req, schema_for::<T>()).await?;
    let value =
        serde_path_to_error::deserialize(&g.value).map_err(|e| InferenceError::Mismatch {
            path: e.path().to_string(),
            message: e.inner().to_string(),
        })?;
    Ok(Generated {
        value,
        cost_usd: g.cost_usd,
        usage: g.usage,
        model: g.model,
        version: g.version,
    })
}

#[derive(Debug, thiserror::Error)]
pub enum RuntimeError {
    #[error(transparent)]
    Spec(#[from] SpecError),
    #[error("couldn't start the agent: {0}")]
    Spawn(#[source] std::io::Error),
    /// The session has ended; nothing more can be sent to it.
    #[error("the session has ended")]
    Gone,
    /// Its input was closed with `close_input`.
    #[error("the session's input is closed")]
    InputClosed,
    /// Not a request that is waiting: answered already, withdrawn, or never asked.
    #[error("no permission request {0} is waiting")]
    NotPending(RequestId),
    /// A session wrapped by [`Permissions`](crate::permissions::Permissions) is answered
    /// only by it: the person's answer goes through `Permissions::decide`.
    #[error("permission requests here are answered through Permissions::decide")]
    AnsweredByPermissions,
    #[error("{0}")]
    Other(String),
    /// The governor won't let it start.
    #[error("the governor refused it: {0}")]
    Refused(crate::governor::Refused),
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum InferenceError {
    #[error(transparent)]
    Spec(#[from] SpecError),
    #[error("couldn't start the call: {0}")]
    Spawn(String),
    /// The process ended without a result to read: a flag or schema it turned down, or a
    /// crash. `stderr` is the end of what it wrote there.
    #[error("the call exited with {code:?} and no result: {stderr}")]
    Exit { code: Option<i32>, stderr: String },
    /// A result that says it failed (`is_error`), such as a spent budget.
    #[error("the call failed ({subtype}): {}", errors.join("; "))]
    Failed {
        subtype: String,
        errors: Vec<String>,
        /// What the call cost, as its result says: a failed call can still spend.
        cost_usd: Option<f64>,
    },
    /// A result with no `structured_output`.
    #[error("the call gave no structured output")]
    NoOutput { cost_usd: Option<f64> },
    /// Output that doesn't read as the type asked for.
    #[error("the output doesn't match at {path}: {message}")]
    Mismatch { path: String, message: String },
    #[error("the call took longer than {0:?}")]
    Timeout(std::time::Duration),
    /// The governor won't let it start.
    #[error("the governor refused it: {0}")]
    Refused(crate::governor::Refused),
}

impl InferenceError {
    /// What the call cost, when it got as far as a result that says.
    pub fn cost_usd(&self) -> Option<f64> {
        match self {
            Self::Failed { cost_usd, .. } | Self::NoOutput { cost_usd } => *cost_usd,
            _ => None,
        }
    }
}

/// What a handle asks of the task that drives its session.
#[derive(Debug)]
pub enum Command {
    Send(String, oneshot::Sender<Result<(), RuntimeError>>),
    Answer(
        RequestId,
        PermissionAnswer,
        oneshot::Sender<Result<(), RuntimeError>>,
    ),
    Interrupt(oneshot::Sender<Result<(), RuntimeError>>),
    CloseInput(oneshot::Sender<Result<(), RuntimeError>>),
    Stop(oneshot::Sender<Result<(), RuntimeError>>),
}

/// Run when a handle is dropped without its session having ended.
pub type DropHook = Box<dyn FnOnce() + Send + Sync>;

/// A running session, the same type for every runtime. Events come in order and end with
/// [`AgentEvent::Exited`].
///
/// Dropping the handle ends the session: the runtime's drop hook acts at once (for
/// Claude Code, SIGTERM to its process group), and the task behind it finishes the job.
pub struct SessionHandle {
    commands: mpsc::Sender<Command>,
    events: mpsc::Receiver<AgentEvent>,
    pid: Option<u32>,
    on_drop: Option<DropHook>,
}

impl std::fmt::Debug for SessionHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionHandle")
            .field("pid", &self.pid)
            .finish_non_exhaustive()
    }
}

impl SessionHandle {
    /// For runtimes: a handle over the task's channels.
    pub fn new(
        commands: mpsc::Sender<Command>,
        events: mpsc::Receiver<AgentEvent>,
        pid: Option<u32>,
        on_drop: Option<DropHook>,
    ) -> Self {
        Self {
            commands,
            events,
            pid,
            on_drop,
        }
    }

    /// The handle's parts, its drop hook taken out so it runs only where the parts go:
    /// for a runtime that wraps another's sessions.
    pub(crate) fn into_parts(
        mut self,
    ) -> (
        mpsc::Sender<Command>,
        mpsc::Receiver<AgentEvent>,
        Option<u32>,
        Option<DropHook>,
    ) {
        let hook = self.on_drop.take();
        let (_, empty) = mpsc::channel(1);
        let events = std::mem::replace(&mut self.events, empty);
        (self.commands.clone(), events, self.pid, hook)
    }

    /// The process's id, for a runtime that has one. Its process group has the same id.
    pub fn pid(&self) -> Option<u32> {
        self.pid
    }

    async fn ask(
        &self,
        make: impl FnOnce(oneshot::Sender<Result<(), RuntimeError>>) -> Command,
    ) -> Result<(), RuntimeError> {
        let (tx, rx) = oneshot::channel();
        self.commands
            .send(make(tx))
            .await
            .map_err(|_| RuntimeError::Gone)?;
        rx.await.map_err(|_| RuntimeError::Gone)?
    }

    /// A turn: a message from the person or the daemon.
    pub async fn send(&self, text: impl Into<String>) -> Result<(), RuntimeError> {
        let text = text.into();
        self.ask(|tx| Command::Send(text, tx)).await
    }

    /// Answers a [`PermissionRequest`](crate::model::PermissionRequest). A request is
    /// answered once: a second answer, or one to a request that isn't waiting, is an
    /// error and sends nothing.
    pub async fn answer(
        &self,
        id: &RequestId,
        answer: PermissionAnswer,
    ) -> Result<(), RuntimeError> {
        let id = id.clone();
        self.ask(|tx| Command::Answer(id, answer, tx)).await
    }

    /// Queue the two park commands in order while the owner continues
    /// draining events. Only the driver's exit, never a command reply,
    /// allows a second process to take over the conversation.
    pub(crate) fn park(&self) -> BoxFuture<'static, ()> {
        let commands = self.commands.clone();
        Box::pin(async move {
            let (interrupt, _) = oneshot::channel();
            let (stop, _) = oneshot::channel();
            if commands.send(Command::Interrupt(interrupt)).await.is_ok() {
                let _ = commands.send(Command::Stop(stop)).await;
            }
        })
    }

    /// Ends the turn now. The session stays up for the next message.
    pub async fn interrupt(&self) -> Result<(), RuntimeError> {
        self.ask(Command::Interrupt).await
    }

    /// No more messages: the session ends once it is idle.
    pub async fn close_input(&self) -> Result<(), RuntimeError> {
        self.ask(Command::CloseInput).await
    }

    /// Ends the session now: SIGTERM, then SIGKILL after a grace. Returns once it has
    /// ended. Its events, `Exited` last, can still be read.
    pub async fn stop(&self) -> Result<(), RuntimeError> {
        self.ask(Command::Stop).await
    }

    /// The next event; `None` once `Exited` has been read.
    pub async fn next_event(&mut self) -> Option<AgentEvent> {
        self.events.recv().await
    }
}

impl Drop for SessionHandle {
    fn drop(&mut self) {
        if let Some(hook) = self.on_drop.take() {
            hook();
        }
    }
}
