//! Requests (SPEC §9.6, §13): the store of request ids, and the runner that answers them.
//!
//! # The store
//!
//! `requests/journal`, in [`journal`]'s framing, holds each request id the bridge took, kept
//! 24 h (SPEC §9.6), so the same id sent again gets `pending` or its outcome, never a second
//! run. Its records:
//!
//! | Record | Written |
//! | --- | --- |
//! | `received` | the request passed its checks, before `202`; with the request itself |
//! | `final` | its outcome, as the outbox item `{"type": "request", …}` |
//! | `sent` | the outcome is in the outbox |
//!
//! None is synced: requests are read-only (SPEC §13.1), so losing a record only means a request
//! runs again, or the daemon, past the deadline, stops waiting for it. At open, a request with
//! no `final` runs again if its deadline is ahead, and fails `expired` if not; a `final` not
//! yet `sent` is pushed again. Then the journal is written whole, without what is settled and
//! older than 24 h, and again at most once an hour as requests finish.
//!
//! # Running
//!
//! Requests run at once, each in its own task, up to `max_in_flight` together; one more gets
//! `429` with `Retry-After` (SPEC §9.6). A `history` request has a place of its own beside them,
//! for one at a time: an import never takes an agent's turn, nor waits for one. Once the bridge
//! stops, no new one starts (those wait in the journal for the next start), and those running
//! get the drain to finish, except `history`, which can take minutes and runs again.
//!
//! # Cancelling
//!
//! `DELETE` (SPEC §9.8) gives a request its outcome there and then, and ends its task. Whatever
//! a request brings goes to the outbox through [`RequestStore::push`], which takes nothing once
//! the outcome is there: so nothing of a request follows its outcome.

use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::{self, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use armageddon_proto::error::{Problem, from_value};
use armageddon_proto::limits::REQUEST_ID_RETENTION;
use armageddon_proto::outcomes::Outcome;
use armageddon_proto::requests::{
    ChangeDiffResult, ObjectResult, PingResult, RequestCall, RequestOutcome, RequestReply,
    RequestStatus, StandardParams,
};
use armageddon_proto::vocab::StandardRequestKind;
use armageddon_proto::{ErrorCode, ErrorDetail, Event, RequestId, RequestResult, Timestamp};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio::task::{AbortHandle, JoinSet};

use super::bridge::{Bridge, Ctx};
use super::fsutil::{ensure_dir, open_append, write_durably};
use super::guard::{Panicked, caught, guarded};
use super::history;
use super::journal::{self, Stop};
use super::keys::elapsed;
use super::log::Log;
use super::outbox::{Kind, NewItem, Outbox, PushError};
use super::scans;
use super::server::Hooks;
use super::shared::Shared;
use crate::Pacer;

/// How long a request id is kept once it is settled (SPEC §9.6).
pub(crate) const KEEP: Duration = REQUEST_ID_RETENTION;
/// How often the journal is compacted, at most.
const COMPACT_EVERY: Duration = Duration::from_secs(60 * 60);
/// What a `429` asks the daemon to wait: a request takes seconds.
pub(crate) const RETRY_AFTER: Duration = Duration::from_secs(2);
const JOURNAL: &str = "journal";

/// The outcome of a `request` that panicked: fixed words, never the panic's own.
const REQUEST_PANICKED: &str = "the bridge failed while answering this request";

/// What the bridge's [`request`](Bridge::request) answers.
#[derive(Clone, Debug, PartialEq)]
pub enum Answered {
    /// Events, for `thread`, `search` and vendor kinds that answer with events.
    Events(Vec<Event>),
    /// A result, for `object`, `change.diff` and vendor kinds that answer with one.
    Result(Value),
    /// Nothing could be answered.
    Failed(ErrorDetail),
}

impl Answered {
    pub fn events(events: Vec<Event>) -> Self {
        Self::Events(events)
    }

    /// `object`'s answer: the current state of what the ref names.
    pub fn object(object: &ObjectResult) -> Self {
        Self::serialized(object)
    }

    /// `change.diff`'s answer.
    pub fn change_diff(diff: &ChangeDiffResult) -> Self {
        Self::serialized(diff)
    }

    /// A vendor kind's result, of the shape its `result_schema` declares.
    pub fn result(result: Value) -> Self {
        Self::Result(result)
    }

    pub fn failed(code: ErrorCode, message: impl Into<String>) -> Self {
        Self::Failed(ErrorDetail::new(code, message))
    }

    fn serialized(value: &impl Serialize) -> Self {
        match serde_json::to_value(value) {
            Ok(value) => Self::Result(value),
            Err(e) => Self::failed(
                ErrorCode::Internal,
                format!("the result can't be sent: {e}"),
            ),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "r", rename_all = "snake_case")]
enum Record {
    Received {
        call: Box<RequestCall>,
        at: Timestamp,
    },
    Final {
        id: RequestId,
        /// The outbox item, `{"type": "request", …}`, as it is pushed.
        outcome: String,
    },
    Sent {
        id: RequestId,
    },
}

#[derive(Debug)]
struct Entry {
    call: Box<RequestCall>,
    at: Timestamp,
    outcome: Option<String>,
    sent: bool,
    /// How many events it has put in the outbox since the bridge started.
    events: u32,
    /// What ends it, while it runs.
    task: Option<AbortHandle>,
}

impl Entry {
    fn new(call: Box<RequestCall>, at: Timestamp) -> Self {
        Self {
            call,
            at,
            outcome: None,
            sent: false,
            events: 0,
            task: None,
        }
    }

    fn settled(&self) -> bool {
        self.outcome.is_some() && self.sent
    }

    fn reply(&self) -> RequestReply {
        let outcome =
            self.outcome
                .as_deref()
                .and_then(|item| match serde_json::from_str::<Outcome>(item) {
                    Ok(Outcome::Request(outcome)) => Some(outcome),
                    _ => None,
                });
        match outcome {
            Some(outcome) => RequestReply::Final {
                outcome: Box::new(outcome),
            },
            None => RequestReply::Pending,
        }
    }
}

/// What a `POST /v1/requests` comes to.
#[derive(Debug)]
pub(crate) enum Accept {
    /// New and taken: `202`, and it runs.
    Taken,
    /// New and refused: `422`, and nothing is kept.
    Refused(ErrorDetail),
    /// Seen before: `pending`, or its outcome.
    Seen(RequestReply),
    /// `max_in_flight` are running, or the one `history` request that can: `429`.
    Busy,
}

#[derive(Debug)]
struct Inner {
    file: File,
    len: u64,
    /// An append failed and couldn't be cut off: the next write rewrites the journal whole.
    spoiled: bool,
    entries: HashMap<RequestId, Entry>,
    compacted_at: Option<Timestamp>,
}

#[derive(Debug)]
pub(crate) struct RequestStore {
    dir: PathBuf,
    log: Log,
    outbox: Arc<Outbox>,
    queue: UnboundedSender<RequestId>,
    inner: Mutex<Inner>,
}

impl RequestStore {
    /// Opens the store in `dir`, making it if missing; replays each request by its last record,
    /// then compacts. Requests to run again are sent on `queue`. Blocks on the disk.
    pub(crate) fn open(
        dir: &Path,
        log: Log,
        outbox: Arc<Outbox>,
        queue: UnboundedSender<RequestId>,
        now: Timestamp,
    ) -> io::Result<Self> {
        ensure_dir(dir)?;
        let path = dir.join(JOURNAL);
        let mut entries: HashMap<RequestId, Entry> = HashMap::new();
        let mut order: Vec<RequestId> = Vec::new();
        let mut len = 0;
        if path.exists() {
            let file = File::open(&path)?;
            let file_len = file.metadata()?.len();
            let mut lost = 0;
            let scan = journal::read(BufReader::new(file), file_len, |_, payload| {
                match serde_json::from_slice::<Record>(&payload) {
                    Ok(record) => apply(&mut entries, &mut order, record),
                    Err(_) => lost += 1,
                }
                Ok(())
            })?;
            lost += scan.damaged.len();
            if let Some((at, Stop::Unreadable)) = scan.stopped {
                log.warn(format!(
                    "requests: the journal is damaged from byte {at}: what it held after that \
                     is lost"
                ));
            }
            if lost > 0 {
                // Requests are read-only: one lost runs again if it is sent again.
                log.warn(format!(
                    "requests: {lost} damaged records in the journal were dropped"
                ));
            }
            len = scan.end;
        }
        let file = open_append(&path)?;
        let store = Self {
            dir: dir.to_owned(),
            log,
            outbox,
            queue,
            inner: Mutex::new(Inner {
                file,
                len,
                spoiled: false,
                entries,
                compacted_at: None,
            }),
        };
        {
            let mut inner = store.lock();
            store.replay(&mut inner, &order, now)?;
            store.compact(&mut inner, now)?;
        }
        Ok(store)
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn replay(&self, inner: &mut Inner, order: &[RequestId], now: Timestamp) -> io::Result<()> {
        for id in order {
            let Some(entry) = inner.entries.get(id) else {
                continue;
            };
            if entry.outcome.is_some() {
                if !entry.sent {
                    self.push_outcome(inner, id)?;
                }
                continue;
            }
            if now > entry.call.deadline {
                let deadline = entry.call.deadline;
                let outcome = failed(id, now, expired(deadline));
                self.finish_locked(inner, id, &outcome)?;
            } else {
                let _ = self.queue.send(id.clone());
            }
        }
        Ok(())
    }

    /// A `POST`: looks the id up, and records a new one, as one step. `refusal` is what the
    /// checks found. Blocks on the disk.
    pub(crate) fn accept(
        &self,
        call: RequestCall,
        refusal: Option<ErrorDetail>,
        max_in_flight: u32,
        now: Timestamp,
    ) -> io::Result<Accept> {
        let mut inner = self.lock();
        if let Some(known) = inner.entries.get(&call.request_id) {
            return Ok(Accept::Seen(known.reply()));
        }
        if let Some(refusal) = refusal {
            return Ok(Accept::Refused(refusal));
        }
        let past = is_past(&call);
        let running = inner
            .entries
            .values()
            .filter(|e| e.outcome.is_none() && is_past(&e.call) == past)
            .count();
        let most = if past { 1 } else { max_in_flight as usize };
        if running >= most {
            return Ok(Accept::Busy);
        }
        let id = call.request_id.clone();
        let call = Box::new(call);
        let mut buffer = Vec::new();
        frame(
            &Record::Received {
                call: call.clone(),
                at: now,
            },
            &mut buffer,
        )?;
        self.append(&mut inner, &buffer)?;
        inner.entries.insert(id.clone(), Entry::new(call, now));
        let _ = self.queue.send(id);
        Ok(Accept::Taken)
    }

    /// The request to run, unless it has its outcome.
    pub(crate) fn call(&self, id: &RequestId) -> Option<RequestCall> {
        let inner = self.lock();
        let entry = inner.entries.get(id)?;
        entry.outcome.is_none().then(|| (*entry.call).clone())
    }

    /// The request `id` runs in `task`: ended at once if it was cancelled just before.
    fn started(&self, id: &RequestId, task: AbortHandle) {
        let mut inner = self.lock();
        match inner.entries.get_mut(id) {
            Some(entry) if entry.outcome.is_none() => entry.task = Some(task),
            _ => task.abort(),
        }
    }

    /// Puts what the request `id` brought in the outbox. `false`, with nothing kept, when it
    /// has its outcome: it was cancelled. Blocks on the disk.
    pub(crate) fn push(&self, id: &RequestId, items: Vec<NewItem>) -> Result<bool, PushError> {
        let mut inner = self.lock();
        let Some(entry) = inner.entries.get_mut(id).filter(|e| e.outcome.is_none()) else {
            return Ok(false);
        };
        let events = items.iter().filter(|i| i.kind == Kind::Event).count();
        self.outbox.push(items)?;
        entry.events = entry
            .events
            .saturating_add(u32::try_from(events).unwrap_or(u32::MAX));
        Ok(true)
    }

    /// A `DELETE`: a request without an outcome fails now, and its task ends where it waits.
    /// `false` for an id never received. Blocks on the disk.
    pub(crate) fn cancel(&self, id: &RequestId, now: Timestamp) -> io::Result<bool> {
        let mut inner = self.lock();
        let Some(entry) = inner.entries.get(id) else {
            return Ok(false);
        };
        if entry.outcome.is_some() {
            return Ok(true);
        }
        let error = ErrorDetail::new(ErrorCode::Expired, "it was cancelled");
        let outcome = RequestOutcome {
            events: entry.events,
            ..failed(id, now, error)
        };
        let finished = self.finish_locked(&mut inner, id, &outcome);
        // Once it is in the journal, even if the outcome only goes at the next start.
        if let Some(entry) = inner.entries.get_mut(id).filter(|e| e.outcome.is_some()) {
            self.log.info(format!("requests: {id} was cancelled"));
            if let Some(task) = entry.task.take() {
                task.abort();
            }
        }
        finished.map(|()| true)
    }

    /// The end of a request: its `final` record, the outcome into the outbox, then `sent`.
    /// Blocks on the disk.
    pub(crate) fn finish(
        &self,
        id: &RequestId,
        outcome: &RequestOutcome,
        now: Timestamp,
    ) -> io::Result<()> {
        let mut inner = self.lock();
        if let Some(entry) = inner.entries.get_mut(id) {
            entry.task = None;
        }
        self.finish_locked(&mut inner, id, outcome)?;
        let due = inner
            .compacted_at
            .is_none_or(|at| elapsed(at, now) >= COMPACT_EVERY);
        if due {
            self.compact(&mut inner, now)?;
        }
        Ok(())
    }

    fn finish_locked(
        &self,
        inner: &mut Inner,
        id: &RequestId,
        outcome: &RequestOutcome,
    ) -> io::Result<()> {
        if inner.entries.get(id).is_none_or(|e| e.outcome.is_some()) {
            return Ok(());
        }
        let item =
            serde_json::to_string(&Outcome::Request(outcome.clone())).map_err(io::Error::other)?;
        let mut buffer = Vec::new();
        frame(
            &Record::Final {
                id: id.clone(),
                outcome: item.clone(),
            },
            &mut buffer,
        )?;
        self.append(inner, &buffer)?;
        if let Some(entry) = inner.entries.get_mut(id) {
            entry.outcome = Some(item);
        }
        self.push_outcome(inner, id)
    }

    fn push_outcome(&self, inner: &mut Inner, id: &RequestId) -> io::Result<()> {
        let Some(item) = inner.entries.get(id).and_then(|e| e.outcome.clone()) else {
            return Ok(());
        };
        self.outbox
            .push(vec![NewItem {
                kind: Kind::Outcome,
                scan: None,
                body: item.into_bytes(),
            }])
            .map_err(|e| io::Error::other(format!("the outcome of {id} can't be queued: {e}")))?;
        let mut buffer = Vec::new();
        frame(&Record::Sent { id: id.clone() }, &mut buffer)?;
        if let Err(e) = self.append(inner, &buffer) {
            self.log.warn(format!(
                "requests: {id}'s outcome is queued, but that can't be noted: {e}"
            ));
        }
        if let Some(entry) = inner.entries.get_mut(id) {
            entry.sent = true;
        }
        Ok(())
    }

    /// Appends `bytes`, unsynced. A failed append is cut off; if the cut fails too, the journal
    /// is rewritten whole from memory before the next one.
    fn append(&self, inner: &mut Inner, bytes: &[u8]) -> io::Result<()> {
        if inner.spoiled {
            self.rewrite(inner)?;
        }
        if let Err(e) = inner.file.write_all(bytes) {
            if inner.file.set_len(inner.len).is_err() {
                inner.spoiled = true;
            }
            return Err(e);
        }
        inner.len += bytes.len() as u64;
        Ok(())
    }

    /// Drops the requests settled more than [`KEEP`] ago, and writes the rest to a new journal.
    fn compact(&self, inner: &mut Inner, now: Timestamp) -> io::Result<()> {
        let before = inner.entries.len();
        inner
            .entries
            .retain(|_, e| !(e.settled() && elapsed(e.at, now) >= KEEP));
        if inner.entries.len() != before || inner.spoiled || inner.compacted_at.is_none() {
            self.rewrite(inner)?;
        }
        inner.compacted_at = Some(now);
        Ok(())
    }

    fn rewrite(&self, inner: &mut Inner) -> io::Result<()> {
        let mut entries: Vec<(&RequestId, &Entry)> = inner.entries.iter().collect();
        entries.sort_by_key(|(_, e)| e.at);
        let mut buffer = Vec::new();
        for (id, entry) in entries {
            frame(
                &Record::Received {
                    call: entry.call.clone(),
                    at: entry.at,
                },
                &mut buffer,
            )?;
            if let Some(outcome) = &entry.outcome {
                frame(
                    &Record::Final {
                        id: id.clone(),
                        outcome: outcome.clone(),
                    },
                    &mut buffer,
                )?;
                if entry.sent {
                    frame(&Record::Sent { id: id.clone() }, &mut buffer)?;
                }
            }
        }
        let path = self.dir.join(JOURNAL);
        write_durably(&path, &buffer)?;
        inner.file = open_append(&path)?;
        inner.len = buffer.len() as u64;
        inner.spoiled = false;
        Ok(())
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.lock().entries.len()
    }
}

fn apply(entries: &mut HashMap<RequestId, Entry>, order: &mut Vec<RequestId>, record: Record) {
    match record {
        Record::Received { call, at } => {
            if let std::collections::hash_map::Entry::Vacant(vacant) =
                entries.entry(call.request_id.clone())
            {
                order.push(call.request_id.clone());
                vacant.insert(Entry::new(call, at));
            }
        }
        Record::Final { id, outcome } => {
            if let Some(entry) = entries.get_mut(&id)
                && entry.outcome.is_none()
            {
                entry.outcome = Some(outcome);
            }
        }
        Record::Sent { id } => {
            if let Some(entry) = entries.get_mut(&id) {
                entry.sent = true;
            }
        }
    }
}

fn frame(record: &Record, out: &mut Vec<u8>) -> io::Result<()> {
    let payload = serde_json::to_vec(record).map_err(io::Error::other)?;
    journal::frame(&payload, out)
}

/// A `history` request, which has a place of its own.
fn is_past(call: &RequestCall) -> bool {
    call.kind == StandardRequestKind::History
}

pub(crate) fn expired(deadline: Timestamp) -> ErrorDetail {
    ErrorDetail::new(
        ErrorCode::Expired,
        format!("its deadline, {deadline}, passed before it was answered"),
    )
}

pub(crate) fn failed(id: &RequestId, at: Timestamp, error: ErrorDetail) -> RequestOutcome {
    RequestOutcome {
        request_id: id.clone(),
        status: RequestStatus::Failed,
        at,
        events: 0,
        result: None,
        error: Some(error),
    }
}

/// The `422` a request gets, if any (SPEC §9.6): an undeclared kind, params its kind's schema
/// or the bridge's hook refuses, a scope the bridge doesn't scan, a window that isn't a past one
/// it takes, or a deadline passed. `Err` when the bridge's hook panicked.
pub(crate) fn check(
    shared: &Shared,
    hooks: &dyn Hooks,
    call: &RequestCall,
    now: Timestamp,
) -> Result<Option<ErrorDetail>, Panicked> {
    Ok(refusal(shared, hooks, call, now)?.err())
}

fn refusal(
    shared: &Shared,
    hooks: &dyn Hooks,
    call: &RequestCall,
    now: Timestamp,
) -> Result<Result<(), ErrorDetail>, Panicked> {
    let refused = |detail| Ok(Err(detail));
    if !shared.declares_request(&call.kind) {
        return refused(ErrorDetail::new(
            ErrorCode::UnknownKind,
            format!("this bridge doesn't answer {}", call.kind.as_str()),
        ));
    }
    match call.standard_params() {
        Some(Err(e)) => {
            // Its field is the path from the request: `params.ref`.
            let mut detail = e.to_detail();
            detail.code = ErrorCode::InvalidParams;
            detail.field.get_or_insert_with(|| "params".to_owned());
            return refused(detail);
        }
        Some(Ok(StandardParams::Scan(params))) => {
            let scopes = shared.scopes();
            for (i, wanted) in params.scopes.iter().enumerate() {
                if let Err(message) = scans::scanned(&scopes, wanted) {
                    return refused(
                        ErrorDetail::new(ErrorCode::InvalidParams, message)
                            .with_field(format!("params.scopes[{i}]")),
                    );
                }
            }
        }
        Some(Ok(StandardParams::History(params))) => {
            if let Err(detail) = history::check(shared, &params, now) {
                return refused(detail);
            }
        }
        _ => {}
    }
    let own = matches!(
        call.kind.standard(),
        Some(
            StandardRequestKind::Scan
                | StandardRequestKind::History
                | StandardRequestKind::TestPing
        )
    );
    if !own {
        let problems: Vec<Problem> = caught(|| hooks.check_params(call))?
            .into_iter()
            .map(|p| Problem::new(format!("params.{}", p.path), p.message))
            .collect();
        if !problems.is_empty() {
            return refused(
                ErrorDetail::new(
                    ErrorCode::InvalidParams,
                    format!(
                        "{} problem{} in the params",
                        problems.len(),
                        if problems.len() == 1 { "" } else { "s" }
                    ),
                )
                .with_problems(problems),
            );
        }
    }
    if now > call.deadline {
        return refused(ErrorDetail::new(
            ErrorCode::Expired,
            format!("its deadline, {}, has passed", call.deadline),
        ));
    }
    Ok(Ok(()))
}

/// The requests that share some places: those waiting for one, and those running.
struct Lane {
    places: usize,
    waiting: VecDeque<RequestId>,
    running: JoinSet<()>,
}

impl Lane {
    fn new(places: usize) -> Self {
        Self {
            places,
            waiting: VecDeque::new(),
            running: JoinSet::new(),
        }
    }

    fn fill<B: Bridge>(&mut self, shared: &Arc<Shared>, bridge: &Arc<B>) {
        while self.running.len() < self.places
            && let Some(id) = self.waiting.pop_front()
        {
            let task = self
                .running
                .spawn(run(shared.clone(), bridge.clone(), id.clone()));
            shared.requests.started(&id, task);
        }
    }
}

/// Runs each request taken, up to `max_in_flight` at once and one `history` beside them, until
/// the bridge stops: from then on it starts none (they wait in the journal for the next start),
/// and those running finish, but for `history`: it runs again at the next start.
pub(crate) async fn runner<B: Bridge>(
    shared: Arc<Shared>,
    bridge: Arc<B>,
    mut queue: UnboundedReceiver<RequestId>,
) {
    let mut stopping = shared.stopping.subscribe();
    let mut lane = Lane::new(shared.described.max_in_flight as usize);
    let mut past = Lane::new(1);
    loop {
        tokio::select! {
            biased;
            _ = stopping.wait_for(|stopping| *stopping) => break,
            Some(_) = lane.running.join_next(), if !lane.running.is_empty() => {}
            Some(_) = past.running.join_next(), if !past.running.is_empty() => {}
            id = queue.recv() => match id {
                Some(id) => match shared.requests.call(&id) {
                    Some(call) if is_past(&call) => past.waiting.push_back(id),
                    Some(_) => lane.waiting.push_back(id),
                    // Cancelled before it began.
                    None => {}
                },
                None => break,
            },
        }
        lane.fill(&shared, &bridge);
        past.fill(&shared, &bridge);
    }
    drop(past);
    while lane.running.join_next().await.is_some() {}
}

async fn run<B: Bridge>(shared: Arc<Shared>, bridge: Arc<B>, id: RequestId) {
    let Some(call) = shared.requests.call(&id) else {
        return;
    };
    let answered = match call.kind.standard() {
        Some(StandardRequestKind::TestPing) => Answered::serialized(&PingResult { pong: true }),
        Some(StandardRequestKind::Scan) => {
            let scanned = scans::requested(&shared, &bridge, &call).await;
            let outcome = if scanned.cut {
                RequestOutcome {
                    events: scanned.pushed,
                    ..failed(&id, shared.clock.now(), expired(call.deadline))
                }
            } else {
                completed(&shared, &id, scanned.pushed, None)
            };
            return finish(&shared, &id, outcome).await;
        }
        Some(StandardRequestKind::History) => {
            let outcome = history::answer(&shared, bridge.as_ref(), &call).await;
            return finish(&shared, &id, outcome).await;
        }
        _ => {
            // The daemon stops waiting at the deadline (SPEC §13.2), and a request is read-only
            // (§13.1): one still running then is cut off, and its place freed.
            let left = elapsed(shared.clock.now(), call.deadline);
            let ctx = Ctx::new(shared.clone());
            tokio::select! {
                biased;
                answered = guarded(bridge.request(&call, &ctx)) => match answered {
                    Ok(answered) => answered,
                    Err(Panicked) => {
                        shared
                            .log
                            .error(format!("requests: {id} panicked in request; it failed"));
                        Answered::failed(ErrorCode::Internal, REQUEST_PANICKED)
                    }
                },
                () = shared.clock.sleep(left) => {
                    shared.log.warn(format!(
                        "requests: {id} ran past its deadline and was cut off; it failed"
                    ));
                    let outcome = failed(&id, shared.clock.now(), expired(call.deadline));
                    return finish(&shared, &id, outcome).await;
                }
            }
        }
    };
    let outcome = answer(&shared, &call, answered).await;
    finish(&shared, &id, outcome).await;
}

/// Turns what the bridge answered into the outcome, pushing its events first.
async fn answer(shared: &Shared, call: &RequestCall, answered: Answered) -> RequestOutcome {
    let id = &call.request_id;
    let now = || shared.clock.now();
    let kind = call.kind.standard();
    let wrong = |what: &str| {
        shared.log.error(format!(
            "requests: {id} ({}) was answered with {what}, which its kind doesn't take",
            call.kind.as_str()
        ));
        failed(
            id,
            shared.clock.now(),
            ErrorDetail::new(
                ErrorCode::Internal,
                format!("the bridge answered {} with {what}", call.kind.as_str()),
            ),
        )
    };
    match answered {
        Answered::Failed(error) => failed(id, now(), error),
        Answered::Events(_)
            if matches!(
                kind,
                Some(StandardRequestKind::Object | StandardRequestKind::ChangeDiff)
            ) =>
        {
            wrong("events")
        }
        Answered::Events(mut events) => {
            for event in &mut events {
                event.request_id = Some(id.clone());
            }
            let count = u32::try_from(events.len()).unwrap_or(u32::MAX);
            if events.is_empty() {
                return completed(shared, id, 0, None);
            }
            let pushed = match Shared::event_items(&events, None) {
                Ok(items) => shared.push_answer(id, items).await,
                Err(e) => Err(e),
            };
            match pushed {
                // One cancelled meanwhile has its outcome, and keeps it.
                Ok(_) => completed(shared, id, count, None),
                Err(PushError::Full) => failed(
                    id,
                    now(),
                    ErrorDetail::new(
                        ErrorCode::Unavailable,
                        "the bridge's outbox is full: ask again later",
                    ),
                ),
                Err(e) => {
                    shared
                        .log
                        .error(format!("requests: {id}'s events can't be queued: {e}"));
                    failed(
                        id,
                        now(),
                        ErrorDetail::new(ErrorCode::Internal, "the events can't be queued"),
                    )
                }
            }
        }
        Answered::Result(_)
            if matches!(
                kind,
                Some(StandardRequestKind::Thread | StandardRequestKind::Search)
            ) =>
        {
            wrong("a result")
        }
        Answered::Result(value) => {
            let shaped = match kind {
                Some(StandardRequestKind::Object) => {
                    from_value::<ObjectResult>(value.clone()).err()
                }
                Some(StandardRequestKind::ChangeDiff) => {
                    from_value::<ChangeDiffResult>(value.clone()).err()
                }
                _ => None,
            };
            if let Some(e) = shaped {
                // Only the path: the value is the source's text.
                let at = e.field.unwrap_or_else(|| "result".to_owned());
                return wrong(&format!("a result that doesn't fit its shape at {at}"));
            }
            match RequestResult::try_from(value) {
                Ok(result) => completed(shared, id, 0, Some(result)),
                Err(_) => wrong("a result over 4 MiB"),
            }
        }
    }
}

pub(crate) fn completed(
    shared: &Shared,
    id: &RequestId,
    events: u32,
    result: Option<RequestResult>,
) -> RequestOutcome {
    RequestOutcome {
        request_id: id.clone(),
        status: RequestStatus::Completed,
        at: shared.clock.now(),
        events,
        result,
        error: None,
    }
}

async fn finish(shared: &Arc<Shared>, id: &RequestId, outcome: RequestOutcome) {
    let now = shared.clock.now();
    let finished = {
        let (shared, id) = (shared.clone(), id.clone());
        tokio::task::spawn_blocking(move || {
            let finished = shared.requests.finish(&id, &outcome, now);
            // Here, as the task that waits for this may be ended first.
            shared.wake.notify_one();
            finished
        })
        .await
    };
    match finished {
        Ok(Ok(())) => {}
        Ok(Err(e)) => shared
            .log
            .error(format!("requests: {id}'s outcome can't be kept: {e}")),
        Err(e) => shared
            .log
            .error(format!("requests: {id}'s outcome can't be kept: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sdk::log::Level;

    fn at(text: &str) -> Timestamp {
        Timestamp::parse(text).unwrap()
    }

    fn call(n: u32, deadline: &str) -> RequestCall {
        from_value(serde_json::json!({
            "request_id": format!("req_01JFAX7Z9Y8X7W6V5U4T3S2R{n:02}"),
            "kind": "thread", "params": {"ref": "echo:msg:ops:1"}, "deadline": deadline
        }))
        .unwrap()
    }

    struct Fixture {
        dir: tempfile::TempDir,
        outbox: Arc<Outbox>,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let outbox = Arc::new(
                Outbox::open(&dir.path().join("outbox"), u64::MAX, Log::to(|_, _| {})).unwrap(),
            );
            Self { dir, outbox }
        }

        fn open(&self, now: &str) -> (RequestStore, Vec<RequestId>, Vec<String>) {
            let (queue, mut queued) = tokio::sync::mpsc::unbounded_channel();
            let lines = Arc::new(Mutex::new(Vec::new()));
            let log = {
                let lines = lines.clone();
                Log::to(move |level, text| {
                    if level >= Level::Warn {
                        lines.lock().unwrap().push(text.to_owned());
                    }
                })
            };
            let store = RequestStore::open(
                &self.dir.path().join("requests"),
                log,
                self.outbox.clone(),
                queue,
                at(now),
            )
            .unwrap();
            let mut ids = Vec::new();
            while let Ok(id) = queued.try_recv() {
                ids.push(id);
            }
            let lines = lines.lock().unwrap().clone();
            (store, ids, lines)
        }

        /// Every outcome in the outbox, as pushed.
        fn outcomes(&self) -> Vec<Value> {
            let mut all = Vec::new();
            while let Some(batch) = self.outbox.next_batch().unwrap() {
                let body: Value = serde_json::from_slice(&batch.body).unwrap();
                all.extend(body["outcomes"].as_array().cloned().unwrap_or_default());
                self.outbox.delivered(&batch, &[]).unwrap();
            }
            all
        }
    }

    fn done(id: &RequestId, at: Timestamp) -> RequestOutcome {
        RequestOutcome {
            request_id: id.clone(),
            status: RequestStatus::Completed,
            at,
            events: 0,
            result: None,
            error: None,
        }
    }

    #[test]
    fn a_request_without_an_outcome_runs_again_before_its_deadline_and_fails_after_it() {
        let fixture = Fixture::new();
        let (store, _, _) = fixture.open("2026-12-15T10:00:00Z");
        let now = at("2026-12-15T10:00:00Z");
        for (n, deadline) in [(1, "2026-12-15T10:05:00Z"), (2, "2026-12-15T10:15:00Z")] {
            let taken = store.accept(call(n, deadline), None, 4, now).unwrap();
            assert!(matches!(taken, Accept::Taken));
        }
        drop(store);

        let (store, queued, _) = fixture.open("2026-12-15T10:10:00Z");
        assert_eq!(queued, [call(2, "2026-12-15T10:15:00Z").request_id]);
        let outcomes = fixture.outcomes();
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0]["request_id"], "req_01JFAX7Z9Y8X7W6V5U4T3S2R01");
        assert_eq!(outcomes[0]["status"], "failed");
        assert_eq!(outcomes[0]["error"]["code"], "expired");
        assert!(
            store
                .call(&call(1, "2026-12-15T10:05:00Z").request_id)
                .is_none()
        );
    }

    #[test]
    fn an_outcome_not_yet_in_the_outbox_goes_at_the_next_open() {
        let fixture = Fixture::new();
        let (store, _, _) = fixture.open("2026-12-15T10:00:00Z");
        let now = at("2026-12-15T10:00:00Z");
        let request = call(1, "2026-12-15T10:15:00Z");
        store.accept(request.clone(), None, 4, now).unwrap();
        // The final record, as a crash between it and the outbox would leave it.
        {
            let mut inner = store.lock();
            let item =
                serde_json::to_string(&Outcome::Request(done(&request.request_id, now))).unwrap();
            let mut buffer = Vec::new();
            frame(
                &Record::Final {
                    id: request.request_id.clone(),
                    outcome: item,
                },
                &mut buffer,
            )
            .unwrap();
            store.append(&mut inner, &buffer).unwrap();
        }
        drop(store);
        assert!(fixture.outcomes().is_empty());

        let (store, queued, _) = fixture.open("2026-12-15T10:01:00Z");
        assert!(queued.is_empty(), "it has its outcome: it never runs again");
        let outcomes = fixture.outcomes();
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0]["status"], "completed");
        drop(store);
        let (_store, _, _) = fixture.open("2026-12-15T10:02:00Z");
        assert!(fixture.outcomes().is_empty(), "and only once");
    }

    #[test]
    fn ids_are_kept_24_hours_once_settled_and_never_before() {
        let fixture = Fixture::new();
        let (store, _, _) = fixture.open("2026-12-15T10:00:00Z");
        let now = at("2026-12-15T10:00:00Z");
        let settled = call(1, "2026-12-15T10:15:00Z");
        let running = call(2, "2026-12-16T12:00:00Z");
        store.accept(settled.clone(), None, 4, now).unwrap();
        store.accept(running.clone(), None, 4, now).unwrap();
        store
            .finish(&settled.request_id, &done(&settled.request_id, now), now)
            .unwrap();

        let almost = at("2026-12-16T09:59:59Z");
        let again = store.accept(settled.clone(), None, 4, almost).unwrap();
        assert!(matches!(again, Accept::Seen(RequestReply::Final { .. })));
        // A finish an hour after the last compaction compacts.
        let third = call(3, "2026-12-16T12:00:00Z");
        store.accept(third.clone(), None, 4, almost).unwrap();
        let later = at("2026-12-16T10:00:00Z");
        store
            .finish(&third.request_id, &done(&third.request_id, later), later)
            .unwrap();
        assert_eq!(
            store.len(),
            2,
            "the settled one is gone; the running one stays"
        );
        let again = store.accept(settled.clone(), None, 4, later).unwrap();
        assert!(matches!(again, Accept::Taken), "{again:?}");
        drop(store);

        // The one taken again is past its deadline by now: it fails, and doesn't run.
        let (_store, queued, _) = fixture.open("2026-12-16T10:00:01Z");
        assert_eq!(queued, [running.request_id]);
    }

    #[test]
    fn requests_past_max_in_flight_are_busy_and_a_refusal_is_not_kept() {
        let fixture = Fixture::new();
        let (store, _, _) = fixture.open("2026-12-15T10:00:00Z");
        let now = at("2026-12-15T10:00:00Z");
        let refused = store
            .accept(
                call(9, "2026-12-15T10:15:00Z"),
                Some(ErrorDetail::new(ErrorCode::Expired, "late")),
                2,
                now,
            )
            .unwrap();
        assert!(matches!(refused, Accept::Refused(_)));
        for n in 1..=2 {
            let taken = store
                .accept(call(n, "2026-12-15T10:15:00Z"), None, 2, now)
                .unwrap();
            assert!(matches!(taken, Accept::Taken));
        }
        let busy = store
            .accept(call(3, "2026-12-15T10:15:00Z"), None, 2, now)
            .unwrap();
        assert!(matches!(busy, Accept::Busy));
        let seen = store
            .accept(call(1, "2026-12-15T10:15:00Z"), None, 2, now)
            .unwrap();
        assert!(matches!(seen, Accept::Seen(RequestReply::Pending)));
        let first = call(1, "2026-12-15T10:15:00Z").request_id;
        store.finish(&first, &done(&first, now), now).unwrap();
        let taken = store
            .accept(call(3, "2026-12-15T10:15:00Z"), None, 2, now)
            .unwrap();
        assert!(matches!(taken, Accept::Taken));
        let again = store
            .accept(call(9, "2026-12-15T10:15:00Z"), None, 2, now)
            .unwrap();
        assert!(
            matches!(again, Accept::Busy),
            "the refused one was never kept"
        );
    }

    #[test]
    fn a_cancelled_request_counts_what_it_brought_and_brings_nothing_more() {
        let fixture = Fixture::new();
        let (store, _, _) = fixture.open("2026-12-15T10:00:00Z");
        let now = at("2026-12-15T10:00:00Z");
        let request = call(1, "2026-12-15T10:15:00Z");
        let id = &request.request_id;
        let brought = || {
            vec![NewItem {
                kind: Kind::Event,
                scan: None,
                body: b"{}".to_vec(),
            }]
        };
        assert!(!store.cancel(id, now).unwrap(), "never received");
        assert!(!store.push(id, brought()).unwrap());
        store.accept(request.clone(), None, 4, now).unwrap();
        assert!(store.push(id, brought()).unwrap());
        assert!(store.cancel(id, now).unwrap());
        // Its task may only be on its way out: neither its events nor its own end count now.
        assert!(!store.push(id, brought()).unwrap());
        store.finish(id, &done(id, now), now).unwrap();
        assert!(store.cancel(id, now).unwrap(), "again");

        let events = fixture.outbox.next_batch().unwrap().unwrap();
        assert_eq!((events.kind, events.entries.len()), (Kind::Event, 1));
        fixture.outbox.delivered(&events, &[]).unwrap();
        let outcomes = fixture.outcomes();
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0]["status"], "failed");
        assert_eq!(outcomes[0]["events"], 1);
        assert_eq!(outcomes[0]["error"]["code"], "expired");
        drop(store);
        let (_store, queued, _) = fixture.open("2026-12-15T10:01:00Z");
        assert!(queued.is_empty(), "it never runs again");
    }

    #[test]
    fn a_task_whose_request_was_cancelled_as_it_began_is_ended() {
        let fixture = Fixture::new();
        let (store, _, _) = fixture.open("2026-12-15T10:00:00Z");
        let now = at("2026-12-15T10:00:00Z");
        let request = call(1, "2026-12-15T10:15:00Z");
        store.accept(request.clone(), None, 4, now).unwrap();
        store.cancel(&request.request_id, now).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        runtime.block_on(async {
            let task = tokio::spawn(std::future::pending::<()>());
            store.started(&request.request_id, task.abort_handle());
            assert!(task.await.unwrap_err().is_cancelled());
        });
    }

    #[test]
    fn a_damaged_journal_keeps_what_it_can_read() {
        let fixture = Fixture::new();
        let (store, _, _) = fixture.open("2026-12-15T10:00:00Z");
        let now = at("2026-12-15T10:00:00Z");
        store
            .accept(call(1, "2026-12-15T10:15:00Z"), None, 4, now)
            .unwrap();
        drop(store);
        let path = fixture.dir.path().join("requests").join(JOURNAL);
        let mut bytes = std::fs::read(&path).unwrap();
        bytes.extend_from_slice(b"\x05\x00\x00\x00garbage-garbage");
        std::fs::write(&path, &bytes).unwrap();
        let (_store, queued, lines) = fixture.open("2026-12-15T10:01:00Z");
        assert_eq!(queued.len(), 1);
        assert!(!lines.is_empty(), "{lines:?}");
    }
}
