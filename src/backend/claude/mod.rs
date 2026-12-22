//! The desktop is both the session host and the executable Claude invokes
//! for the authenticated stdio relay and PreToolUse check.
mod doctor;
mod hook;
mod host;
mod mcp;
mod session;
use super::*;
use armageddon_agents as agent;
use clap::Parser;
use serde_json::{Value, json};
pub(super) use session::run;
use tokio::sync::oneshot;

#[derive(Parser)]
enum Helper {
    Doctor(doctor::Args),
    Hook(hook::Args),
    Mcp(mcp::Args),
}

pub(crate) fn helper() -> Result<std::process::ExitCode, Box<dyn std::error::Error>> {
    // Claude treats a hook process exiting with 2 as a refusal.
    let args = match Helper::try_parse() {
        Err(_) if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("hook")) => {
            return Ok(std::process::ExitCode::from(2));
        }
        other => other?,
    };
    let status = match args {
        Helper::Doctor(args) => doctor::run(args),
        Helper::Hook(args) => hook::run(args),
        Helper::Mcp(args) => mcp::run(args),
    };
    Ok(status)
}

pub(super) type Operation = Box<dyn FnOnce(&mut State, &Task) -> Result<Value, String> + Send>;
pub(super) enum Request {
    Call(Operation, oneshot::Sender<Result<Value, String>>),
    Permit(String, String, oneshot::Sender<bool>),
}

impl Engine {
    pub(super) fn claude_request(&mut self, id: Id, request: Request) {
        let Some(task) = self
            .state
            .tasks
            .iter()
            .find(|t| t.id == id && !terminal(&t.status) && self.state.active(t.stream))
            .cloned()
        else {
            return;
        };
        match request {
            Request::Call(op, tx) => {
                if tx.is_closed() {
                    return;
                }
                let mut result = Err("Could not save tool result".into());
                let saved = self.change(|s| {
                    result = op(s, &task);
                    result.as_ref().map(|_| ()).map_err(Clone::clone)
                });
                if saved || result.is_err() {
                    let _ = tx.send(result);
                }
            }
            Request::Permit(tool, body, tx) => {
                if tx.is_closed() {
                    return;
                }
                let mut proposal = 0;
                if self.change(|s| {
                    proposal = s.propose(Proposal {
                        stream: task.stream,
                        change: Change::Permission(id),
                        target: format!(
                            "{} · {tool}",
                            if task.label.is_empty() {
                                &task.role
                            } else {
                                &task.label
                            }
                        ),
                        body,
                        ..Default::default()
                    });
                    Ok(())
                }) {
                    self.permissions.insert(proposal, tx);
                }
            }
        }
    }

    pub(super) fn settle_permissions(&mut self) {
        let mut expired = vec![];
        for (&id, tx) in &self.permissions {
            let Some(p) = self.state.proposal(id) else {
                continue;
            };
            if p.status == Status::Pending
                && (tx.is_closed()
                    || !matches!(p.change,Change::Permission(task) if self.state.tasks.iter().any(|t|t.id==task&&!terminal(&t.status))))
            {
                expired.push(id);
            }
        }
        if !expired.is_empty() {
            self.change(|s| {
                for p in &mut s.proposals {
                    if expired.contains(&p.id) {
                        workspace::stale(p, "This session is no longer waiting.");
                    }
                }
                Ok(())
            });
        }
        let ready: Vec<_> = self
            .permissions
            .keys()
            .copied()
            .filter(|&id| {
                !self
                    .state
                    .proposal(id)
                    .is_some_and(|p| p.status == Status::Pending)
            })
            .collect();
        for id in ready {
            if let Some(tx) = self.permissions.remove(&id) {
                let allowed=self.state.proposal(id).is_some_and(|p|p.status==Status::Approved && matches!(p.change, Change::Permission(t) if self.state.tasks.iter().any(|a|a.id==t&&!terminal(&a.status))));
                let _ = tx.send(allowed);
            }
        }
    }
}

#[derive(Clone)]
struct Client {
    id: Id,
    tx: Sender<Update>,
}
impl Client {
    async fn call(
        &self,
        f: impl FnOnce(&mut State, &Task) -> Result<Value, String> + Send + 'static,
    ) -> Result<Value, String> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .try_send(Update::Claude(self.id, Request::Call(Box::new(f), tx)))
            .map_err(|_| "Coordinator busy")?;
        rx.await.map_err(|_| "Session ended")?
    }
}
