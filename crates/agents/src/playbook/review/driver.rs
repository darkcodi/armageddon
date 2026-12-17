//! One admitted, non-interactive reader. Only the final checked batch
//! crosses this boundary. Intermediate text and tool output stay private.

use std::time::Duration;

use armageddon_proto::local_api::ids::ModelName;
use tokio::sync::oneshot;

use super::{InlineCard, Prepared, Review};
use crate::{
    AgentEvent, RuntimeError, SessionHandle, SessionId,
    git::review::{Binding, Lease},
    governor::{Admitted, Wall},
    mcp::RunRef,
    runtime::ReviewGuard,
};

/// A successful batch still needs the writer's freshness and authority check.
/// A dropped future provides no proof of exit, even though it stops the child.
pub struct ReviewExit {
    pub binding: Binding,
    pub run: RunRef,
    pub cost_usd: Option<f64>,
    pub outcome: Result<Review<InlineCard>, ReviewFailure>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ReviewFailure {
    #[error("The review does not match its admission or checkout.")]
    Mismatch,
    #[error("Could not start the reviewer.")]
    Launch,
    #[error("The reviewer was stopped.")]
    Stopped,
    #[error("The review reached its budget.")]
    Budget,
    #[error("The reviewer did not finish successfully.")]
    Failed,
    #[error("The reviewer returned an invalid response.")]
    Invalid,
    /// Retain the receipt. The process group may still have a reader.
    #[error("Could not confirm the end of the review.")]
    Uncertain,
}
use ReviewFailure::*;

impl Prepared {
    /// The caller has already committed the run binding. Sending Stop or
    /// closing its channel cancels this run. Await the result before cleanup.
    pub async fn run(
        self,
        admitted: Admitted,
        lease: Lease,
        model: ModelName,
        tmp: std::path::PathBuf,
        wall: &dyn Wall,
        mut stop: oneshot::Receiver<()>,
    ) -> ReviewExit {
        let mut end = ReviewExit {
            binding: lease.binding().clone(),
            run: lease.run().clone(),
            cost_usd: None,
            outcome: Err(Mismatch),
        };
        if self.basis.bridge != end.binding.bridge
            || self.basis.change != end.binding.change
            || self.basis.head != end.binding.head
        {
            return end;
        }
        if cancelled(&mut stop) {
            end.outcome = Err(Stopped);
            return end;
        }

        let (gone, mut proof) = oneshot::channel();
        let (native, mut handle) = match admitted
            .start_review(
                ReviewGuard { lease, gone },
                model,
                self.prompt.system().into(),
                tmp,
            )
            .await
        {
            Ok(pair) => pair,
            Err(e) => {
                end.outcome = Err(match e {
                    RuntimeError::Gone => Mismatch,
                    RuntimeError::Spec(_) | RuntimeError::Spawn(_) => Launch,
                    _ => Uncertain,
                });
                return end;
            }
        };
        let mut exited = false;
        let result = if cancelled(&mut stop) {
            Err(Stopped)
        } else if handle.send(self.prompt.user()).await.is_err() {
            Err(Failed)
        } else {
            tokio::select! {
                biased;
                _ = &mut stop => Err(Stopped),
                result = listen(&mut handle, &native, &mut exited, &mut end.cost_usd) => result,
            }
        };

        if !exited {
            // Neither a Stop acknowledgement nor receipt of the last result
            // establishes that the driver has reaped the reader.
            let mut park = handle.park();
            loop {
                tokio::select! {
                    () = &mut park => park = Box::pin(std::future::pending()),
                    event = handle.next_event() => match event {
                        Some(AgentEvent::Exited { .. }) | None => break,
                        Some(AgentEvent::Result(r)) => end.cost_usd = r.cost_usd,
                        _ => {}
                    }
                }
            }
        }
        end.outcome = if proof.try_recv().is_err() {
            Err(Uncertain)
        } else {
            result.and_then(|text| {
                self.finish_cards(text.as_bytes(), &end.binding.session, wall.now().into())
                    .map_err(|_| Invalid)
            })
        };
        end
    }
}

fn cancelled(stop: &mut oneshot::Receiver<()>) -> bool {
    !matches!(stop.try_recv(), Err(oneshot::error::TryRecvError::Empty))
}

const READERS: [&str; 3] = ["Read", "Grep", "Glob"];

async fn listen(
    handle: &mut SessionHandle,
    native: &SessionId,
    exited: &mut bool,
    cost: &mut Option<f64>,
) -> Result<String, ReviewFailure> {
    let mut initialized = false;
    let mut result = None;
    // Stop remains available throughout a long review. Once the result has
    // arrived, closing stdin must end the session promptly.
    let mut deadline = tokio::time::Instant::now() + Duration::from_secs(15 * 60);
    loop {
        let event = tokio::time::timeout_at(deadline, handle.next_event())
            .await
            .map_err(|_| Failed)?
            .ok_or(Uncertain)?;
        match event {
            AgentEvent::Exited { code, signal } => {
                *exited = true;
                return if code == Some(0) && signal.is_none() {
                    result.ok_or(Invalid)
                } else {
                    Err(Failed)
                };
            }
            _ if result.is_some() => return Err(Invalid),
            AgentEvent::Init {
                session_id,
                tools,
                mcp_servers,
                ..
            } if !initialized
                && session_id == native.as_str()
                && mcp_servers.is_empty()
                && tools.len() == READERS.len()
                && READERS
                    .iter()
                    .all(|expected| tools.iter().any(|t| t == expected)) =>
            {
                initialized = true;
            }
            _ if !initialized => return Err(Invalid),
            AgentEvent::ToolCall { name, .. } if READERS.contains(&name.as_str()) => {}
            AgentEvent::TextDelta { .. }
            | AgentEvent::Text { .. }
            | AgentEvent::Usage(_)
            | AgentEvent::ToolResult { .. } => {}
            AgentEvent::Result(r) => {
                *cost = r.cost_usd;
                if r.session_id.as_deref() != Some(native.as_str()) {
                    return Err(Invalid);
                }
                if r.subtype == "error_max_budget_usd" {
                    return Err(Budget);
                }
                if r.is_error
                    || r.subtype != "success"
                    || !r.errors.is_empty()
                    || r.startup_failure_reason.is_some()
                    || !r.permission_denials.is_empty()
                    || r.structured_output.is_some()
                {
                    return Err(Failed);
                }
                result = Some(
                    r.result
                        .filter(|s| s.len() <= super::MAX_ANSWER)
                        .ok_or(Invalid)?,
                );
                let _ = handle.close_input().await;
                deadline = tokio::time::Instant::now() + Duration::from_secs(10);
            }
            _ => return Err(Invalid),
        }
    }
}
