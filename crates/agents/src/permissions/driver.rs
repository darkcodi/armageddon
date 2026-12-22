//! The driver: a session's permission requests answered in order, by the daemon itself, the
//! person's rules, then the person, and every waiting prompt ended once.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use armageddon_proto::Timestamp;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use super::host::{By, Ended, Expiry, Outcome, PermissionHost};
use super::{
    Choice, DENIED, DENIED_WROTE, EXPIRED, Prompt, PromptId, RequestId, Rule, Rules, RunFacts,
    builtin,
};
use crate::model::{AgentEvent, PermissionAnswer, PermissionRequest};
use crate::runtime::{Command, RuntimeError, SessionHandle};

/// What the model is told when its request couldn't be shown to the person.
pub const NOT_SHOWN: &str = "The request couldn't be shown to the person, so it wasn't allowed.";

/// What the daemon sets.
#[derive(Clone)]
pub struct PermissionConfig {
    /// How long a prompt waits for the person before it is denied with [`EXPIRED`]. While it
    /// waits, the run holds its place in the governor.
    pub expire_after: Duration,
    /// The time a prompt was asked at.
    pub now: Arc<dyn Fn() -> Timestamp + Send + Sync>,
    /// How long an expiry the host couldn't decide waits before it is tried again, doubling
    /// to `retry_most`. The prompt waits meanwhile.
    pub retry_first: Duration,
    pub retry_most: Duration,
}

impl PermissionConfig {
    /// With the system's clock.
    pub fn new(expire_after: Duration) -> Self {
        Self {
            expire_after,
            now: Arc::new(|| Timestamp::from(jiff::Timestamp::now())),
            retry_first: Duration::from_secs(5),
            retry_most: Duration::from_secs(60),
        }
    }
}

impl std::fmt::Debug for PermissionConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PermissionConfig")
            .field("expire_after", &self.expire_after)
            .finish_non_exhaustive()
    }
}

/// Why the person's answer wasn't taken.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DecideError {
    /// Answered already, withdrawn, expired, or its run ended: the answer is dropped, and
    /// nothing is sent.
    #[error("{0} isn't waiting for an answer any more")]
    NotWaiting(PromptId),
    /// "Always allow" for a prompt that offers no rule. It still waits.
    #[error("{0} has no rule to make")]
    NoRule(PromptId),
}

struct Waiting {
    tx: oneshot::Sender<Choice>,
    has_rule: bool,
}

struct Inner {
    host: Arc<dyn PermissionHost>,
    config: PermissionConfig,
    /// The prompts waiting for the person. An entry leaves it exactly once: by `decide`, by
    /// expiry, or as its prompt ends.
    book: Mutex<HashMap<PromptId, Waiting>>,
}

impl Inner {
    fn book(&self) -> std::sync::MutexGuard<'_, HashMap<PromptId, Waiting>> {
        self.book.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes the prompt out of the book: `false` when something else took it first.
    fn take(&self, id: &PromptId) -> bool {
        self.book().remove(id).is_some()
    }
}

/// Permission prompts for every session it wraps. The daemon holds one, and answers the
/// person's choices through [`decide`](Self::decide).
#[derive(Clone)]
pub struct Permissions(Arc<Inner>);

/// A [`Permissions`] that doesn't keep it alive: for a host that answers through it.
#[derive(Clone)]
pub struct WeakPermissions(Weak<Inner>);

impl WeakPermissions {
    pub fn upgrade(&self) -> Option<Permissions> {
        self.0.upgrade().map(Permissions)
    }
}

impl std::fmt::Debug for Permissions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Permissions")
            .field("config", &self.0.config)
            .finish_non_exhaustive()
    }
}

/// How a waiting prompt ended, as its timer task saw it.
enum Resolved {
    Chose(Choice),
    Expired,
    /// Withdrawn in the store: nothing is sent.
    Gone,
}

impl Permissions {
    pub fn new(host: Arc<dyn PermissionHost>, config: PermissionConfig) -> Self {
        Self(Arc::new(Inner {
            host,
            config,
            book: Mutex::new(HashMap::new()),
        }))
    }

    pub fn downgrade(&self) -> WeakPermissions {
        WeakPermissions(Arc::downgrade(&self.0))
    }

    /// The person's answer to a waiting prompt: the daemon's `decide` path, and the only
    /// way a person's choice, or a rule, comes in.
    pub fn decide(&self, id: &PromptId, choice: Choice) -> Result<(), DecideError> {
        let mut book = self.0.book();
        match book.get(id) {
            None => return Err(DecideError::NotWaiting(id.clone())),
            Some(w) if choice == Choice::AlwaysAllow && !w.has_rule => {
                return Err(DecideError::NoRule(id.clone()));
            }
            Some(_) => {}
        }
        // Sent while the book is held, so the timer that finds the entry gone finds the
        // choice already in its channel.
        match book.remove(id) {
            Some(w) => {
                w.tx.send(choice)
                    .map_err(|_| DecideError::NotWaiting(id.clone()))
            }
            None => Err(DecideError::NotWaiting(id.clone())),
        }
    }

    /// The session, with its permission requests answered here. Its events all pass on, in
    /// order. Its `answer` is refused: only this answers.
    pub fn wrap(&self, handle: SessionHandle, run: RunFacts) -> SessionHandle {
        let (commands, events, pid, on_drop) = handle.into_parts();
        let (cmd_tx, mut cmd_rx) = mpsc::channel::<Command>(16);
        let to_session = commands.clone();
        tokio::spawn(async move {
            while let Some(c) = cmd_rx.recv().await {
                match c {
                    Command::Answer(_, _, tx) => {
                        let _ = tx.send(Err(RuntimeError::AnsweredByPermissions));
                    }
                    other => {
                        if to_session.send(other).await.is_err() {
                            break;
                        }
                    }
                }
            }
        });
        let (out_tx, out_rx) = mpsc::channel(256);
        let (done_tx, done_rx) = mpsc::unbounded_channel();
        let driver = Driver {
            perms: self.clone(),
            run,
            commands,
            waiting: HashMap::new(),
            done_tx,
        };
        tokio::spawn(driver.run(events, done_rx, out_tx));
        SessionHandle::new(cmd_tx, out_rx, pid, on_drop)
    }
}

/// A prompt the person hasn't answered yet.
struct Wait {
    id: PromptId,
    req: PermissionRequest,
    rule: Option<Rule>,
    timer: JoinHandle<()>,
}

struct Driver {
    perms: Permissions,
    run: RunFacts,
    commands: mpsc::Sender<Command>,
    waiting: HashMap<RequestId, Wait>,
    done_tx: mpsc::UnboundedSender<(RequestId, Resolved)>,
}

/// Waits for the person's choice, or the bound. At the bound the host's store decides: a
/// choice it took first is sent, never an expiry, and an expiry it can't record is tried
/// again, the prompt waiting meanwhile. Claude Code is told only what the store holds.
async fn wait_for(
    inner: Arc<Inner>,
    id: PromptId,
    mut rx: oneshot::Receiver<Choice>,
    done: mpsc::UnboundedSender<(RequestId, Resolved)>,
) {
    let mut wait = inner.config.expire_after;
    let mut retry = inner.config.retry_first;
    let resolved = loop {
        tokio::select! {
            biased;
            c = &mut rx => match c {
                Ok(c) => break Resolved::Chose(c),
                Err(_) => return,
            },
            () = tokio::time::sleep(wait) => {}
        }
        let expiry = inner.host.expire(&id);
        let expiry = tokio::select! {
            biased;
            c = &mut rx => match c {
                Ok(c) => break Resolved::Chose(c),
                Err(_) => return,
            },
            e = expiry => e,
        };
        let then = match expiry {
            Expiry::Failed => {
                wait = retry;
                retry = (retry * 2).min(inner.config.retry_most);
                continue;
            }
            Expiry::Expired => Resolved::Expired,
            Expiry::Gone => Resolved::Gone,
            Expiry::Answered(c) => Resolved::Chose(c),
        };
        if inner.take(&id) {
            break then;
        }
        // `decide` took it meanwhile, once the store had the answer: its choice is in the
        // channel.
        match rx.await {
            Ok(c) => break Resolved::Chose(c),
            Err(_) => return,
        }
    };
    let _ = done.send((id.request, resolved));
}

impl Driver {
    fn host(&self) -> &dyn PermissionHost {
        self.perms.0.host.as_ref()
    }

    async fn run(
        mut self,
        mut events: mpsc::Receiver<AgentEvent>,
        mut done: mpsc::UnboundedReceiver<(RequestId, Resolved)>,
        out: mpsc::Sender<AgentEvent>,
    ) {
        let mut out = Some(out);
        loop {
            tokio::select! {
                ev = events.recv() => {
                    let Some(ev) = ev else {
                        self.end_all();
                        return;
                    };
                    match &ev {
                        AgentEvent::PermissionRequest(req) => self.request(req.clone()).await,
                        AgentEvent::PermissionCancelled { request_id } => {
                            self.cancelled(request_id);
                        }
                        // Nothing can be sent once the process is gone.
                        AgentEvent::Exited { .. } => self.end_all(),
                        _ => {}
                    }
                    if let Some(tx) = &out
                        && tx.send(ev).await.is_err()
                    {
                        // The handle is gone, and its drop hook ends the session: read on,
                        // to end what waits.
                        out = None;
                    }
                }
                Some((request, resolved)) = done.recv() => self.resolved(&request, resolved).await,
            }
        }
    }

    fn prompt_id(&self, req: &PermissionRequest) -> PromptId {
        PromptId {
            session: self.run.session.clone(),
            request: req.request_id.clone(),
        }
    }

    async fn request(&mut self, req: PermissionRequest) {
        let id = self.prompt_id(&req);
        // Read at each request, never kept: what the person sets, or a rule another run of the
        // workstream made, or one the person removed, counts from the next call.
        let pre = self.host().pre_allowed().await;
        if let Some(a) = builtin::answer(&self.run, &req, &pre) {
            return self.send(&id, &req, a, By::Builtin, None).await;
        }
        // Rules that can't be read answer nothing: the person is asked. A loose run has
        // none to read.
        if let Some(ws) = &self.run.workstream {
            let rules = self.host().rules(ws, self.run.kind).await;
            if let Some(a) = rules
                .ok()
                .and_then(|r| Rules::new(r).answer(&self.run, &req))
            {
                let prompt = Prompt::new(&self.run, &req, (self.perms.0.config.now)());
                self.host().by_rule(&prompt).await;
                return self.send(&id, &req, a, By::Rule, None).await;
            }
        }
        let prompt = Prompt::new(&self.run, &req, (self.perms.0.config.now)());
        let (tx, rx) = oneshot::channel();
        self.perms.0.book().insert(
            id.clone(),
            Waiting {
                tx,
                has_rule: prompt.rule.is_some(),
            },
        );
        let timer = tokio::spawn(wait_for(
            Arc::clone(&self.perms.0),
            id.clone(),
            rx,
            self.done_tx.clone(),
        ));
        // In the book before it is shown: the person's answer may come the moment it is.
        self.waiting.insert(
            req.request_id.clone(),
            Wait {
                id: id.clone(),
                req: req.clone(),
                rule: prompt.rule.clone(),
                timer,
            },
        );
        if self.host().show(&prompt).await.is_err()
            && let Some(w) = self.waiting.remove(&req.request_id)
        {
            // Nobody can see it, so nobody can answer it: denied now, never left waiting.
            w.timer.abort();
            self.perms.0.take(&w.id);
            let deny = PermissionAnswer::Deny {
                message: NOT_SHOWN.into(),
            };
            self.send(&w.id, &w.req, deny, By::Builtin, None).await;
        }
    }

    /// Claude Code withdrew the request: its card goes, and an answer to it is never sent.
    fn cancelled(&mut self, request: &RequestId) {
        if let Some(w) = self.waiting.remove(request) {
            self.end(w, Ended::Cancelled);
            tracing::debug!(%request, "Claude Code withdrew a permission request");
        }
    }

    /// The run ended: every waiting card goes, and nothing is sent.
    fn end_all(&mut self) {
        for (_, w) in std::mem::take(&mut self.waiting) {
            self.end(w, Ended::RunEnded);
        }
    }

    fn end(&self, w: Wait, why: Ended) {
        w.timer.abort();
        self.perms.0.take(&w.id);
        self.host().withdraw(&w.id, why);
    }

    async fn resolved(&mut self, request: &RequestId, resolved: Resolved) {
        // Not waiting any more (withdrawn meanwhile): the answer is dropped.
        let Some(w) = self.waiting.remove(request) else {
            return;
        };
        let deny = |message: String| PermissionAnswer::Deny { message };
        match resolved {
            // The store expired it: its card went with that.
            Resolved::Expired => {
                self.send(&w.id, &w.req, deny(EXPIRED.into()), By::Expiry, None)
                    .await;
            }
            Resolved::Gone => {}
            Resolved::Chose(Choice::AllowOnce) => {
                self.send(&w.id, &w.req, PermissionAnswer::AllowOnce, By::Person, None)
                    .await;
            }
            Resolved::Chose(Choice::AlwaysAllow) => {
                // The store made the rule with the answer, before it came here.
                let saved = w.rule.as_ref().map(|_| Ok(()));
                self.send(
                    &w.id,
                    &w.req,
                    PermissionAnswer::AllowOnce,
                    By::Person,
                    saved,
                )
                .await;
            }
            Resolved::Chose(Choice::Deny) => {
                self.send(&w.id, &w.req, deny(DENIED.into()), By::Person, None)
                    .await;
            }
            Resolved::Chose(Choice::DenyAndExplain { words }) => {
                let message = format!("{DENIED_WROTE}{}", words.as_str());
                self.send(&w.id, &w.req, deny(message), By::Person, None)
                    .await;
            }
        }
    }

    /// Sends the answer, an allow only once the hook's judge has passed it, and records it.
    async fn send(
        &self,
        id: &PromptId,
        req: &PermissionRequest,
        answer: PermissionAnswer,
        by: By,
        rule: Option<Result<(), String>>,
    ) {
        let (answer, by) = match answer {
            PermissionAnswer::AllowOnce => match builtin::fence(&self.run, req) {
                Some(message) => (PermissionAnswer::Deny { message }, By::Fence),
                None => (PermissionAnswer::AllowOnce, by),
            },
            deny => (deny, by),
        };
        let (tx, rx) = oneshot::channel();
        let sent = self
            .commands
            .send(Command::Answer(req.request_id.clone(), answer.clone(), tx))
            .await
            .is_ok()
            && matches!(rx.await, Ok(Ok(())));
        self.host().record(
            id,
            &Outcome {
                by,
                answer,
                rule,
                sent,
            },
        );
    }
}
