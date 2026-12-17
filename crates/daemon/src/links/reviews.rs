//! Acquire the two fixed review reads. The database owns the queue. Only
//! the task given a newly committed Dispatch can ever post that request.

mod ready;

use std::sync::Arc;
use std::time::Duration;

use armageddon_agents::host::Host;
use armageddon_bridge::{PreparedRequest, RequestDelivery, client::REQUEST_RETRY_WAITS};
use armageddon_core::store::{NewRequest, ReviewId, ReviewStep};
use armageddon_proto::{ErrorCode, ErrorDetail, RequestCall, RequestId, RequestReply};
use jiff::SignedDuration;
use tokio::sync::oneshot;
use tokio::task::{JoinHandle, JoinSet};

use super::{Callable, Links, lock, requests::Send};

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
            sends.spawn(dispatch(links.clone(), id, row));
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

async fn dispatch(links: Arc<Links>, review: ReviewId, row: NewRequest) {
    let deadline = row.deadline.as_jiff();
    let call = RequestCall {
        request_id: row.id,
        kind: row.kind,
        params: row.params,
        deadline: row.deadline,
    };
    let result = tokio::select! {
        biased;
        () = links.timer.sleep_until(deadline) => return,
        result = deliver(&links, review, &row.bridge, &call) => result,
    };
    if let Some((send, delivery)) = result {
        send.record(delivery).await;
    } else {
        // No further attempts for an invalidated reservation. This cannot
        // replace a prior settlement, even if an outcome beat the response.
        let changes = links.changes().clone();
        let timer = links.timer.clone();
        let _ = links
            .store
            .call(move |s| {
                let now = timer.now();
                if now < deadline {
                    let detail = ErrorDetail::new(
                        ErrorCode::Unavailable,
                        "Review request no longer available.",
                    );
                    changes.requests(s.request_failed_with_changes(
                        &call.request_id,
                        &detail,
                        now,
                    )?);
                }
                Ok(())
            })
            .await;
    }
}

fn published(links: &Links, id: &armageddon_proto::BridgeId) -> Option<Callable> {
    let caller = links.callable(id).ok()?;
    let bridges = lock(&links.bridges);
    let link = bridges.get(id)?;
    if link.restored_url
        || link.unpublished
        || link.regenerated_at.is_some()
        || !caller.sender.as_ref()?.live()
        || !Arc::ptr_eq(&caller.known, link.known.as_ref()?)
        || !Arc::ptr_eq(&caller.client, link.client.as_ref()?)
    {
        return None;
    }
    Some(caller)
}

async fn current(links: &Links, review: ReviewId, request: &RequestId) -> bool {
    let timer = links.timer.clone();
    let request = request.clone();
    matches!(
        links
            .store
            .call(move |s| Ok(s.review_request_current(review, &request, timer.now())))
            .await,
        Ok(Ok(true))
    )
}

async fn deliver(
    links: &Links,
    review: ReviewId,
    bridge: &armageddon_proto::BridgeId,
    call: &RequestCall,
) -> Option<(Send, RequestDelivery)> {
    if !matches!(call.kind.as_str(), "object" | "change.diff") || call.params.len() != 1 {
        return None;
    }
    call.standard_params()?.ok()?;
    let prepared = PreparedRequest::new(call).ok()?;
    // A restart can expose actionable work before the first fresh hello.
    // Wait only for publication, never borrow a restored URL's authority.
    let mut publication = links.review_publication.subscribe();
    let caller = loop {
        if let Some(caller) = published(links, bridge) {
            break caller;
        }
        if !current(links, review, prepared.id()).await {
            return None;
        }
        publication.changed().await.ok()?;
    };
    let sender = caller.sender.as_ref()?;
    let permit = tokio::select! {
        biased;
        () = sender.retired() => return None,
        p = caller.permits.clone().acquire_owned() => p.ok()?,
    };
    // SPEC §17.2 retries the same bytes, never a new reservation. Unlike
    // ordinary reads each transport attempt needs a fresh writer check.
    let mut waits = REQUEST_RETRY_WAITS.into_iter();
    let delivery = loop {
        if !current(links, review, prepared.id()).await {
            return None;
        }
        let fresh = published(links, bridge)?;
        if !Arc::ptr_eq(&caller.client, &fresh.client)
            || !Arc::ptr_eq(&caller.permits, &fresh.permits)
            || !fresh.known.request_kinds.contains(&call.kind)
            || links.timer.now() >= call.deadline.as_jiff()
        {
            return None;
        }
        let mut began = false;
        match sender
            .start(&mut began, caller.client.post_request(&prepared))
            .await?
        {
            Ok(RequestReply::Accepted | RequestReply::Pending) => break RequestDelivery::Accepted,
            Ok(RequestReply::Final { outcome }) if &outcome.request_id == prepared.id() => {
                break RequestDelivery::Final(outcome);
            }
            Ok(RequestReply::Final { .. }) => return None,
            Err(e) => {
                let Some(wait) = waits.next().filter(|_| e.is_retryable()) else {
                    break RequestDelivery::Failed(e);
                };
                let wait = wait.max(e.retry_after().unwrap_or_default());
                if wait
                    >= Duration::try_from(call.deadline.as_jiff().duration_since(links.timer.now()))
                        .unwrap_or_default()
                {
                    break RequestDelivery::Failed(e);
                }
                tokio::select! {
                    () = sender.retired() => return None,
                    () = links.timer.sleep(wait) => {}
                }
            }
        }
    };
    drop(permit);
    Some((Send::new(links, bridge, call, caller, prepared), delivery))
}
