//! Offer one committed generation at a time. The host owns claims and
//! session recovery. No evidence or session state is queued here.

use std::time::Duration;

use armageddon_agents::host::{Host, HostError, review::ReviewKey};
use armageddon_core::store::{ReviewId, ReviewStep};
use armageddon_proto::BridgeId;
use tokio::sync::{Notify, watch};

use super::{Links, PAGE};
use crate::links::fixed::published;
use crate::store::StoreHandle;
use crate::timer::Timer;

#[cfg(test)]
mod tests;

const MIN_DELAY: Duration = Duration::from_millis(250);
const MAX_DELAY: Duration = Duration::from_secs(30);

pub(super) async fn run(links: &Links, host: Host) {
    drive(
        &links.store,
        &links.changes().ready_reviews,
        links.review_publication.subscribe(),
        links.timer.as_ref(),
        |bridge| published(links, bridge).is_some(),
        |key| async { host.start_review(key).await.map(|_| ()) },
    )
    .await;
}

// Recheck just before offering. Zero capacity forbids reserving a new read
// even if the page is obsolete. Discard the evidence on the writer thread.
async fn key(
    store: &StoreHandle,
    id: ReviewId,
    now: jiff::Timestamp,
) -> Result<Option<ReviewKey>, ()> {
    store
        .call(move |s| {
            Ok(s.advance_review(id, now, now, 0).map(|step| match step {
                ReviewStep::Ready(e) => Some(ReviewKey {
                    bridge: e.bridge,
                    change: e.change,
                    sequence: id.sequence(),
                }),
                _ => None,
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
    timer: &dyn Timer,
    available: impl Fn(&BridgeId) -> bool,
    offer: impl Fn(ReviewKey) -> F,
) {
    let mut after = None;
    let mut delay = MIN_DELAY;
    let mut revisit = false;
    loop {
        let page = store.call(move |s| Ok(s.ready_reviews(after, PAGE))).await;
        let Ok(Ok(page)) = page else {
            timer.sleep(delay).await;
            delay = (delay * 2).min(MAX_DELAY);
            continue;
        };
        let more = page.len() == PAGE as usize;
        let mut defer = false;
        for id in page {
            after = Some(id);
            let candidate = match key(store, id, timer.now()).await {
                Ok(Some(key)) if available(&key.bridge) => key,
                Ok(_) => continue,
                Err(()) => {
                    defer = true;
                    continue;
                }
            };
            match offer(candidate).await {
                Ok(()) => {}
                Err(HostError::Gone) => return,
                Err(HostError::Busy) => {
                    // Global capacity is full. Continue *after* this id
                    // following the delay, then wrap for the missed keys.
                    defer = true;
                    break;
                }
                Err(HostError::Store(_)) => {
                    // A claim reply can be lost after commit. Only a
                    // still-unclaimed Ready generation needs another pass.
                    if !matches!(key(store, id, timer.now()).await, Ok(None)) {
                        defer = true;
                    }
                }
                Err(_) => {}
            }
        }
        if defer {
            // Pay once, then continue after this page or Busy key. A later
            // wrap needs no second delay for the same refusal.
            revisit = true;
            timer.sleep(delay).await;
            delay = (delay * 2).min(MAX_DELAY);
            continue;
        }
        if more {
            tokio::task::yield_now().await;
            continue;
        }
        after = None;
        if std::mem::take(&mut revisit) {
            continue;
        }
        // Only a complete pass with no deferred work resets the backoff.
        // Wakes during the scan remain pending.
        delay = MIN_DELAY;
        tokio::select! {
            () = ready.notified() => {}
            result = publication.changed() => if result.is_err() {return;},
        }
    }
}
