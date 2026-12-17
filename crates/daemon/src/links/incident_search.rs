//! The host owns this future. A lost writer reply, Stop or shutdown drops
//! it without leaving a task that could send a request.
use super::{Callable, Links, fixed::published};
use armageddon_agents::host::incident::Dispatch;
use armageddon_bridge::{PreparedRequest, client::REQUEST_RETRY_WAITS};
use armageddon_core::store::ResultCheck;
use armageddon_proto::{ErrorCode, ErrorDetail, RequestReply};
use std::{sync::Arc, time::Duration};

impl Links {
    pub(crate) fn incident_capacity(&self) -> u32 {
        self.config.max_open_requests
    }

    pub(crate) fn incident_reserved(&self) {
        self.sweep.notify_one();
    }
}

pub(crate) struct Search<'a> {
    links: &'a Links,
    dispatch: &'a Dispatch,
    caller: Callable,
}

impl<'a> Search<'a> {
    pub(crate) fn new(links: &'a Links, dispatch: &'a Dispatch) -> Option<Self> {
        let caller = published(links, &dispatch.authorized().source().bridge)?;
        Some(Self {
            links,
            dispatch,
            caller,
        })
    }

    // A token or capacity change can replace a client or semaphore
    // without retiring the process behind the original declaration.
    pub(crate) fn current(&self) -> bool {
        let auth = self.dispatch.authorized();
        published(self.links, &auth.source().bridge).is_some_and(|fresh| {
            Arc::ptr_eq(&fresh.client, &self.caller.client)
                && Arc::ptr_eq(&fresh.permits, &self.caller.permits)
                && fresh.known.request_kinds.contains(&auth.call().kind)
        })
    }

    pub(crate) async fn retired(&self) {
        if let Some(sender) = &self.caller.sender {
            sender.retired().await;
        }
    }

    /// True only for acknowledged delivery awaiting a pushed settlement.
    /// Always consult the private receipt afterwards, including on refusal:
    /// a push may already have won. `first` is the next attempt's ordinal: 1, or after a
    /// restart the one after those already made, with their waits spent.
    pub(crate) async fn deliver<F: Future<Output = bool>>(
        &self,
        first: u32,
        attempt: impl Fn(u32) -> F,
    ) -> bool {
        let auth = self.dispatch.authorized();
        let call = auth.call();
        let id = &auth.source().bridge;
        let deadline = call.deadline.as_jiff();
        let links = self.links;
        let Some(sender) = &self.caller.sender else {
            return false;
        };
        if call.kind.as_str() != "search" || !matches!(call.standard_params(), Some(Ok(_))) {
            return false;
        }
        let Ok(prepared) = PreparedRequest::new(call) else {
            return false;
        };
        let Ok(permit) = self.caller.permits.acquire().await else {
            return false;
        };
        let mut waits = REQUEST_RETRY_WAITS
            .into_iter()
            .skip(first.saturating_sub(1) as usize);
        let mut ordinal = first;
        let reply = loop {
            if !attempt(ordinal).await {
                return false;
            }
            if !self.current() || links.timer.now() >= deadline {
                return false;
            }
            let mut began = false;
            match sender
                .start(&mut began, self.caller.client.post_request(&prepared))
                .await
            {
                None => return false,
                Some(Ok(r)) => break Some(r),
                Some(Err(error)) => {
                    let Some(wait) = waits.next().filter(|_| error.is_retryable()) else {
                        break None;
                    };
                    let wait = wait.max(error.retry_after().unwrap_or_default());
                    if wait
                        >= Duration::try_from(deadline.duration_since(links.timer.now()))
                            .unwrap_or_default()
                    {
                        break None;
                    }
                    links.timer.sleep(wait).await;
                    ordinal += 1;
                }
            }
        };
        drop(permit);
        let request = call.request_id.clone();
        let bridge = id.clone();
        let timer = links.timer.clone();
        let changes = links.changes().clone();
        links
            .store
            .call(move |s| {
                let now = timer.now();
                let receipt = match reply {
                    Some(RequestReply::Accepted | RequestReply::Pending) => {
                        s.request_sent(&request, now)?;
                        return Ok(true);
                    }
                    // Search returns events only. Never copy a bridge diagnostic
                    // or unexpected body into a local failure.
                    Some(RequestReply::Final { outcome })
                        if outcome.request_id == request
                            && outcome.result.is_none()
                            && outcome.error.is_none() =>
                    {
                        s.record_outcome_with_changes(&bridge, &outcome, &ResultCheck::None, now)?
                            .1
                    }
                    _ => s.request_failed_with_changes(
                        &request,
                        &ErrorDetail::new(ErrorCode::Unavailable, "Search unavailable."),
                        now,
                    )?,
                };
                changes.requests(receipt);
                Ok(false)
            })
            .await
            .unwrap_or(false)
    }
}
