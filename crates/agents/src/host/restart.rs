//! The restart rule: what each session left open becomes when the daemon starts again. A
//! restart loses nothing but the processes (I5).
//!
//! | Left as | Becomes |
//! | --- | --- |
//! | Queued | queued again, oldest first |
//! | Working, or NeedsYou with a permission (a process was alive) | its open tool rows cut; resumed with the daemon's line ([`super::store::RESTARTED`]), shown as a `resumed` entry. Its tool calls are safe to repeat |
//! | …the same, already resumed after a restart in this run | its open tool rows cut; Failed{Interrupted}, with Retry: no resume loop across crashes |
//! | Idle with a `bridge_request` out | asked again by its key, or, when it can't be, resumed with the answer lost |
//! | Idle, NeedsYou with a question, Live | unchanged: no process was alive. Live keeps its live id, and the app reconciles on connecting |
//!
//! First, every run the store holds open ends, interrupted, and its permission requests are
//! withdrawn: their process is gone. Each goes into its session's transcript, and the move
//! above leaves the one a session named.

use std::sync::Arc;

use armageddon_proto::local_api::agents::asks::AskWhat;
use armageddon_proto::local_api::agents::transcript::{EntryWhat, ResumedWhy};
use armageddon_proto::local_api::agents::{Failure, Held, SessionState};

use super::store::{BridgeWait, HostSessionId, SessionRecord, Turn};
use super::transcript::cut_short;
use super::{HostError, Shared};
use crate::runtime::BoxFuture;

/// Whether a `bridge_request` a session waited on could be asked again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reasked {
    /// Asked again with its key: its answer is delivered as before.
    Asked,
    /// It can't be: the session is told so.
    Lost,
}

/// The daemon's bridge requests, for the restart.
pub trait Requests: Send + Sync {
    fn reask(&self, session: SessionRecord, wait: BridgeWait) -> BoxFuture<'_, Reasked>;
}

/// When a session was queued, or else started: the order runs are queued again in.
fn order(r: &SessionRecord) -> armageddon_proto::time::Timestamp {
    match &r.state {
        SessionState::Queued { since, .. } => *since,
        _ => r.started_at,
    }
}

pub(super) async fn run(shared: &Arc<Shared>) -> Result<(), HostError> {
    let p = &shared.parts;
    let now: armageddon_proto::time::Timestamp = p.wall.now().into();
    let interrupted = p.store.interrupt_runs().await?;
    for row in interrupted.asks.removed {
        let session: HostSessionId = row.session.clone();
        p.store
            .append(session, now, EntryWhat::Ask { ask: Box::new(row) })
            .await?;
    }
    let mut open = p.store.open_sessions().await?;
    open.sort_by_key(order);
    for mut rec in open {
        let had_process = match &rec.state {
            SessionState::Working { .. } => true,
            SessionState::NeedsYou { ask } => matches!(ask.what, AskWhat::Permission(_)),
            _ => false,
        };
        if had_process {
            // The dead process's calls ended with it; nobody knows when.
            for open in std::mem::take(&mut rec.open_tools) {
                let row = EntryWhat::Tool {
                    call: open.call,
                    outcome: Some(cut_short()),
                    took_ms: None,
                };
                p.store.update(rec.id.clone(), open.n, row).await?;
            }
            rec.running_since = None;
            rec.cut_mid_turn = true;
            if rec.resumed_after_restart {
                rec.state = SessionState::Failed {
                    why: Failure::Interrupted,
                    retry: true,
                };
                rec.ended_at = Some(now);
                p.store.save(rec, now).await?;
            } else {
                rec.resumed_after_restart = true;
                rec.queued_turn = Some(Turn::restarted());
                rec.state = SessionState::Queued {
                    why: Held::AtOnce,
                    since: now,
                };
                p.store.save(rec.clone(), now).await?;
                // A call the cut turn made may be made again: the transcript says why.
                p.store
                    .append(
                        rec.id.clone(),
                        now,
                        EntryWhat::Resumed {
                            why: ResumedWhy::Restart,
                        },
                    )
                    .await?;
                shared.begin(rec);
            }
            continue;
        }
        match &rec.state {
            SessionState::Queued { .. } => shared.begin(rec),
            SessionState::Idle => {
                if let Some(wait) = rec.bridge_wait.clone()
                    && p.requests.reask(rec.clone(), wait).await == Reasked::Lost
                {
                    rec.bridge_wait = None;
                    rec.queued_turn = Some(Turn::lost());
                    rec.state = SessionState::Queued {
                        why: Held::AtOnce,
                        since: now,
                    };
                    p.store.save(rec.clone(), now).await?;
                    shared.begin(rec);
                }
            }
            _ => {}
        }
    }
    Ok(())
}
