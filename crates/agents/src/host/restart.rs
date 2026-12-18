//! The restart rule: what each session left open becomes when the daemon starts again. A
//! restart loses nothing but the processes (I5).
//!
//! | Left as | Becomes |
//! | --- | --- |
//! | Queued | queued again, oldest first |
//! | Working, or NeedsYou with a permission (a process was alive) | its open tool rows cut; resumed with the daemon's line ([`super::store::RESTARTED`]), shown as a `resumed` entry. Its tool calls are safe to repeat |
//! | NeedsYou with a running process and a waiting question, whichever ask is first | its open tool rows cut; needing you for the question. The daemon's line goes in the turn your answer starts |
//! | …the same, already resumed after a restart in this run | its open tool rows cut; Failed{Interrupted}, with Retry: no resume loop across crashes |
//! | Idle, NeedsYou with a question at rest, Live | unchanged: no headless process was alive. Live keeps its live id, and the app reconciles on connecting |
//!
//! Every `bridge_request` a session waits on is asked again by its key. One that can't be is
//! no longer waited on, and the session is told: an Idle one runs with that line, any other
//! holds it for its next turn.
//!
//! First, every run the store holds open ends, interrupted, and its permission requests are
//! withdrawn: their process is gone. Each goes into its session's transcript, and the move
//! above leaves the one a session named.

use std::sync::Arc;

use armageddon_proto::local_api::agents::asks::AskWhat;
use armageddon_proto::local_api::agents::transcript::{EntryWhat, ResumedWhy};
use armageddon_proto::local_api::agents::{Failure, Held, SessionState};

use super::session::{hold, withdrawn};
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
    /// Recovery failed. Keep the wait intact for the next startup.
    Unavailable,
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
    let panel = super::assistant::recover(shared).await?;
    let reviews = super::review::interrupt(shared).await?;
    super::incident::interrupt(shared).await?;
    let interrupted = p.store.interrupt_runs().await?;
    for row in interrupted.asks.removed {
        let session: HostSessionId = row.session.clone();
        p.store
            .append(session, now, EntryWhat::Ask { ask: Box::new(row) })
            .await?;
    }
    let mut open = p.store.open_sessions().await?;
    for rec in &open {
        rec.check_incident_marker(false)?;
    }
    open.sort_by_key(order);
    for mut rec in open {
        if shared.panel.owns(&rec.id) != rec.is_panel() {
            return Err(super::StoreError::Failed("Inconsistent Ask session".into()).into());
        }
        // The Coder host's own recover() closes a fix a restart cut.
        if rec.is_panel() || rec.setup.first.kind == super::TurnKind::Review || rec.is_coder() {
            continue;
        }

        // Each wait asked again; one that can't be is out, and the session told.
        let mut lost = false;
        for wait in std::mem::take(&mut rec.bridge_waits) {
            match p.requests.reask(rec.clone(), wait.clone()).await {
                Reasked::Unavailable => {
                    return Err(super::StoreError::Failed(
                        "Cannot recover agent bridge requests".into(),
                    )
                    .into());
                }
                Reasked::Lost => {
                    hold(&mut rec, Turn::lost());
                    lost = true;
                }
                Reasked::Asked => rec.bridge_waits.push(wait),
            }
        }
        // The record's question is a copy: the store's row says whether it waits.
        if let Some(q) = &rec.question
            && !p
                .store
                .ask_row(q.id.clone())
                .await?
                .is_some_and(|r| r.state.needs_you())
        {
            rec.question = None;
        }
        let had_process = match &rec.state {
            SessionState::Working { .. } => true,
            // A question can be first while its tool call is still running.
            // Once parked, it stays first but no longer has a running_since.
            SessionState::NeedsYou { ask } => {
                rec.running_since.is_some() || matches!(ask.what, AskWhat::Permission(_))
            }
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
            // A question of the run still waits: nothing runs until you answer it, and the
            // daemon's line goes with your answer.
            if let Some(q) = &rec.question {
                rec.state = SessionState::NeedsYou {
                    ask: Box::new(q.brief()),
                };
                hold(&mut rec, Turn::restarted());
                rec.resumed_after_restart = true;
                p.store.save(rec, now).await?;
                continue;
            }
            if rec.resumed_after_restart {
                withdrawn(&mut rec);
                rec.state = SessionState::Failed {
                    why: Failure::Interrupted,
                    retry: true,
                };
                rec.ended_at = Some(now);
                p.store.save(rec, now).await?;
            } else {
                rec.resumed_after_restart = true;
                rec.queued_turn = Some(match rec.queued_turn.take() {
                    Some(held) => Turn::restarted().join(held),
                    None => Turn::restarted(),
                });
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
            SessionState::Idle if lost => {
                rec.state = SessionState::Queued {
                    why: Held::AtOnce,
                    since: now,
                };
                p.store.save(rec.clone(), now).await?;
                shared.begin(rec);
            }
            // Held for its next turn: your answer's, or its next run's.
            _ if lost => {
                p.store.save(rec, now).await?;
            }
            _ => {}
        }
    }
    if let Some(p) = panel {
        super::assistant::resume(shared, p)?;
    }
    super::review::resume(shared, reviews)?;
    Ok(())
}
