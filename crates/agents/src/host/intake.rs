//! The intake: stored events to Stage-1 triage, then to Stage-2 generic playbook runs.
//!
//! It reads what the store holds after its cursor, never a queue of its own: the daemon only
//! says how far the stored events go ([`Intake::stored`]). So a restart triages every event
//! stored and not yet triaged, once, and the very first start begins at the newest event
//! ([`IntakeStore::begin_intake`]).
//!
//! - **Reading.** In batches of at most the collector's room, so a burst fills only at a
//!   batch's last event. At each record, then, every event in (cursor, through] is in the
//!   burst or settled by the skip rules, and none still waits. Nothing more is read while a
//!   burst is triaged or the collector is full: that is the backpressure.
//! - **Mechanical skips** (history, tombstones, and Armageddon-sent echoes) never wait for a
//!   burst. A batch they skip whole, with nothing waiting, is recorded at once, so it is never
//!   read again.
//! - **Stage-1 triage**: triages the burst with enabled plain-English playbooks and per-event
//!   open-work context, applies each event's cheap workstream operation, and checks per-playbook
//!   and global daily budgets.
//! - **Stage-2 playbook runs**: for each selected playbook with non-empty `do_instructions` that
//!   passes budget checks, starts a generic playbook run via [`Host`] with `Proposes::Any` and
//!   records its session id on the audit decisions.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use armageddon_proto::ids::{BridgeId, EventId};
use armageddon_proto::local_api::ids::{PlaybookId, WorkstreamId};
use armageddon_proto::local_api::playbooks::Playbook;
use armageddon_proto::local_api::triage::{TriageOutcome, WorkstreamDecision};
use armageddon_proto::time::Timestamp;
use tokio::sync::watch;
use tokio::time::Instant;

use super::store::{
    BudgetVerdict, HostSessionId, IntakeStore, RecordedDecision, StoreError, StoredEvent,
    TriageWrite,
};
use super::{Host, HostError};
use crate::governor::Wall;
use crate::mcp::ToolHost;
use crate::model::Role;
use crate::playbook::generic::{GenericPlaybookInput, GenericPlaybookRun};
use crate::prompt::Nonce;
use crate::runtime::Inference;
use crate::triage::collector::MAX_EVENTS;
use crate::triage::{
    Collector, CollectorTiming, EventKey, Failure, Fallback, Floor, OpenWork, RecordEvent, Rule,
    Ruled, Skip, TriageConfig, TriageEvent, TriagePlaybook, Triaged, Verdict, Why, WorkstreamOp,
    rule, triage_with_playbooks_and_settings,
};

/// How long the intake waits before reading again after it failed, doubling each time it
/// fails again before a record lands, to at most [`MAX_RETRY`].
const RETRY: Duration = Duration::from_secs(5);
const MAX_RETRY: Duration = Duration::from_secs(300);

/// What a playbook's runs default to when the playbook does not override them.
#[derive(Debug, Clone, PartialEq)]
pub struct DrafterConfig {
    /// The folder playbook runs execute in, which the daemon made.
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
    /// What the skip rules skipped, for the record and audit log.
    skipped: Vec<SkippedEvent>,
}

#[derive(Default)]
struct BurstOutcomes {
    started_runs: HashMap<EventKey, Vec<HostSessionId>>,
    workstream_decisions: HashMap<EventKey, WorkstreamDecision>,
    decision_overrides: HashMap<EventKey, (bool, String)>,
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
                        sent_by_armageddon: stored.sent_by_armageddon,
                        open_work: OpenWork::default(),
                    };
                    let key = te.key();
                    let revision = stored.revision;
                    let workstream = stored.workstream.as_ref().map(|w| w.id.clone());
                    read.meta
                        .insert(key.clone(), (revision, workstream.clone()));
                    if let Ruled::Skip(s) = rule(&te) {
                        if s == Skip::ArmageddonSent {
                            // Best-effort: let the daemon update/close its workstream without
                            // starting a new run.
                            let _ = store
                                .on_armageddon_sent(
                                    stored.bridge.clone(),
                                    stored.event.id.clone(),
                                    stored.event.subject.clone(),
                                )
                                .await;
                        }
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
                    // The skip rules settled the whole batch: recorded now, never read again.
                    // Skipped-only drains never set `last_run`.
                    let marks = std::mem::take(&mut read.seqs);
                    cursor = self
                        .record(marks, &mut read, cursor, None, BurstOutcomes::default())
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

    /// Stage-1 triages `burst`, applies workstream ops, starts Stage-2 playbook runs where
    /// enabled and within budget, then records the burst. Returns `(cursor, ran_model)`.
    async fn burst(
        &mut self,
        mut burst: Vec<TriageEvent>,
        read: &mut Read,
        cursor: i64,
    ) -> Result<(i64, bool), Stop> {
        let at: Timestamp = self.parts.wall.now().into();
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
                event.sent_by_armageddon = facts.sent_by_armageddon;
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

        let playbooks = self.parts.store.enabled_playbooks().await?;
        let triage_playbooks: Vec<TriagePlaybook> = playbooks
            .iter()
            .map(|p| TriagePlaybook {
                id: p.id.clone(),
                name: p.name.clone(),
                when: p.when.clone(),
            })
            .collect();

        // Populate per-event open-work context (§6) before Stage-1 triage.
        let mut open_work_by_key: HashMap<EventKey, OpenWork> = HashMap::new();
        for ev in &mut burst {
            if let Some(bridge) = &ev.bridge {
                let ow = self
                    .parts
                    .store
                    .open_work(
                        bridge.clone(),
                        ev.event.subject.clone(),
                        ev.event.refs.to_vec(),
                    )
                    .await?;
                open_work_by_key.insert(ev.key(), ow.clone());
                ev.open_work = ow;
            }
        }

        let triaged = triage_with_playbooks_and_settings(
            self.parts.inference.as_ref(),
            &self.parts.triage,
            burst,
            &triage_playbooks,
            at,
            || self.host.0.snapshot(Role::Triage),
        )
        .await;
        let ran_model = !triaged.record.calls.is_empty();

        // Handle any ArmageddonSent skips discovered during the pre-triage `current()` recheck.
        for (key, skip) in &triaged.skipped {
            if *skip == Skip::ArmageddonSent
                && let Some((_, stored)) = read.stored.get(key)
            {
                let _ = self
                    .parts
                    .store
                    .on_armageddon_sent(
                        stored.bridge.clone(),
                        stored.event.id.clone(),
                        stored.event.subject.clone(),
                    )
                    .await;
            }
        }

        let mut outcomes = BurstOutcomes::default();
        // Stage-2 groups keyed by `(playbook_id, subject_key)` so multiple events in one burst
        // matching the same playbook & subject launch one consolidated run.
        struct PendingPlaybookGroup {
            playbook_id: PlaybookId,
            subject_key: String,
            bridge: BridgeId,
            subject: armageddon_proto::ids::Ref,
            workstream_id: Option<WorkstreamId>,
            workstream_title: Option<String>,
            events: Vec<(EventKey, i64, armageddon_proto::Event)>,
            open_work: OpenWork,
        }
        let mut groups: BTreeMap<(String, String), PendingPlaybookGroup> = BTreeMap::new();

        for (key, verdict) in &triaged.verdicts {
            let Some((seq, stored)) = read.stored.get(key) else {
                continue;
            };

            // 1. Apply Stage-1 cheap workstream op and capture the resulting WorkstreamDecision.
            let ws_decision = if verdict.workstream_op == WorkstreamOp::None {
                workstream_decision(stored.workstream.as_ref().map(|w| w.id.clone()))
            } else {
                self.parts
                    .store
                    .apply_workstream_op(
                        stored.bridge.clone(),
                        stored.event.id.clone(),
                        stored.event.subject.clone(),
                        stored.event.refs.to_vec(),
                        verdict.workstream_op.clone(),
                    )
                    .await?
            };
            outcomes
                .workstream_decisions
                .insert(key.clone(), ws_decision.clone());

            // 2. If triage selected an enabled playbook with non-empty `do_instructions`,
            //    queue it for Stage-2 execution. Triage-only playbooks (`do_instructions` empty)
            //    and `None` stop here with Stage-1's workstream decision and `needs_you`.
            let Some(playbook_id) = &verdict.playbook else {
                continue;
            };
            let Some(playbook) = playbooks.iter().find(|p| &p.id == playbook_id) else {
                continue;
            };
            if playbook.do_instructions.trim().is_empty() {
                continue;
            }

            let effective_ws = match &ws_decision {
                WorkstreamDecision::Linked { workstream }
                | WorkstreamDecision::Created { workstream } => Some(workstream.clone()),
                WorkstreamDecision::None => stored.workstream.as_ref().map(|w| w.id.clone()),
            };
            let ws_title = match (&verdict.workstream_op, &stored.workstream) {
                (WorkstreamOp::Create { title, .. }, _) => Some(title.clone()),
                (_, Some(w)) => Some(w.title.clone()),
                _ => None,
            };
            let subject_key = match &effective_ws {
                Some(ws) => ws.as_str().to_owned(),
                None => format!("{}:{}", stored.bridge, stored.event.subject),
            };
            let group_key = (playbook.id.as_str().to_owned(), subject_key.clone());
            let entry = groups
                .entry(group_key)
                .or_insert_with(|| PendingPlaybookGroup {
                    playbook_id: playbook.id.clone(),
                    subject_key,
                    bridge: stored.bridge.clone(),
                    subject: stored.event.subject.clone(),
                    workstream_id: effective_ws.clone(),
                    workstream_title: ws_title,
                    events: Vec::new(),
                    open_work: open_work_by_key.get(key).cloned().unwrap_or_default(),
                });
            entry.events.push((key.clone(), *seq, stored.event.clone()));
        }

        // Launch Stage-2 generic playbook runs for each queued group.
        for (_, mut group) in groups {
            let Some(playbook) = playbooks.iter().find(|p| p.id == group.playbook_id) else {
                continue;
            };
            // Recheck `current()` after Stage-1 inference so superseded/history/echoed revisions
            // never launch a stale run.
            let seqs: Vec<i64> = group.events.iter().map(|(_, s, _)| *s).collect();
            let current = self.parts.store.current(seqs).await?;
            group.events.retain(|(_, s, _)| {
                current
                    .iter()
                    .any(|f| f.seq == *s && !f.history && !f.sent_by_armageddon)
            });
            if group.events.is_empty() {
                continue;
            }
            let keys: Vec<EventKey> = group.events.iter().map(|(k, _, _)| k.clone()).collect();
            let through = group
                .events
                .iter()
                .map(|(_, s, _)| *s)
                .max()
                .unwrap_or(cursor);
            let triggers: Vec<armageddon_proto::Event> =
                group.events.into_iter().map(|(_, _, e)| e).collect();
            let now_ts: Timestamp = self.parts.wall.now().into();

            // Check per-playbook budget before starting a Stage-2 run.
            match self
                .parts
                .store
                .check_playbook_budget(playbook.id.clone(), group.subject_key.clone(), now_ts)
                .await?
            {
                BudgetVerdict::Blocked { reason } => {
                    for key in keys {
                        outcomes
                            .decision_overrides
                            .insert(key, (true, reason.clone()));
                    }
                    continue;
                }
                BudgetVerdict::Allowed => {}
            }

            // Check global daily budget / role limits before starting a Stage-2 run.
            if let Some(reason) = self
                .host
                .0
                .parts
                .runtime
                .budget_block(Role::Assistant, playbook.budget.per_run_micros)
            {
                for key in keys {
                    outcomes
                        .decision_overrides
                        .insert(key, (true, reason.clone()));
                }
                continue;
            }

            match self
                .start_playbook(
                    playbook,
                    &group.bridge,
                    &group.subject,
                    &triggers,
                    group.workstream_id,
                    group.workstream_title.as_deref(),
                    &group.open_work,
                    through,
                    now_ts,
                )
                .await
            {
                Ok(Some(session_id)) => {
                    self.parts
                        .store
                        .record_playbook_run(
                            session_id.clone(),
                            playbook.id.clone(),
                            group.subject_key,
                            now_ts,
                        )
                        .await?;
                    for key in keys {
                        let runs = outcomes.started_runs.entry(key).or_default();
                        if !runs.contains(&session_id) {
                            runs.push(session_id.clone());
                        }
                    }
                }
                Ok(None) => {}
                Err(StartPlaybookError::Refused(reason)) => {
                    for key in keys {
                        outcomes
                            .decision_overrides
                            .insert(key, (true, reason.clone()));
                    }
                }
                Err(StartPlaybookError::Stop(stop)) => return Err(stop),
            }
        }

        let seqs = std::mem::take(&mut read.seqs);
        let next_cursor = self
            .record(seqs, read, cursor, Some(triaged), outcomes)
            .await?;
        Ok((next_cursor, ran_model))
    }

    #[allow(clippy::too_many_arguments)]
    async fn start_playbook(
        &mut self,
        playbook: &Playbook,
        bridge: &BridgeId,
        subject: &armageddon_proto::ids::Ref,
        triggers: &[armageddon_proto::Event],
        workstream_id: Option<WorkstreamId>,
        workstream_title: Option<&str>,
        open_work: &OpenWork,
        through: i64,
        now_ts: Timestamp,
    ) -> Result<Option<HostSessionId>, StartPlaybookError> {
        let thread = self
            .parts
            .store
            .thread(bridge.clone(), subject.clone())
            .await
            .map_err(Stop::from)?;
        let me = self.parts.store.me().await.map_err(Stop::from)?;
        let drafter_guidance = self
            .parts
            .store
            .drafter_guidance(bridge.clone())
            .await
            .map_err(Stop::from)?;
        let bridge_tools = self.host.0.tools.dynamic_tools();
        let nonce = fresh()?;
        let Ok(run) = GenericPlaybookRun::new(
            &GenericPlaybookInput {
                playbook,
                bridge,
                triggers,
                thread: &thread,
                me: &me,
                workstream_id: workstream_id.as_ref(),
                workstream_title,
                open_work,
                guidance: &drafter_guidance.guidance,
                bridge_tools: &bridge_tools,
                now: now_ts,
            },
            nonce,
        ) else {
            // No prompt could be framed safely: leave the decision in Inbox, triaged.
            return Ok(None);
        };
        let budget_usd = playbook
            .budget
            .per_run_micros
            .map(crate::governor::day::usd)
            .or(self.parts.drafter.budget_usd);
        let setup = run.into_setup(
            self.parts.drafter.cwd.clone(),
            Some(playbook.model.as_str().to_owned()),
            budget_usd,
            workstream_id,
            nonce,
        );
        match self
            .host
            .start_given_with_guides(setup, Some(through), drafter_guidance.guide_ids)
            .await
        {
            Ok(id) => Ok(Some(id)),
            Err(HostError::Refused(reason)) => Err(StartPlaybookError::Refused(reason)),
            Err(e) => Err(StartPlaybookError::Stop(e.into())),
        }
    }

    async fn record(
        &mut self,
        events: Vec<i64>,
        read: &mut Read,
        cursor: i64,
        triaged: Option<Triaged>,
        mut outcomes: BurstOutcomes,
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
                    let workstream = outcomes
                        .workstream_decisions
                        .remove(&ev.id)
                        .unwrap_or_else(|| workstream_decision(ws));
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
                                let runs = outcomes.started_runs.remove(&ev.id).unwrap_or_default();
                                let mut decision = verdict_decision(
                                    bridge.clone(),
                                    id.clone(),
                                    revision,
                                    workstream,
                                    verdict,
                                    runs,
                                );
                                if let Some((needs_you, reason)) =
                                    outcomes.decision_overrides.remove(&ev.id)
                                {
                                    decision.needs_you = needs_you;
                                    decision.reason = reason;
                                }
                                decisions.push(decision);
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
}

enum StartPlaybookError {
    Refused(String),
    Stop(Stop),
}

impl From<Stop> for StartPlaybookError {
    fn from(s: Stop) -> Self {
        Self::Stop(s)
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
        Skip::ArmageddonSent => (
            "sent by Armageddon",
            "Skipped: echo of an action sent by Armageddon.",
        ),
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
    let playbook = verdict.playbook.as_ref().map(|p| p.as_str().to_owned());
    let (outcome, reason) = match verdict.why {
        Why::Rule { rule } => (TriageOutcome::Decided, rule_reason(rule).to_owned()),
        Why::Model { why, raised } => {
            let trimmed = why.trim();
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
