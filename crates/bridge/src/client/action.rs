//! Sending an action (SPEC §9.4, §9.5, §12, §17.2): never assumed lost, never sent twice.
//!
//! The one rule: **only a GET's `404` with the error `not_found` leads to a second POST**, and
//! every POST sends the same bytes with the same key. An answer means something only where
//! `read_post` and `read_get` say so; anything else is uncertain, and the next round asks with
//! a GET.
//!
//! ```text
//! round 1 (0 s)          POST ─┬─ 202 / 200 accepted|pending ──▶ Accepted
//!                              ├─ 200 final, this key ─────────▶ Final(outcome)
//!                              ├─ 409 ─────────────────────────▶ Conflict
//!                              ├─ 422 ─────────────────────────▶ Rejected (the outcome `rejected`)
//!                              ├─ 4xx but 408, 429 ────────────▶ Refused (nothing happened)
//!                              └─ anything else ───────────────▶ uncertain: next round
//! rounds 2–5             GET ──┬─ 200 accepted|pending ────────▶ Accepted
//! (30 s, 1.5, 3.5,             ├─ 200 final, this key ─────────▶ Final(outcome)
//!  7.5 min; never              ├─ 404 not_found ─▶ POST, read as above, in the same round
//!  before Retry-After,         └─ anything else ───────────────▶ uncertain: next round
//!  never after 10 min)
//! no round left ───────────────────────────────────────────────▶ Unknown(last error)
//! ```

use std::time::Duration;

use armageddon_proto::error::{ErrorDetail, ItemError};
use armageddon_proto::{
    ActionOutcome, ActionReply, ActionStatus, ErrorCode, IdempotencyKey, Timestamp,
};
use reqwest::Method;

use super::{Answer, BridgeClient, CallError, MAX_ANSWER_BYTES, Pacer, PreparedAction};

/// When each round may start, from the first POST: 5 attempts over 10 minutes (SPEC §17.2).
pub const ROUND_STARTS: [Duration; 5] = [
    Duration::from_secs(0),
    Duration::from_secs(30),
    Duration::from_secs(90),
    Duration::from_secs(210),
    Duration::from_secs(450),
];

/// No round starts later than this after the first POST.
pub const ROUNDS_WITHIN: Duration = Duration::from_secs(600);

/// How sending an action ended.
#[derive(Clone, Debug, PartialEq)]
pub enum ActionDelivery {
    /// The bridge has it (`202`, or `pending`): its outcome will be pushed (SPEC §12.5), or read
    /// with `GET` later (§12.6).
    Accepted,
    /// The bridge already had a final outcome for this key.
    Final(Box<ActionOutcome>),
    /// `422`: refused before anything was done. This is the outcome `rejected` (SPEC §9.4); the
    /// bridge need not push one. See [`ActionDelivery::rejected_outcome`].
    Rejected(ErrorDetail),
    /// `409`: the key was seen with a different body (SPEC §12.2). Nothing was done.
    Conflict(ErrorDetail),
    /// Another definite refusal, such as `401` or `400`. Nothing was done.
    Refused(CallError),
    /// No round gave a definite answer. The action may or may not have happened: the app shows
    /// it as unknown, and the user checks (SPEC §12.5).
    Unknown(CallError),
}

impl ActionDelivery {
    /// The `rejected` outcome a `422` stands for (SPEC §9.4), to be stored as if pushed.
    pub fn rejected_outcome(&self, key: &IdempotencyKey, at: Timestamp) -> Option<ActionOutcome> {
        match self {
            Self::Rejected(error) => Some(ActionOutcome {
                idempotency_key: key.clone(),
                status: ActionStatus::Rejected,
                at,
                receipt: None,
                error: Some(error.clone()),
            }),
            _ => None,
        }
    }
}

/// Which call an attempt made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Call {
    Post,
    Get,
}

/// What one call's answer meant.
#[derive(Clone, Debug, PartialEq)]
pub enum AttemptResult {
    Accepted,
    Final(ActionStatus),
    /// A GET's `404`.
    NotReceived,
    Conflict,
    Rejected(ErrorCode),
    Refused(CallError),
    Uncertain(CallError),
}

/// One call of a dance, for the caller's log. Holds no header, so no token.
#[derive(Clone, Debug, PartialEq)]
pub struct Attempt {
    /// 1 to 5.
    pub round: usize,
    pub call: Call,
    /// When the call started, from the first POST.
    pub at: Duration,
    pub result: AttemptResult,
}

/// A dance's end and every call it made.
#[derive(Clone, Debug, PartialEq)]
pub struct ActionSent {
    pub delivery: ActionDelivery,
    pub trace: Vec<Attempt>,
}

/// What an answer means for the dance: an end, or uncertain.
#[derive(Debug)]
enum Read {
    Done(ActionDelivery),
    Uncertain(CallError),
}

impl Read {
    fn summary(&self) -> AttemptResult {
        match self {
            Self::Done(ActionDelivery::Accepted) => AttemptResult::Accepted,
            Self::Done(ActionDelivery::Final(outcome)) => AttemptResult::Final(outcome.status),
            Self::Done(ActionDelivery::Rejected(error)) => {
                AttemptResult::Rejected(error.code.clone())
            }
            Self::Done(ActionDelivery::Conflict(_)) => AttemptResult::Conflict,
            Self::Done(ActionDelivery::Refused(error)) => AttemptResult::Refused(error.clone()),
            // One call never ends in Unknown; only running out of rounds does.
            Self::Done(ActionDelivery::Unknown(error)) | Self::Uncertain(error) => {
                AttemptResult::Uncertain(error.clone())
            }
        }
    }
}

/// What a POST's answer means. Definite only where an arm says so; the last arm is uncertain.
fn read_post(key: &IdempotencyKey, answer: Result<Answer, CallError>) -> Read {
    let answer = match answer {
        Ok(answer) => answer,
        // No answer, a failed connection included: the next round asks.
        Err(error) => return Read::Uncertain(error),
    };
    match answer.status.as_u16() {
        200 | 202 => read_reply(key, &answer),
        409 => Read::Done(ActionDelivery::Conflict(detail(
            answer,
            ErrorCode::Conflict,
        ))),
        422 => Read::Done(ActionDelivery::Rejected(detail(
            answer,
            ErrorCode::InvalidPayload,
        ))),
        status @ 400..=499 if status != 408 && status != 429 => {
            Read::Done(ActionDelivery::Refused(answer.into_error()))
        }
        // 1xx, 3xx, any other 2xx, 408, 429, 5xx.
        _ => Read::Uncertain(answer.into_error()),
    }
}

/// What a GET's answer means: `None` for `404` with the error `not_found`, never received (SPEC
/// §9.5). Definite only where an arm says so; the last arm is uncertain, a `404` from anything
/// else on the port included.
fn read_get(key: &IdempotencyKey, answer: Result<Answer, CallError>) -> Option<Read> {
    let answer = match answer {
        Ok(answer) => answer,
        Err(error) => return Some(Read::Uncertain(error)),
    };
    match answer.status.as_u16() {
        200 => Some(read_reply(key, &answer)),
        404 if answer.is_not_found() => None,
        _ => Some(Read::Uncertain(answer.into_error())),
    }
}

/// A `200` or `202` body: accepted, pending, or a final outcome for this very key. Anything else,
/// a final outcome for another key included, isn't an answer.
fn read_reply(key: &IdempotencyKey, answer: &Answer) -> Read {
    match answer.parse::<ActionReply>() {
        Ok(ActionReply::Accepted | ActionReply::Pending) => Read::Done(ActionDelivery::Accepted),
        Ok(ActionReply::Final { outcome }) if outcome.idempotency_key == *key => {
            Read::Done(ActionDelivery::Final(outcome))
        }
        Ok(ActionReply::Final { outcome }) => Read::Uncertain(CallError::Malformed {
            status: answer.status.as_u16(),
            error: ItemError {
                code: ErrorCode::InvalidField,
                field: Some("outcome.idempotency_key".to_owned()),
                message: format!("the outcome is for {}, not {key}", outcome.idempotency_key),
            },
        }),
        Err(error) => Read::Uncertain(error),
    }
}

/// The error a `409` or `422` carries, or one made up from the status when its body has none.
fn detail(answer: Answer, code: ErrorCode) -> ErrorDetail {
    let status = answer.status.as_u16();
    match answer.into_error() {
        CallError::Status {
            error: Some(error), ..
        } => *error,
        _ => ErrorDetail::new(
            code,
            format!("the bridge answered {status} without an error body"),
        ),
    }
}

impl BridgeClient {
    /// Sends an approved action, exactly once at most (SPEC §17.2). See the module's docs.
    ///
    /// The caller records the action as sent before calling, and after a restart calls again
    /// with the same [`PreparedAction`]: the dance starts with a POST, which the bridge answers
    /// from its record of the key.
    pub async fn send_action(&self, action: &PreparedAction, pacer: &impl Pacer) -> ActionSent {
        let key = action.key();
        let mut trace = Vec::new();

        // Round 1: POST.
        let at = pacer.elapsed();
        let read = read_post(key, self.post_action_answer(action).await);
        record(&mut trace, 1, Call::Post, at, read.summary());
        let mut last = match read {
            Read::Done(delivery) => return ActionSent { delivery, trace },
            Read::Uncertain(error) => error,
        };
        let mut not_before = next_round_not_before(&last, pacer);

        // Rounds 2 to 5: GET, and POST again only on its 404.
        for (index, scheduled) in ROUND_STARTS.iter().enumerate().skip(1) {
            let round = index + 1;
            let start = (*scheduled).max(not_before).max(pacer.elapsed());
            if start > ROUNDS_WITHIN {
                break;
            }
            pacer.sleep(start.saturating_sub(pacer.elapsed())).await;

            let at = pacer.elapsed();
            let read = match read_get(key, self.get_action_answer(key).await) {
                Some(read) => {
                    record(&mut trace, round, Call::Get, at, read.summary());
                    read
                }
                None => {
                    record(&mut trace, round, Call::Get, at, AttemptResult::NotReceived);
                    // Never received: the same bytes again, in this round.
                    let at = pacer.elapsed();
                    let read = read_post(key, self.post_action_answer(action).await);
                    record(&mut trace, round, Call::Post, at, read.summary());
                    read
                }
            };
            last = match read {
                Read::Done(delivery) => return ActionSent { delivery, trace },
                Read::Uncertain(error) => error,
            };
            not_before = next_round_not_before(&last, pacer);
        }
        ActionSent {
            delivery: ActionDelivery::Unknown(last),
            trace,
        }
    }

    async fn get_action_answer(&self, key: &IdempotencyKey) -> Result<Answer, CallError> {
        self.call(
            Method::GET,
            &format!("/v1/actions/{key}"),
            None,
            self.timeouts.call,
            MAX_ANSWER_BYTES,
        )
        .await
    }
}

fn record(trace: &mut Vec<Attempt>, round: usize, call: Call, at: Duration, result: AttemptResult) {
    trace.push(Attempt {
        round,
        call,
        at,
        result,
    });
}

/// The earliest the next round may start: when a `429` or `503` said `Retry-After`, that long
/// from now (the answer just came); otherwise no constraint.
fn next_round_not_before(error: &CallError, pacer: &impl Pacer) -> Duration {
    match (error.status(), error.retry_after()) {
        (Some(429 | 503), Some(wait)) => pacer.elapsed().saturating_add(wait),
        _ => Duration::ZERO,
    }
}
