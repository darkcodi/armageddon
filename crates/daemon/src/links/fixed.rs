//! Delivery of a fixed playbook read. Only the task holding the newly
//! committed reservation may post it, including on a transport retry.
use std::sync::Arc;
use std::time::Duration;

use armageddon_bridge::{PreparedRequest, RequestDelivery, client::REQUEST_RETRY_WAITS};
use armageddon_core::store::{NewRequest, ReviewId};
use armageddon_proto::{ErrorCode, ErrorDetail, RequestCall, RequestId, RequestReply};

use super::{Callable, Links, lock, requests::Send};

#[derive(Clone, Copy)]
enum Owner {
    Review(ReviewId),
}

pub(super) struct Reservation {
    owner: Owner,
    row: NewRequest,
}

impl Reservation {
    pub(super) fn review(id: ReviewId, row: NewRequest) -> Self {
        Self {
            owner: Owner::Review(id),
            row,
        }
    }

    pub(super) async fn dispatch(self, links: Arc<Links>) {
        let Self { owner, row } = self;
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
            result = deliver(&links, owner, &row.bridge, &call) => result,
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
                            match owner {
                                Owner::Review(_) => "Review request no longer available.",
                            },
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
}

pub(super) fn published(links: &Links, id: &armageddon_proto::BridgeId) -> Option<Callable> {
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

async fn current(links: &Links, owner: Owner, request: &RequestId) -> bool {
    let timer = links.timer.clone();
    let request = request.clone();
    matches!(
        links
            .store
            .call(move |s| Ok(match owner {
                Owner::Review(id) => s.review_request_current(id, &request, timer.now()),
            }))
            .await,
        Ok(Ok(true))
    )
}

async fn deliver(
    links: &Links,
    owner: Owner,
    bridge: &armageddon_proto::BridgeId,
    call: &RequestCall,
) -> Option<(Send, RequestDelivery)> {
    let allowed = match owner {
        Owner::Review(_) => matches!(call.kind.as_str(), "object" | "change.diff"),
    };
    if !allowed || call.params.len() != 1 {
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
        if !current(links, owner, prepared.id()).await {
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
        if !current(links, owner, prepared.id()).await {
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
