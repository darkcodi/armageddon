//! Sending a request (SPEC §9.6, §13, §17.2): retried with the same `request_id` up to 3 times,
//! 4 calls in all, then failed. Requests are read-only (§13.1), so a retry can't do harm.

use std::time::Duration;

use armageddon_proto::error::ItemError;
use armageddon_proto::{ErrorCode, RequestOutcome, RequestReply};

use super::{BridgeClient, CallError, Pacer, PreparedRequest};

/// The waits before each retry, unless the bridge's `Retry-After` asks for longer.
pub const REQUEST_RETRY_WAITS: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
];

/// How sending a request ended.
#[derive(Clone, Debug, PartialEq)]
pub enum RequestDelivery {
    /// The bridge has it (`202`, or `pending`): results and an outcome will be pushed.
    Accepted,
    /// The bridge already had a final outcome for this `request_id`.
    Final(Box<RequestOutcome>),
    /// The bridge said no (`422`, `401`, another `4xx`), so it wasn't retried.
    Refused(CallError),
    /// Every call failed, or an answer couldn't be read: the request is `failed`.
    Failed(CallError),
}

/// One step of sending a request, for the caller's log.
#[derive(Clone, Debug, PartialEq)]
pub enum RequestStep {
    /// A call: 1 to 4, when it started, and its error if it wasn't answered.
    Call {
        call: usize,
        at: Duration,
        error: Option<CallError>,
    },
    /// The deadline ended it: the next call would have started at `next` (from the first), past
    /// the `deadline` the caller gave.
    DeadlineReached { next: Duration, deadline: Duration },
}

/// A request's end and every step it took.
#[derive(Clone, Debug, PartialEq)]
pub struct RequestSent {
    pub delivery: RequestDelivery,
    pub trace: Vec<RequestStep>,
}

impl BridgeClient {
    /// Sends a request, retrying what can be retried (SPEC §17.2), until `deadline`: the time
    /// left before the request's `deadline` field, from when `pacer` started, which the daemon
    /// computes with its own clock. No call starts after it (§13.2: the daemon stops waiting);
    /// a wait that would end past it, `Retry-After` included, ends the request as `Failed` with
    /// the last error. A deadline already past makes no call at all.
    pub async fn send_request(
        &self,
        request: &PreparedRequest,
        deadline: Duration,
        pacer: &impl Pacer,
    ) -> RequestSent {
        let mut trace = Vec::new();
        let mut last = CallError::Expired;
        for call in 1..=REQUEST_RETRY_WAITS.len() + 1 {
            let wait = match call {
                1 => Duration::ZERO,
                _ => REQUEST_RETRY_WAITS
                    .get(call - 2)
                    .copied()
                    .unwrap_or_default()
                    .max(last.retry_after().unwrap_or_default()),
            };
            let next = pacer.elapsed().saturating_add(wait);
            if next >= deadline {
                trace.push(RequestStep::DeadlineReached { next, deadline });
                return RequestSent {
                    delivery: RequestDelivery::Failed(last),
                    trace,
                };
            }
            if !wait.is_zero() {
                pacer.sleep(wait).await;
            }

            let at = pacer.elapsed();
            let answer = self
                .post_request(request)
                .await
                .and_then(|reply| match reply {
                    RequestReply::Final { outcome } if outcome.request_id != *request.id() => {
                        Err(CallError::Malformed {
                            status: 200,
                            error: ItemError {
                                code: ErrorCode::InvalidField,
                                field: Some("outcome.request_id".to_owned()),
                                message: format!(
                                    "the outcome is for {}, not {}",
                                    outcome.request_id,
                                    request.id()
                                ),
                            },
                        })
                    }
                    reply => Ok(reply),
                });
            trace.push(RequestStep::Call {
                call,
                at,
                error: answer.as_ref().err().cloned(),
            });
            let delivery = match answer {
                Ok(RequestReply::Accepted | RequestReply::Pending) => RequestDelivery::Accepted,
                Ok(RequestReply::Final { outcome }) => RequestDelivery::Final(outcome),
                Err(error) if error.is_retryable() => {
                    last = error;
                    continue;
                }
                Err(error @ (CallError::Unauthorized(_) | CallError::Status { .. })) => {
                    RequestDelivery::Refused(error)
                }
                Err(error) => RequestDelivery::Failed(error),
            };
            return RequestSent { delivery, trace };
        }
        RequestSent {
            delivery: RequestDelivery::Failed(last),
            trace,
        }
    }
}
