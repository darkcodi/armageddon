//! The desktop is both the session host and the executable Claude invokes
//! for the authenticated stdio relay and PreToolUse check.
mod calls;
mod doctor;
mod hook;
mod host;
mod mcp;
mod ready;
mod session;
mod tools;
#[cfg(test)]
pub(super) mod trial;
use super::*;
use armageddon_agents as agent;
use clap::Parser;
pub(super) use host::{proposal_id, reference, service};
pub(super) use ready::check as ready;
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
    helper_with(std::env::args_os().collect())
}

fn helper_with(
    args: Vec<std::ffi::OsString>,
) -> Result<std::process::ExitCode, Box<dyn std::error::Error>> {
    let hook = args.get(1).is_some_and(|a| a == "hook");
    // Claude treats a hook process exiting with 2 as a refusal.
    let args = match Helper::try_parse_from(args) {
        Err(_) if hook => return Ok(std::process::ExitCode::from(2)),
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
    Permit(Permit, oneshot::Sender<bool>),
}

pub(super) struct Permit {
    tool: String,
    body: String,
    /// Claude Code's name for the call.
    call: Option<String>,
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
                // A refusal is for the agent, which can correct its call. Try the call on a copy
                // so that it doesn't show up as an error in the window.
                let mut next = (*self.state).clone();
                let mut result = op(&mut next, &task);
                let save = |s: &mut State| {
                    *s = next;
                    Ok(())
                };
                if result.is_ok() && !self.change(save) {
                    result = Err("Could not save tool result".into());
                }
                let _ = tx.send(result);
            }
            Request::Permit(Permit { tool, body, call }, tx) => {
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
                    if let Some(c) = call.and_then(|key| s.call(id, &key)) {
                        c.permission = Some(proposal);
                    }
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

#[cfg(test)]
mod tests {
    use super::*;

    /// The test program has no `hook` and `mcp` commands of its own. A stand-in for Claude Code
    /// starts them through this test, with their arguments in the variable.
    #[test]
    fn helper_process() -> std::process::ExitCode {
        let Ok(args) = std::env::var("ARMAGEDDON_TEST_HELPER") else {
            return std::process::ExitCode::SUCCESS;
        };
        let args: Vec<String> = serde_json::from_str(&args).unwrap();
        helper_with(args.into_iter().map(Into::into).collect()).unwrap()
    }
}
