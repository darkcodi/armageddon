//! A single governed Coder turn: Claude Code's runtime, or a private script.
//! Neither the editor nor a waiter receives a tool dispatcher; the runtime
//! answers the editor's asks itself.
//! The host keeps one Driver and durably records the outstanding run before
//! calling start. After a crash, only the writer can reconcile that record.

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use armageddon_proto::local_api::{agents::settings::MAX_ROLE_AT_ONCE, ids::ModelName};
use tokio::{sync::oneshot, time::timeout};

use super::{
    gate::{Release, gate},
    plan::MAX_RESULT,
    result::{Current, Editor, Exit},
};
use crate::{
    AgentEvent, Budget, Role, SessionHandle, SessionId,
    governor::{Admitted, Permit, RunId, Ticket, day},
    roles::CODER,
    runtime::AdmittedCoder,
};

const TURN: Duration = Duration::from_secs(15 * 60);
const DRAIN: Duration = Duration::from_secs(10);
/// About four events a tool call; the turn's time bounds it too.
const MAX_EVENTS: usize = 8192;
/// Claude Code's word for a host without the sandbox the Coder requires.
const NO_SANDBOX: &str = "sandbox_required_unavailable";

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("The Coder run could not start.")]
    Refused,
    #[error("Could not confirm the end of the Coder run.")]
    Uncertain,
    #[error("Could not confirm the Coder charge.")]
    Settlement,
}

/// Only the transport outcome. Even a complete report must go through
/// Run::finish, which checks its nonce, binding and the actual files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    Reported,
    Failed,
    Stopped,
    /// Claude Code refused to start without its sandbox. Nothing ran.
    Unavailable,
}

pub struct Waiter {
    end: oneshot::Receiver<Result<End, Error>>,
    leader: Option<u32>,
    gate: Option<Release>,
}

impl Waiter {
    /// The editor's group leader, as the launcher reported it.
    pub fn leader(&self) -> Option<u32> {
        self.leader
    }

    /// Let the editor exec. Only after its identity is durable.
    pub fn release(&mut self) -> std::io::Result<()> {
        self.gate.take().map_or(Ok(()), Release::release)
    }

    /// An editor never released never execs: its stub exits.
    pub async fn wait(mut self) -> Result<End, Error> {
        drop(self.gate.take());
        self.end.await.unwrap_or(Err(Error::Uncertain))
    }
}

struct Held {
    editor: Editor,
    permit: Option<Permit>,
}

/// Shared by the host for its lifetime. An uncertain run keeps its lease
/// and capacity here, without an unbounded task waiting for a lost reply.
#[derive(Clone, Default)]
pub struct Driver(Arc<Mutex<BTreeMap<RunId, Held>>>);

impl Driver {
    fn held(&self) -> MutexGuard<'_, BTreeMap<RunId, Held>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn outstanding(&self, id: &RunId) -> bool {
        self.held().contains_key(id)
    }

    /// Blocking worker in the host's runtime, after the durable start check.
    /// Closing Stop or dropping the waiter requests cancellation.
    pub fn start(
        &self,
        admitted: Admitted,
        native: SessionId,
        editor: Editor,
        current: Current<'_>,
        tmp: std::path::PathBuf,
        mut stop: oneshot::Receiver<()>,
    ) -> Result<Waiter, Error> {
        editor.recheck(current).map_err(|_| Error::Refused)?;
        let role = &current.binding.setup.role;
        let budget = role
            .per_run_micros
            .map(|n| Budget::usd(day::usd(n)))
            .transpose()
            .map_err(|_| Error::Refused)?;
        let (gone, proof) = oneshot::channel();
        let (closed, release) = gate().map_err(|_| Error::Refused)?;
        let mut turn = Turn {
            native,
            model: role.model.clone(),
            report: None,
            cost: None,
            exited: false,
        };
        let spec = AdmittedCoder {
            ticket: Ticket {
                role: Role::Coder,
                session: turn.native.clone(),
                budget,
                resumed: false,
            },
            model: role.model.clone(),
            cwd: editor.cwd().into(),
            system: editor.prompt().system().into(),
            gone,
            gate: Some(closed),
            tmp,
        };
        let input = editor.prompt().user().to_owned();
        let id = current.run.clone();
        {
            let mut held = self.held();
            if held.len() >= MAX_ROLE_AT_ONCE as usize
                || held.contains_key(&id)
                || !matches!(stop.try_recv(), Err(oneshot::error::TryRecvError::Empty))
            {
                return Err(Error::Refused);
            }
            held.insert(
                id.clone(),
                Held {
                    editor,
                    permit: None,
                },
            );
        }
        let Some((permit, handle)) = admitted.start_coder(&id, spec) else {
            self.held().remove(&id);
            return Err(Error::Refused);
        };
        self.held().get_mut(&id).ok_or(Error::Uncertain)?.permit = Some(permit);
        let leader = handle.pid();
        let (mut tx, rx) = oneshot::channel();
        let driver = self.clone();
        tokio::spawn(async move {
            let done = turn.drive(handle, input, stop, &mut tx, proof).await;
            let result = match done {
                Ok(end) => driver.settle(&id, turn, end).await,
                Err(error) => Err(error),
            };
            let _ = tx.send(result);
        });
        Ok(Waiter {
            end: rx,
            leader,
            gate: Some(release),
        })
    }

    async fn settle(&self, id: &RunId, turn: Turn, end: End) -> Result<End, Error> {
        // Both exit signals arrived. Settlement failure still withholds the
        // report and every observation. The private checkout stays on disk.
        let held = self.held().remove(id).ok_or(Error::Uncertain)?;
        let permit = held.permit.ok_or(Error::Uncertain)?;
        let charge = turn.cost.unwrap_or_else(|| permit.unknown());
        timeout(
            DRAIN,
            permit.settle(charge, end != End::Reported, turn.cost, turn.cost.is_none()),
        )
        .await
        .map_err(|_| Error::Settlement)?
        .map_err(|_| Error::Settlement)?;
        held.editor.exited(match end {
            End::Reported => {
                Exit::Completed(turn.report.as_deref().ok_or(Error::Uncertain)?.as_bytes())
            }
            End::Failed | End::Unavailable => Exit::Failed,
            End::Stopped => Exit::Stopped,
        });
        Ok(end)
    }
}

struct Turn {
    native: SessionId,
    model: ModelName,
    report: Option<String>,
    cost: Option<day::Micros>,
    exited: bool,
}

impl Turn {
    async fn drive(
        &mut self,
        mut handle: SessionHandle,
        input: String,
        mut stop: oneshot::Receiver<()>,
        waiter: &mut oneshot::Sender<Result<End, Error>>,
        proof: oneshot::Receiver<()>,
    ) -> Result<End, Error> {
        let end = tokio::select! {
            biased;
            _ = &mut stop => End::Stopped,
            _ = waiter.closed() => End::Stopped,
            result = timeout(TURN, self.listen(&mut handle, input)) =>
                result.unwrap_or(End::Failed),
        };
        // Neither a Stop acknowledgement, EOF, the exit of the leader nor
        // the passage of time alone proves that the last writer has gone.
        timeout(DRAIN, async {
            if !self.exited {
                let park = handle.park();
                tokio::pin!(park);
                let mut sent = false;
                loop {
                    tokio::select! {
                        biased;
                        () = &mut park, if !sent => sent = true,
                        ev = handle.next_event() => match ev {
                            Some(AgentEvent::Exited { code, signal }) if code.is_some() ^ signal.is_some() => break,
                            Some(AgentEvent::Exited { .. }) | None => return Err(Error::Uncertain),
                            Some(_) => {}
                        }
                    }
                }
            }
            proof.await.map_err(|_| Error::Uncertain)?;
            if end == End::Reported && (waiter.is_closed()
                || !matches!(stop.try_recv(), Err(oneshot::error::TryRecvError::Empty))) {
                return Ok(End::Stopped);
            }
            Ok(end)
        }).await.unwrap_or(Err(Error::Uncertain))
    }

    async fn listen(&mut self, handle: &mut SessionHandle, input: String) -> End {
        if !matches!(timeout(DRAIN, handle.send(input)).await, Ok(Ok(()))) {
            return End::Failed;
        }
        let mut initialized = false;
        for _ in 0..MAX_EVENTS {
            let event = if self.report.is_some() {
                let Ok(next) = timeout(DRAIN, handle.next_event()).await else {
                    return End::Failed;
                };
                next
            } else {
                handle.next_event().await
            };
            match event {
                Some(AgentEvent::Exited { code, signal }) => {
                    self.exited = code.is_some() ^ signal.is_some();
                    return if code == Some(0) && signal.is_none() && self.report.is_some() {
                        End::Reported
                    } else {
                        End::Failed
                    };
                }
                _ if self.report.is_some() => return End::Failed,
                // Before or after the init: the sandbox check comes first.
                Some(AgentEvent::Result(r))
                    if r.startup_failure_reason.as_deref() == Some(NO_SANDBOX) =>
                {
                    return End::Unavailable;
                }
                Some(AgentEvent::Init {
                    session_id,
                    model,
                    tools,
                    mcp_servers,
                    ..
                }) if !initialized
                    && session_id == self.native.as_str()
                    && model == self.model.as_str()
                    && mcp_servers.is_empty()
                    && tools.len() == CODER.tools.len()
                    && CODER
                        .tools
                        .iter()
                        .all(|t| tools.iter().any(|name| name == t.name())) =>
                {
                    initialized = true
                }
                // The turn's own work: the files are checked after it ends.
                Some(
                    AgentEvent::Usage(_)
                    | AgentEvent::Text { .. }
                    | AgentEvent::ToolCall { .. }
                    | AgentEvent::ToolResult { .. }
                    | AgentEvent::PermissionCancelled { .. },
                ) if initialized => {}
                Some(AgentEvent::Result(r)) if initialized => {
                    if r.session_id.as_deref() != Some(self.native.as_str()) {
                        return End::Failed;
                    }
                    self.cost = r.cost_usd.and_then(day::micros);
                    if r.is_error
                        || r.subtype != "success"
                        || !r.errors.is_empty()
                        || r.startup_failure_reason.is_some()
                        || !r.permission_denials.is_empty()
                        || r.structured_output.is_some()
                    {
                        return End::Failed;
                    }
                    self.report = r.result.filter(|s| s.len() <= MAX_RESULT);
                    if self.report.is_none()
                        || !matches!(timeout(DRAIN, handle.close_input()).await, Ok(Ok(())))
                    {
                        return End::Failed;
                    }
                }
                // No prompt reaches the driver, nor diagnostics or deltas.
                _ => return End::Failed,
            }
        }
        End::Failed
    }
}
