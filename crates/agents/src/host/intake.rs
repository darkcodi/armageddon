//! The intake: stored events to triage, then to the playbooks' runs.
//!
//! It reads what the store holds after its cursor, never a queue of its own: the daemon only
//! says how far the stored events go ([`Intake::stored`]). So a restart triages every event
//! stored and not yet triaged, once, and the very first start begins at the newest event
//! ([`IntakeStore::begin_intake`]).
//!
//! - **Reading.** In batches of at most the collector's room, so a burst fills only at a
//!   batch's last event. At each record, then, every event in (cursor, through] is in the
//!   burst or settled by the rules, and none still waits. Nothing more is read while a burst
//!   is triaged or the collector is full: that is the backpressure.
//! - **What the rules skip** (history, a tombstone, your own) never waits for a burst. A
//!   batch they skip whole, with nothing waiting, is recorded at once, so it is never read
//!   again.
//! - **A burst**: triaged, its asks given to their thread's drafter, then recorded with the
//!   cursor moved to the last seq read. Drafters come before the record: a crash between
//!   the two triages the burst again at the restart, and the drafter it started is found
//!   ([`HostStore::drafter_of`]) and given nothing it was given ([`SessionRecord::given_through`]).
//! - **One drafter per thread.** A thread's asks go to its current drafter as a message
//!   ([`Host::more`]), never to a second session; a second the store refuses
//!   ([`HostError::DrafterBusy`]) gets them the same way.
//!
//! What runs is decided by code ([`reply::starts`]); the model's verdict only labels.
//!
//! [`SessionRecord::given_through`]: super::store::SessionRecord::given_through

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use armageddon_proto::ids::{BridgeId, EventId};
use armageddon_proto::local_api::ids::WorkstreamId;
use armageddon_proto::local_api::triage::{TriageOutcome, WorkstreamDecision};
use tokio::sync::watch;
use tokio::time::Instant;

use super::store::{
    Ends, HostSessionId, HostStore, IntakeStore, RecordedDecision, SessionSetup, StoreError,
    StoredEvent, ThreadKey, TriageWrite, Turn, TurnKind,
};
use super::{Host, HostError};
use crate::governor::Wall;
use crate::playbook::reply::{self, Asking, ReplyGroup, ReplyRun};
use crate::prompt::{Nonce, PromptError};
use crate::runtime::Inference;
use crate::triage::collector::MAX_EVENTS;
use crate::triage::{
    Collector, CollectorTiming, EventKey, Failure, Fallback, Floor, RecordEvent, Rule, Ruled, Skip,
    TriageConfig, TriageEvent, Triaged, Verdict, Why, rule, triage_with_settings,
};

/// How long the intake waits before reading again after it failed, doubling each time it
/// fails again before a record lands, to at most [`MAX_RETRY`].
const RETRY: Duration = Duration::from_secs(5);
const MAX_RETRY: Duration = Duration::from_secs(300);

/// What a playbook's drafter runs with.
#[derive(Debug, Clone, PartialEq)]
pub struct DrafterConfig {
    /// The folder drafters run in, which the daemon made.
    pub cwd: PathBuf,
    pub model: Option<String>,
    /// Each run's most, in US dollars; `None` when the person set no budget.
    pub budget_usd: Option<f64>,
}

/// What the intake is made of.
pub struct IntakeParts {
    pub store: Arc<dyn IntakeStore>,
    pub inference: Arc<dyn Inference>,
    pub triage: TriageConfig,
    pub drafter: DrafterConfig,
    pub wall: Arc<dyn Wall>,
}

/// The intake's task, which ends when this is dropped.
pub struct Intake {
    newest: watch::Sender<i64>,
    task: tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl Intake {
    /// Starts the intake's task on `host` with default collector timing.
    pub fn start(host: Host, parts: IntakeParts) -> Self {
        Self::start_with_timing(host, parts, None)
    }

    /// Starts the intake's task on `host`, optionally following live collector timing updates.
    pub fn start_with_timing(
        host: Host,
        parts: IntakeParts,
        timing: Option<watch::Receiver<CollectorTiming>>,
    ) -> Self {
        let (newest, rx) = watch::channel(0);
        let task = tokio::spawn(async move {
            let mut task = Task {
                host,
                parts,
                newest: rx,
                timing,
                failing: None,
            };
            task.main().await;
        });
        Self {
            newest,
            task: tokio::sync::Mutex::new(Some(task)),
        }
    }

    /// End even a triage call or retry sleep already in progress.
    pub async fn close(&self) {
        let task = self.task.lock().await.take();
        if let Some(task) = task {
            task.abort();
            let _ = task.await;
        }
    }

    /// The store holds events up to `seq`: the intake reads on to there.
    pub fn stored(&self, seq: i64) {
        self.newest.send_if_modified(|n| {
            let newer = seq > *n;
            if newer {
                *n = seq;
            }
            newer
        });
    }
}

/// Why the intake stopped reading for now.
#[derive(Debug)]
enum Stop {
    /// Its `Intake` was dropped.
    Ended,
    /// What failed, for the log.
    Failed(String),
    /// A new drafter was refused: the thread has this one.
    Busy(HostSessionId),
}

impl From<StoreError> for Stop {
    fn from(e: StoreError) -> Self {
        Stop::Failed(e.to_string())
    }
}

impl From<HostError> for Stop {
    fn from(e: HostError) -> Self {
        Stop::Failed(e.to_string())
    }
}

/// Whether a drafter took the asks.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Given {
    Given(Option<HostSessionId>),
    /// It has failed or been stopped.
    Ended,
}

fn fresh() -> Result<Nonce, Stop> {
    Nonce::fresh().map_err(|e| Stop::Failed(format!("no nonce: {e}")))
}

/// A skipped event alongside its store revision and matched workstream.
struct SkippedEvent {
    record: RecordEvent,
    revision: u32,
    workstream: Option<WorkstreamId>,
}

/// The events read since the cursor: what the next record holds.
#[derive(Default)]
struct Read {
    /// The last seq read.
    through: i64,
    /// All change marks, including skips and edits, bound the batch.
    marks: usize,
    /// Every seq read into the collector, an event edited before its burst included.
    seqs: Vec<i64>,
    /// Each waiting event's latest seq and what the store said of it.
    stored: HashMap<EventKey, (i64, StoredEvent)>,
    /// Revision and workstream for every event read in the current batch, including skips.
    meta: HashMap<EventKey, (u32, Option<WorkstreamId>)>,
    /// What the rules skipped, for the record and audit log.
    skipped: Vec<SkippedEvent>,
}

struct Task {
    host: Host,
    parts: IntakeParts,
    newest: watch::Receiver<i64>,
    timing: Option<watch::Receiver<CollectorTiming>>,
    /// How long it last waited, while it fails and no record has landed since.
    failing: Option<Duration>,
}

impl Task {
    async fn main(&mut self) {
        loop {
            let why = match self.read_on().await {
                Stop::Ended => return,
                Stop::Failed(why) => why,
                Stop::Busy(current) => format!("its drafter {current} was busy"),
            };
            // Begin again from the stored cursor, as a restart would, waiting longer each
            // time until a record lands: a store that keeps refusing costs a triage call at
            // most every few minutes.
            let wait = self.failing.map_or(RETRY, |w| (w * 2).min(MAX_RETRY));
            if self.failing.is_none() {
                tracing::warn!(
                    "the intake can't go on: {why}; trying again in {} s",
                    wait.as_secs()
                );
            }
            self.failing = Some(wait);
            tokio::time::sleep(wait).await;
        }
    }

    async fn read_on(&mut self) -> Stop {
        match self.read().await {
            Ok(never) => match never {},
            Err(stop) => stop,
        }
    }

    async fn read(&mut self) -> Result<std::convert::Infallible, Stop> {
        let store = Arc::clone(&self.parts.store);
        let mut cursor = store.begin_intake().await?;
        let mut read = Read {
            through: cursor,
            ..Read::default()
        };
        let mut timing_open = self.timing.is_some();
        let initial_timing = self
            .timing
            .as_mut()
            .map(|rx| *rx.borrow_and_update())
            .unwrap_or_default();
        let mut collector = Collector::new(initial_timing, MAX_EVENTS);
        // A crash after the push committed can leave events past the cursor with
        // no wakeup. Read through that backlog before relying on new notifications.
        let mut catching_up = true;
        loop {
            while collector.has_capacity()
                && read.marks < MAX_EVENTS
                && (*self.newest.borrow_and_update() > read.through || catching_up)
            {
                let room = (MAX_EVENTS - read.marks).min(collector.remaining_capacity());
                let batch = store.events_after(read.through, room).await?;
                if batch.is_empty() {
                    catching_up = false;
                    break;
                }
                for (seq, stored) in batch {
                    read.through = seq;
                    read.marks += 1;
                    let te = TriageEvent {
                        bridge: Some(stored.bridge.clone()),
                        event: stored.event.clone(),
                        workstream: stored.workstream.as_ref().map(|w| w.title.clone()),
                        answered: stored.answered,
                        history: stored.history,
                    };
                    let key = te.key();
                    let revision = stored.revision;
                    let workstream = stored.workstream.as_ref().map(|w| w.id.clone());
                    read.meta
                        .insert(key.clone(), (revision, workstream.clone()));
                    if let Ruled::Skip(s) = rule(&te) {
                        collector.remove(&te);
                        read.stored.remove(&key);
                        read.skipped.push(SkippedEvent {
                            record: RecordEvent {
                                id: key,
                                ruled: Ruled::Skip(s),
                            },
                            revision,
                            workstream,
                        });
                        continue;
                    }
                    read.seqs.push(seq);
                    read.stored.insert(key, (seq, stored));
                    collector.insert(te, now());
                }
                if should_flush(&collector, &read, now()) {
                    let (next_cursor, ran_model) =
                        self.burst(collector.take(), &mut read, cursor).await?;
                    cursor = next_cursor;
                    if ran_model {
                        collector.record_run(now());
                    }
                }
                if collector.is_empty() && read.through > cursor {
                    // The rules settled the whole batch: recorded now, never read again.
                    // Skipped-only drains never set `last_run`.
                    let marks = std::mem::take(&mut read.seqs);
                    cursor = self
                        .record(marks, &mut read, cursor, None, HashMap::new())
                        .await?;
                }
            }
            if should_flush(&collector, &read, now()) {
                let (next_cursor, ran_model) =
                    self.burst(collector.take(), &mut read, cursor).await?;
                cursor = next_cursor;
                if ran_model {
                    collector.record_run(now());
                }
                continue;
            }
            let can_read = collector.has_capacity() && read.marks < MAX_EVENTS;
            let due = collector.next_deadline().map(Instant::from_std);
            tokio::select! {
                changed = wait_newest(&mut self.newest, can_read) => {
                    if changed.is_err() {
                        return Err(Stop::Ended);
                    }
                }
                timing = timing_changed(self.timing.as_mut()), if timing_open => {
                    match timing {
                        Ok(t) => collector.set_timing(t),
                        Err(_) => {
                            if let Some(rx) = self.timing.as_mut() {
                                collector.set_timing(*rx.borrow_and_update());
                            }
                            timing_open = false;
                        }
                    }
                }
                () = sleep_until(due), if due.is_some() => {
                    if !collector.is_empty()
                        && collector.next_deadline().is_some_and(|d| d <= now())
                    {
                        let (next_cursor, ran_model) =
                            self.burst(collector.take(), &mut read, cursor).await?;
                        cursor = next_cursor;
                        if ran_model {
                            collector.record_run(now());
                        }
                    }
                }
            }
        }
    }

    /// Triages `burst`, gives its asks to their drafters, then records it: the cursor moves
    /// to the last seq read. Returns `(cursor, ran_model)`.
    async fn burst(
        &mut self,
        mut burst: Vec<TriageEvent>,
        read: &mut Read,
        cursor: i64,
    ) -> Result<(i64, bool), Stop> {
        let at = self.parts.wall.now().into();
        let revisions = read.stored.values().map(|(seq, _)| *seq).collect();
        let current = self.parts.store.current(revisions).await?;
        burst.retain_mut(|event| {
            let key = event.key();
            let Some((seq, _)) = read.stored.get(&key) else {
                return false;
            };
            if let Some(facts) = current.iter().find(|f| f.seq == *seq) {
                event.answered = facts.answered;
                event.history = facts.history;
                true
            } else {
                let (revision, workstream) = read
                    .stored
                    .get(&key)
                    .map(|(_, s)| (s.revision, s.workstream.as_ref().map(|w| w.id.clone())))
                    .or_else(|| read.meta.get(&key).cloned())
                    .unwrap_or((1, None));
                read.skipped.push(SkippedEvent {
                    record: RecordEvent {
                        id: key,
                        ruled: Ruled::Skip(Skip::Superseded),
                    },
                    revision,
                    workstream,
                });
                false
            }
        });
        let triaged = triage_with_settings(
            self.parts.inference.as_ref(),
            &self.parts.triage,
            burst,
            at,
            || self.host.0.snapshot(crate::model::Role::Triage),
        )
        .await;
        let ran_model = !triaged.record.calls.is_empty();
        let asking: Vec<Asking> = triaged
            .verdicts
            .iter()
            .filter_map(|(id, verdict)| {
                let (_, s) = read.stored.get(id)?;
                Some(Asking {
                    bridge: s.bridge.clone(),
                    event: s.event.clone(),
                    verdict: verdict.clone(),
                })
            })
            .collect();
        let mut started_runs: HashMap<EventKey, Vec<HostSessionId>> = HashMap::new();
        for mut group in reply::group(asking) {
            // A long model call may span another push. A later revision
            // gets its own turn at its new seq, never the obsolete turn.
            let seq_of = |e: &armageddon_proto::Event| {
                read.stored
                    .get(&EventKey::Stored {
                        bridge: group.bridge.clone(),
                        id: e.id.clone(),
                    })
                    .map(|(s, _)| *s)
            };
            let seqs = group.asking.iter().filter_map(seq_of).collect();
            let current = self.parts.store.current(seqs).await?;
            group.asking.retain(|e| {
                seq_of(e).is_some_and(|n| {
                    current
                        .iter()
                        .any(|f| f.seq == n && !f.answered && !f.history)
                })
            });
            let Some(answer) = group.asking.last().cloned() else {
                continue;
            };
            let keys: Vec<EventKey> = group
                .asking
                .iter()
                .map(|e| EventKey::Stored {
                    bridge: group.bridge.clone(),
                    id: e.id.clone(),
                })
                .collect();
            group.answer = answer;
            if let Some(session) = self.draft(group, read).await? {
                for key in keys {
                    let runs = started_runs.entry(key).or_default();
                    if !runs.contains(&session) {
                        runs.push(session.clone());
                    }
                }
            }
        }
        let seqs = std::mem::take(&mut read.seqs);
        let next_cursor = self
            .record(seqs, read, cursor, Some(triaged), started_runs)
            .await?;
        Ok((next_cursor, ran_model))
    }

    async fn record(
        &mut self,
        events: Vec<i64>,
        read: &mut Read,
        cursor: i64,
        triaged: Option<Triaged>,
        mut started_runs: HashMap<EventKey, Vec<HostSessionId>>,
    ) -> Result<i64, Stop> {
        if read.through <= cursor {
            return Ok(cursor);
        }
        let at = self.parts.wall.now().into();
        let skipped = std::mem::take(&mut read.skipped);
        let mut decisions = Vec::with_capacity(
            skipped.len() + triaged.as_ref().map_or(0, |t| t.record.events.len()),
        );
        for s in &skipped {
            if let (EventKey::Stored { bridge, id }, Ruled::Skip(skip)) =
                (&s.record.id, &s.record.ruled)
            {
                decisions.push(skipped_decision(
                    bridge.clone(),
                    id.clone(),
                    s.revision,
                    workstream_decision(s.workstream.clone()),
                    *skip,
                ));
            }
        }
        let mut record = match triaged {
            Some(triaged) => {
                let mut verdicts: HashMap<EventKey, Verdict> =
                    triaged.verdicts.into_iter().collect();
                for ev in &triaged.record.events {
                    let EventKey::Stored { bridge, id } = &ev.id else {
                        continue;
                    };
                    let (revision, ws) = read
                        .stored
                        .get(&ev.id)
                        .map(|(_, s)| (s.revision, s.workstream.as_ref().map(|w| w.id.clone())))
                        .or_else(|| read.meta.get(&ev.id).cloned())
                        .unwrap_or((1, None));
                    let workstream = workstream_decision(ws);
                    match &ev.ruled {
                        Ruled::Skip(skip) => {
                            decisions.push(skipped_decision(
                                bridge.clone(),
                                id.clone(),
                                revision,
                                workstream,
                                *skip,
                            ));
                        }
                        Ruled::Decided(_) | Ruled::Ask(_) => {
                            if let Some(verdict) = verdicts.remove(&ev.id) {
                                let runs = started_runs.remove(&ev.id).unwrap_or_default();
                                decisions.push(verdict_decision(
                                    bridge.clone(),
                                    id.clone(),
                                    revision,
                                    workstream,
                                    verdict,
                                    runs,
                                ));
                            }
                        }
                    }
                }
                triaged.record
            }
            None => crate::triage::TriageRecord {
                at,
                events: Vec::new(),
                too_large: Vec::new(),
                calls: Vec::new(),
            },
        };
        record
            .events
            .splice(0..0, skipped.into_iter().map(|s| s.record));
        let record = serde_json::to_string(&record).map_err(|e| Stop::Failed(e.to_string()))?;
        self.parts
            .store
            .record_triage(TriageWrite {
                at,
                through: read.through,
                events,
                record,
                decisions,
            })
            .await?;
        if self.failing.take().is_some() {
            tracing::info!("the intake records its triage again");
        }
        read.marks = 0;
        read.stored.clear();
        read.meta.clear();
        Ok(read.through)
    }

    /// A thread's asks: to its drafter, or to a new one. Returns the drafter session id when
    /// one was started or updated for the reply group.
    async fn draft(
        &mut self,
        group: ReplyGroup,
        read: &Read,
    ) -> Result<Option<HostSessionId>, Stop> {
        let seq_of = |e: &armageddon_proto::Event| {
            read.stored
                .get(&EventKey::Stored {
                    bridge: group.bridge.clone(),
                    id: e.id.clone(),
                })
                .map(|(s, _)| *s)
        };
        let Some(through) = group.asking.iter().filter_map(seq_of).max() else {
            return Ok(None);
        };
        let thread = ThreadKey {
            bridge: group.bridge.clone(),
            subject: group.subject.clone(),
        };
        if let Some(current) = self.host_store().drafter_of(thread.clone()).await? {
            match self.try_more(current, group.clone(), read, through).await? {
                Given::Given(session) => return Ok(session),
                // Stopped or failed since the store answered: the asks are for a new one.
                Given::Ended => {}
            }
        }
        match self.start(group.clone(), thread, read, through).await {
            Ok(session) => Ok(session),
            // A drafter became current meanwhile (a person's Retry): the asks go to it. One
            // that ends meanwhile too leaves them in the Inbox, triaged.
            Err(Stop::Busy(current)) => self.more(current, group, read, through).await,
            Err(e) => Err(e),
        }
    }

    /// A new drafter for the thread's asks.
    async fn start(
        &mut self,
        group: ReplyGroup,
        thread: ThreadKey,
        read: &Read,
        through: i64,
    ) -> Result<Option<HostSessionId>, Stop> {
        let workstream = read
            .stored
            .get(&EventKey::Stored {
                bridge: group.bridge.clone(),
                id: group.answer.id.clone(),
            })
            .and_then(|(_, s)| s.workstream.clone());
        let events = self
            .parts
            .store
            .thread(group.bridge.clone(), group.subject.clone())
            .await?;
        let me = self.parts.store.me().await?;
        let drafter_guidance = self
            .parts
            .store
            .drafter_guidance(group.bridge.clone())
            .await?;
        let nonce = fresh()?;
        let now = self.parts.wall.now().into();
        let title = workstream.as_ref().map(|w| w.title.as_str());
        let Ok(run) = ReplyRun::new_with_guidance(
            &group,
            &events,
            &me,
            title,
            &drafter_guidance.guidance,
            now,
            nonce,
        ) else {
            // No prompt could be made of it: the ask stays in the Inbox, triaged.
            return Ok(None);
        };
        let d = &self.parts.drafter;
        let setup = SessionSetup {
            role: run.role,
            cwd: d.cwd.clone(),
            model: d.model.clone(),
            prompt: Some(run.system.clone()),
            budget_usd: d.budget_usd,
            workstream: workstream.map(|w| w.id),
            first: Turn {
                text: run.message.clone(),
                kind: TurnKind::First,
            },
            ends: Ends::Done,
            proposes: run.proposes.clone(),
            thread: Some(thread),
            nonce: Some(nonce),
        };
        match self
            .host
            .start_given_with_guides(setup, Some(through), drafter_guidance.guide_ids)
            .await
        {
            Ok(id) => Ok(Some(id)),
            Err(HostError::DrafterBusy { current }) => Err(Stop::Busy(current)),
            Err(e) => Err(e.into()),
        }
    }

    /// Sends the thread's new asks to its drafter `current`, returning `Some(current)` if
    /// updated or already given.
    async fn more(
        &mut self,
        current: HostSessionId,
        group: ReplyGroup,
        read: &Read,
        through: i64,
    ) -> Result<Option<HostSessionId>, Stop> {
        match self.try_more(current, group, read, through).await? {
            Given::Given(session) => Ok(session),
            Given::Ended => Ok(None),
        }
    }

    /// The thread's new asks for its drafter `current`: only what it wasn't given.
    async fn try_more(
        &mut self,
        current: HostSessionId,
        mut group: ReplyGroup,
        read: &Read,
        through: i64,
    ) -> Result<Given, Stop> {
        let Some(rec) = self.host_store().session(current.clone()).await? else {
            return Err(Stop::Failed(format!("its drafter {current} isn't stored")));
        };
        let given = rec.given_through.unwrap_or(i64::MIN);
        group.asking.retain(|e| {
            read.stored
                .get(&EventKey::Stored {
                    bridge: group.bridge.clone(),
                    id: e.id.clone(),
                })
                .is_some_and(|(s, _)| *s > given)
        });
        let Some(answer) = group.asking.last().cloned() else {
            // Given already: a re-triage after a restart gives nothing again.
            return Ok(Given::Given(Some(current)));
        };
        group.answer = answer;
        let events = self
            .parts
            .store
            .thread(group.bridge.clone(), group.subject.clone())
            .await?;
        let me = self.parts.store.me().await?;
        let nonce = match rec.setup.nonce {
            Some(n) => n,
            None => fresh()?,
        };
        let title = read
            .stored
            .get(&EventKey::Stored {
                bridge: group.bridge.clone(),
                id: group.answer.id.clone(),
            })
            .and_then(|(_, s)| s.workstream.as_ref().map(|w| w.title.clone()));
        let now = self.parts.wall.now().into();
        let text = match ReplyRun::more(&group, &events, &me, title.as_deref(), now, nonce) {
            Ok(text) => text,
            Err(PromptError::NonceInData) => {
                let Ok(text) = ReplyRun::more_with_fresh_nonce(
                    &group,
                    &events,
                    &me,
                    title.as_deref(),
                    now,
                    fresh()?,
                ) else {
                    return Ok(Given::Given(None));
                };
                text
            }
            Err(_) => return Ok(Given::Given(None)),
        };
        match self.host.more(&current, Turn::more(text), through).await {
            Ok(()) => Ok(Given::Given(Some(current))),
            Err(HostError::Ended) => Ok(Given::Ended),
            // It waits for your answer and holds all it can: not taken, its `given_through`
            // unmoved, so the thread's next events bring these again.
            Err(HostError::Full) => {
                tracing::warn!(session = %current, "a drafter waiting for you holds all it can: new events wait for the thread's next");
                Ok(Given::Given(None))
            }
            Err(e) => Err(e.into()),
        }
    }

    fn host_store(&self) -> Arc<dyn HostStore> {
        Arc::clone(&self.host.0.parts.store)
    }
}

fn workstream_decision(ws: Option<WorkstreamId>) -> WorkstreamDecision {
    match ws {
        Some(workstream) => WorkstreamDecision::Linked { workstream },
        None => WorkstreamDecision::None,
    }
}

fn skipped_decision(
    bridge: BridgeId,
    event_id: EventId,
    event_revision: u32,
    workstream: WorkstreamDecision,
    skip: Skip,
) -> RecordedDecision {
    let (short, reason) = match skip {
        Skip::History => (
            "historical backfill",
            "Skipped: occurred before scope tracking began.",
        ),
        Skip::Tombstone => (
            "deleted at source",
            "Skipped: event was deleted at the source.",
        ),
        Skip::Mine => ("own message", "Skipped: your own message or action."),
        Skip::Superseded => (
            "superseded by newer revision",
            "Skipped: superseded by a newer revision.",
        ),
    };
    RecordedDecision {
        bridge,
        event_id,
        event_revision,
        outcome: TriageOutcome::Skipped {
            reason: short.to_owned(),
        },
        playbook: None,
        workstream,
        needs_you: false,
        reason: reason.to_owned(),
        runs: Vec::new(),
    }
}

fn verdict_decision(
    bridge: BridgeId,
    event_id: EventId,
    event_revision: u32,
    workstream: WorkstreamDecision,
    verdict: Verdict,
    runs: Vec<HostSessionId>,
) -> RecordedDecision {
    let playbook = verdict.playbook.map(|p| p.as_str().to_owned());
    let (outcome, reason) = match verdict.why {
        Why::Rule { rule } => (TriageOutcome::Decided, rule_reason(rule).to_owned()),
        Why::Model { why_now, raised } => {
            let trimmed = why_now.trim();
            let reason = if !trimmed.is_empty() {
                trimmed.to_owned()
            } else {
                match raised {
                    Some(Floor::DirectMessage) => "Kept visible: direct message.".to_owned(),
                    Some(Floor::Mention) => "Kept visible: mentioned you.".to_owned(),
                    Some(Floor::Assigned) => "Kept visible: assigned to you.".to_owned(),
                    None => "Triaged by model.".to_owned(),
                }
            };
            (TriageOutcome::Decided, reason)
        }
        Why::Fallback { fallback } => {
            let (short, reason) = fallback_reason(fallback);
            (
                TriageOutcome::Fallback {
                    reason: short.to_owned(),
                },
                reason.to_owned(),
            )
        }
    };
    RecordedDecision {
        bridge,
        event_id,
        event_revision,
        outcome,
        playbook,
        workstream,
        needs_you: verdict.needs_you,
        reason,
        runs,
    }
}

fn rule_reason(rule: Rule) -> &'static str {
    match rule {
        Rule::Answered => "Answered by your reply in the thread.",
        Rule::ReviewRequested => "Review requested directly.",
        Rule::Alert => "Serious alert triggered investigation.",
        Rule::AlertResolved => "Alert resolved.",
    }
}

fn fallback_reason(fallback: Fallback) -> (&'static str, &'static str) {
    match fallback {
        Fallback::TooLarge => (
            "event too large",
            "Fallback: event exceeded the triage call size limit.",
        ),
        Fallback::Missing => (
            "missing verdict",
            "Fallback: model response omitted a verdict for this event.",
        ),
        Fallback::Duplicated => (
            "duplicate verdict",
            "Fallback: model response returned duplicate verdicts for this event.",
        ),
        Fallback::CallFailed { failure } => match failure {
            Failure::Prompt => (
                "prompt build failed",
                "Fallback: could not build a triage prompt.",
            ),
            Failure::Request => ("invalid request", "Fallback: triage request was rejected."),
            Failure::Spawn => (
                "runtime failed to start",
                "Fallback: triage runtime failed to start.",
            ),
            Failure::Exit => (
                "runtime exited unexpectedly",
                "Fallback: triage runtime exited without a result.",
            ),
            Failure::Failed => ("model call failed", "Fallback: triage model call failed."),
            Failure::NoOutput => (
                "empty model output",
                "Fallback: triage model returned no output.",
            ),
            Failure::Output => (
                "unreadable model output",
                "Fallback: triage model output could not be parsed.",
            ),
            Failure::Timeout => ("model timeout", "Fallback: triage model call timed out."),
            Failure::Refused => (
                "blocked by governor",
                "Fallback: triage call was refused by budget or role limits.",
            ),
        },
    }
}

fn should_flush(collector: &Collector, read: &Read, at: std::time::Instant) -> bool {
    if collector.is_empty() {
        return false;
    }
    let full = !collector.has_capacity() || read.marks >= MAX_EVENTS;
    (full && collector.cooldown_elapsed(at)) || collector.next_deadline().is_some_and(|d| d <= at)
}

fn now() -> std::time::Instant {
    Instant::now().into_std()
}

async fn wait_newest(newest: &mut watch::Receiver<i64>, can_read: bool) -> Result<(), ()> {
    if can_read {
        newest.changed().await.map_err(|_| ())
    } else {
        while newest.changed().await.is_ok() {}
        Err(())
    }
}

async fn timing_changed(
    rx: Option<&mut watch::Receiver<CollectorTiming>>,
) -> Result<CollectorTiming, watch::error::RecvError> {
    match rx {
        Some(rx) => {
            rx.changed().await?;
            Ok(*rx.borrow_and_update())
        }
        None => std::future::pending().await,
    }
}

async fn sleep_until(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}
