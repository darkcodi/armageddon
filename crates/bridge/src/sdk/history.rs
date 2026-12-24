//! Past windows (SPEC §11.5): a `history` request scans one window of one scope, for an import
//! that the person asked for, while the live scans go on.
//!
//! It shares nothing with them: it takes none of their slots, waits for no scope's lock, and
//! neither reads nor moves the points they resume from, so `scans.json` never knows of it. Its
//! own place is the requests' runner's, for one at a time.
//!
//! A bridge that stops midway runs the request again at its next start. The report's id comes
//! from the request's, so a second report of it is the same one to the daemon.

use std::sync::Arc;

use armageddon_proto::hello::Scope;
use armageddon_proto::limits::MAX_MESSAGE_CHARS;
use armageddon_proto::requests::{HistoryParams, RequestCall, RequestOutcome, StandardParams};
use armageddon_proto::text::cleaned;
use armageddon_proto::{ErrorCode, ErrorDetail, RequestId, ScanId, ScopeId, Timestamp, Window};

use super::bridge::{Bridge, Ctx};
use super::guard::{Panicked, guarded};
use super::keys::elapsed;
use super::requests::{completed, expired, failed};
use super::scans::{self, Past, Pushed, SCAN_PANICKED, Scanned};
use super::shared::Shared;
use crate::Pacer;

/// Why `params` can't be scanned at `now`, at the field at fault: a scope that isn't scanned, or
/// a window that is empty, too long or not over yet.
pub(crate) fn check(
    shared: &Shared,
    params: &HistoryParams,
    now: Timestamp,
) -> Result<(), ErrorDetail> {
    let refused = |field: &str, message: String| {
        Err(ErrorDetail::new(ErrorCode::InvalidParams, message).with_field(field))
    };
    if let Err(message) = scans::scanned(&shared.scopes(), &params.scope) {
        return refused("params.scope", message);
    }
    let (from, to) = (params.window.from(), params.window.to());
    let longest = shared.described.history_step;
    if from == to {
        return refused("params.window", "the window is empty".to_owned());
    }
    if elapsed(from, to) > longest {
        let seconds = longest.as_secs();
        return refused(
            "params.window",
            format!("the window is longer than the {seconds} s this bridge takes at once"),
        );
    }
    if to > now {
        return refused("params.window.to", format!("{to} is in the future"));
    }
    Ok(())
}

/// Scans the window that `call` asks for and pushes what was found: the events, then one report,
/// each with the request's id. Completed once the report is in the outbox, whatever it says.
pub(crate) async fn answer<B: Bridge>(
    shared: &Arc<Shared>,
    bridge: &B,
    call: &RequestCall,
) -> RequestOutcome {
    let id = &call.request_id;
    let fail = |error| failed(id, shared.clock.now(), error);
    let Some(Ok(StandardParams::History(HistoryParams { scope, window }))) = call.standard_params()
    else {
        return fail(ErrorDetail::new(ErrorCode::InvalidParams, "no past window"));
    };
    let scope = match place(shared, &scope, call.deadline).await {
        Ok(scope) => scope,
        Err(error) => return fail(error),
    };
    let scan_id = match scan_id(id) {
        Ok(scan_id) => scan_id,
        Err(e) => return fail(ErrorDetail::new(ErrorCode::Internal, e)),
    };

    let started_at = shared.clock.now();
    let left = elapsed(started_at, call.deadline);
    let timeout = shared.described.scan_timeout;
    let name = scope.id.as_str();
    let mut cut = false;
    let ctx = Ctx::past(shared.clone(), id.clone());
    let past = tokio::select! {
        biased;
        past = guarded(bridge.history(&scope, window, &ctx)) => past.unwrap_or_else(|Panicked| {
            shared
                .log
                .error(format!("history: {name} panicked in {id}; its report is failed"));
            Scanned::failed(ErrorCode::Internal, SCAN_PANICKED).into()
        }),
        () = shared.clock.sleep(left.min(timeout)) => {
            cut = left <= timeout;
            let why = if cut {
                "the request's deadline passed during this scan".to_owned()
            } else {
                format!("the scan ran past {} and was cut off", scans::span(timeout))
            };
            shared.log.warn(format!("history: {name} in {id}: {why}"));
            Scanned::failed(ErrorCode::Expired, why).into()
        }
    };

    let (window, note) = had(window, &past);
    let (events, mut report) = scans::reported(
        shared,
        scan_id,
        &scope,
        window,
        past.scanned,
        started_at,
        Some(id),
    );
    report.note = note;
    let found = report.events;
    let pushed = match scans::push(shared, events, report).await {
        Ok(Pushed::Whole) => found,
        // One cancelled has its outcome, and keeps it.
        Ok(Pushed::Failed | Pushed::Cancelled) => 0,
        Err(e) => {
            shared.log.error(format!(
                "history: {name}'s scan in {id} can't be queued: {e}"
            ));
            return fail(ErrorDetail::new(
                ErrorCode::Internal,
                "what was found can't be queued",
            ));
        }
    };
    if cut {
        return fail(expired(call.deadline));
    }
    completed(shared, id, pushed, None)
}

/// The scope to scan, once the bridge works. A request that runs again at a start is there
/// before the bridge is configured.
async fn place(
    shared: &Shared,
    wanted: &ScopeId,
    deadline: Timestamp,
) -> Result<Scope, ErrorDetail> {
    let mut changed = shared.status_changed.subscribe();
    while !shared.scans_now() {
        let left = elapsed(shared.clock.now(), deadline);
        tokio::select! {
            biased;
            _ = changed.changed() => {}
            () = shared.clock.sleep(left) => return Err(expired(deadline)),
        }
    }
    if shared.clock.now() >= deadline {
        return Err(expired(deadline));
    }
    scans::scanned(&shared.scopes(), wanted)
        .cloned()
        .map_err(|message| {
            ErrorDetail::new(ErrorCode::InvalidParams, message).with_field("params.scope")
        })
}

/// The part of `asked` that the source still had, and why there is nothing before it. All of it
/// is gone when the source begins later: the window is empty then, at its end.
fn had(asked: Window, past: &Past) -> (Window, Option<String>) {
    let Some((since, why)) = past.since.as_ref().filter(|(at, _)| *at > asked.from()) else {
        return (asked, None);
    };
    let window = Window::new((*since).min(asked.to()), asked.to()).unwrap_or(asked);
    (window, Some(cleaned(why, MAX_MESSAGE_CHARS)))
}

/// The same for the same request, each time it runs.
fn scan_id(request: &RequestId) -> Result<ScanId, String> {
    ScanId::try_from(format!("history-{request}")).map_err(|e| e.to_string())
}
