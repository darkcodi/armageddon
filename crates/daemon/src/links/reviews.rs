//! Acquire the two fixed review reads. The database owns the queue. Only
//! the task given a newly committed Dispatch can ever post that request.

mod ready;

use std::sync::Arc;
use std::time::Duration;

use armageddon_agents::host::Host;
use armageddon_core::store::{NewRequest, ReviewId, ReviewStep};
use jiff::SignedDuration;
use tokio::sync::oneshot;
use tokio::task::{JoinHandle, JoinSet};

use super::{Links, fixed::Reservation};

const PAGE: u32 = 50;
// Across all bridges, bound pending permits, HTTP responses and result checks.
const SENDS: usize = 16;

pub(crate) struct Worker {
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl Worker {
    pub(crate) fn start(links: Arc<Links>) -> Self {
        Self::start_with_host(links, None)
    }

    pub(crate) fn start_with_host(links: Arc<Links>, host: Option<Host>) -> Self {
        let (stop, stopping) = oneshot::channel();
        let task = tokio::spawn(async move {
            let mut sends = JoinSet::new();
            tokio::select! {
                biased;
                _ = stopping => {}
                () = async {
                    if let Some(host) = host {
                        tokio::join!(run(&links, &mut sends), ready::run(&links, host));
                    } else {
                        run(&links, &mut sends).await;
                    }
                } => {}
            }
            sends.shutdown().await;
        });
        Self { stop, task }
    }

    pub(crate) async fn close(self) {
        let _ = self.stop.send(());
        let _ = self.task.await;
    }
}

async fn run(links: &Arc<Links>, sends: &mut JoinSet<()>) {
    loop {
        if scan(links, sends).await.is_err() {
            tracing::error!("Could not advance review acquisition.");
            links.timer.sleep(Duration::from_secs(5)).await;
            continue;
        }
        // Notify retains a wake during the scan. Busy rows stay in work,
        // open requests belong to the existing deadline sweeper.
        links.changes().reviews.notified().await;
    }
}

async fn scan(links: &Arc<Links>, sends: &mut JoinSet<()>) -> Result<(), ()> {
    let mut after = None;
    loop {
        while sends.try_join_next().is_some() {}
        if sends.len() >= SENDS {
            sends.join_next().await;
        }
        let timer = links.timer.clone();
        let max = links.config.max_open_requests;
        let sweep = links.sweep.clone();
        let changes = links.changes().clone();
        let next = links
            .store
            .call(move |s| Ok(advance_work(s, after, timer.now(), max, &sweep, &changes)))
            .await
            .map_err(|_| ())?
            .map_err(|_| ())?;
        let Some((id, row)) = next else { return Ok(()) };
        after = Some(id);
        if let Some(row) = row {
            sends.spawn(Reservation::review(id, row).dispatch(links.clone()));
        }
    }
}

// Select and advance one work row in the same writer job. Only this
// transition publishes Ready, never a revalidation by the admission loop.
fn advance_work(
    s: &mut armageddon_core::store::Store,
    after: Option<ReviewId>,
    now: jiff::Timestamp,
    max: u32,
    sweep: &tokio::sync::Notify,
    changes: &crate::changes::Changes,
) -> Result<Option<(ReviewId, Option<NewRequest>)>, armageddon_core::store::AgentsError> {
    let Some(id) = s.review_work(after, 1)?.pop() else {
        return Ok(None);
    };
    let deadline = now
        .checked_add(SignedDuration::from_secs(600))
        .unwrap_or(jiff::Timestamp::MAX);
    let row = match s.advance_review(id, now, deadline, max)? {
        ReviewStep::Dispatch(row) => {
            sweep.notify_one();
            Some(row)
        }
        ReviewStep::Ready(_) => {
            changes.ready_reviews.notify_one();
            None
        }
        _ => None,
    };
    Ok(Some((id, row)))
}
