//! Scans (SPEC §11): the scheduler, the windows it picks, and where each scope's last complete
//! window ended.
//!
//! # Windows
//!
//! Each scope has a point to resume from: where its last complete window ended. A window starts
//! there, less the overlap, and ends now, at most one step long; a scope far behind catches up
//! step by step, back to back (SPEC §21.6). Only a `complete` report moves that point: a
//! partial or failed window, or one the outbox had no room for, comes again from the same
//! start. A scope never complete resumes from one interval back from when it was first seen.
//!
//! The points are kept in `scans.json`, written lightly when they move. A scope missing from it
//! (the file lost, or a scope new to this bridge) is looked up in `GET /v1/coverage`'s
//! `complete_until` (SPEC §8.6, §11.4) before it is scanned.
//!
//! One scan runs at a time, scheduled or asked for (a `scan` request, SPEC §13.4).

use std::collections::{BTreeMap, HashMap};
use std::hash::{BuildHasher, RandomState};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, PoisonError};
use std::time::Duration;

use armageddon_proto::error::from_slice;
use armageddon_proto::hello::Scope;
use armageddon_proto::requests::{RequestCall, ScanParams, StandardParams};
use armageddon_proto::scans::{CoverageResponse, ScanStatus};
use armageddon_proto::{
    ErrorCode, ErrorDetail, Event, OpaqueId, RequestId, ScanId, ScanReport, ScopeId, Timestamp,
    Window,
};
use serde::{Deserialize, Serialize};

use super::bridge::{Bridge, Ctx};
use super::daemon::Answer;
use super::fsutil::write_lightly;
use super::guard::{Panicked, guarded};
use super::keys::elapsed;
use super::log::Log;
use super::outbox::PushError;
use super::shared::Shared;
use crate::Pacer;

const FILE: &str = "scans.json";

/// The report of a `scan` that panicked: fixed words, never the panic's own.
const SCAN_PANICKED: &str = "the bridge failed while scanning";

/// What the bridge's [`scan`](Bridge::scan) found in one window.
#[derive(Clone, Debug, PartialEq)]
pub enum Scanned {
    /// Every event in the window: nothing can be missing (SPEC §11.2).
    Complete(Vec<Event>),
    /// Part of the window was examined: these events are real, and others may be missing.
    Partial(Vec<Event>, ErrorDetail),
    /// Nothing reliable was learned.
    Failed(ErrorDetail),
}

impl Scanned {
    pub fn complete(events: Vec<Event>) -> Self {
        Self::Complete(events)
    }

    /// Why only part was examined: a page limit, a timeout, a rate limit.
    pub fn partial(events: Vec<Event>, code: ErrorCode, message: impl Into<String>) -> Self {
        Self::Partial(events, ErrorDetail::new(code, message))
    }

    pub fn failed(code: ErrorCode, message: impl Into<String>) -> Self {
        Self::Failed(ErrorDetail::new(code, message))
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Saved {
    #[serde(default)]
    resume: BTreeMap<String, Timestamp>,
}

#[derive(Debug, Default)]
struct State {
    /// Where each scope's next window starts, before the overlap.
    resume: HashMap<ScopeId, Timestamp>,
}

impl State {
    fn knows(&self, scope: &ScopeId) -> bool {
        self.resume.contains_key(scope)
    }

    /// Moves a scope's point forward, never back.
    fn advance(&mut self, scope: &ScopeId, to: Timestamp) {
        let at = self.resume.entry(scope.clone()).or_insert(to);
        if *at < to {
            *at = to;
        }
    }
}

#[derive(Debug)]
pub(crate) struct Scans {
    path: PathBuf,
    state: tokio::sync::Mutex<State>,
    /// The `to` of each `complete` report queued since the state last took them: the SDK's own
    /// and those a bridge pushes itself, alike. A std mutex, never held across an `.await`, so
    /// a `push_scan` from inside `scan` can't wait on the scan that holds `state`.
    queued: std::sync::Mutex<HashMap<ScopeId, Timestamp>>,
}

impl Scans {
    /// Reads `scans.json` in `dir`. Missing or unreadable, every scope is looked up in the
    /// daemon's coverage instead. Blocks on the disk.
    pub(crate) fn open(dir: &Path, log: &Log) -> Self {
        let path = dir.join(FILE);
        let mut state = State::default();
        match std::fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<Saved>(&bytes) {
                Ok(saved) => {
                    for (scope, at) in saved.resume {
                        if let Ok(scope) = ScopeId::try_from(scope) {
                            state.resume.insert(scope, at);
                        }
                    }
                }
                Err(e) => log.warn(format!(
                    "scans: {FILE} can't be read ({e}): where to resume comes from the daemon"
                )),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => log.warn(format!(
                "scans: {FILE} can't be read ({e}): where to resume comes from the daemon"
            )),
        }
        Self {
            path,
            state: tokio::sync::Mutex::new(state),
            queued: std::sync::Mutex::default(),
        }
    }

    /// A `complete` report of `scope` up to `to` is in the outbox: its point moves there, by
    /// the next [`take_queued`](Self::take_queued).
    pub(crate) fn queued(&self, scope: &ScopeId, to: Timestamp) {
        let mut queued = self.queued.lock().unwrap_or_else(PoisonError::into_inner);
        let at = queued.entry(scope.clone()).or_insert(to);
        if *at < to {
            *at = to;
        }
    }

    /// Moves each point to the complete reports queued since the last time, and saves when one
    /// moved. The one rule by which a point moves, whoever pushed the report.
    async fn take_queued(&self, state: &mut State, log: &Log) {
        let queued =
            std::mem::take(&mut *self.queued.lock().unwrap_or_else(PoisonError::into_inner));
        if queued.is_empty() {
            return;
        }
        for (scope, to) in queued {
            state.advance(&scope, to);
        }
        self.save(state, log).await;
    }

    async fn save(&self, state: &State, log: &Log) {
        let saved = Saved {
            resume: state
                .resume
                .iter()
                .map(|(scope, at)| (scope.as_str().to_owned(), *at))
                .collect(),
        };
        let path = self.path.clone();
        let written = tokio::task::spawn_blocking(move || {
            let bytes = serde_json::to_vec(&saved).map_err(std::io::Error::other)?;
            write_lightly(&path, &bytes)
        })
        .await
        .map_err(std::io::Error::other)
        .and_then(|written| written);
        if let Err(e) = written {
            // The next start looks the scopes up in the daemon's coverage.
            log.warn(format!("scans: {FILE} can't be written: {e}"));
        }
    }
}

/// Scans each scope with an interval on it, while hello stands and the bridge is `ok` or
/// `degraded`. Once the bridge stops, no new scan begins; the one running finishes.
pub(crate) async fn scheduler<B: Bridge>(shared: Arc<Shared>, bridge: Arc<B>) {
    let mut stopping = shared.stopping.subscribe();
    let mut changed = shared.status_changed.subscribe();
    let mut gate = shared.gate.subscribe();
    let mut next: HashMap<ScopeId, Timestamp> = HashMap::new();
    loop {
        if *stopping.borrow() {
            return;
        }
        changed.borrow_and_update();
        let open = *gate.borrow_and_update();
        let now = shared.clock.now();
        let scopes: Vec<Scope> = if open && shared.scans_now() {
            shared.scanned_scopes()
        } else {
            Vec::new()
        };
        let due = scopes
            .iter()
            .map(|s| (next.get(&s.id).copied().unwrap_or(now), s))
            .min_by_key(|(at, _)| *at);
        let wait = match due {
            Some((at, scope)) if at <= now => {
                // The next is due an interval after this one began, or at once while catching up.
                let more = scheduled(&shared, bridge.as_ref(), scope).await;
                let interval =
                    Duration::from_secs(u64::from(scope.interval_seconds.unwrap_or(1).max(1)));
                next.insert(
                    scope.id.clone(),
                    if more { now } else { later(now, interval) },
                );
                continue;
            }
            Some((at, _)) => Some(elapsed(now, at)),
            None => None,
        };
        let sleep = async {
            match wait {
                Some(wait) => shared.clock.sleep(wait).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            biased;
            _ = stopping.wait_for(|stopping| *stopping) => return,
            changed = changed.changed() => if changed.is_err() { return },
            opened = gate.changed() => if opened.is_err() { return },
            () = sleep => {}
        }
    }
}

/// One scheduled step of `scope`. Whether the next step is due at once: the window was
/// complete and ended before now.
async fn scheduled<B: Bridge>(shared: &Arc<Shared>, bridge: &B, scope: &Scope) -> bool {
    let mut state = shared.scans.state.lock().await;
    shared.scans.take_queued(&mut state, &shared.log).await;
    let now = shared.clock.now();
    if !state.knows(&scope.id) && !seed(shared, &mut state, now).await {
        return false;
    }
    let resume = state.resume.get(&scope.id).copied();
    let Some(window) = window(shared, resume, scope, now).filter(|w| w.to() > w.from()) else {
        return false;
    };
    let stepped = step(shared, bridge, scope, window, None, None).await;
    shared.scans.take_queued(&mut state, &shared.log).await;
    stepped.complete && window.to() < now
}

/// What a `scan` request came to.
pub(crate) struct Requested {
    /// How many events it pushed.
    pub(crate) pushed: u32,
    /// Its deadline came before every scope was scanned.
    pub(crate) cut: bool,
}

/// A `scan` request (SPEC §13.4): the next step of each scope asked for (every scope scanned
/// when none is), now, with the request's id on each event and report. No step runs past the
/// request's deadline.
pub(crate) async fn requested<B: Bridge>(
    shared: &Arc<Shared>,
    bridge: &B,
    call: &RequestCall,
) -> Requested {
    let params = match call.standard_params() {
        Some(Ok(StandardParams::Scan(params))) => params,
        _ => ScanParams::default(),
    };
    let declared = shared.scanned_scopes();
    let scopes: Vec<Scope> = if params.scopes.is_empty() {
        declared
    } else {
        params
            .scopes
            .iter()
            .filter_map(|id| declared.iter().find(|s| &s.id == id).cloned())
            .collect()
    };
    let run = OpaqueId::try_from(new_id("run")).ok();
    let request = Some(&call.request_id);
    let mut done = Requested {
        pushed: 0,
        cut: false,
    };
    let mut state = shared.scans.state.lock().await;
    shared.scans.take_queued(&mut state, &shared.log).await;
    for scope in &scopes {
        let now = shared.clock.now();
        if now >= call.deadline {
            done.cut = true;
            break;
        }
        if !state.knows(&scope.id) && !seed(shared, &mut state, now).await {
            let Some(window) = window(shared, None, scope, now) else {
                continue;
            };
            let unknown = Scanned::failed(
                ErrorCode::Unavailable,
                "where to resume is unknown: the daemon's coverage can't be read",
            );
            report(shared, scope, window, unknown, now, request, run.as_ref()).await;
            continue;
        }
        let resume = state.resume.get(&scope.id).copied();
        let Some(window) = window(shared, resume, scope, now) else {
            continue;
        };
        let asked = Some((&call.request_id, call.deadline));
        let stepped = step(shared, bridge, scope, window, asked, run.as_ref()).await;
        done.pushed = done.pushed.saturating_add(stepped.pushed);
        shared.scans.take_queued(&mut state, &shared.log).await;
        if stepped.cut {
            done.cut = true;
            break;
        }
    }
    done
}

/// Looks every scope up in the daemon's coverage: one with a `complete_until` resumes there,
/// and one without, one interval back from `now`. Whether that worked.
async fn seed(shared: &Shared, state: &mut State, now: Timestamp) -> bool {
    let why = match shared.daemon.get("/v1/coverage").await {
        Answer::Done(Some(body)) => match from_slice::<CoverageResponse>(&body) {
            Ok(coverage) => {
                for scope in coverage.scopes {
                    if let Some(until) = scope.complete_until {
                        state.advance(&scope.scope, until);
                    }
                }
                let overlap = shared.described.scan_overlap;
                for scope in &shared.scopes() {
                    // So its first window starts one interval back, and comes again from there
                    // until it is complete.
                    let start = later(earlier(now, back(shared, scope)), overlap);
                    state.resume.entry(scope.id.clone()).or_insert(start);
                }
                shared.scans.save(state, &shared.log).await;
                return true;
            }
            Err(e) => format!("its answer can't be read: {e}"),
        },
        Answer::Done(None) => "its answer was too long".to_owned(),
        Answer::Unauthorized => "it refused the token".to_owned(),
        Answer::HelloRequired => "it wants hello first".to_owned(),
        Answer::Refused { status, error } => format!("it answered {status} ({error})"),
        Answer::Retry { why, .. } => why,
    };
    shared.log.warn(format!(
        "scans: the daemon's coverage can't be read ({why}): scopes it would place wait"
    ));
    false
}

/// How far back a scope never complete starts: one interval, at most one step.
fn back(shared: &Shared, scope: &Scope) -> Duration {
    let step = shared.described.scan_step;
    scope
        .interval_seconds
        .map_or(step, |s| Duration::from_secs(u64::from(s)))
        .min(step)
}

/// The window of `scope`'s next step from its point to resume from: empty when that point is
/// now or later. (`None` can't come: `from` is never after `to`.)
fn window(
    shared: &Shared,
    resume: Option<Timestamp>,
    scope: &Scope,
    now: Timestamp,
) -> Option<Window> {
    let d = &shared.described;
    let from = match resume {
        Some(at) => earlier(at, d.scan_overlap),
        None => earlier(now, back(shared, scope)),
    };
    let from = from.min(now);
    let to = later(from, d.scan_step).min(now);
    Window::new(from, to).ok()
}

fn earlier(at: Timestamp, by: Duration) -> Timestamp {
    at.as_jiff().checked_sub(by).map_or(at, Timestamp::from)
}

fn later(at: Timestamp, by: Duration) -> Timestamp {
    at.as_jiff().checked_add(by).map_or(at, Timestamp::from)
}

struct Stepped {
    /// How many events went to the outbox.
    pushed: u32,
    /// The window was complete, and is in the outbox.
    complete: bool,
    /// The scan was cut off at its request's deadline.
    cut: bool,
}

/// Scans `scope` over `window`, for at most [`Options::scan_timeout`](super::Options) and never
/// past the deadline of the request that asked, and pushes what it found.
async fn step<B: Bridge>(
    shared: &Arc<Shared>,
    bridge: &B,
    scope: &Scope,
    window: Window,
    asked: Option<(&RequestId, Timestamp)>,
    run: Option<&OpaqueId>,
) -> Stepped {
    let started_at = shared.clock.now();
    let timeout = shared.described.scan_timeout;
    let left = asked.map(|(_, deadline)| elapsed(started_at, deadline));
    let by_deadline = left.is_some_and(|left| left < timeout);
    let limit = left.map_or(timeout, |left| left.min(timeout));
    let name = scope.id.as_str();
    let mut cut = false;
    let ctx = Ctx(shared.clone());
    let scanned = tokio::select! {
        biased;
        scanned = guarded(bridge.scan(scope, window, &ctx)) => match scanned {
            Ok(scanned) => scanned,
            Err(Panicked) => {
                shared
                    .log
                    .error(format!("scans: {name} panicked in scan; its report is failed"));
                Scanned::failed(ErrorCode::Internal, SCAN_PANICKED)
            }
        },
        () = shared.clock.sleep(limit) => {
            if by_deadline {
                cut = true;
                shared.log.warn(format!(
                    "scans: {name}'s scan was cut off at its request's deadline; its window \
                     comes again"
                ));
                Scanned::failed(
                    ErrorCode::Expired,
                    "the scan request's deadline passed during this scan",
                )
            } else {
                let took = span(timeout);
                shared.log.warn(format!(
                    "scans: {name}'s scan ran past {took} and was cut off; its window comes \
                     again"
                ));
                Scanned::failed(
                    ErrorCode::UpstreamError,
                    format!("the scan ran past {took} and was cut off"),
                )
            }
        }
    };
    let request = asked.map(|(id, _)| id);
    Stepped {
        cut,
        ..report(shared, scope, window, scanned, started_at, request, run).await
    }
}

/// `10 min`, or `90 s`.
fn span(duration: Duration) -> String {
    let seconds = duration.as_secs();
    if seconds.is_multiple_of(60) {
        format!("{} min", seconds / 60)
    } else {
        format!("{seconds} s")
    }
}

/// Pushes a scan's events and its report. At the outbox's cap the report goes `failed`,
/// without the events, and the window comes again.
async fn report(
    shared: &Arc<Shared>,
    scope: &Scope,
    window: Window,
    scanned: Scanned,
    started_at: Timestamp,
    request: Option<&RequestId>,
    run: Option<&OpaqueId>,
) -> Stepped {
    let (status, mut events, error) = match scanned {
        Scanned::Complete(events) => (ScanStatus::Complete, events, None),
        Scanned::Partial(events, error) => (ScanStatus::Partial, events, Some(error)),
        Scanned::Failed(error) => (ScanStatus::Failed, Vec::new(), Some(error)),
    };
    for event in &mut events {
        event.request_id = request.cloned();
    }
    let found = u32::try_from(events.len()).unwrap_or(u32::MAX);
    let finished_at = shared.clock.now();
    let make = |status, error| {
        Ok::<_, String>(ScanReport {
            scan_id: ScanId::try_from(new_id("s")).map_err(|e| e.to_string())?,
            run_id: run.cloned(),
            scope: scope.id.clone(),
            window,
            status,
            events: found,
            started_at,
            finished_at,
            error,
            note: None,
            request_id: request.cloned(),
        })
    };
    let ctx = Ctx(shared.clone());
    let pushed = match make(status, error) {
        Ok(report) => ctx.push_scan(events, report).await,
        Err(e) => Err(PushError::Encode(e)),
    };
    match pushed {
        Ok(()) => Stepped {
            pushed: found,
            complete: status == ScanStatus::Complete,
            cut: false,
        },
        Err(PushError::Full) => {
            let full = ErrorDetail::new(
                ErrorCode::Unavailable,
                "the bridge's outbox is full: this window is scanned again",
            );
            let failed = match make(ScanStatus::Failed, Some(full)) {
                Ok(report) => ctx.push_scan(Vec::new(), report).await,
                Err(e) => Err(PushError::Encode(e)),
            };
            if let Err(e) = failed {
                shared.log.error(format!(
                    "scans: {}'s report can't be queued: {e}",
                    scope.id.as_str()
                ));
            }
            Stepped {
                pushed: 0,
                complete: false,
                cut: false,
            }
        }
        Err(e) => {
            shared.log.error(format!(
                "scans: {}'s scan can't be queued: {e}",
                scope.id.as_str()
            ));
            Stepped {
                pushed: 0,
                complete: false,
                cut: false,
            }
        }
    }
}

/// An id no other report or run of this bridge has: random, with a count.
fn new_id(prefix: &str) -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let random = RandomState::new().hash_one((n, std::time::SystemTime::now()));
    format!("{prefix}-{random:016x}{n:x}")
}
