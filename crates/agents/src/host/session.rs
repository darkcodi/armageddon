//! A session's task: the single owner of its process, from Queued to the process's end.
//!
//! It runs while the session has a process or a wait (its admit), and ends at rest once no
//! command waits for it. Each wait selects on the task's commands, so Stop ends every one.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use armageddon_proto::time::Timestamp;
use tokio::sync::mpsc;
use tokio::time::Instant;

use super::launch::LaunchFor;
use super::store::{Ends, HostSessionId, OpenTool, SessionRecord, StoreError, Turn};
use super::tools::HostRun;
use super::transcript::{cut, cut_short, outcome, tool_call, words};
use super::{Begin, Cmd, HostError, Reply, Shared};
use crate::governor::day::micros;
use crate::governor::{RunId, Ticket, Waiting};
use crate::mcp::{RunRecord, RunRef};
use crate::model::{AgentEvent, RunResult};
use crate::roles::{DirKind, RoleSpec};
use crate::runtime::SessionHandle;
use crate::spec::{Budget, SessionSpec};
use armageddon_proto::local_api::agents::transcript::{EntryWhat, ResumedWhy, ToolCall};
use armageddon_proto::local_api::agents::{
    Failure, Held, MAX_FAILURE_CHARS, MAX_SUMMARY_CHARS, SessionState,
};

/// How often a queued session reads why the governor holds it.
const HELD_EVERY: Duration = Duration::from_secs(1);

/// Claude Code's `result` subtype for a run that reached `--max-budget-usd`.
const OVER_BUDGET: &str = "error_max_budget_usd";

pub(super) fn spawn(shared: Arc<Shared>, id: HostSessionId, rx: mpsc::Receiver<Cmd>, begin: Begin) {
    shared.running.fetch_add(1, Ordering::SeqCst);
    let counted = Counted(Arc::clone(&shared));
    tokio::spawn(async move {
        let _counted = counted;
        Task { shared, id, rx }.main(begin).await;
    });
}

/// Counts the task as running until it ends, however it ends.
struct Counted(Arc<Shared>);

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.running.fetch_sub(1, Ordering::SeqCst);
    }
}

struct Task {
    shared: Arc<Shared>,
    id: HostSessionId,
    rx: mpsc::Receiver<Cmd>,
}

/// A run's process, while it lives.
struct Running {
    /// Turns sent that have had no `Result` yet.
    turns_out: u32,
    /// The input is closed: the process ends once idle.
    closing: bool,
    last: Option<RunResult>,
    /// The calls under way, in the order they began: their rows, and when they began.
    tools: Vec<(String, u64, ToolCall, Instant)>,
    stopping: Vec<Reply>,
    /// A message that came once the input was closed: the next run's turn.
    next: Option<Turn>,
    /// The store refused a write: the run is stopped, and fails.
    broken: Option<StoreError>,
}

/// How a run ended, for the task.
enum After {
    /// At rest: the record as written.
    Rest(SessionRecord),
    /// Queued again with its next turn.
    Again(SessionRecord),
    /// A write failed: the store has the last state written.
    Lost,
}

fn open_rows(run: &Running) -> Vec<OpenTool> {
    run.tools
        .iter()
        .map(|(_, n, call, _)| OpenTool {
            n: *n,
            call: call.clone(),
        })
        .collect()
}

/// `next` after the turn waiting, if one does.
fn joined(waiting: Option<Turn>, next: Turn) -> Turn {
    match waiting {
        Some(t) => t.join(next),
        None => next,
    }
}

/// A drafter's new events into the record: joined to the turn its next run sends.
fn give(rec: &mut SessionRecord, turn: Turn, through: i64) {
    rec.queued_turn = Some(joined(rec.queued_turn.take(), turn));
    rec.given_through = Some(rec.given_through.map_or(through, |g| g.max(through)));
}

fn held(w: Option<Waiting>) -> Held {
    match w {
        Some(Waiting::RoleDay { .. } | Waiting::TotalDay { .. }) => Held::DayBudget,
        _ => Held::AtOnce,
    }
}

fn couldnt_start(e: &str) -> Failure {
    Failure::Error {
        text: cut(&format!("couldn't start the agent: {e}"), MAX_FAILURE_CHARS),
    }
}

/// A `Result` that says the run failed: its own words, or its budget reached.
fn failure_of(r: &RunResult, budget: Option<Budget>) -> (Failure, bool) {
    if r.subtype == OVER_BUDGET {
        let most_micros = budget.and_then(|b| micros(b.as_usd())).unwrap_or(0);
        return (Failure::Budget { most_micros }, false);
    }
    let text = r
        .startup_failure_reason
        .clone()
        .or_else(|| r.errors.first().cloned())
        .unwrap_or_else(|| r.subtype.clone());
    (
        Failure::Error {
            text: cut(&text, MAX_FAILURE_CHARS),
        },
        true,
    )
}

impl Task {
    fn now(&self) -> Timestamp {
        self.shared.parts.wall.now().into()
    }

    async fn save(&self, rec: &SessionRecord) -> Result<(), HostError> {
        Ok(self.shared.parts.store.save(rec.clone()).await?)
    }

    async fn append(&self, what: EntryWhat) -> Result<u64, StoreError> {
        let at = self.now();
        self.shared
            .parts
            .store
            .append(self.id.clone(), at, what)
            .await
    }

    async fn main(mut self, begin: Begin) {
        let mut kept = match begin {
            Begin::Load => None,
            Begin::Run(rec) => self.run(*rec, None).await,
        };
        loop {
            let Some(cmd) = self.next_or_end() else {
                return;
            };
            let rec = match kept.take() {
                Some(r) => r,
                None => match self.shared.parts.store.session(self.id.clone()).await {
                    Ok(Some(r)) => r,
                    Ok(None) => {
                        cmd.reply(Err(HostError::NotFound));
                        continue;
                    }
                    Err(e) => {
                        cmd.reply(Err(e.into()));
                        continue;
                    }
                },
            };
            kept = self.at_rest(rec, cmd).await;
        }
    }

    /// The next command waiting, or `None`: then the task's sender leaves the map, under the
    /// lock every command is handed over with, so none can arrive after.
    fn next_or_end(&mut self) -> Option<Cmd> {
        let mut tasks = self.shared.tasks();
        match self.rx.try_recv() {
            Ok(c) => Some(c),
            Err(_) => {
                tasks.remove(&self.id);
                None
            }
        }
    }

    /// A command to a session with no process.
    async fn at_rest(&mut self, mut rec: SessionRecord, cmd: Cmd) -> Option<SessionRecord> {
        match cmd {
            Cmd::More(turn, through, reply) => {
                // Run again only while it may still be its thread's drafter: never over a
                // person's Stop, nor after a failure.
                if matches!(
                    rec.state,
                    SessionState::Failed { .. } | SessionState::Stopped
                ) {
                    let _ = reply.send(Err(HostError::Ended));
                    return Some(rec);
                }
                give(&mut rec, turn, through);
                match &rec.state {
                    // Kept for its next run: after your answer, or once handed back.
                    SessionState::NeedsYou { .. }
                    | SessionState::Live { .. }
                    | SessionState::Queued { .. }
                    | SessionState::Working { .. } => {
                        let saved = self.save(&rec).await;
                        let ok = saved.is_ok();
                        let _ = reply.send(saved);
                        ok.then_some(rec)
                    }
                    _ => self.run(rec, Some(reply)).await,
                }
            }
            Cmd::Stop(reply) => match &rec.state {
                SessionState::Live { .. } => {
                    let _ = reply.send(Err(HostError::Conflict("it's live: hand it back first")));
                    Some(rec)
                }
                s if s.ended() => {
                    let _ = reply.send(Err(HostError::Conflict("it has ended")));
                    Some(rec)
                }
                _ => self.stopped(rec, vec![reply]).await,
            },
            Cmd::Message(text, reply) => match &rec.state {
                SessionState::Idle
                | SessionState::Done { .. }
                | SessionState::Failed { .. }
                | SessionState::Stopped => {
                    if let Err(e) = self.append(EntryWhat::You { text: text.clone() }).await {
                        let _ = reply.send(Err(e.into()));
                        return None;
                    }
                    rec.queued_turn = Some(Turn::you(text));
                    self.run(rec, Some(reply)).await
                }
                SessionState::NeedsYou { .. } => {
                    let _ = reply.send(Err(HostError::Conflict("it waits for your answer")));
                    Some(rec)
                }
                SessionState::Live { .. } => {
                    let _ = reply.send(Err(HostError::Conflict("it's live")));
                    Some(rec)
                }
                SessionState::Queued { .. } | SessionState::Working { .. } => {
                    let _ = reply.send(Err(HostError::Conflict("it's queued")));
                    Some(rec)
                }
            },
            Cmd::Retry(reply) => {
                if !matches!(rec.state, SessionState::Failed { retry: true, .. }) {
                    let _ = reply.send(Err(HostError::Conflict(
                        "only a failed session that offers Retry can retry",
                    )));
                    return Some(rec);
                }
                // Shown in place of the line the agent is sent, never as your words.
                if let Err(e) = self
                    .append(EntryWhat::Resumed {
                        why: ResumedWhy::Retry,
                    })
                    .await
                {
                    let _ = reply.send(Err(e.into()));
                    return None;
                }
                // A turn never sent is sent now; a run cut mid-turn is asked to go on;
                // otherwise it is asked to try again.
                if rec.queued_turn.is_none() {
                    rec.queued_turn = Some(if rec.cut_mid_turn {
                        Turn::go_on()
                    } else {
                        Turn::retry()
                    });
                }
                self.run(rec, Some(reply)).await
            }
        }
    }

    /// Writes Stopped, then answers each `reply`.
    async fn stopped(&self, mut rec: SessionRecord, replies: Vec<Reply>) -> Option<SessionRecord> {
        rec.state = SessionState::Stopped;
        rec.ended_at = Some(self.now());
        rec.running_since = None;
        rec.queued_turn = None;
        rec.bridge_wait = None;
        let saved = self.save(&rec).await;
        let ok = saved.is_ok();
        for r in replies {
            let _ = r.send(saved.clone());
        }
        ok.then_some(rec)
    }

    async fn fail(&self, mut rec: SessionRecord, why: Failure, retry: bool) -> After {
        rec.state = SessionState::Failed { why, retry };
        rec.ended_at = Some(self.now());
        rec.running_since = None;
        match self.save(&rec).await {
            Ok(()) => After::Rest(rec),
            Err(_) => After::Lost,
        }
    }

    /// Runs the session until it rests: Queued until admitted, then its process until it
    /// exits, again while a message waits for the next run. `reply` is answered once the
    /// first Queued is written.
    async fn run(
        &mut self,
        mut rec: SessionRecord,
        mut reply: Option<Reply>,
    ) -> Option<SessionRecord> {
        loop {
            let since = match &rec.state {
                SessionState::Queued { since, .. } => *since,
                _ => self.now(),
            };
            rec.state = SessionState::Queued {
                why: Held::AtOnce,
                since,
            };
            rec.ended_at = None;
            let saved = self.save(&rec).await;
            let ok = saved.is_ok();
            if let Some(r) = reply.take() {
                let _ = r.send(saved);
            }
            if !ok {
                return None;
            }
            match self.once(rec).await {
                After::Rest(r) => return Some(r),
                After::Again(r) => rec = r,
                After::Lost => return None,
            }
        }
    }

    /// One run: its admit, its launch, its process.
    async fn once(&mut self, mut rec: SessionRecord) -> After {
        // Claude Code runs a turn only for a message: a run with none would wait forever,
        // holding its slot. Not reached: every way into a run queues its turn.
        if rec.queued_turn.is_none() {
            let text = "the run had no turn to send".to_owned();
            return self.fail(rec, Failure::Error { text }, true).await;
        }
        let resumed = rec.claude_started;
        let budget = match rec.setup.budget_usd.map(Budget::usd).transpose() {
            Ok(b) => b,
            Err(e) => return self.fail(rec, couldnt_start(&e.to_string()), false).await,
        };
        let ticket = Ticket {
            role: rec.setup.role,
            session: rec.claude.clone(),
            budget,
            resumed,
        };
        let rt = Arc::clone(&self.shared.parts.runtime);
        let mut admit = Box::pin(async move { rt.admit(ticket).await });
        let mut tick = tokio::time::interval(HELD_EVERY);
        let admitted = loop {
            tokio::select! {
                biased;
                a = &mut admit => break a,
                c = self.rx.recv() => match c {
                    Some(Cmd::Stop(r)) => {
                        // Dropping the admit leaves the governor's queue: nothing reserved,
                        // nothing started.
                        drop(admit);
                        return match self.stopped(rec, vec![r]).await {
                            Some(r) => After::Rest(r),
                            None => After::Lost,
                        };
                    }
                    Some(Cmd::More(turn, through, r)) => {
                        // Joined to the turn its run will send.
                        give(&mut rec, turn, through);
                        let saved = self.save(&rec).await;
                        let ok = saved.is_ok();
                        let _ = r.send(saved);
                        if !ok {
                            return After::Lost;
                        }
                    }
                    Some(c) => c.reply(Err(HostError::Conflict("it's queued"))),
                    // Not reached: the map holds a sender while the task runs.
                    None => return After::Lost,
                },
                _ = tick.tick() => {
                    let why = held(self.shared.parts.runtime.waiting(rec.claude.as_str()));
                    if let SessionState::Queued { why: was, since } = rec.state
                        && was != why
                    {
                        rec.state = SessionState::Queued { why, since };
                        if self.save(&rec).await.is_err() {
                            return After::Lost;
                        }
                    }
                }
            }
        };
        let admitted = match admitted {
            Ok(a) => a,
            Err(e) => {
                let text = cut(&e.to_string(), MAX_FAILURE_CHARS);
                return self.fail(rec, Failure::Error { text }, true).await;
            }
        };
        // Served from here until the process has ended: an ended run serves nothing. Named by
        // its ledger id, which no other run ever had, in this daemon or any before it: the
        // daemon's tools key what a run files by it.
        let ledger = admitted.run().cloned().unwrap_or_else(RunId::random);
        let serving_run = RunRef(format!("{}/{}", rec.id, ledger.as_str()));
        let serving = self.shared.tools.serve(HostRun {
            session: rec.id.clone(),
            run: serving_run.clone(),
            record: RunRecord {
                role: rec.setup.role,
                live: true,
                worktree: (RoleSpec::of(rec.setup.role).dir == DirKind::Worktree)
                    .then(|| rec.setup.cwd.clone()),
                proposes: rec.setup.proposes.clone(),
                workstream: rec.setup.workstream.clone(),
            },
        });
        let launch = self
            .shared
            .parts
            .launcher
            .launch(LaunchFor {
                session: rec.id.clone(),
                claude: rec.claude.clone(),
                role: rec.setup.role,
                workstream: rec.setup.workstream.clone(),
                cwd: rec.setup.cwd.clone(),
                resumed,
                run: serving_run.clone(),
                tools: Arc::clone(&self.shared.tools) as Arc<dyn crate::mcp::ToolHost>,
            })
            .await;
        let launch = match launch {
            Ok(l) => l,
            Err(e) => {
                // Given back unused: charged nothing.
                drop(admitted);
                return self.fail(rec, couldnt_start(&e), true).await;
            }
        };
        let spec = SessionSpec {
            role: rec.setup.role,
            id: rec.claude.clone(),
            cwd: rec.setup.cwd.clone(),
            model: rec.setup.model.clone(),
            prompt: rec.setup.prompt.clone(),
            budget,
            mcp_config: launch.mcp_config.clone(),
            hook: launch.hook.clone(),
        };
        let mut handle = match admitted.start(spec).await {
            Ok(h) => h,
            Err(e) => return self.fail(rec, couldnt_start(&e.to_string()), true).await,
        };
        if let (Some(p), Some(pid)) = (&launch.parent, handle.pid()) {
            p.set(pid);
        }
        let turn = rec.queued_turn.take().map(|t| t.text).unwrap_or_default();
        rec.state = SessionState::Working { doing: None };
        rec.claude_started = true;
        rec.running_since = Some(self.now());
        let began = Instant::now();
        let mut run = Running {
            turns_out: 1,
            closing: false,
            last: None,
            tools: Vec::new(),
            stopping: Vec::new(),
            next: None,
            broken: None,
        };
        if let Err(HostError::Store(e)) = self.save(&rec).await {
            run.broken = Some(e);
            let _ = handle.stop().await;
        } else {
            // A send that fails finds the process gone: its Exited comes next.
            let _ = handle.send(turn).await;
        }
        let (code, signal) = loop {
            tokio::select! {
                ev = handle.next_event() => match ev {
                    Some(AgentEvent::Exited { code, signal }) => break (code, signal),
                    None => break (None, None),
                    Some(ev) => {
                        if let Err(e) = self.event(&mut rec, &mut run, &handle, ev).await
                            && run.broken.is_none()
                        {
                            run.broken = Some(e);
                            let _ = handle.stop().await;
                        }
                    }
                },
                c = self.rx.recv(), if run.stopping.is_empty() => match c {
                    Some(Cmd::Stop(r)) => {
                        run.stopping.push(r);
                        // Returns once the process has ended; its Exited is read next.
                        let _ = handle.stop().await;
                    }
                    Some(Cmd::Message(text, r)) => {
                        let sent = self.message(&mut run, &handle, text).await;
                        let _ = r.send(sent);
                    }
                    Some(Cmd::More(turn, through, r)) => {
                        let sent = self.more(&mut rec, &mut run, &handle, turn, through).await;
                        let _ = r.send(sent);
                    }
                    Some(Cmd::Retry(r)) => {
                        let _ = r.send(Err(HostError::Conflict("it's working")));
                    }
                    None => {}
                },
            }
        };
        drop(handle);
        drop(launch);
        drop(serving);
        // A row still open says the run ended before its call did.
        for (_, n, call, began) in run.tools.drain(..) {
            let took = u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX);
            let cut_row = EntryWhat::Tool {
                call,
                outcome: Some(cut_short()),
                took_ms: Some(took),
            };
            // A store that refuses it refuses the state after it too: the run is lost.
            let _ = self
                .shared
                .parts
                .store
                .update(self.id.clone(), n, cut_row)
                .await;
        }
        rec.open_tools.clear();
        rec.ran_ms = rec
            .ran_ms
            .saturating_add(u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX));
        rec.running_since = None;
        let cut_mid_turn = run.turns_out > 0;
        rec.cut_mid_turn = cut_mid_turn;
        if !run.stopping.is_empty() {
            return match self.stopped(rec, run.stopping).await {
                Some(r) => After::Rest(r),
                None => After::Lost,
            };
        }
        if let Some(e) = run.broken {
            return self
                .fail(
                    rec,
                    Failure::Error {
                        text: cut(&e.to_string(), MAX_FAILURE_CHARS),
                    },
                    true,
                )
                .await;
        }
        if let Some(t) = run.next.take() {
            rec.queued_turn = Some(t);
            rec.state = SessionState::Queued {
                why: Held::AtOnce,
                since: self.now(),
            };
            return After::Again(rec);
        }
        if cut_mid_turn {
            return self
                .fail(
                    rec,
                    Failure::Exited {
                        status: code,
                        signal,
                    },
                    true,
                )
                .await;
        }
        match run.last {
            Some(r) if r.is_error => {
                let (why, retry) = failure_of(&r, budget);
                self.fail(rec, why, retry).await
            }
            last => {
                // The turn ended well: a second restart inside a later run is a new one.
                rec.resumed_after_restart = false;
                match rec.setup.ends {
                    Ends::Done => {
                        rec.state = SessionState::Done {
                            summary: last
                                .and_then(|r| r.result)
                                .map(|s| cut(s.trim(), MAX_SUMMARY_CHARS))
                                .filter(|s| !s.is_empty()),
                        };
                        rec.ended_at = Some(self.now());
                    }
                    Ends::Idle => rec.state = SessionState::Idle,
                }
                match self.save(&rec).await {
                    Ok(()) => After::Rest(rec),
                    Err(_) => After::Lost,
                }
            }
        }
    }

    /// Your message while the process runs: its next turn, or, once its input is closed, the
    /// next run's.
    async fn message(
        &self,
        run: &mut Running,
        handle: &SessionHandle,
        text: String,
    ) -> Result<(), HostError> {
        self.append(EntryWhat::You { text: text.clone() }).await?;
        if !run.closing && handle.send(text.clone()).await.is_ok() {
            run.turns_out += 1;
        } else {
            run.next = Some(joined(run.next.take(), Turn::you(text)));
        }
        Ok(())
    }

    /// A drafter's new events while its process runs: its next turn, or, once its input is
    /// closed, the next run's. The record says what it was given before it is sent.
    async fn more(
        &self,
        rec: &mut SessionRecord,
        run: &mut Running,
        handle: &SessionHandle,
        turn: Turn,
        through: i64,
    ) -> Result<(), HostError> {
        rec.given_through = Some(rec.given_through.map_or(through, |g| g.max(through)));
        self.save(rec).await?;
        if !run.closing && handle.send(turn.text.clone()).await.is_ok() {
            run.turns_out += 1;
        } else {
            run.next = Some(joined(run.next.take(), turn));
        }
        Ok(())
    }

    /// One event of the run, into the transcript and the session's state.
    async fn event(
        &self,
        rec: &mut SessionRecord,
        run: &mut Running,
        handle: &SessionHandle,
        ev: AgentEvent,
    ) -> Result<(), StoreError> {
        let store = &self.shared.parts.store;
        match ev {
            AgentEvent::Init { model, .. } => {
                if !model.is_empty() && rec.model != model {
                    rec.model = model;
                    store.save(rec.clone()).await?;
                }
            }
            AgentEvent::Text { text } => {
                for part in words(&text) {
                    self.append(EntryWhat::Words { text: part }).await?;
                }
            }
            AgentEvent::ToolCall { id, name, input } => {
                let call = tool_call(&name, &input);
                let n = self
                    .append(EntryWhat::Tool {
                        call: call.clone(),
                        outcome: None,
                        took_ms: None,
                    })
                    .await?;
                run.tools.push((id, n, call.clone(), Instant::now()));
                rec.open_tools = open_rows(run);
                rec.state = SessionState::Working {
                    doing: Some(Box::new(call)),
                };
                store.save(rec.clone()).await?;
            }
            AgentEvent::ToolResult {
                tool_use_id,
                is_error,
                ..
            } => {
                if let Some(at) = run.tools.iter().position(|t| t.0 == tool_use_id) {
                    let (_, n, call, began) = run.tools.remove(at);
                    let took = u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX);
                    store
                        .update(
                            self.id.clone(),
                            n,
                            EntryWhat::Tool {
                                call,
                                outcome: Some(outcome(is_error)),
                                took_ms: Some(took),
                            },
                        )
                        .await?;
                    rec.open_tools = open_rows(run);
                    rec.state = SessionState::Working {
                        doing: run.tools.last().map(|t| Box::new(t.2.clone())),
                    };
                    store.save(rec.clone()).await?;
                }
            }
            AgentEvent::Result(r) => {
                run.turns_out = run.turns_out.saturating_sub(1);
                // Claude Code's total is the session's so far, across its resumes.
                if let Some(c) = r.cost_usd.and_then(micros) {
                    rec.cost_micros = Some(c);
                    store.save(rec.clone()).await?;
                }
                run.last = Some(r);
                if run.turns_out == 0 && !run.closing {
                    run.closing = true;
                    // A close that fails finds the process gone: its Exited comes next.
                    let _ = handle.close_input().await;
                }
            }
            _ => {}
        }
        Ok(())
    }
}
