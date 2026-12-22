//! A session's task: the single owner of its process, from Queued to the process's end.
//!
//! It runs while the session has a process or a wait (its admit), and ends at rest once no
//! command waits for it. Each wait selects on the task's commands, so Stop ends every one.
//!
//! A run's permission requests are its task's too ([`super::asks`]): the task keeps each in
//! the store, with the state it moves the session to, before Claude Code hears of it. So are
//! its questions (`ask_user`) and its `bridge_request` waits: the agent hears of each once
//! the record has it.
//!
//! A question waits across its run's end and a restart, the session needing you; your answer
//! is the run's next message, or runs it again. What else comes for the session meanwhile (a
//! drafter's new events, a bridge's answers, the restart's line) is held in its record's
//! turn, within [`super::store::MAX_QUEUED_TURN_BYTES`], and goes with your answer.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use armageddon_proto::local_api::agents::asks::{
    Answer, AskBrief, AskRow, AskState, AskWhat, Choice as QuestionChoice, PermissionChoice,
    Question, QuestionAnswer,
};
use armageddon_proto::local_api::ids::AskId;
use armageddon_proto::time::Timestamp;
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;

use super::asks::{
    Episode, Held as HeldAsk, RunAsk, RunAsks, RunPermissionHost, choice, expiry_of, moved_off,
};
use super::launch::LaunchFor;
use super::live::{self, Command as LiveCommand};
#[path = "session_live.rs"]
mod session_live;
use super::store::{
    ANSWER_TOO_LARGE, ANSWERS_WITHDRAWN, AskChanges, BRIDGE_ANSWERED, BridgeWait, Ends,
    HostSessionId, MAX_BRIDGE_ANSWER_BYTES, MAX_BRIDGE_TURN_BYTES, MAX_BRIDGE_WAITS,
    MAX_HELD_ANSWER_BYTES, NOTICE_BYTES, NewAsk, ONE_QUESTION, OpenTool, QUESTION_ANSWERED,
    QUESTION_WITHDRAWN, RunOutcome, SessionRecord, StoreError, TOO_MANY_REQUESTS, Turn, TurnKind,
    WaitingQuestion,
};
use super::tools::HostRun;
use super::transcript::{cut, cut_short, outcome, tool_call, words};
use super::{Begin, Cmd, HostError, PinTold, Reply, Shared};
use crate::governor::day::micros;
use crate::governor::{RunId, Ticket, Waiting};
use crate::mcp::catalogue::{AskUser, BridgeRequest};
use crate::mcp::host::ToolResult;
use crate::mcp::result::{DATA_NOTE, text_with};
use crate::mcp::{CallKey, Data, Done, DoneWords, RunRecord, RunRef, ToolError};
use crate::model::{AgentEvent, RunResult};
use crate::permissions::{DecideError, Ended, Expiry, Permissions, Prompt, PromptId, RunFacts};
use crate::prompt::{Nonce, PromptError, data_json};
use crate::runtime::SessionHandle;
use crate::spec::{Budget, SessionSpec};
use armageddon_proto::local_api::agents::transcript::{Entry, EntryWhat, ResumedWhy, ToolCall};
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
        let mut closing = shared.closing.subscribe();
        let task = Task { shared, id, rx }.main(begin);
        tokio::pin!(task);
        tokio::select! {
            biased;
            _ = async { let _ = closing.wait_for(|stop| *stop).await; } => {
                // Let a process already running stop and reap. A stuck write,
                // governor queue or backoff must not hold the host open.
                let _ = tokio::time::timeout(Duration::from_secs(4), task).await;
            }
            _ = &mut task => {}
        }
    });
}

/// Counts the task as running until it ends, however it ends.
pub(super) struct Counted(pub(super) Arc<Shared>);

impl Drop for Counted {
    fn drop(&mut self) {
        if self.0.running.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.0.drained.notify_waiters();
        }
    }
}

struct Sending(Arc<Shared>);
impl Drop for Sending {
    fn drop(&mut self) {
        if self.0.sending.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.0.drained.notify_waiters();
        }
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
    /// The store refused a write: the run is stopped, and fails.
    broken: Option<StoreError>,
    /// Its permission requests: the person's answers go to Claude Code through this.
    perms: Permissions,
    asks: RunAsks,
    /// The run's own channel, for a retry that is due.
    ask_tx: mpsc::UnboundedSender<RunAsk>,
    /// Its ledger id: an ask's key is the request's id within it.
    ledger: RunId,
    /// A withdrawal the store refused is tried again: whether one is due, and after how long
    /// the next one is.
    retry_due: bool,
    retry_wait: Duration,
    withdrawing: Episode,
    expiring: Episode,
    /// The run as the daemon's tools are given it.
    served: HostRun,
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

/// A press on its pins into the record: joined to the turn its next run sends, given once.
fn give_press(rec: &mut SessionRecord, turn: Turn, seq: i64) {
    hold(rec, turn);
    rec.pressed_through = Some(rec.pressed_through.map_or(seq, |g| g.max(seq)));
}

/// A press joined to the record's held turn, unless it was given already: `Full` when the
/// held turn can't take it.
fn held_press(rec: &mut SessionRecord, told: &PinTold) -> Result<(), HostError> {
    if told.given(rec) {
        return Ok(());
    }
    let turn = told.turn(rec)?;
    if !rec.holds(&turn) {
        return Err(HostError::Full);
    }
    give_press(rec, turn, told.seq);
    Ok(())
}

/// Words of ours with `data` in a block, under the session's nonce when the session has
/// one (the same markers its instructions name), else a fresh one.
pub(super) fn with_data(
    rec: &SessionRecord,
    words: &str,
    note: &'static str,
    data: &Data,
) -> Result<String, PromptError> {
    if let Some(n) = rec.setup.nonce {
        match text_with(n, words, note, data) {
            Err(PromptError::NonceInData) => {}
            r => return r,
        }
    }
    text_with(Nonce::fresh()?, words, note, data)
}

/// The question `ask_user` asks, as the store keeps it whole.
fn question_of(a: &AskUser) -> Result<Question, ToolError> {
    use crate::mcp::catalogue::Check;
    a.check()
        .map_err(|why| ToolError::Invalid(Data::from(serde_json::json!([why]))))?;
    let choices = a.choices.clone().unwrap_or_default();
    Ok(Question {
        question: a.question.clone(),
        choices: choices
            .into_iter()
            .map(|choice| QuestionChoice {
                title: choice.title,
                detail: choice.detail,
            })
            .collect(),
    })
}

/// The note for an `ask_user` answer turn: begins with [`crate::mcp::result::PERSON_NOTE`] and clarifies that
/// only `answer` is the person's own words, while `question` is the agent's earlier question.
const ANSWER_NOTE: &str = "What follows between the two DATA lines is the person's answer to \
    your question, in their own words. Only the `answer` field is from the person; `question` \
    is the question you asked earlier and is context only.";

/// Your answer, as the session's turn: our line, then the question it answers and your
/// answer in a block, under [`ANSWER_NOTE`].
fn answer_turn(rec: &SessionRecord, q: &Question, a: &QuestionAnswer) -> Result<Turn, HostError> {
    let answer = match a {
        QuestionAnswer::Choice { index } => {
            let c = usize::try_from(*index)
                .ok()
                .and_then(|i| q.choices.get(i))
                .ok_or(HostError::Invalid("the question has no such choice"))?;
            serde_json::json!({"choice": c.title})
        }
        QuestionAnswer::Words { text } => serde_json::json!(text),
    };
    let data = Data::from(serde_json::json!({"question": q.question, "answer": answer}));
    let text = with_data(rec, QUESTION_ANSWERED, ANSWER_NOTE, &data)
        .map_err(|_| HostError::Invalid("the answer couldn't be written for the agent"))?;
    Ok(Turn::of(text, TurnKind::Answer))
}

enum Destination {
    /// The session is waiting for the person or admission.
    Held,
    /// Input is closed or may fail. The next run receives this turn.
    Next,
}

impl Destination {
    fn fits(&self, rec: &SessionRecord, turn: &Turn) -> bool {
        // The answered wait is gone. Leave room for every remaining fallback, even if
        // several more answers arrive while the same process is exiting.
        let notices = rec.bridge_waits.len() * NOTICE_BYTES;
        if matches!(self, Self::Held) {
            return rec.holds(turn);
        }
        let pending = rec.queued_turn.as_ref().map_or(0, |t| t.text.len() + 2);
        let added = turn.text.len() + notices;
        if pending + added > MAX_BRIDGE_TURN_BYTES {
            return false;
        }
        // The record includes both the first turn and all unsent text.
        // Leave space for the separator, turn fields and the change to Queued.
        let Some(extra) = base64::encoded_len(added + 2, true) else {
            return false;
        };
        serde_json::to_vec(rec)
            .is_ok_and(|r| r.len() + extra + 1024 <= super::store::MAX_HOST_BYTES)
    }
}

/// A bridge's answer, as the session's turn: our line, then the request and its answer in
/// a data block (I4). If the answer or the joined turn is too large, send our notice and
/// end the wait.
fn bridge_turn(
    rec: &SessionRecord,
    wait: &BridgeWait,
    answer: &Data,
    destination: Destination,
) -> Turn {
    let request = serde_json::json!({"bridge": wait.bridge, "kind": wait.kind});
    let small = || {
        let text = with_data(
            rec,
            ANSWER_TOO_LARGE,
            DATA_NOTE,
            &Data::from(serde_json::json!({"request": request})),
        )
        .ok()
        .filter(|text| text.len() + 2 <= NOTICE_BYTES)
        .unwrap_or_else(|| ANSWER_TOO_LARGE.to_owned());
        Turn::of(text, TurnKind::Bridge)
    };
    let size = data_json(answer.value()).map_or(usize::MAX, |j| j.len());
    // Held for your answer, it shares the held turn's bound; at rest, it is the run's turn.
    let most = if matches!(destination, Destination::Held) {
        MAX_HELD_ANSWER_BYTES
    } else {
        MAX_BRIDGE_ANSWER_BYTES
    };
    if size > most {
        return small();
    }
    let data = Data::from(serde_json::json!({"request": request, "answer": answer.value()}));
    match with_data(rec, BRIDGE_ANSWERED, DATA_NOTE, &data) {
        Ok(text) => {
            let turn = Turn::of(text, TurnKind::Bridge);
            if destination.fits(rec, &turn) {
                turn
            } else {
                small()
            }
        }
        Err(_) => small(),
    }
}

/// A turn into the record's held turn, kept for the next run or your answer.
pub(super) fn hold(rec: &mut SessionRecord, turn: Turn) {
    rec.queued_turn = Some(joined(rec.queued_turn.take(), turn));
}

/// The run failed: its question, and the bridge answers it waited for, were withdrawn with
/// the move off NeedsYou. Retry's turn, or your message, says so after its own line.
pub(super) fn withdrawn(rec: &mut SessionRecord) {
    let mut lines = Vec::new();
    if rec.question.take().is_some() {
        lines.push(QUESTION_WITHDRAWN);
    }
    if !rec.bridge_waits.is_empty() {
        rec.bridge_waits.clear();
        lines.push(ANSWERS_WITHDRAWN);
    }
    if !lines.is_empty() {
        hold(rec, Turn::of(lines.join("\n\n"), TurnKind::Withdrawn));
    }
}

/// What a Conflict says to a message while the session needs you.
fn answer_first(rec: &SessionRecord) -> &'static str {
    match &rec.state {
        SessionState::NeedsYou { ask } if matches!(ask.what, AskWhat::Question(_)) => {
            "answer its question first, or Stop"
        }
        _ => "answer its request first, or Stop",
    }
}

pub(super) fn held(w: Option<Waiting>) -> Held {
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
    fn host_run(rec: &SessionRecord, run: RunRef) -> HostRun {
        HostRun {
            effects: Default::default(),
            session: rec.id.clone(),
            run,
            record: RunRecord {
                kind: rec.setup.kind,
                capability: rec.setup.capability,
                turn_source: rec.turn_source,
                live: true,
                write_dirs: rec.setup.write_dirs.clone(),
                proposes: rec.setup.proposes.clone(),
                workstream: rec.setup.workstream.clone(),
            },
        }
    }

    async fn launch_for(
        &self,
        rec: &SessionRecord,
        run: RunRef,
        resumed: bool,
    ) -> Result<super::launch::Launch, String> {
        self.shared
            .parts
            .launcher
            .launch(LaunchFor {
                session: rec.id.clone(),
                claude: rec.claude.clone(),
                kind: rec.setup.kind,
                capability: rec.setup.capability,
                workstream: rec.setup.workstream.clone(),
                cwd: rec.setup.cwd.clone(),
                write_dirs: rec.setup.write_dirs.clone(),
                deny_read: rec.setup.deny_read.clone(),
                tool_policy: rec.setup.tool_policy.clone(),
                active_mcps: rec.setup.active_mcps.clone(),
                resumed,
                run,
                tools: Arc::clone(&self.shared.tools) as Arc<dyn crate::mcp::ToolHost>,
            })
            .await
    }

    fn now(&self) -> Timestamp {
        self.shared.parts.wall.now().into()
    }

    async fn save(&self, rec: &SessionRecord) -> Result<(), HostError> {
        Ok(self.write(rec).await?)
    }

    /// Writes the record; the asks its move withdrew go into the transcript.
    async fn write(&self, rec: &SessionRecord) -> Result<(), StoreError> {
        let changes = self
            .shared
            .parts
            .store
            .save(rec.clone(), self.now())
            .await?;
        self.ended_asks(&changes.removed).await
    }

    /// Each ask that has ended, into the transcript with how it ended: one entry each, once
    /// it no longer waits. While it waits, the session's state shows it.
    async fn ended_asks(&self, rows: &[AskRow]) -> Result<(), StoreError> {
        for row in rows.iter().filter(|r| !r.state.needs_you()) {
            self.append(EntryWhat::Ask {
                ask: Box::new(row.clone()),
            })
            .await?;
        }
        Ok(())
    }

    /// An answer to an ask that isn't one of a run under way: how it ended, or that its run
    /// has.
    async fn ended_ask(&self, ask: &AskId) -> Result<(), HostError> {
        match self.shared.parts.store.ask_row(ask.clone()).await? {
            None => Err(HostError::NotFound),
            Some(row) if !row.state.needs_you() => Err(HostError::AskEnded { state: row.state }),
            Some(_) => Err(HostError::Conflict("its run has ended")),
        }
    }

    async fn append(&self, what: EntryWhat) -> Result<u64, StoreError> {
        let at = self.now();
        self.shared
            .parts
            .store
            .append(self.id.clone(), at, what)
            .await
    }

    async fn append_message(
        &self,
        text: &str,
        reply: oneshot::Sender<Entry>,
    ) -> Result<(), StoreError> {
        let at = self.now();
        let what = EntryWhat::You {
            text: text.to_owned(),
        };
        let n = self
            .shared
            .parts
            .store
            .append(self.id.clone(), at, what.clone())
            .await?;
        let _ = reply.send(Entry { n, at, what });
        Ok(())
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
            Cmd::Live(cmd) => {
                let after = match cmd {
                    LiveCommand::Open(open) => self.open_terminal(rec, open, false).await,
                    LiveCommand::Back(id, reply) if matches!(&rec.state, SessionState::Live { live, .. } if live == &id) =>
                    {
                        // No active terminal task here: the daemon restarted.
                        self.return_to_host(rec, Some(reply), false).await
                    }
                    other => {
                        other.reject(HostError::Conflict("not the current live session"));
                        return Some(rec);
                    }
                };
                match after {
                    After::Rest(r) => Some(r),
                    After::Again(r) => self.run(r, None).await,
                    After::Lost => None,
                }
            }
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
                let held = matches!(
                    rec.state,
                    SessionState::NeedsYou { .. }
                        | SessionState::Live { .. }
                        | SessionState::Queued { .. }
                        | SessionState::Working { .. }
                );
                // Past the held turn's bound, not taken: the thread's next events bring them
                // again, its record's `given_through` not moved.
                if held && !rec.holds(&turn) {
                    let _ = reply.send(Err(HostError::Full));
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
            Cmd::Message(text, entry, reply) => match &rec.state {
                SessionState::Idle
                | SessionState::Done { .. }
                | SessionState::Failed { .. }
                | SessionState::Stopped => {
                    let turn = Turn::you(text);
                    // A previous message may still be unsent after a failed
                    // launch. Keep it ahead of the new one.
                    if !rec.holds(&turn) || !Destination::Next.fits(&rec, &turn) {
                        let _ = reply.send(Err(HostError::Full));
                        return Some(rec);
                    }
                    if let Err(e) = self.append_message(&turn.text, entry).await {
                        let _ = reply.send(Err(e.into()));
                        return None;
                    }
                    hold(&mut rec, turn);
                    self.run(rec, Some(reply)).await
                }
                SessionState::NeedsYou { .. } => {
                    let _ = reply.send(Err(HostError::Conflict(answer_first(&rec))));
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
            Cmd::Answer(ask, Answer::Question(a), at, reply) => {
                self.answer_at_rest(rec, &ask, a, at, reply).await
            }
            // Its run has ended, and its permission requests with it.
            Cmd::Answer(ask, Answer::Permission(_), _, reply) => {
                let _ = reply.send(self.ended_ask(&ask).await);
                Some(rec)
            }
            Cmd::Bridge(key, data, reply) => {
                self.bridge_at_rest(rec, &key, data.as_ref(), reply).await
            }
            Cmd::Press(told, reply) => self.press_at_rest(rec, &told, reply).await,
            Cmd::Compact(reply) => {
                if !matches!(rec.state, SessionState::Idle) {
                    let _ = reply.send(Err(HostError::Conflict(
                        "only an idle session can compact now",
                    )));
                    return Some(rec);
                }
                if !rec.claude_started {
                    let _ = reply.send(Err(HostError::Conflict("the session has not started yet")));
                    return Some(rec);
                }
                rec.queued_turn = Some(Turn::compact());
                rec.turn_source = crate::mcp::TurnSource::EventDriven;
                self.run(rec, Some(reply)).await
            }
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
                // A failure's line, if it left one, follows.
                let line = if rec.cut_mid_turn {
                    Turn::go_on()
                } else {
                    Turn::retry()
                };
                rec.queued_turn = Some(match rec.queued_turn.take() {
                    None => line,
                    Some(t) if t.kind == TurnKind::Withdrawn => line.join(t),
                    Some(t) => t,
                });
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
        rec.bridge_waits.clear();
        rec.question = None;
        let saved = self.save(&rec).await;
        let ok = saved.is_ok();
        for r in replies {
            let _ = r.send(saved.clone());
        }
        ok.then_some(rec)
    }

    async fn fail(&self, mut rec: SessionRecord, why: Failure, retry: bool) -> After {
        withdrawn(&mut rec);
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
        if *self.shared.closing.borrow() {
            return After::Lost;
        }
        // Claude Code runs a turn only for a message: a run with none would wait forever,
        // holding its slot. Not reached: every way into a run queues its turn.
        if rec.queued_turn.is_none() {
            let text = "the run had no turn to send".to_owned();
            return self.fail(rec, Failure::Error { text }, true).await;
        }
        let resumed = rec.claude_started;
        // Rebuild mutable session config live on every wake while keeping `cwd` constant.
        if let Ok(Some(live_cfg)) = self
            .shared
            .parts
            .store
            .live_session_config(rec.id.clone())
            .await
        {
            rec.setup.write_dirs = live_cfg.write_dirs;
            rec.setup.deny_read = live_cfg.deny_read;
            rec.setup.sandbox_dir = live_cfg.sandbox_dir;
            rec.setup.tool_policy = live_cfg.tool_policy;
            rec.setup.active_mcps = live_cfg.active_mcps;
            if live_cfg.model.is_some() {
                rec.setup.model = live_cfg.model;
            }
            if live_cfg.budget_usd.is_some() {
                rec.setup.budget_usd = live_cfg.budget_usd;
            }
        }
        // A permit reserves this budget. A settings change during the wait
        // applies only to the next run, never to this permit's launch.
        let (model, dollars) = match self.shared.snapshot(rec.setup.kind) {
            Some((model, dollars)) => (Some(model), dollars),
            None => (rec.setup.model.clone(), rec.setup.budget_usd),
        };
        let budget = match dollars.map(Budget::usd).transpose() {
            Ok(b) => b,
            Err(e) => return self.fail(rec, couldnt_start(&e.to_string()), false).await,
        };
        let ticket = Ticket {
            kind: rec.setup.kind,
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
                        if !rec.holds(&turn) {
                            let _ = r.send(Err(HostError::Full));
                            continue;
                        }
                        give(&mut rec, turn, through);
                        let saved = self.save(&rec).await;
                        let ok = saved.is_ok();
                        let _ = r.send(saved);
                        if !ok {
                            return After::Lost;
                        }
                    }
                    Some(Cmd::Answer(ask, _, _, r)) => {
                        let _ = r.send(self.ended_ask(&ask).await);
                    }
                    Some(Cmd::Press(told, r)) => {
                        // Joined to the turn its run will send.
                        let mut next = rec.clone();
                        let held = held_press(&mut next, &told);
                        if held.is_err() || next == rec {
                            let _ = r.send(held);
                            continue;
                        }
                        let saved = self.save(&next).await;
                        let ok = saved.is_ok();
                        let _ = r.send(saved);
                        if !ok {
                            return After::Lost;
                        }
                        rec = next;
                    }
                    Some(Cmd::Bridge(key, data, r)) => {
                        // Joined to the turn its run will send.
                        if let Some(i) = self.resolve(&rec, &key, data.is_some()) {
                            let wait = rec.bridge_waits.remove(i);
                            if let Some(data)=data {
                                let turn = bridge_turn(&rec, &wait, &data, Destination::Held);
                                hold(&mut rec, turn);
                            }
                            let saved = self.save(&rec).await;
                            let ok = saved.is_ok();
                            let _ = r.send(saved);
                            if !ok {
                                return After::Lost;
                            }
                        } else {
                            let _ = r.send(Ok(()));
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
        if *self.shared.closing.borrow() {
            return After::Lost;
        }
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
        let store = Arc::clone(&self.shared.parts.store);
        // The run is open in the store from here: its asks are its, and its end withdraws
        // those that wait.
        if let Err(e) = store
            .start_run(rec.id.clone(), serving_run.clone(), self.now())
            .await
        {
            drop(admitted);
            return self.fail(rec, couldnt_start(&e.to_string()), true).await;
        }
        // The run's permission requests, questions and bridge requests come to this task on
        // `asks`, each answered once the store has it.
        let (ask_tx, mut asks) = mpsc::unbounded_channel();
        let served = Self::host_run(&rec, serving_run.clone());
        let serving = self.shared.tools.serve(served.clone(), ask_tx.clone());
        let launch = self.launch_for(&rec, serving_run, resumed).await;
        let mut launch = match launch {
            Ok(l) => l,
            Err(e) => {
                // Given back unused: charged nothing.
                drop(admitted);
                return self.fail_run(rec, couldnt_start(&e), true).await;
            }
        };
        let spec = SessionSpec {
            disabled: vec![],
            ask_reads: false,
            kind: rec.setup.kind,
            capability: rec.setup.capability,
            id: rec.claude.clone(),
            cwd: rec.setup.cwd.clone(),
            model,
            prompt: rec.setup.prompt.clone(),
            budget,
            mcp_config: launch.mcp_config.clone(),
            hook: launch.hook.clone(),
            write_dirs: launch.write_dirs.clone(),
            deny_read: launch.deny_read.clone(),
            sandbox_dir: rec.setup.sandbox_dir.clone(),
            tool_policy: launch.tool_policy.clone(),
            active_mcps: launch.active_mcps.clone(),
        };
        rec.model = spec.model().to_owned();
        let handle = match admitted.start(spec).await {
            Ok(h) => h,
            Err(e) => {
                return self
                    .fail_run(rec, couldnt_start(&e.to_string()), true)
                    .await;
            }
        };
        if let (Some(p), Some(pid)) = (&launch.parent, handle.pid()) {
            p.set(pid);
        }
        let parts = &self.shared.parts.permissions;
        let perms = Permissions::new(
            Arc::new(RunPermissionHost {
                tx: ask_tx.clone(),
                store: Arc::clone(&store),
                pre_allowed: Arc::clone(&parts.pre_allowed),
            }),
            parts.config.clone(),
        );
        let mut handle = perms.wrap(
            handle,
            RunFacts {
                session: rec.claude.clone(),
                kind: rec.setup.kind,
                capability: rec.setup.capability,
                workstream: rec.setup.workstream.clone(),
                write_dirs: launch.write_dirs.clone(),
                deny_read: launch.deny_read.clone(),
                api_socket: launch.api_socket.clone(),
                tool_policy: launch.tool_policy.clone(),
                active_mcps: launch.active_mcps.clone(),
            },
        );
        let Some(turn) = rec.queued_turn.take() else {
            return self
                .fail_run(rec, couldnt_start("missing first turn"), true)
                .await;
        };
        rec.turn_source = turn.source();
        rec.state = SessionState::Working { doing: None };
        rec.claude_started = true;
        rec.running_since = Some(self.now());
        let began = Instant::now();
        let mut served = served;
        served.record.turn_source = rec.turn_source;
        let mut run = Running {
            turns_out: 1,
            closing: false,
            last: None,
            tools: Vec::new(),
            stopping: Vec::new(),
            broken: None,
            perms,
            asks: RunAsks::default(),
            ask_tx,
            ledger,
            retry_due: false,
            retry_wait: self.shared.parts.permissions.backoff.first,
            withdrawing: Episode::new("withdrawing a permission request"),
            expiring: Episode::new("expiring a permission request"),
            served,
        };
        let mut first_failed = false;
        let written = self.write(&rec).await;
        if let Err(e) = written {
            rec.queued_turn = Some(turn);
            self.broke(&mut run, &handle, e).await;
        } else if handle.send(turn.text.clone()).await.is_err() {
            // The process never accepted the turn. Its exit fails the run
            // as before. Retry must use the original text, not a "go on".
            first_failed = true;
            rec.queued_turn = Some(turn);
            if let Err(e) = self.write(&rec).await {
                self.broke(&mut run, &handle, e).await;
            }
        }
        // Every branch reads a channel, so a branch that loses the race loses nothing: each
        // is cancellation-safe. `asks` is read in every state, stopping included: the driver
        // waits on this task to show a prompt before it passes the next event on.
        let mut closing = self.shared.closing.subscribe();
        let mut tools_lost = None;
        let mut parking: Option<live::Open> = None;
        let mut stop_driver: crate::runtime::BoxFuture<'static, ()> =
            Box::pin(std::future::pending());
        let (code, signal) = loop {
            tokio::select! {
                _ = async { let _ = closing.wait_for(|stop| *stop).await; } => {
                    let _ = handle.stop().await;
                    return After::Lost;
                }
                () = &mut stop_driver => stop_driver = Box::pin(std::future::pending()),
                end = &mut launch.ended, if parking.is_none() && tools_lost.is_none() && !run.closing && run.stopping.is_empty() => {
                    tools_lost = Some(end);
                    let _ = handle.stop().await;
                }
                ev = handle.next_event() => match ev {
                    Some(AgentEvent::Exited { code, signal }) => break (code, signal),
                    None => {
                        // A dead channel alone is not proof of a process exit.
                        if let Some(open) = parking.take() {
                            open.refuse(HostError::Gone);
                        }
                        break (None, None);
                    }
                    Some(ev) => {
                        if let Err(e) = self.event(&mut rec, &mut run, &handle, ev).await {
                            self.broke(&mut run, &handle, e).await;
                        }
                    }
                },
                Some(a) = asks.recv() => {
                    if let Err(e) = self.run_ask(&mut rec, &mut run, a).await {
                        self.broke(&mut run, &handle, e).await;
                    }
                }
                c = self.rx.recv(), if run.stopping.is_empty() && parking.is_none() => match c {
                    Some(Cmd::Live(LiveCommand::Open(open))) => {
                        if open.cancelled() {
                            open.refuse(HostError::Gone);
                        } else if run.closing || run.broken.is_some() || tools_lost.is_some() || first_failed {
                            open.refuse(HostError::Conflict("the driver is closing"));
                        } else {
                            // Continue draining the driver, including its final
                            // tool results. Only its exit can grant the terminal.
                            run.closing = true;
                            stop_driver = handle.park();
                            parking = Some(open);
                        }
                    }
                    Some(Cmd::Live(c)) => c.reject(HostError::Conflict("not live")),
                    Some(Cmd::Stop(r)) => {
                        run.stopping.push(r);
                        // Returns once the process has ended, which never waits on the
                        // driver; its Exited is read next.
                        let _ = handle.stop().await;
                    }
                    Some(Cmd::Message(text, entry, r)) => {
                        let sent = if matches!(rec.state, SessionState::NeedsYou { .. }) {
                            // Claude Code waits on the request, or the agent on your answer:
                            // a turn now would go before it.
                            Err(HostError::Conflict(answer_first(&rec)))
                        } else {
                            self.message(&mut rec, &mut run, &handle, text, entry).await
                        };
                        if sent.is_ok() {
                            rec.turn_source = crate::mcp::TurnSource::UserDriven;
                            run.served.record.turn_source = rec.turn_source;
                            self.shared
                                .tools
                                .set_turn_source(&run.served.run, rec.turn_source);
                        }
                        let _ = r.send(sent);
                    }
                    Some(Cmd::More(turn, through, r)) => {
                        let source = turn.source();
                        let sent = self.more(&mut rec, &mut run, &handle, turn, through).await;
                        if sent.is_ok() {
                            rec.turn_source = source;
                            run.served.record.turn_source = source;
                            self.shared.tools.set_turn_source(&run.served.run, source);
                        }
                        let _ = r.send(sent);
                    }
                    Some(Cmd::Answer(ask, Answer::Question(a), at, r)) => {
                        match self
                            .answer_question(&mut rec, &mut run, &handle, &ask, a, at)
                            .await
                        {
                            Ok(broken) => {
                                let _ = r.send(Ok(()));
                                if let Some(e) = broken {
                                    self.broke(&mut run, &handle, e).await;
                                }
                            }
                            Err(e) => {
                                let _ = r.send(Err(e));
                            }
                        }
                    }
                    Some(Cmd::Press(told, r)) => {
                        let sent = self.press_in_run(&mut rec, &mut run, &handle, &told).await;
                        if sent.is_ok() {
                            rec.turn_source = crate::mcp::TurnSource::UserDriven;
                            run.served.record.turn_source = rec.turn_source;
                            self.shared
                                .tools
                                .set_turn_source(&run.served.run, rec.turn_source);
                        }
                        if let Err(HostError::Store(e)) = &sent {
                            let e = e.clone();
                            let _ = r.send(sent);
                            self.broke(&mut run, &handle, e).await;
                        } else {
                            let _ = r.send(sent);
                        }
                    }
                    Some(Cmd::Bridge(key, data, r)) => {
                        let sent = self.bridge_in_run(&mut rec, &mut run, &handle, &key, data.as_ref()).await;
                        if let Err(HostError::Store(e)) = &sent {
                            let e = e.clone();
                            let _ = r.send(sent);
                            self.broke(&mut run, &handle, e).await;
                        } else {
                            let _ = r.send(sent);
                        }
                    }
                    Some(Cmd::Answer(ask, Answer::Permission(choice), at, r)) => {
                        match self.answer(&mut rec, &mut run, &ask, choice, at).await {
                            Ok(broken) => {
                                let _ = r.send(Ok(()));
                                if let Some(e) = broken {
                                    self.broke(&mut run, &handle, e).await;
                                }
                            }
                            Err(e) => {
                                let _ = r.send(Err(e));
                            }
                        }
                    }
                    Some(Cmd::Retry(r)) => {
                        let _ = r.send(Err(HostError::Conflict("it's working")));
                    }
                    Some(Cmd::Compact(r)) => {
                        let sent = if matches!(rec.state, SessionState::NeedsYou { .. }) {
                            Err(HostError::Conflict(answer_first(&rec)))
                        } else if handle.send(crate::host::store::COMPACT_CMD).await.is_err() {
                            Err(HostError::Gone)
                        } else {
                            run.turns_out += 1;
                            run.closing = false;
                            rec.turn_source = crate::mcp::TurnSource::EventDriven;
                            run.served.record.turn_source = rec.turn_source;
                            self.shared
                                .tools
                                .set_turn_source(&run.served.run, rec.turn_source);
                            Ok(())
                        };
                        let _ = r.send(sent);
                    }
                    None => {}
                },
            }
        };
        drop(handle);
        drop(launch);
        drop(serving);
        // Nothing more is shown or kept for this run: a prompt still on its way is denied.
        asks.close();
        while let Ok(a) = asks.try_recv() {
            match a {
                RunAsk::Withdraw(id, _) => {
                    self.unsent(&mut run, &id);
                }
                // The run that would have asked has ended: nothing is kept.
                RunAsk::Question(_, _, reply) | RunAsk::Bridge(_, _, reply) => {
                    let _ = reply.send(Err(ToolError::Unavailable));
                }
                RunAsk::Show(..) | RunAsk::ByRule(..) | RunAsk::Expire(..) | RunAsk::Retry => {}
            }
        }
        for (request, ask, _) in std::mem::take(&mut run.asks.unsent) {
            tracing::debug!(
                %ask,
                %request,
                "the person's answer was kept, but the run ended first: nothing was sent"
            );
        }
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
        let cut_mid_turn = first_failed || run.turns_out > 0;
        rec.cut_mid_turn = cut_mid_turn;
        if !run.stopping.is_empty() {
            rec.state = SessionState::Stopped;
            rec.ended_at = Some(self.now());
            rec.queued_turn = None;
            rec.bridge_waits.clear();
            rec.question = None;
            let ended = self
                .end_run_answering(&rec, RunOutcome::Stopped, run.stopping)
                .await;
            return match ended {
                Ok(()) => After::Rest(rec),
                Err(_) => After::Lost,
            };
        }
        if let Some(end) = tools_lost {
            let failure = match end {
                crate::mcp::endpoint::End::NeverConnected => {
                    couldnt_start("armctl mcp did not connect in time")
                }
                crate::mcp::endpoint::End::Closed => Failure::ToolsLost,
            };
            return self.fail_run(rec, failure, true).await;
        }
        if let Some(e) = run.broken {
            return self
                .fail_run(
                    rec,
                    Failure::Error {
                        text: cut(&e.to_string(), MAX_FAILURE_CHARS),
                    },
                    true,
                )
                .await;
        }
        if let Some(open) = parking {
            return self.open_terminal(rec, open, true).await;
        }
        if !first_failed && rec.queued_turn.is_some() && rec.question.is_none() {
            rec.state = SessionState::Queued {
                why: Held::AtOnce,
                since: self.now(),
            };
            return match self.end_run(&rec, RunOutcome::Rested).await {
                Ok(()) => After::Again(rec),
                Err(_) => After::Lost,
            };
        }
        if cut_mid_turn {
            return self
                .fail_run(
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
                self.fail_run(rec, why, retry).await
            }
            last => {
                // The turn ended well: a second restart inside a later run is a new one.
                rec.resumed_after_restart = false;
                // A question waits on, the session needing you for it: the run's end
                // withdraws only its permission requests.
                if let Some(q) = &rec.question {
                    rec.state = SessionState::NeedsYou {
                        ask: Box::new(q.brief()),
                    };
                    return match self.end_run(&rec, RunOutcome::Rested).await {
                        Ok(()) => After::Rest(rec),
                        Err(_) => After::Lost,
                    };
                }
                // A request Claude Code withdrew as its turn ended, before this task read
                // that: the session works on, as the withdrawal would have moved it (a
                // session that needs you never rests).
                if matches!(rec.state, SessionState::NeedsYou { .. }) {
                    rec.state = SessionState::Working { doing: None };
                    if self.write(&rec).await.is_err() {
                        return After::Lost;
                    }
                }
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
                match self.end_run(&rec, RunOutcome::Rested).await {
                    Ok(()) => After::Rest(rec),
                    Err(_) => After::Lost,
                }
            }
        }
    }

    /// A run whose process started fails: its end and the Failed state in one write.
    async fn fail_run(&mut self, mut rec: SessionRecord, why: Failure, retry: bool) -> After {
        withdrawn(&mut rec);
        rec.state = SessionState::Failed { why, retry };
        rec.ended_at = Some(self.now());
        rec.running_since = None;
        match self.end_run(&rec, RunOutcome::Failed).await {
            Ok(()) => After::Rest(rec),
            Err(_) => After::Lost,
        }
    }

    /// Ends the run in the store, moving the session to `rec` in the same write: its
    /// permission requests still waiting are withdrawn. A store that fails is tried again
    /// until it takes it, every command meanwhile answered with its failure: the task never
    /// rests with its run open.
    async fn end_run(
        &mut self,
        rec: &SessionRecord,
        outcome: RunOutcome,
    ) -> Result<(), StoreError> {
        self.end_run_answering(rec, outcome, Vec::new()).await
    }

    /// [`Self::end_run`], answering `replies` once it has landed, or with its first failure.
    async fn end_run_answering(
        &mut self,
        rec: &SessionRecord,
        outcome: RunOutcome,
        replies: Vec<Reply>,
    ) -> Result<(), StoreError> {
        self.finish_run(Some(rec), outcome, replies).await
    }

    async fn finish_run(
        &mut self,
        rec: Option<&SessionRecord>,
        outcome: RunOutcome,
        mut replies: Vec<Reply>,
    ) -> Result<(), StoreError> {
        let at = self.now();
        let backoff = self.shared.parts.permissions.backoff;
        let mut episode = Episode::new("ending a run");
        let mut wait = backoff.first;
        let answer = |replies: &mut Vec<Reply>, r: Result<(), HostError>| {
            for tx in replies.drain(..) {
                let _ = tx.send(r.clone());
            }
        };
        loop {
            let ended = self
                .shared
                .parts
                .store
                .end_run(self.id.clone(), outcome, at, rec.cloned())
                .await;
            match ended {
                Ok(changes) => {
                    episode.landed();
                    answer(&mut replies, Ok(()));
                    // The session has its state: a transcript that can't take the entries
                    // loses them, not the run.
                    if let Err(e) = self.ended_asks(&changes.removed).await {
                        tracing::warn!(error = %e, "a run's ended asks couldn't be written");
                    }
                    return Ok(());
                }
                Err(e @ StoreError::Failed(_)) => {
                    episode.failed(&e);
                    answer(&mut replies, Err(HostError::Store(e.clone())));
                    let until = tokio::time::sleep(wait);
                    tokio::pin!(until);
                    loop {
                        tokio::select! {
                            () = &mut until => break,
                            Some(c) = self.rx.recv() => c.reply(Err(HostError::Store(e.clone()))),
                        }
                    }
                    wait = backoff.next(wait);
                }
                Err(e) => {
                    tracing::error!(error = %e, "a run's end was refused");
                    answer(&mut replies, Err(e.clone().into()));
                    return Err(e);
                }
            }
        }
    }

    /// A write the run needs was refused: it stops, and fails.
    async fn broke(&self, run: &mut Running, handle: &SessionHandle, e: StoreError) {
        if run.broken.is_none() {
            run.broken = Some(e);
            let _ = handle.stop().await;
        }
    }

    /// What the run's driver asks: each kept in the store before it is answered.
    async fn run_ask(
        &self,
        rec: &mut SessionRecord,
        run: &mut Running,
        a: RunAsk,
    ) -> Result<(), StoreError> {
        match a {
            RunAsk::Show(prompt, reply) => {
                let shown = self.show(rec, run, &prompt).await;
                match &shown {
                    Ok(_) => self.shared.show_failing.landed(),
                    Err(e) => self.shared.show_failing.failed(e),
                }
                let _ = reply.send(shown.as_ref().map(|_| ()).map_err(ToString::to_string));
                // The prompt waits in the store: the entries of what its move withdrew
                // follow.
                if let Ok(changes) = shown {
                    self.ended_asks(&changes.removed).await?;
                }
            }
            RunAsk::ByRule(prompt, reply) => {
                let kept = self.by_rule(run, &prompt).await;
                let _ = reply.send(());
                match kept {
                    Ok(row) => self.ended_asks(&[row]).await?,
                    // The call is allowed all the same: the rule allows it.
                    Err(e) => tracing::warn!(error = %e, "a rule's allow couldn't be kept"),
                }
            }
            RunAsk::Withdraw(id, Ended::Cancelled) => {
                if self.unsent(run, &id) {
                    return Ok(());
                }
                if let Some(i) = run.asks.by_prompt(&id)
                    && let Some(h) = run.asks.waiting.get_mut(i)
                {
                    h.withdrawing = Some(self.now());
                    let ask = h.ask.clone();
                    self.withdraw(rec, run, &ask).await?;
                }
            }
            // The run's end withdraws what waits, with its state; an expiry is the store's.
            RunAsk::Withdraw(id, Ended::RunEnded | Ended::Expired) => {
                self.unsent(run, &id);
            }
            RunAsk::Expire(id, reply) => {
                let expiry = self.expire(rec, run, &id).await;
                let _ = reply.send(expiry?);
            }
            RunAsk::Retry => {
                run.retry_due = false;
                let due: Vec<AskId> = run
                    .asks
                    .waiting
                    .iter()
                    .filter(|h| h.withdrawing.is_some())
                    .map(|h| h.ask.clone())
                    .collect();
                for ask in due {
                    self.withdraw(rec, run, &ask).await?;
                }
                // All landed: the next refusal is a new episode, and waits the first wait.
                if !run.retry_due {
                    run.retry_wait = self.shared.parts.permissions.backoff.first;
                }
            }
            RunAsk::Question(a, key, reply) => {
                let (asked, entries) = self.ask_question(rec, run, &a, &key).await;
                let _ = reply.send(asked);
                entries?;
            }
            RunAsk::Bridge(a, key, reply) => {
                self.bridge_request(rec, &run.served, *a, key, reply).await
            }
        }
        Ok(())
    }

    /// The agent's `ask_user`: kept as the session's question, needing you for it (or, when
    /// a permission request already has it needing you, beside that), before the agent is
    /// told it asked. One question at a time; the same call again is the first question.
    /// Answers the tool's result, and the transcript's failure apart.
    async fn ask_question(
        &self,
        rec: &mut SessionRecord,
        run: &mut Running,
        a: &AskUser,
        key: &CallKey,
    ) -> (ToolResult<Done>, Result<(), StoreError>) {
        let question = match question_of(a) {
            Ok(q) => q,
            Err(e) => return (Err(e), Ok(())),
        };
        let store = &self.shared.parts.store;
        let key = format!("{}:{}", run.ledger.as_str(), key.as_str());
        let unavailable = |e: &StoreError| {
            tracing::warn!(error = %e, "the agent's question couldn't be kept");
            Err(ToolError::Unavailable)
        };
        // A copy naming an ask that has ended is no question: the store's row decides.
        if let Some(q) = &rec.question
            && q.key != key
        {
            match store.ask_row(q.id.clone()).await {
                Ok(Some(row)) if row.state.needs_you() => {
                    let words = Data::from(serde_json::json!([ONE_QUESTION]));
                    return (Err(ToolError::Refused(words)), Ok(()));
                }
                Ok(_) => {}
                Err(e) => return (unavailable(&e), Ok(())),
            }
        }
        let id = match store.new_ask_id() {
            Ok(id) => id,
            Err(e) => return (unavailable(&e), Ok(())),
        };
        let asked_at = self.now();
        let waiting = WaitingQuestion {
            id: id.clone(),
            key: key.clone(),
            question: question.clone(),
            asked_at,
        };
        let mut next = rec.clone();
        next.question = Some(waiting.clone());
        let named_ended = rec.question.as_ref().is_some_and(
            |q| matches!(&rec.state, SessionState::NeedsYou { ask } if ask.id == q.id),
        );
        if !matches!(rec.state, SessionState::NeedsYou { .. }) || named_ended {
            next.state = SessionState::NeedsYou {
                ask: Box::new(waiting.brief()),
            };
        }
        let saved = store
            .ask(
                NewAsk {
                    id: id.clone(),
                    session: rec.id.clone(),
                    key,
                    what: AskWhat::Question(question),
                    rule: None,
                    asked_at,
                    by_rule: false,
                },
                Some(next.clone()),
            )
            .await;
        let saved = match saved {
            Ok(s) => s,
            Err(e) => return (unavailable(&e), Ok(())),
        };
        // The same call again: what the first is now.
        if saved.ask.id != id {
            let done = match &saved.ask.state {
                AskState::Waiting => Ok(Done {
                    words: DoneWords::Asked,
                    data: Data::from(serde_json::json!({"ask": saved.ask.id})),
                }),
                AskState::Answered {
                    answer: Answer::Question(a),
                    ..
                } => Ok(Done {
                    words: DoneWords::AnswerCame,
                    data: Data::from(serde_json::json!({"answer": a})),
                }),
                _ => Err(ToolError::Refused(Data::from(serde_json::json!([
                    "That question has ended without an answer."
                ])))),
            };
            return (done, Ok(()));
        }
        *rec = next;
        run.asks.question = Some(run.asks.next_order());
        let entries = self.ended_asks(&saved.changes.removed).await;
        (
            Ok(Done {
                words: DoneWords::Asked,
                data: Data::from(serde_json::json!({"ask": id})),
            }),
            entries,
        )
    }

    /// The agent's `bridge_request`: its wait kept in the record, then the daemon asked on a
    /// task of its own. Retrying a pending call shares its request id. The last
    /// failure withdraws the wait only if no attempt succeeded, even if the
    /// originating run has already exited.
    async fn bridge_request(
        &self,
        rec: &mut SessionRecord,
        served: &HostRun,
        a: BridgeRequest,
        key: CallKey,
        reply: tokio::sync::oneshot::Sender<ToolResult<Done>>,
    ) {
        let k = key.as_str().to_owned();
        let daemon = self.shared.tools.daemon();
        let wait = if let Some(wait) = rec.bridge_waits.iter().find(|w| w.key == k) {
            wait.clone()
        } else {
            let refusal = if rec.bridge_waits.len() >= MAX_BRIDGE_WAITS {
                Some(TOO_MANY_REQUESTS)
            } else if !rec.room_to_hold(NOTICE_BYTES) {
                Some("The next turn is full. Wait for it before asking for more.")
            } else {
                None
            };
            if let Some(reason) = refusal {
                let words = Data::from(serde_json::json!([reason]));
                let _ = reply.send(Err(ToolError::Refused(words)));
                return;
            }
            let mut next = rec.clone();
            let Ok(request) = daemon.new_request() else {
                let _ = reply.send(Err(ToolError::Unavailable));
                return;
            };
            let wait = BridgeWait {
                request,
                key: k,
                bridge: a.bridge.clone(),
                kind: a.kind.clone(),
            };
            next.bridge_waits.push(wait.clone());
            if let Err(e) = self.write(&next).await {
                tracing::warn!(error = %e, "a bridge request's wait couldn't be kept");
                let _ = reply.send(Err(ToolError::Unavailable));
                return;
            }
            *rec = next;
            self.shared.submissions().insert(wait.request.clone(), 0);
            wait
        };
        let shared = self.shared.clone();
        if let Some(n) = shared.submissions().get_mut(&wait.request) {
            *n += 1;
        }
        let served = served.clone();
        shared.sending.fetch_add(1, Ordering::SeqCst);
        let counted = Sending(shared.clone());
        tokio::spawn(async move {
            let _counted = counted;
            let mut closing = shared.closing.subscribe();
            let submit = async {
                let sent = daemon
                    .bridge_request(&served, key, wait.request.clone(), a)
                    .await;
                let withdraw = {
                    let mut map = shared.submissions();
                    if sent.is_ok() {
                        map.remove(&wait.request);
                        false
                    } else if let Some(n) = map.get_mut(&wait.request) {
                        *n -= 1;
                        *n == 0
                    } else {
                        false
                    }
                };
                if withdraw {
                    let host = super::Host(shared);
                    while let Err(HostError::Busy) = host
                        .command(&served.session, |r| Cmd::Bridge(wait.clone(), None, r))
                        .await
                    {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                }
                let _ = reply.send(sent);
            };
            tokio::select! {
                _ = closing.wait_for(|stop| *stop) => {}
                _ = submit => {}
            }
        });
    }

    /// Recheck in the session task. Another retry may have been accepted
    /// between the last failure and this command.
    fn resolve(&self, rec: &SessionRecord, wait: &BridgeWait, answer: bool) -> Option<usize> {
        let mut map = self.shared.submissions();
        if !answer && map.get(&wait.request) != Some(&0) {
            return None;
        }
        let index = rec.bridge_waits.iter().position(|w| w == wait);
        if !answer || index.is_some() {
            map.remove(&wait.request);
        }
        index
    }

    /// Keeps the prompt as an ask that waits, the session needing you: for it, or, when it
    /// already needs you, still for the ask it named, this one waiting beside it.
    async fn show(
        &self,
        rec: &mut SessionRecord,
        run: &mut Running,
        prompt: &Prompt,
    ) -> Result<AskChanges, StoreError> {
        let store = &self.shared.parts.store;
        let id = store.new_ask_id()?;
        let brief = AskBrief {
            id: id.clone(),
            what: prompt.ask_what(),
        };
        let next = (!matches!(rec.state, SessionState::NeedsYou { .. })).then(|| {
            let mut next = rec.clone();
            next.state = SessionState::NeedsYou {
                ask: Box::new(brief.clone()),
            };
            next
        });
        let saved = store
            .ask(
                NewAsk {
                    id: id.clone(),
                    session: rec.id.clone(),
                    key: format!("{}:{}", run.ledger.as_str(), prompt.id.request),
                    what: brief.what.clone(),
                    rule: prompt.rule_json(),
                    asked_at: prompt.asked_at,
                    by_rule: false,
                },
                next.clone(),
            )
            .await?;
        // A key asked before is the same request again: never shown twice.
        if saved.ask.id != id {
            return Err(StoreError::Conflict("the request was asked before".into()));
        }
        if let Some(n) = next {
            *rec = n;
        }
        let order = run.asks.next_order();
        run.asks.waiting.push_back(HeldAsk {
            ask: id,
            prompt: prompt.id.clone(),
            brief,
            order,
            withdrawing: None,
        });
        Ok(saved.changes)
    }

    /// Keeps a rule's allow as an ask answered by it: never waiting, never shown.
    async fn by_rule(&self, run: &Running, prompt: &Prompt) -> Result<AskRow, StoreError> {
        let store = &self.shared.parts.store;
        let id = store.new_ask_id()?;
        let saved = store
            .ask(
                NewAsk {
                    id,
                    session: self.id.clone(),
                    key: format!("{}:{}", run.ledger.as_str(), prompt.id.request),
                    what: prompt.ask_what(),
                    rule: prompt.rule_json(),
                    asked_at: prompt.asked_at,
                    by_rule: true,
                },
                None,
            )
            .await?;
        Ok(saved.ask)
    }

    /// Claude Code withdrew the ask: the store takes it with the session's next state, or it
    /// is tried again. Answers the run's write failures.
    async fn withdraw(
        &self,
        rec: &mut SessionRecord,
        run: &mut Running,
        ask: &AskId,
    ) -> Result<(), StoreError> {
        let Some(at) = run
            .asks
            .by_ask(ask)
            .and_then(|i| run.asks.waiting.get(i))
            .and_then(|h| h.withdrawing)
        else {
            return Ok(());
        };
        let next = moved_off(rec, &run.asks, ask);
        match self
            .shared
            .parts
            .store
            .withdraw_ask(ask.clone(), at, next.clone())
            .await
        {
            Ok(saved) => {
                run.withdrawing.landed();
                self.settled(rec, run, &saved.ask, next, &saved.changes.removed)
                    .await
            }
            Err(e) => {
                run.withdrawing.failed(&e);
                self.retry_later(run);
                Ok(())
            }
        }
    }

    /// The bound passed on the prompt: what the store holds of it decides.
    async fn expire(
        &self,
        rec: &mut SessionRecord,
        run: &mut Running,
        id: &PromptId,
    ) -> Result<Expiry, StoreError> {
        // Answered in the store as the timer took it from the book: that answer is sent.
        if let Some(at) = run.asks.unsent.iter().position(|u| u.0 == id.request) {
            let (_, _, c) = run.asks.unsent.remove(at);
            return Ok(Expiry::Answered(c));
        }
        let Some(h) = run.asks.by_prompt(id).and_then(|i| run.asks.waiting.get(i)) else {
            return Ok(Expiry::Gone);
        };
        if h.withdrawing.is_some() {
            return Ok(Expiry::Gone);
        }
        let ask = h.ask.clone();
        let next = moved_off(rec, &run.asks, &ask);
        match self
            .shared
            .parts
            .store
            .expire_ask(ask, self.now(), next.clone())
            .await
        {
            Ok(saved) => {
                run.expiring.landed();
                let expiry = expiry_of(&saved.ask);
                self.settled(rec, run, &saved.ask, next, &saved.changes.removed)
                    .await?;
                Ok(expiry)
            }
            Err(e) => {
                run.expiring.failed(&e);
                Ok(Expiry::Failed)
            }
        }
    }

    /// After a store call on `row`'s ask: once it no longer waits, the session is in `next`
    /// and the asks that ended are out of the run's, and into the transcript.
    async fn settled(
        &self,
        rec: &mut SessionRecord,
        run: &mut Running,
        row: &AskRow,
        next: Option<SessionRecord>,
        removed: &[AskRow],
    ) -> Result<(), StoreError> {
        if row.state.needs_you() {
            return Ok(());
        }
        // Moved only by the call that ended it: a later one changes nothing.
        if removed.iter().any(|r| r.id == row.id)
            && let Some(n) = next
        {
            *rec = n;
        }
        run.asks.forget(std::slice::from_ref(row));
        run.asks.forget(removed);
        self.ended_asks(removed).await
    }

    /// A store call to try again, once its wait is over: 5 s, doubling to 60 s.
    fn retry_later(&self, run: &mut Running) {
        if run.retry_due {
            return;
        }
        run.retry_due = true;
        let wait = run.retry_wait;
        run.retry_wait = self.shared.parts.permissions.backoff.next(wait);
        let tx = run.ask_tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(wait).await;
            let _ = tx.send(RunAsk::Retry);
        });
    }

    /// Claude Code no longer waits on a request whose answer the store took: nothing was
    /// sent, and the debug log says so. `false` when it wasn't one.
    fn unsent(&self, run: &mut Running, id: &PromptId) -> bool {
        let Some(at) = run.asks.unsent.iter().position(|u| u.0 == id.request) else {
            return false;
        };
        let (request, ask, _) = run.asks.unsent.remove(at);
        tracing::debug!(
            %ask,
            %request,
            "the person's answer was kept, but Claude Code had withdrawn the request: nothing was sent"
        );
        true
    }

    /// The person's answer: kept in the store with the session's next state, then sent to
    /// Claude Code. Once the store has taken it, the answer stands: a transcript that
    /// refuses its entry breaks the run, given back here.
    async fn answer(
        &self,
        rec: &mut SessionRecord,
        run: &mut Running,
        ask: &AskId,
        c: PermissionChoice,
        at: Timestamp,
    ) -> Result<Option<StoreError>, HostError> {
        let Some(i) = run.asks.by_ask(ask) else {
            return self.ended_ask(ask).await.map(|()| None);
        };
        if let Some(at) = run.asks.waiting.get(i).and_then(|h| h.withdrawing) {
            return Err(HostError::AskEnded {
                state: AskState::Withdrawn { at },
            });
        }
        let decided = choice(&c)?;
        let next = moved_off(rec, &run.asks, ask).unwrap_or_else(|| rec.clone());
        let saved = self
            .shared
            .parts
            .store
            .answer_ask(ask.clone(), Answer::Permission(c), at, next.clone())
            .await?;
        *rec = next;
        let Some(held) = run.asks.waiting.remove(i) else {
            return Ok(None);
        };
        run.asks.forget(&saved.changes.removed);
        // Only now, with the store holding it: Claude Code hears exactly what it holds.
        match run.perms.decide(&held.prompt, decided.clone()) {
            Ok(()) => {}
            // The timer took it as the bound passed (its expiry finds this answer and sends
            // it), or Claude Code withdrew it (nothing is sent).
            Err(DecideError::NotWaiting(_) | DecideError::NoRule(_)) => {
                run.asks
                    .unsent
                    .push((held.prompt.request.clone(), held.ask.clone(), decided));
            }
        }
        Ok(self.ended_asks(&saved.changes.removed).await.err())
    }

    /// Your answer to the run's question while its process runs: kept with the session's
    /// next state (the oldest ask still waiting, or working), then the run's next message,
    /// with what was held for it. Once the store has it, the answer stands: a transcript
    /// that refuses its entry breaks the run, given back here.
    async fn answer_question(
        &self,
        rec: &mut SessionRecord,
        run: &mut Running,
        handle: &SessionHandle,
        ask: &AskId,
        a: QuestionAnswer,
        at: Timestamp,
    ) -> Result<Option<StoreError>, HostError> {
        let Some(q) = rec.question.clone().filter(|q| &q.id == ask) else {
            return self.ended_ask(ask).await.map(|()| None);
        };
        let turn = answer_turn(rec, &q.question, &a)?;
        let mut next = moved_off(rec, &run.asks, ask).unwrap_or_else(|| rec.clone());
        // Once input is closed the answer and its place after any
        // unsent messages can be kept in the same transaction.
        let to_send = if run.closing {
            hold(&mut next, turn);
            None
        } else {
            Some(joined(next.queued_turn.take(), turn))
        };
        let saved = self
            .shared
            .parts
            .store
            .answer_ask(ask.clone(), Answer::Question(a), at, next.clone())
            .await?;
        *rec = next;
        run.asks.forget(&saved.changes.removed);
        let failed = match to_send {
            Some(turn) => self.send_or_hold(rec, run, handle, turn).await.err(),
            None => None,
        };
        Ok(failed.or(self.ended_asks(&saved.changes.removed).await.err()))
    }

    /// Your answer to the question a session at rest waits on: kept with the session queued
    /// at once, its turn the answer after what was held for it, in one write; then it runs.
    async fn answer_at_rest(
        &mut self,
        rec: SessionRecord,
        ask: &AskId,
        a: QuestionAnswer,
        at: Timestamp,
        reply: Reply,
    ) -> Option<SessionRecord> {
        let Some(q) = rec.question.clone().filter(|q| &q.id == ask) else {
            let _ = reply.send(self.ended_ask(ask).await);
            return Some(rec);
        };
        let turn = match answer_turn(&rec, &q.question, &a) {
            Ok(t) => t,
            Err(e) => {
                let _ = reply.send(Err(e));
                return Some(rec);
            }
        };
        let mut next = rec.clone();
        next.question = None;
        hold(&mut next, turn);
        next.state = SessionState::Queued {
            why: Held::AtOnce,
            since: self.now(),
        };
        next.ended_at = None;
        let saved = self
            .shared
            .parts
            .store
            .answer_ask(ask.clone(), Answer::Question(a), at, next.clone())
            .await;
        match saved {
            Ok(saved) => {
                let _ = reply.send(Ok(()));
                // The session has its state: a transcript that refuses the entry loses it.
                if let Err(e) = self.ended_asks(&saved.changes.removed).await {
                    tracing::warn!(error = %e, "an answered question's entry couldn't be written");
                }
                self.run(next, None).await
            }
            Err(e) => {
                let _ = reply.send(Err(e.into()));
                Some(rec)
            }
        }
    }

    /// A bridge's answer while the process runs: held for your answer while a question
    /// waits, else the run's next message (or the next run's, once its input is closed).
    /// The record loses the wait first.
    async fn bridge_in_run(
        &self,
        rec: &mut SessionRecord,
        run: &mut Running,
        handle: &SessionHandle,
        key: &BridgeWait,
        data: Option<&Data>,
    ) -> Result<(), HostError> {
        let Some(i) = self.resolve(rec, key, data.is_some()) else {
            tracing::debug!(
                request = %key.request,
                "a bridge answer the session doesn't wait on: nothing changes"
            );
            return Ok(());
        };
        let mut next = rec.clone();
        let wait = next.bridge_waits.remove(i);
        let Some(data) = data else {
            self.save(&next).await?;
            *rec = next;
            return Ok(());
        };
        let destination = if next.question.is_some() {
            Destination::Held
        } else {
            Destination::Next
        };
        let turn = bridge_turn(&next, &wait, data, destination);
        if next.question.is_some() || run.closing || next.queued_turn.is_some() {
            hold(&mut next, turn);
            self.save(&next).await?;
            *rec = next;
            return Ok(());
        }
        self.save(&next).await?;
        *rec = next;
        self.send_or_hold(rec, run, handle, turn).await?;
        Ok(())
    }

    /// A bridge's answer to a session with no process: it runs again with the answer as its
    /// turn, or, needing you or live, holds it for its next run.
    async fn bridge_at_rest(
        &mut self,
        mut rec: SessionRecord,
        key: &BridgeWait,
        data: Option<&Data>,
        reply: Reply,
    ) -> Option<SessionRecord> {
        if let Some(data) = data
            && matches!(rec.state, SessionState::Idle | SessionState::Done { .. })
        {
            if let Some(i) = self.resolve(&rec, key, true) {
                let wait = rec.bridge_waits.remove(i);
                let turn = bridge_turn(&rec, &wait, data, Destination::Next);
                hold(&mut rec, turn);
                return self.run(rec, Some(reply)).await;
            }
            let _ = reply.send(Ok(()));
            return Some(rec);
        }
        let result = self.held_bridge(&mut rec, key, data).await;
        let ok = result.is_ok();
        let _ = reply.send(result);
        ok.then_some(rec)
    }

    /// A press on its pins to a session with no process: it runs again with the press as its
    /// turn, or, needing you, live or queued, holds it for its next run. One that has ended
    /// isn't told (M9-pins-rest).
    async fn press_at_rest(
        &mut self,
        mut rec: SessionRecord,
        told: &PinTold,
        reply: Reply,
    ) -> Option<SessionRecord> {
        if told.given(&rec) {
            let _ = reply.send(Ok(()));
            return Some(rec);
        }
        match rec.state {
            SessionState::Idle => {
                let turn = match told.turn(&rec) {
                    Ok(t) if rec.holds(&t) && Destination::Next.fits(&rec, &t) => t,
                    Ok(_) => {
                        let _ = reply.send(Err(HostError::Full));
                        return Some(rec);
                    }
                    Err(e) => {
                        let _ = reply.send(Err(e));
                        return Some(rec);
                    }
                };
                give_press(&mut rec, turn, told.seq);
                self.run(rec, Some(reply)).await
            }
            SessionState::Done { .. } | SessionState::Failed { .. } | SessionState::Stopped => {
                let _ = reply.send(Err(HostError::Ended));
                Some(rec)
            }
            _ => {
                let result = self.hold_press(&mut rec, told).await;
                let keep = !matches!(result, Err(HostError::Store(_)));
                let _ = reply.send(result);
                keep.then_some(rec)
            }
        }
    }

    /// A press held for the session's next run, saved with what it was given.
    pub(super) async fn hold_press(
        &self,
        rec: &mut SessionRecord,
        told: &PinTold,
    ) -> Result<(), HostError> {
        let mut next = rec.clone();
        held_press(&mut next, told)?;
        if next != *rec {
            self.save(&next).await?;
            *rec = next;
        }
        Ok(())
    }

    /// A press while the process runs: held for your answer while it needs you, else the
    /// run's next message (or the next run's, once its input is closed). The record says it
    /// was given before it is sent.
    async fn press_in_run(
        &self,
        rec: &mut SessionRecord,
        run: &mut Running,
        handle: &SessionHandle,
        told: &PinTold,
    ) -> Result<(), HostError> {
        if told.given(rec) {
            return Ok(());
        }
        if rec.question.is_some()
            || matches!(rec.state, SessionState::NeedsYou { .. })
            || run.closing
            || rec.queued_turn.is_some()
        {
            return self.hold_press(rec, told).await;
        }
        let turn = told.turn(rec)?;
        if !rec.holds(&turn) || !Destination::Next.fits(rec, &turn) {
            return Err(HostError::Full);
        }
        let mut next = rec.clone();
        next.pressed_through = Some(rec.pressed_through.map_or(told.seq, |g| g.max(told.seq)));
        self.save(&next).await?;
        *rec = next;
        self.send_or_hold(rec, run, handle, turn).await?;
        Ok(())
    }

    /// A held answer never starts a driver. Keep the old wait on a failed save.
    async fn held_bridge(
        &self,
        rec: &mut SessionRecord,
        key: &BridgeWait,
        data: Option<&Data>,
    ) -> Result<(), HostError> {
        let Some(i) = self.resolve(rec, key, data.is_some()) else {
            return Ok(());
        };
        let mut next = rec.clone();
        let wait = next.bridge_waits.remove(i);
        if let Some(data) = data {
            let turn = bridge_turn(&next, &wait, data, Destination::Held);
            hold(&mut next, turn);
        }
        self.save(&next).await?;
        *rec = next;
        Ok(())
    }

    /// The record is the single ordered queue for a closing or broken
    /// input. Never let later turns overtake an unsent one. A successful
    /// send leaves nothing for a restart to send again.
    async fn send_or_hold(
        &self,
        rec: &mut SessionRecord,
        run: &mut Running,
        handle: &SessionHandle,
        turn: Turn,
    ) -> Result<(), StoreError> {
        if !run.closing && rec.queued_turn.is_none() && handle.send(turn.text.clone()).await.is_ok()
        {
            run.turns_out += 1;
        } else {
            let mut next = rec.clone();
            hold(&mut next, turn);
            self.write(&next).await?;
            *rec = next;
        }
        Ok(())
    }

    async fn message(
        &self,
        rec: &mut SessionRecord,
        run: &mut Running,
        handle: &SessionHandle,
        text: String,
        entry: oneshot::Sender<Entry>,
    ) -> Result<(), HostError> {
        let turn = Turn::you(text);
        if !rec.holds(&turn) || !Destination::Next.fits(rec, &turn) {
            return Err(HostError::Full);
        }
        self.append_message(&turn.text, entry).await?;
        self.send_or_hold(rec, run, handle, turn).await?;
        Ok(())
    }

    async fn hold_more(
        &self,
        rec: &mut SessionRecord,
        turn: Turn,
        through: i64,
    ) -> Result<(), HostError> {
        if !rec.holds(&turn) || !Destination::Next.fits(rec, &turn) {
            return Err(HostError::Full);
        }
        let mut next = rec.clone();
        give(&mut next, turn, through);
        self.save(&next).await?;
        *rec = next;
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
        // Save held events with their cursor, including while a question waits.
        if rec.question.is_some() || run.closing || rec.queued_turn.is_some() {
            return self.hold_more(rec, turn, through).await;
        }
        if !rec.holds(&turn) || !Destination::Next.fits(rec, &turn) {
            return Err(HostError::Full);
        }
        let mut next = rec.clone();
        next.given_through = Some(rec.given_through.map_or(through, |g| g.max(through)));
        self.save(&next).await?;
        *rec = next;
        self.send_or_hold(rec, run, handle, turn).await?;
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
                    self.write(rec).await?;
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
                // A call beside a waiting request leaves the session needing you: moving it
                // would withdraw the request in the store while Claude Code waits on it.
                if !matches!(rec.state, SessionState::NeedsYou { .. }) {
                    rec.state = SessionState::Working {
                        doing: Some(Box::new(call)),
                    };
                }
                self.write(rec).await?;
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
                    if !matches!(rec.state, SessionState::NeedsYou { .. }) {
                        rec.state = SessionState::Working {
                            doing: run.tools.last().map(|t| Box::new(t.2.clone())),
                        };
                    }
                    self.write(rec).await?;
                }
            }
            AgentEvent::Compacted {
                trigger,
                pre_tokens,
                post_tokens,
                duration_ms: _,
            } => {
                let summary = match (pre_tokens, post_tokens) {
                    (Some(pre), Some(post)) => {
                        Some(format!("Compacted ({trigger}): {pre} → {post} tokens"))
                    }
                    _ => Some(format!("Compacted ({trigger})")),
                };
                self.append(EntryWhat::Compacted { summary }).await?;
            }
            AgentEvent::Result(r) => {
                run.turns_out = run.turns_out.saturating_sub(1);
                // Claude Code's total is cumulative across resumes and `/compact`; guard so it
                // never decreases.
                if let Some(c) = r.cost_usd.and_then(micros) {
                    rec.record_cost_micros(c);
                    self.write(rec).await?;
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
