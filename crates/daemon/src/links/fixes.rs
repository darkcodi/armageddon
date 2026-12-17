//! Only the committing writer can issue a fix read. A waiting row
//! belongs to the ordinary request sweeper, including across restart.

mod publish;
pub(crate) use publish::Publisher;

use std::sync::Arc;
use std::time::Duration;

use armageddon_core::store::{FixId, FixStep};
use jiff::SignedDuration;
use tokio::sync::watch;
use tokio::task::{JoinHandle, JoinSet};

use super::{Links, fixed::Reservation};

// A separate bound leaves reviews independent of slow issue trackers.
// The per-bridge request and HTTP limits remain shared with all callers.
const SENDS: usize = 4;

pub(crate) struct Worker {
    stop: watch::Sender<()>,
    task: JoinHandle<()>,
}

impl Worker {
    pub(crate) fn start(links: Arc<Links>, publisher: Option<Publisher>) -> Self {
        let (stop, mut stopping) = watch::channel(());
        let task = tokio::spawn(async move {
            let mut sends = JoinSet::new();
            tokio::select! {
                biased;
                _ = stopping.changed() => {}
                () = async {
                    if let Some(publisher) = publisher {
                        tokio::join!(run(&links, &mut sends), publisher.run(&links));
                    } else {
                        run(&links, &mut sends).await;
                    }
                } => {}
            }
            sends.shutdown().await;
        });
        Self { stop, task }
    }

    pub(crate) fn stop(&self) {
        self.stop.send_replace(());
    }

    pub(crate) async fn close(self) {
        self.stop();
        if self.task.await.is_err() {
            tracing::error!("Fix acquisition stopped unexpectedly.");
        }
    }
}

async fn run(links: &Arc<Links>, sends: &mut JoinSet<()>) {
    let mut after: Option<FixId> = None;
    loop {
        while sends.try_join_next().is_some() {}
        if sends.len() >= SENDS {
            sends.join_next().await;
        }
        let max = links.config.max_open_requests;
        let sweep = links.sweep.clone();
        let changes = links.changes().clone();
        let timer = links.timer.clone();
        // Page by one. No other job can change the selected row between
        // finding work and advancing it. Busy rows cannot hide later IDs.
        let next = links
            .store
            .call(move |s| {
                let Some(id) = s.fix_work(after, 1)?.pop() else {
                    return Ok(None);
                };
                let now = timer.now();
                let deadline = now
                    .checked_add(SignedDuration::from_secs(600))
                    .unwrap_or(jiff::Timestamp::MAX);
                let dispatch = match s.advance_fix(id, now, deadline, max)? {
                    FixStep::Dispatch(row) => {
                        sweep.notify_one();
                        Some(Reservation::fix(id, row))
                    }
                    FixStep::Ready => {
                        changes.ready_fixes.notify_one();
                        None
                    }
                    FixStep::Waiting { .. }
                    | FixStep::Busy
                    | FixStep::Stale
                    | FixStep::Failed
                    | FixStep::Expired => None,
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
                links.changes().fixes.notified().await;
            }
            Err(_) => {
                tracing::error!("Could not advance fix acquisition.");
                links.timer.sleep(Duration::from_secs(5)).await;
            }
        }
    }
}
