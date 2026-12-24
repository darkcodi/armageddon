//! Actions (SPEC §9.4, §9.5, §12): the checks before `202`, and the executor, which runs them
//! one at a time, in the order they were taken.
//!
//! The deadline is checked three times: when the action arrives (`422 expired`), when it leaves
//! the queue (never started), and once more after its `started` record is synced, immediately
//! before `act`. An action that started in time may finish after it; one still running past it
//! is logged once, and the bridge shows `degraded` until it returns, since every action queued
//! behind it waits.

use std::sync::Arc;

use armageddon_proto::actions::{ActionOutcome, ActionRequest, ActionStatus, Receipt};
use armageddon_proto::error::Problem;
use armageddon_proto::ids::OpaqueId;
use armageddon_proto::vocab::StandardActionKind;
use armageddon_proto::{ErrorCode, ErrorDetail, IdempotencyKey, Timestamp};
use tokio::sync::mpsc::UnboundedReceiver;

use super::bridge::{Bridge, Ctx};
use super::guard::{Panicked, caught, guarded};
use super::keys::{Begin, elapsed, outcome};
use super::points::CrashPoint;
use super::server::Hooks;
use super::shared::Shared;
use crate::Pacer;

/// What `act` did (SPEC §12.5).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Acted {
    /// Performed, once. The receipt SHOULD carry the created item's `ref` and `url`.
    Succeeded(Receipt),
    /// Attempted, and it definitely did not happen. `error.retryable` hints whether a new
    /// attempt might work.
    Failed(ErrorDetail),
    /// Refused before attempting, e.g. a precondition that no longer holds.
    Rejected(ErrorDetail),
    /// The bridge can't tell whether it happened (the outside call timed out). The person
    /// checks. It stays the key's outcome, unless the bridge finds out later and settles it
    /// once with [`Ctx::settle`](super::Ctx::settle).
    Unknown(String),
}

impl Acted {
    pub fn succeeded(receipt: Receipt) -> Self {
        Self::Succeeded(receipt)
    }

    pub fn failed(code: ErrorCode, message: impl Into<String>) -> Self {
        Self::Failed(ErrorDetail::new(code, message))
    }

    /// The precondition `name` no longer holds: `found` is what was there instead, as data (SPEC
    /// §12.4): the status, the head SHA, or for `not_replied_since` the reply's time in RFC 3339.
    /// It is the remote's text, so it goes cleaned and cut to 100 characters.
    pub fn precondition_failed(name: &str, found: impl std::fmt::Display) -> Self {
        let found = found.to_string();
        Self::Rejected(
            ErrorDetail::new(
                ErrorCode::PreconditionFailed,
                format!("{name}: found {found}"),
            )
            .with_field(format!("preconditions.{name}"))
            .with_found(&found),
        )
    }

    /// The precondition `name` no longer holds, and nothing of it was found. No `found` goes
    /// with it.
    ///
    /// A target that is gone fails `exists` where the bridge declares it, before any other
    /// precondition (SPEC §12.4): that is `exists`'s refusal. For a value precondition, this
    /// is for a target that is there but holds no value, or one whose kind declares no
    /// `exists`.
    pub fn precondition_failed_finding_nothing(name: &str) -> Self {
        Self::Rejected(
            ErrorDetail::new(
                ErrorCode::PreconditionFailed,
                format!("{name}: found nothing"),
            )
            .with_field(format!("preconditions.{name}")),
        )
    }

    pub fn unknown(why: impl Into<String>) -> Self {
        Self::Unknown(why.into())
    }
}

/// The `422`s of SPEC §9.4, in the order they are checked: `None` when the action may be taken.
/// `Err` when the bridge's `check_payload` panicked.
pub(crate) fn check(
    shared: &Shared,
    hooks: &dyn Hooks,
    action: &ActionRequest,
    now: Timestamp,
) -> Result<Option<ErrorDetail>, Panicked> {
    let refused = |detail| Ok(Some(detail));
    let Some(declared) = shared
        .described
        .action_kinds
        .iter()
        .find(|d| d.kind == action.kind)
    else {
        return refused(ErrorDetail::new(
            ErrorCode::UnknownKind,
            format!("this bridge doesn't perform {}", action.kind.as_str()),
        ));
    };
    let unsupported: Vec<String> = action
        .preconditions
        .unsupported(&declared.preconditions)
        .map(|name| name.as_str().to_owned())
        .collect();
    if let Some(first) = unsupported.first()
        && !shared.described.faults.ignore_precondition
    {
        return refused(
            ErrorDetail::new(
                ErrorCode::UnsupportedPrecondition,
                format!("this bridge doesn't check {}", unsupported.join(", ")),
            )
            .with_field(format!("preconditions.{first}")),
        );
    }
    if let Some(Err(e)) = action.standard_payload() {
        // Its field is the path from the action: `payload.text`.
        let mut detail = e.to_detail();
        detail.code = ErrorCode::InvalidPayload;
        detail.field.get_or_insert_with(|| "payload".to_owned());
        return refused(detail);
    }
    let problems: Vec<Problem> = if action.kind == StandardActionKind::TestEcho {
        Vec::new()
    } else {
        caught(|| hooks.check_payload(action))?
            .into_iter()
            .map(|p| Problem::new(format!("payload.{}", p.path), p.message))
            .collect()
    };
    if !problems.is_empty() {
        return refused(
            ErrorDetail::new(
                ErrorCode::InvalidPayload,
                format!(
                    "{} problem{} in the payload",
                    problems.len(),
                    if problems.len() == 1 { "" } else { "s" }
                ),
            )
            .with_problems(problems),
        );
    }
    if now > action.deadline {
        return refused(expired(action.deadline));
    }
    Ok(None)
}

fn expired(deadline: Timestamp) -> ErrorDetail {
    ErrorDetail::new(
        ErrorCode::Expired,
        format!("its deadline, {deadline}, passed before it began"),
    )
}

/// Runs each queued key, one at a time, until the bridge stops: from then on it takes no new
/// key (those stay `received`, and run at the next start), and the one running finishes.
pub(crate) async fn executor<B: Bridge>(
    shared: Arc<Shared>,
    bridge: Arc<B>,
    mut queue: UnboundedReceiver<IdempotencyKey>,
) {
    let mut stopping = shared.stopping.subscribe();
    loop {
        let key = tokio::select! {
            biased;
            _ = stopping.wait_for(|stopping| *stopping) => return,
            key = queue.recv() => match key {
                Some(key) => key,
                None => return,
            },
        };
        run(&shared, bridge.as_ref(), key).await;
    }
}

/// The outcome of an `act` that panicked: fixed words, never the panic's own.
const ACT_PANICKED: &str =
    "the bridge failed while performing this action: it may or may not have happened";

async fn run<B: Bridge>(shared: &Arc<Shared>, bridge: &B, key: IdempotencyKey) {
    let keys = shared.keys.clone();
    let now = shared.clock.now();
    let begun = {
        let key = key.clone();
        tokio::task::spawn_blocking(move || keys.begin(&key, now)).await
    };
    let (action, starts) = match begun {
        Ok(Ok(Begin::Run { action, starts })) => (action, starts),
        Ok(Ok(Begin::Expired { deadline })) => {
            let rejected = outcome(&key, ActionStatus::Rejected, now, Some(expired(deadline)));
            return finish(shared, key, rejected).await;
        }
        Ok(Ok(Begin::Nothing)) => return,
        Ok(Err(e)) => {
            shared.log.error(format!(
                "actions: {key} can't be started ({e}); it waits for the bridge's next start"
            ));
            return;
        }
        Err(_) => return,
    };
    shared.points.at(CrashPoint::ActionStarted);

    // The last check: nothing but the call itself comes after it.
    let now = shared.clock.now();
    if now > action.deadline {
        let rejected = outcome(
            &key,
            ActionStatus::Rejected,
            now,
            Some(expired(action.deadline)),
        );
        return finish(shared, key, rejected).await;
    }
    let acted = watched(shared, bridge, &action, starts, now).await;
    shared.points.at(CrashPoint::ActionActed);

    let at = shared.clock.now();
    let acted = match acted {
        Ok(acted) => acted,
        Err(Panicked) => {
            shared.log.error(format!(
                "actions: {key} panicked in act; its outcome is unknown"
            ));
            let unknown = outcome(
                &key,
                ActionStatus::Unknown,
                at,
                Some(ErrorDetail::new(ErrorCode::Internal, ACT_PANICKED)),
            );
            return finish(shared, key, unknown).await;
        }
    };
    let done = outcome_of(&key, acted, at);
    finish(shared, key, done).await;
}

/// The outcome `acted` comes to, for `key`, at `at`.
pub(crate) fn outcome_of(key: &IdempotencyKey, acted: Acted, at: Timestamp) -> ActionOutcome {
    match acted {
        Acted::Succeeded(receipt) => ActionOutcome {
            receipt: Some(receipt),
            ..outcome(key, ActionStatus::Succeeded, at, None)
        },
        Acted::Failed(error) => outcome(key, ActionStatus::Failed, at, Some(error)),
        Acted::Rejected(error) => outcome(key, ActionStatus::Rejected, at, Some(error)),
        Acted::Unknown(why) => outcome(
            key,
            ActionStatus::Unknown,
            at,
            Some(ErrorDetail::new(ErrorCode::UpstreamError, why)),
        ),
    }
}

/// Calls `act` (or performs `test.echo`), and says so once it runs past its deadline.
async fn watched<B: Bridge>(
    shared: &Arc<Shared>,
    bridge: &B,
    action: &ActionRequest,
    starts: u32,
    now: Timestamp,
) -> Result<Acted, Panicked> {
    let ctx = Ctx::new(shared.clone());
    let acting = async {
        if action.kind == StandardActionKind::TestEcho {
            Ok(echo(starts))
        } else {
            guarded(bridge.act(action, &ctx)).await
        }
    };
    tokio::pin!(acting);
    let left = elapsed(now, action.deadline);
    tokio::select! {
        biased;
        acted = &mut acting => acted,
        () = shared.clock.sleep(left) => {
            shared.log.warn(format!(
                "actions: {} is still running past its deadline, {}; the actions after it wait",
                action.idempotency_key, action.deadline
            ));
            shared.set_act_overdue(true);
            let acted = acting.await;
            shared.set_act_overdue(false);
            acted
        }
    }
}

/// `test.echo` (SPEC §15.2): does nothing outside, and says how many times its key ran.
fn echo(starts: u32) -> Acted {
    match OpaqueId::try_from(format!("echo-{starts}")) {
        Ok(id) => Acted::Succeeded(Receipt {
            external_id: Some(id),
            ..Receipt::default()
        }),
        Err(e) => Acted::failed(ErrorCode::Internal, e.to_string()),
    }
}

async fn finish(shared: &Arc<Shared>, key: IdempotencyKey, outcome: ActionOutcome) {
    let keys = shared.keys.clone();
    let now = shared.clock.now();
    let done = {
        let key = key.clone();
        tokio::task::spawn_blocking(move || keys.finish(&key, &outcome, now)).await
    };
    match done {
        Ok(Ok(())) => shared.wake.notify_one(),
        Ok(Err(e)) => shared.log.error(format!(
            "actions: {key}'s outcome can't be kept ({e}); the bridge's next start sends it, or \
             unknown if it never reached the disk"
        )),
        Err(_) => {}
    }
}
