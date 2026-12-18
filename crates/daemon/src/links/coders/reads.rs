//! Only the committing writer can issue a Coder read: the merge request's, then the
//! pipeline's, one row at a time. A waiting row belongs to the ordinary request sweeper,
//! including across a restart.

use std::sync::Arc;
use std::time::Duration;

use armageddon_core::store::CoderStep;
use jiff::SignedDuration;
use tokio::sync::Notify;
use tokio::task::JoinSet;

use crate::links::{Links, fixed::Reservation};
use crate::pause::{self, PausePoint};

/// Read deliveries in flight at once. The per-bridge request and HTTP limits remain shared
/// with all callers.
const SENDS: usize = 4;

/// How long one read may take to answer.
const READ: SignedDuration = SignedDuration::from_secs(600);

pub(super) async fn run(links: &Arc<Links>, sends: &mut JoinSet<()>, ready: &Arc<Notify>) {
    let mut after = None;
    loop {
        while sends.try_join_next().is_some() {}
        if sends.len() >= SENDS {
            sends.join_next().await;
        }
        let max = links.config.max_open_requests;
        let sweep = links.sweep.clone();
        let timer = links.timer.clone();
        let ready = ready.clone();
        // Page by one. No other job can change the selected row between finding work and
        // advancing it. Busy rows cannot hide later ids.
        let next = links
            .store
            .call(move |s| {
                let Some((id, mr_read)) = s.coder_work(after, 1)?.pop() else {
                    return Ok(None);
                };
                // Between the merge request read's settlement and the pipeline read's
                // reservation: a test can stop the daemon exactly here, so a restart
                // carries the acquisition on without reading twice.
                if mr_read {
                    pause::at(PausePoint::CoderBetweenReads);
                }
                let now = timer.now();
                let deadline = now.checked_add(READ).unwrap_or(jiff::Timestamp::MAX);
                let dispatch = match s.advance_coder(id, now, deadline, max)? {
                    CoderStep::Dispatch(row) => {
                        sweep.notify_one();
                        Some(Reservation::coder(id, row))
                    }
                    CoderStep::Ready => {
                        ready.notify_one();
                        None
                    }
                    CoderStep::Waiting { .. }
                    | CoderStep::Busy
                    | CoderStep::Stale
                    | CoderStep::Failed
                    | CoderStep::Expired => None,
                };
                Ok(Some((id, dispatch)))
            })
            .await;
        match next {
            Ok(Some((id, dispatch))) => {
                after = Some(id);
                if let Some(read) = dispatch {
                    sends.spawn(read.dispatch(links.clone()));
                }
                tokio::task::yield_now().await;
            }
            Ok(None) => {
                after = None;
                links.changes().coders.notified().await;
            }
            Err(_) => {
                tracing::error!("Could not advance the Coder's acquisition.");
                links.timer.sleep(Duration::from_secs(5)).await;
            }
        }
    }
}
