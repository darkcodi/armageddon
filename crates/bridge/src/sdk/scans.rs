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
//! Up to [`Options::max_concurrent_scans`](super::Options::max_concurrent_scans) distinct scopes
//! may scan at once (default 1), scheduled or asked for (a `scan` request, SPEC §13.4); the same
//! scope is never scanned concurrently with itself. The past windows of an import run beside all
//! of this and touch none of it ([`super::history`]).

use std::collections::{BTreeMap, HashMap, HashSet};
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
use tokio::sync::{Notify, OwnedMutexGuard, OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinSet;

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

/// The scheduler looks at the clock at least this often. No timer runs while the computer
/// sleeps, so one for a whole interval would come much too late after waking up.
const LOOK_AGAIN: Duration = Duration::from_secs(30);

/// The report of a `scan` that panicked: fixed words, never the panic's own.
pub(super) const SCAN_PANICKED: &str = "the bridge failed while scanning";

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

/// What the bridge's [`history`](Bridge::history) found in one past window.
#[derive(Clone, Debug, PartialEq)]
pub struct Past {
    pub scanned: Scanned,
    /// Where what the source still has begins, if that is inside the window, and why there is
    /// nothing before it. In a few words for the person.
    pub since: Option<(Timestamp, String)>,
}

impl Past {
    /// Nothing before `at` can be had any more, or ever could.
    pub fn since(mut self, at: Timestamp, why: impl Into<String>) -> Self {
        self.since = Some((at, why.into()));
        self
    }
}

impl From<Scanned> for Past {
    fn from(scanned: Scanned) -> Self {
        Self {
            scanned,
            since: None,
        }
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

/// Holds one scope's FIFO exclusion lock, notifying the scheduler after it is released.
struct ScopeGuard {
    guard: Option<OwnedMutexGuard<()>>,
    shared: Arc<Shared>,
}

impl Drop for ScopeGuard {
    fn drop(&mut self) {
        drop(self.guard.take());
        self.shared.scans.freed.notify_waiters();
    }
}

/// Holds both a global scan concurrency slot and one scope's exclusion lock.
struct ScanPermit {
    slot: Option<OwnedSemaphorePermit>,
    scope: Option<ScopeGuard>,
}

impl Drop for ScanPermit {
    fn drop(&mut self) {
        // Release the global slot before the scope lock, whose drop notifies waiters.
        drop(self.slot.take());
        drop(self.scope.take());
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
    /// Global concurrency cap (`Options::max_concurrent_scans`), shared across scheduled and
    /// requested scans.
    slots: Arc<Semaphore>,
    /// Per-scope FIFO lock: guarantees the same scope is never scanned concurrently with itself,
    /// and gives waiting `scan` requests FIFO turns ahead of scheduler retries.
    scopes: std::sync::Mutex<HashMap<ScopeId, Arc<tokio::sync::Mutex<()>>>>,
    /// Notified after a global slot or scope lock is released.
    freed: Notify,
}

impl Scans {
    /// Reads `scans.json` in `dir`. Missing or unreadable, every scope is looked up in the
    /// daemon's coverage instead. Blocks on the disk.
    pub(crate) fn open(dir: &Path, log: &Log, max_concurrent_scans: usize) -> Self {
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
            slots: Arc::new(Semaphore::new(max_concurrent_scans.max(1))),
            scopes: std::sync::Mutex::default(),
            freed: Notify::new(),
        }
    }

    fn scope_lock(&self, scope: &ScopeId) -> Arc<tokio::sync::Mutex<()>> {
        let mut scopes = self.scopes.lock().unwrap_or_else(PoisonError::into_inner);
        if scopes.len() > 64 {
            scopes.retain(|_, lock| Arc::strong_count(lock) > 1);
        }
        scopes
            .entry(scope.clone())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    /// Tries to claim a global scan slot and `scope`'s lock without waiting.
    fn try_acquire(&self, shared: &Arc<Shared>, scope: &ScopeId) -> Option<ScanPermit> {
        let slot = self.slots.clone().try_acquire_owned().ok()?;
        let lock = self.scope_lock(scope);
        let scope_guard = lock.try_lock_owned().ok()?;
        Some(ScanPermit {
            slot: Some(slot),
            scope: Some(ScopeGuard {
                guard: Some(scope_guard),
                shared: shared.clone(),
            }),
        })
    }

    /// Claims `scope`'s FIFO lock and then a global scan slot, returning `None` if `deadline`
    /// passes first. Never holds a global slot while waiting on another scan of `scope`, and
    /// avoids touching the clock's sleep queue on the uncontended fast path.
    async fn acquire_before(
        &self,
        shared: &Arc<Shared>,
        scope: &ScopeId,
        deadline: Timestamp,
    ) -> Option<ScanPermit> {
        if shared.clock.now() >= deadline {
            return None;
        }
        let lock = self.scope_lock(scope);
        if let Ok(scope_guard) = lock.clone().try_lock_owned() {
            let scope = ScopeGuard {
                guard: Some(scope_guard),
                shared: shared.clone(),
            };
            if let Ok(slot) = self.slots.clone().try_acquire_owned() {
                return Some(ScanPermit {
                    slot: Some(slot),
                    scope: Some(scope),
                });
            }
            let now = shared.clock.now();
            if now >= deadline {
                return None;
            }
            let sleep = shared.clock.sleep(elapsed(now, deadline));
            tokio::pin!(sleep);
            let slot = tokio::select! {
                biased;
                permit = self.slots.clone().acquire_owned() => permit.ok()?,
                () = &mut sleep => return None,
            };
            if shared.clock.now() >= deadline {
                return None;
            }
            return Some(ScanPermit {
                slot: Some(slot),
                scope: Some(scope),
            });
        }

        let now = shared.clock.now();
        if now >= deadline {
            return None;
        }
        let sleep = shared.clock.sleep(elapsed(now, deadline));
        tokio::pin!(sleep);
        let scope_guard = tokio::select! {
            biased;
            guard = lock.lock_owned() => guard,
            () = &mut sleep => return None,
        };
        let scope = ScopeGuard {
            guard: Some(scope_guard),
            shared: shared.clone(),
        };
        if let Ok(slot) = self.slots.clone().try_acquire_owned() {
            if shared.clock.now() >= deadline {
                return None;
            }
            return Some(ScanPermit {
                slot: Some(slot),
                scope: Some(scope),
            });
        }
        let slot = tokio::select! {
            biased;
            permit = self.slots.clone().acquire_owned() => permit.ok()?,
            () = &mut sleep => return None,
        };
        if shared.clock.now() >= deadline {
            return None;
        }
        Some(ScanPermit {
            slot: Some(slot),
            scope: Some(scope),
        })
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
/// `degraded`, up to `Options::max_concurrent_scans` distinct scopes at once. Once the bridge
/// stops, no new scan begins; those running finish.
pub(crate) async fn scheduler<B: Bridge>(shared: Arc<Shared>, bridge: Arc<B>) {
    let mut stopping = shared.stopping.subscribe();
    let mut changed = shared.status_changed.subscribe();
    let mut gate = shared.gate.subscribe();
    let limit = shared.described.max_concurrent_scans;
    let mut next: HashMap<ScopeId, Timestamp> = HashMap::new();
    let mut in_flight: HashSet<ScopeId> = HashSet::new();
    let mut running: JoinSet<(ScopeId, Timestamp, Duration, bool)> = JoinSet::new();
    loop {
        if *stopping.borrow() {
            break;
        }
        changed.borrow_and_update();
        let open = *gate.borrow_and_update();

        // Register before checking active scopes/slots so no release between check and select is
        // missed.
        let freed = shared.scans.freed.notified();
        tokio::pin!(freed);
        freed.as_mut().enable();

        let now = shared.clock.now();
        let scopes: Vec<Scope> = if open && shared.scans_now() {
            shared.scanned_scopes()
        } else {
            Vec::new()
        };

        let mut blocked_on_active = false;
        let mut next_due: Option<Timestamp> = None;
        if !scopes.is_empty() {
            let mut candidates: Vec<(Timestamp, &Scope)> = scopes
                .iter()
                .filter(|s| !in_flight.contains(&s.id))
                .map(|s| (next.get(&s.id).copied().unwrap_or(now), s))
                .collect();
            candidates.sort_by_key(|(at, _)| *at);

            for (at, scope) in candidates {
                if at > now {
                    next_due = Some(at);
                    break;
                }
                if running.len() >= limit {
                    break;
                }
                match shared.scans.try_acquire(&shared, &scope.id) {
                    Some(permit) => {
                        let scope = scope.clone();
                        let shared = shared.clone();
                        let bridge = bridge.clone();
                        let interval = Duration::from_secs(u64::from(
                            scope.interval_seconds.unwrap_or(1).max(1),
                        ));
                        in_flight.insert(scope.id.clone());
                        running.spawn(async move {
                            let more = scheduled(&shared, bridge.as_ref(), &scope, permit).await;
                            (scope.id, now, interval, more)
                        });
                    }
                    None => {
                        blocked_on_active = true;
                    }
                }
            }
        }

        let slots_full = running.len() < limit && shared.scans.slots.available_permits() == 0;
        let wait_for_freed = blocked_on_active || slots_full;
        let wait = if running.len() >= limit || slots_full {
            None
        } else {
            next_due.map(|at| elapsed(now, at))
        };
        let sleep = async {
            match wait {
                Some(wait) => shared.clock.sleep(wait.min(LOOK_AGAIN)).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            biased;
            _ = stopping.wait_for(|stopping| *stopping) => break,
            Some(done) = running.join_next(), if !running.is_empty() => {
                match done {
                    Ok((scope_id, started_now, interval, more)) => {
                        in_flight.remove(&scope_id);
                        // The next is due an interval after this one began, or at once while
                        // catching up.
                        next.insert(
                            scope_id,
                            if more {
                                started_now
                            } else {
                                later(started_now, interval)
                            },
                        );
                    }
                    Err(e) => {
                        shared
                            .log
                            .error(format!("scans: scheduled scan task failed: {e}"));
                    }
                }
            }
            () = &mut freed, if wait_for_freed => {}
            changed = changed.changed() => if changed.is_err() { break },
            opened = gate.changed() => if opened.is_err() { break },
            () = sleep => {}
        }
    }
    while running.join_next().await.is_some() {}
}

/// One scheduled step of `scope`. Whether the next step is due at once: the window was
/// complete and ended before now. `_permit` is held through `take_queued` so the next scan of
/// `scope` sees the updated resume point.
async fn scheduled<B: Bridge>(
    shared: &Arc<Shared>,
    bridge: &B,
    scope: &Scope,
    _permit: ScanPermit,
) -> bool {
    let (now, window) = {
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
        (now, window)
    };
    let stepped = step(shared, bridge, scope, window, None, None).await;
    {
        let mut state = shared.scans.state.lock().await;
        shared.scans.take_queued(&mut state, &shared.log).await;
    }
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
/// when none is), now, with the request's id on each event and report. Runs up to
/// `Options::max_concurrent_scans` distinct scopes at once; no step runs past the request's
/// deadline.
pub(crate) async fn requested<B: Bridge>(
    shared: &Arc<Shared>,
    bridge: &Arc<B>,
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
    let limit = shared.described.max_concurrent_scans;
    let mut done = Requested {
        pushed: 0,
        cut: false,
    };
    let mut pending = scopes.into_iter();
    let mut running: JoinSet<Stepped> = JoinSet::new();

    loop {
        while !done.cut && running.len() < limit {
            let Some(scope) = pending.next() else {
                break;
            };
            if shared.clock.now() >= call.deadline {
                done.cut = true;
                break;
            }
            running.spawn(requested_scope(
                shared.clone(),
                bridge.clone(),
                scope,
                call.request_id.clone(),
                call.deadline,
                run.clone(),
            ));
        }
        let Some(finished) = running.join_next().await else {
            break;
        };
        match finished {
            Ok(stepped) => {
                done.pushed = done.pushed.saturating_add(stepped.pushed);
                if stepped.cut {
                    done.cut = true;
                }
            }
            Err(e) => {
                shared
                    .log
                    .error(format!("scans: requested scan task failed: {e}"));
            }
        }
    }
    done
}

/// One requested scope scan: waits for its scope lock and a global slot (until `deadline`),
/// computes its window under `state`, runs `step` without holding `state`, and advances `state`
/// before releasing its permit.
async fn requested_scope<B: Bridge>(
    shared: Arc<Shared>,
    bridge: Arc<B>,
    scope: Scope,
    request_id: RequestId,
    deadline: Timestamp,
    run: Option<OpaqueId>,
) -> Stepped {
    let Some(_permit) = shared
        .scans
        .acquire_before(&shared, &scope.id, deadline)
        .await
    else {
        return Stepped {
            pushed: 0,
            complete: false,
            cut: true,
        };
    };
    enum Plan {
        Scan(Window),
        SeedFailed(Timestamp, Window),
        Skip,
        Cut,
    }
    let plan = {
        let mut state = shared.scans.state.lock().await;
        shared.scans.take_queued(&mut state, &shared.log).await;
        let now = shared.clock.now();
        if now >= deadline {
            Plan::Cut
        } else if !state.knows(&scope.id) && !seed(&shared, &mut state, now).await {
            match window(&shared, None, &scope, now) {
                Some(w) => Plan::SeedFailed(now, w),
                None => Plan::Skip,
            }
        } else {
            let resume = state.resume.get(&scope.id).copied();
            match window(&shared, resume, &scope, now) {
                Some(w) => Plan::Scan(w),
                None => Plan::Skip,
            }
        }
    };
    let stepped = match plan {
        Plan::Cut => {
            return Stepped {
                pushed: 0,
                complete: false,
                cut: true,
            };
        }
        Plan::Skip => {
            return Stepped {
                pushed: 0,
                complete: false,
                cut: false,
            };
        }
        Plan::SeedFailed(now, window) => {
            let unknown = Scanned::failed(
                ErrorCode::Unavailable,
                "where to resume is unknown: the daemon's coverage can't be read",
            );
            report(
                &shared,
                &scope,
                window,
                unknown,
                now,
                Some(&request_id),
                run.as_ref(),
            )
            .await;
            return Stepped {
                pushed: 0,
                complete: false,
                cut: false,
            };
        }
        Plan::Scan(window) => {
            let asked = Some((&request_id, deadline));
            step(
                &shared,
                bridge.as_ref(),
                &scope,
                window,
                asked,
                run.as_ref(),
            )
            .await
        }
    };
    {
        let mut state = shared.scans.state.lock().await;
        shared.scans.take_queued(&mut state, &shared.log).await;
    }
    stepped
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
    let ctx = Ctx::new(shared.clone());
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
pub(super) fn span(duration: Duration) -> String {
    let seconds = duration.as_secs();
    if seconds.is_multiple_of(60) {
        format!("{} min", seconds / 60)
    } else {
        format!("{seconds} s")
    }
}

/// Pushes a scan's events and its report. At the outbox's cap the report goes `failed`,
/// without the events, and the window comes again. Only a complete one, once it is in the outbox,
/// moves the point that its scope resumes from.
async fn report(
    shared: &Arc<Shared>,
    scope: &Scope,
    window: Window,
    scanned: Scanned,
    started_at: Timestamp,
    request: Option<&RequestId>,
    run: Option<&OpaqueId>,
) -> Stepped {
    let nothing = Stepped {
        pushed: 0,
        complete: false,
        cut: false,
    };
    let name = scope.id.as_str();
    let scan_id = match ScanId::try_from(new_id("s")) {
        Ok(scan_id) => scan_id,
        Err(e) => {
            shared
                .log
                .error(format!("scans: {name}'s scan can't be queued: {e}"));
            return nothing;
        }
    };
    let (events, mut report) =
        reported(shared, scan_id, scope, window, scanned, started_at, request);
    report.run_id = run.cloned();
    let (pushed, complete) = (report.events, report.status == ScanStatus::Complete);
    match push(shared, events, report).await {
        Ok(Pushed::Whole) => {
            if complete {
                shared.scans.queued(&scope.id, window.to());
            }
            Stepped {
                pushed,
                complete,
                cut: false,
            }
        }
        Ok(Pushed::Failed | Pushed::Cancelled) => nothing,
        Err(e) => {
            shared
                .log
                .error(format!("scans: {name}'s scan can't be queued: {e}"));
            nothing
        }
    }
}

/// What a scan that ended now found, and its report.
pub(super) fn reported(
    shared: &Shared,
    scan_id: ScanId,
    scope: &Scope,
    window: Window,
    scanned: Scanned,
    started_at: Timestamp,
    request: Option<&RequestId>,
) -> (Vec<Event>, ScanReport) {
    let (status, mut events, error) = match scanned {
        Scanned::Complete(events) => (ScanStatus::Complete, events, None),
        Scanned::Partial(events, error) => (ScanStatus::Partial, events, Some(error)),
        Scanned::Failed(error) => (ScanStatus::Failed, Vec::new(), Some(error)),
    };
    for event in &mut events {
        event.request_id = request.cloned();
    }
    let report = ScanReport {
        scan_id,
        run_id: None,
        scope: scope.id.clone(),
        window,
        status,
        events: u32::try_from(events.len()).unwrap_or(u32::MAX),
        started_at,
        finished_at: shared.clock.now(),
        error,
        note: None,
        request_id: request.cloned(),
    };
    (events, report)
}

/// What became of a scan's events and report.
pub(super) enum Pushed {
    /// They are in the outbox, as they were.
    Whole,
    /// The outbox had no room for the events: the report is in it alone, as `failed`.
    Failed,
    /// Its request was cancelled meanwhile: nothing of it is kept.
    Cancelled,
}

/// Puts a scan's events in the outbox, then its report.
pub(super) async fn push(
    shared: &Shared,
    events: Vec<Event>,
    mut report: ScanReport,
) -> Result<Pushed, PushError> {
    match push_once(shared, &events, &report).await {
        Ok(true) => Ok(Pushed::Whole),
        Ok(false) => Ok(Pushed::Cancelled),
        Err(PushError::Full) => {
            report.status = ScanStatus::Failed;
            report.error = Some(ErrorDetail::new(
                ErrorCode::Unavailable,
                "the bridge's outbox is full: this window has to be scanned again",
            ));
            let kept = push_once(shared, &[], &report).await?;
            Ok(if kept {
                Pushed::Failed
            } else {
                Pushed::Cancelled
            })
        }
        Err(e) => Err(e),
    }
}

/// Whether they were taken: a request's aren't once it is cancelled.
async fn push_once(
    shared: &Shared,
    events: &[Event],
    report: &ScanReport,
) -> Result<bool, PushError> {
    let items = shared.scan_items(events, report)?;
    match &report.request_id {
        Some(request) => shared.push_answer(request, items).await,
        None => shared.push(items).await.map(|()| true),
    }
}

/// The scope `wanted` of `scopes`, if it is one that is scanned, or why it isn't.
pub(super) fn scanned<'a>(scopes: &'a [Scope], wanted: &ScopeId) -> Result<&'a Scope, String> {
    match scopes.iter().find(|s| &s.id == wanted) {
        None => Err(format!("this bridge has no scope {}", wanted.as_str())),
        Some(scope) if scope.interval_seconds.is_none() => Err(format!(
            "{} is watched by events alone: it isn't scanned",
            wanted.as_str()
        )),
        Some(scope) => Ok(scope),
    }
}

/// An id no other report or run of this bridge has: random, with a count.
fn new_id(prefix: &str) -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let random = RandomState::new().hash_one((n, std::time::SystemTime::now()));
    format!("{prefix}-{random:016x}{n:x}")
}
