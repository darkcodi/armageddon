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

/// One call of a request, for the caller's log.
#[derive(Clone, Debug, PartialEq)]
pub struct RequestAttempt {
    /// 1 to 4.
    pub call: usize,
    /// When it started, from the first call.
    pub at: Duration,
    /// `None` when it was answered.
    pub error: Option<CallError>,
}

/// A request's end and every call it made.
#[derive(Clone, Debug, PartialEq)]
pub struct RequestSent {
    pub delivery: RequestDelivery,
    pub trace: Vec<RequestAttempt>,
}

impl BridgeClient {
    /// Sends a request, retrying what can be retried (SPEC §17.2).
    pub async fn send_request(&self, request: &PreparedRequest, pacer: &impl Pacer) -> RequestSent {
        let mut trace = Vec::new();
        let mut last: Option<CallError> = None;
        for call in 1..=REQUEST_RETRY_WAITS.len() + 1 {
            if let Some(error) = &last {
                let wait = REQUEST_RETRY_WAITS
                    .get(call - 2)
                    .copied()
                    .unwrap_or_default()
                    .max(error.retry_after().unwrap_or_default());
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
            trace.push(RequestAttempt {
                call,
                at,
                error: answer.as_ref().err().cloned(),
            });
            let delivery = match answer {
                Ok(RequestReply::Accepted | RequestReply::Pending) => RequestDelivery::Accepted,
                Ok(RequestReply::Final { outcome }) => RequestDelivery::Final(outcome),
                Err(error) if error.is_retryable() => {
                    last = Some(error);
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
            delivery: RequestDelivery::Failed(
                last.unwrap_or_else(|| CallError::Build("no call was made".to_owned())),
            ),
            trace,
        }
    }
}
