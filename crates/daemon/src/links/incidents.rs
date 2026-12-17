//! The ready queue is in the store. Offer only its current identity to the host.

#[cfg(test)]
pub(crate) mod fixture;
#[cfg(test)]
mod tests;

use crate::{store::StoreHandle, timer::Timer};
use armageddon_agents::host::{Host, HostError, incident::IncidentKey};
use armageddon_proto::BridgeId;
use std::{sync::Arc, time::Duration};
use tokio::sync::{Notify, watch};

const PAGE: usize = 25;
const MIN_DELAY: Duration = Duration::from_millis(250);
const MAX_DELAY: Duration = Duration::from_secs(30);

pub(crate) struct Worker {
    stop: watch::Sender<()>,
    task: tokio::task::JoinHandle<()>,
}

impl Worker {
    pub(crate) fn start(links: Arc<super::Links>, host: Host) -> Self {
        let publications = links.review_publication();
        Self::spawn(async move {
            drive(
                &links.store,
                &links.changes().incidents,
                publications,
                &links.timer,
                |id| super::fixed::published(&links, id).is_some(),
                |key| async { host.start_incident(key).await.map(|_| ()) },
            )
            .await;
        })
    }

    fn spawn(run: impl Future<Output = ()> + Send + 'static) -> Self {
        let (stop, mut stopping) = watch::channel(());
        let task = tokio::spawn(async move {
            tokio::select! {
                biased;
                _ = stopping.changed() => {}
                () = run => {}
            }
        });
        Self { stop, task }
    }

    pub(crate) fn stop(&self) {
        self.stop.send_replace(());
    }

    pub(crate) async fn close(self) {
        self.stop();
        if self.task.await.is_err() {
            tracing::error!("Investigation scheduling stopped unexpectedly.");
        }
    }
}

// Read the clock inside the writer job. An earlier offer may have
// waited for capacity. No saved query leaves the writer in this pass.
async fn current(
    store: &StoreHandle,
    key: armageddon_core::store::IncidentKey,
    timer: Arc<dyn Timer>,
) -> Result<Option<IncidentKey>, ()> {
    store
        .call(move |s| {
            Ok(s.incident_evidence(&key, timer.now()).map(|row| {
                row.map(|_| IncidentKey {
                    bridge: key.bridge,
                    subject: key.subject,
                    generation: key.generation,
                })
            }))
        })
        .await
        .map_err(|_| ())?
        .map_err(|_| ())
}

async fn drive<F: Future<Output = Result<(), HostError>>>(
    store: &StoreHandle,
    ready: &Notify,
    mut publication: watch::Receiver<()>,
    timer: &Arc<dyn Timer>,
    available: impl Fn(&BridgeId) -> bool,
    offer: impl Fn(IncidentKey) -> F,
) {
    let mut delay = MIN_DELAY;
    let mut after = None;
    let mut retry = false;
    loop {
        let page = store.call(move |s| Ok(s.incident_work(after, PAGE))).await;
        if let Ok(Ok(page)) = page {
            for key in page.keys {
                let candidate = match current(store, key, timer.clone()).await {
                    Ok(Some(candidate)) if available(&candidate.bridge) => candidate,
                    Ok(_) => continue,
                    Err(()) => {
                        retry = true;
                        continue;
                    }
                };
                match offer(candidate).await {
                    Ok(()) => {}
                    Err(HostError::Gone) => return,
                    // A lost reply can follow a committed claim. Another
                    // pass reads only still-unclaimed rows. Try the rest
                    // before paying one backoff for the whole pass.
                    Err(_) => retry = true,
                }
            }
            if page.scanned == PAGE {
                after = page.through;
                tokio::task::yield_now().await;
                continue;
            }
            after = None;
        } else {
            // Retry this page, then revisit earlier deferred rows.
            timer.sleep(delay).await;
            delay = (delay * 2).min(MAX_DELAY);
            continue;
        }
        if std::mem::take(&mut retry) {
            timer.sleep(delay).await;
            delay = (delay * 2).min(MAX_DELAY);
        } else {
            delay = MIN_DELAY;
            // Both signals retain changes made during the scan.
            tokio::select! {
                () = ready.notified() => {}
                changed = publication.changed() => if changed.is_err() { return; },
            }
        }
    }
}
