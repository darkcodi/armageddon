//! The MemoryStore's asks, runs and rules: core's rules (crates/core's `store/agents/asks.rs`,
//! `runs.rs` and `sessions.rs`'s `save_in`), kept here so the host's tests run against them.
//!
//! - A session's waiting asks wait on it needing you: NeedsYou names one of them, and moving
//!   off NeedsYou withdraws every one, in the same write.
//! - An answer, a withdrawal and an expiry change an ask only while it waits: the first wins.
//!   A later answer is `AskEnded`; a later withdrawal or expiry changes nothing.
//! - Ending the ask a session names needs the session's next record in the same call.
//! - A run's end withdraws its permission requests; a question waits on, and never expires.

use armageddon_proto::local_api::agents::SessionState;
use armageddon_proto::local_api::agents::asks::{
    Answer, AnswerPermission, AnswerQuestion, AskRow, AskState, AskWhat, PermissionChoice,
    QuestionAnswer,
};
use armageddon_proto::local_api::ids::{AskId, WorkstreamId};
use armageddon_proto::local_api::workstreams::WorkstreamTitle;
use armageddon_proto::time::Timestamp;

use super::super::store::{
    AskChanges, AskSaved, HostSessionId, Interrupted, MAX_ASK_KEY_BYTES, MAX_RULE_BYTES, NewAsk,
    RunOutcome, SessionRecord, StoreError, agent_role,
};
use super::{Inner, Write};
use crate::mcp::RunRef;
use crate::model::Role;

impl super::MemoryStore {
    /// Private provenance for a writer double, absent from the public row.
    pub fn ask_key(&self, id: &AskId) -> Option<String> {
        let g = self.lock();
        g.ask_at(id).map(|i| g.asks[i].key.clone())
    }
}

/// A run id, in bytes.
const MAX_RUN_BYTES: usize = 128;

/// A run, as the store keeps it.
#[derive(Debug, Clone, PartialEq)]
pub struct RunRow {
    pub session: HostSessionId,
    pub n: u32,
    pub run: RunRef,
    pub started_at: Timestamp,
    pub ended_at: Option<Timestamp>,
    pub outcome: Option<RunOutcome>,
}

/// An ask, as the store keeps it.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct AskRec {
    id: AskId,
    session: HostSessionId,
    /// Its run's index in `runs`.
    run: usize,
    key: String,
    what: AskWhat,
    rule: Option<String>,
    asked_at: Timestamp,
    state: AskState,
}

impl AskRec {
    fn is_permission(&self) -> bool {
        matches!(self.what, AskWhat::Permission(_))
    }

    fn waits(&self) -> bool {
        self.state.needs_you()
    }
}

/// A rule "Always allow" made.
#[derive(Debug, Clone, PartialEq)]
pub struct RuleRow {
    pub workstream: WorkstreamId,
    pub role: Role,
    pub rule: String,
    pub made_at: Timestamp,
    pub ask: AskId,
}

fn invalid(what: &str, why: impl std::fmt::Display) -> StoreError {
    StoreError::Invalid(format!("{what}: {why}"))
}

fn conflict(why: impl Into<String>) -> StoreError {
    StoreError::Conflict(why.into())
}

impl Inner {
    /// The ask as the Inbox and its session show it.
    pub(super) fn row(&self, a: &AskRec) -> AskRow {
        let session = self.sessions.get(&a.session);
        let mut row = AskRow {
            id: a.id.clone(),
            session: a.session.clone(),
            role: agent_role(session.map_or(Role::Assistant, |s| s.setup.role)),
            workstream: session.and_then(|s| s.setup.workstream.clone()).map(|id| {
                WorkstreamTitle {
                    title: id.as_str().to_owned(),
                    id,
                }
            }),
            asked_at: a.asked_at,
            what: a.what.clone(),
            needs_you: a.waits(),
            state: a.state.clone(),
        };
        row.fit();
        row
    }

    fn ask_at(&self, id: &AskId) -> Option<usize> {
        self.asks.iter().position(|a| &a.id == id)
    }

    fn open_run(&self, session: &HostSessionId) -> Option<usize> {
        self.runs
            .iter()
            .position(|r| &r.session == session && r.ended_at.is_none())
    }

    /// Ends the waiting ask `i` at `at`, or its asking if later; answers its row.
    fn end(&mut self, i: usize, state: impl FnOnce(Timestamp) -> AskState, at: Timestamp) {
        if let Some(a) = self.asks.get_mut(i)
            && a.waits()
        {
            a.state = state(at.max(a.asked_at));
        }
    }

    fn end_row(
        &mut self,
        i: usize,
        state: impl FnOnce(Timestamp) -> AskState,
        at: Timestamp,
    ) -> AskRow {
        self.end(i, state, at);
        self.row(&self.asks[i].clone())
    }

    /// Withdraws each waiting ask `which` picks, at `at`: the asks that leave the Inbox.
    fn withdraw_where(&mut self, which: impl Fn(&AskRec) -> bool, at: Timestamp) -> Vec<AskRow> {
        let picked: Vec<usize> = (0..self.asks.len())
            .filter(|&i| self.asks[i].waits() && which(&self.asks[i]))
            .collect();
        picked
            .into_iter()
            .map(|i| self.end_row(i, |at| AskState::Withdrawn { at }, at))
            .collect()
    }

    /// Whether `ask` is one of the session's waiting asks: what NeedsYou may name.
    fn waits_on(&self, session: &HostSessionId, ask: &AskId) -> bool {
        self.asks
            .iter()
            .any(|a| &a.id == ask && &a.session == session && a.waits())
    }

    /// Writes `r`, checked as core's `save_in`: NeedsYou names a waiting ask of its own, and
    /// moving off NeedsYou withdraws every waiting ask of the session. Answers those.
    pub(super) fn save_in(
        &mut self,
        r: &SessionRecord,
        at: Timestamp,
    ) -> Result<Vec<AskRow>, StoreError> {
        r.check_incident_marker(self.incidents.contains(&r.id))?;
        if r.ended_at.is_some() != r.state.ended() {
            return Err(invalid("ended_at", "set exactly when the state has ended"));
        }
        if r.running_since.is_some()
            && !matches!(
                r.state,
                SessionState::Working { .. } | SessionState::NeedsYou { .. }
            )
        {
            return Err(invalid(
                "running_since",
                "only while working, or needing you with its process alive",
            ));
        }
        let before = self.sessions.get(&r.id);
        if !allowed(before.map(|w| &w.state), &r.state) {
            return Err(conflict(format!(
                "a session {} can't become {}",
                before.map_or("not yet made", |w| name(&w.state)),
                name(&r.state)
            )));
        }
        if let Some(w) = before {
            let fixed = [
                ("role", w.setup.role == r.setup.role),
                ("workstream", w.setup.workstream == r.setup.workstream),
                ("thread", w.setup.thread == r.setup.thread),
                ("proposes", w.setup.proposes == r.setup.proposes),
                ("cwd", w.setup.cwd == r.setup.cwd),
                ("claude", w.claude == r.claude),
                ("started_at", w.started_at == r.started_at),
            ];
            if let Some((field, _)) = fixed.iter().find(|(_, same)| !same) {
                return Err(conflict(format!("a session's {field} never changes")));
            }
        }
        let was = before.map(|w| w.state.clone());
        if let SessionState::NeedsYou { ask } = &r.state
            && (was.is_none() || !self.waits_on(&r.id, &ask.id))
        {
            return Err(conflict(format!(
                "a session needs you for an ask of its own that waits, and {} doesn't",
                ask.id
            )));
        }
        // The host's own rule, beside core's: the record's question is a copy of a waiting
        // ask of its own, named only while it needs you.
        if let Some(q) = &r.question
            && (!matches!(r.state, SessionState::NeedsYou { .. })
                || !self.asks.iter().any(|a| {
                    a.session == r.id
                        && a.id == q.id
                        && a.waits()
                        && q.matches(&a.key, &a.what, a.asked_at)
                }))
        {
            return Err(conflict(format!(
                "the record's question {} isn't a waiting ask of a session that needs you",
                q.id
            )));
        }
        if let Some(thread) = &r.setup.thread {
            // One current drafter per thread, as core's unique index keeps it.
            if self.current(r)
                && let Some(current) = self.drafter_of(thread)
                && current != r.id
            {
                return Err(StoreError::DrafterBusy { current });
            }
        }
        self.log.push(Write::Saved(Box::new(r.clone())));
        self.sessions.insert(r.id.clone(), r.clone());
        let moved_off = matches!(was, Some(SessionState::NeedsYou { .. }))
            && !matches!(r.state, SessionState::NeedsYou { .. });
        Ok(if moved_off {
            let id = r.id.clone();
            self.withdraw_where(|a| a.session == id, at)
        } else {
            Vec::new()
        })
    }

    /// Before a call that ended an ask commits: a session that needs you names an ask of its
    /// own that still waits.
    fn names_a_waiting_ask(&self, session: &HostSessionId) -> Result<(), StoreError> {
        if let Some(q) = self.sessions.get(session).and_then(|s| s.question.as_ref())
            && !self.waits_on(session, &q.id)
        {
            return Err(conflict(format!(
                "the record's question {} has ended: move the session in the same call",
                q.id
            )));
        }
        match self.sessions.get(session).map(|s| &s.state) {
            Some(SessionState::NeedsYou { ask }) if !self.waits_on(session, &ask.id) => {
                Err(conflict(format!(
                    "the session needs you for {}: move the session in the same call",
                    ask.id
                )))
            }
            _ => Ok(()),
        }
    }

    /// After a call: a waiting ask waits on a session that needs you.
    fn needs_you(&self, session: &HostSessionId) -> Result<(), StoreError> {
        match self.sessions.get(session).map(|s| &s.state) {
            Some(SessionState::NeedsYou { .. }) => Ok(()),
            _ => Err(conflict("an ask waits only on a session that needs you")),
        }
    }

    pub(super) fn start_run(
        &mut self,
        session: &HostSessionId,
        run: &RunRef,
        at: Timestamp,
    ) -> Result<u32, StoreError> {
        if run.0.is_empty() || run.0.len() > MAX_RUN_BYTES {
            return Err(invalid("run", format!("1 to {MAX_RUN_BYTES} bytes")));
        }
        if !self.sessions.contains_key(session) {
            return Err(StoreError::NotFound("session"));
        }
        if self.open_run(session).is_some() {
            return Err(conflict("a run of this session is under way"));
        }
        if self.runs.iter().any(|r| &r.run == run) {
            return Err(conflict("that run id was given before"));
        }
        let n = self
            .runs
            .iter()
            .filter(|r| &r.session == session)
            .map(|r| r.n)
            .max()
            .unwrap_or(0)
            + 1;
        self.runs.push(RunRow {
            session: session.clone(),
            n,
            run: run.clone(),
            started_at: at,
            ended_at: None,
            outcome: None,
        });
        Ok(n)
    }

    pub(super) fn end_run(
        &mut self,
        session: &HostSessionId,
        outcome: RunOutcome,
        at: Timestamp,
        next: Option<&SessionRecord>,
    ) -> Result<AskChanges, StoreError> {
        if next.is_some_and(|r| &r.id != session) {
            return Err(invalid("session", "the run's own session"));
        }
        let Some(i) = self.open_run(session) else {
            return Err(conflict("no run of this session is under way"));
        };
        let ended = at.max(self.runs[i].started_at);
        self.runs[i].ended_at = Some(ended);
        self.runs[i].outcome = Some(outcome);
        let mut changes = AskChanges {
            asked: Vec::new(),
            removed: self.withdraw_where(|a| a.run == i && a.is_permission(), ended),
        };
        if let Some(r) = next {
            changes.removed.extend(self.save_in(r, ended)?);
        }
        self.names_a_waiting_ask(session)?;
        Ok(changes)
    }

    pub(super) fn interrupt_runs(&mut self) -> Interrupted {
        let mut out = Interrupted::default();
        for i in 0..self.runs.len() {
            if self.runs[i].ended_at.is_some() {
                continue;
            }
            let run = &self.runs[i];
            // The last thing known to have happened: the session's last entry.
            let last = self
                .entries
                .get(&run.session)
                .and_then(|l| l.last())
                .map(|e| e.at);
            let ended = last.map_or(run.started_at, |l| l.max(run.started_at));
            self.runs[i].ended_at = Some(ended);
            self.runs[i].outcome = Some(RunOutcome::Interrupted);
            out.runs += 1;
            out.asks
                .removed
                .extend(self.withdraw_where(|a| a.run == i && a.is_permission(), ended));
        }
        out
    }

    pub(super) fn ask(
        &mut self,
        a: &NewAsk,
        next: Option<&SessionRecord>,
    ) -> Result<AskSaved, StoreError> {
        check(a)?;
        if next.is_some_and(|r| r.id != a.session) {
            return Err(invalid("session", "the ask's own session"));
        }
        let Some(stored) = self.sessions.get(&a.session) else {
            return Err(StoreError::NotFound("session"));
        };
        let workstream = stored.setup.workstream.clone();
        if let Some(first) = self
            .asks
            .iter()
            .find(|r| r.session == a.session && r.key == a.key)
        {
            if first.what != a.what {
                return Err(conflict("that key asked something else"));
            }
            return Ok(AskSaved {
                ask: self.row(&first.clone()),
                changes: AskChanges::default(),
            });
        }
        if a.rule.is_some() && workstream.is_none() {
            return Err(invalid("rule", "a rule needs its session's workstream"));
        }
        let Some(run) = self.open_run(&a.session) else {
            return Err(conflict("no run of this session is under way"));
        };
        if self.ask_at(&a.id).is_some() {
            return Err(conflict("that ask id was given before"));
        }
        let state = if a.by_rule {
            AskState::Answered {
                answer: Answer::Permission(PermissionChoice::AllowOnce),
                at: a.asked_at,
            }
        } else {
            AskState::Waiting
        };
        self.asks.push(AskRec {
            id: a.id.clone(),
            session: a.session.clone(),
            run,
            key: a.key.clone(),
            what: a.what.clone(),
            rule: a.rule.clone(),
            asked_at: a.asked_at,
            state,
        });
        let mut changes = AskChanges::default();
        if let Some(r) = next {
            changes.removed = self.save_in(r, a.asked_at)?;
        }
        let ask = self.row(&self.asks[self.asks.len() - 1].clone());
        if !a.by_rule {
            self.needs_you(&a.session)?;
            changes.asked.push(ask.clone());
        }
        Ok(AskSaved { ask, changes })
    }

    pub(super) fn answer_ask(
        &mut self,
        id: &AskId,
        answer: &Answer,
        at: Timestamp,
        next: &SessionRecord,
    ) -> Result<AskSaved, StoreError> {
        let i = self.ask_at(id).ok_or(StoreError::NotFound("ask"))?;
        let held = self.asks[i].clone();
        if !held.waits() {
            return Err(StoreError::AskEnded { state: held.state });
        }
        check_answer(&held, answer)?;
        if next.id != held.session {
            return Err(invalid("session", "the ask's own session"));
        }
        let answered = self.end_row(
            i,
            |at| AskState::Answered {
                answer: answer.clone(),
                at,
            },
            at,
        );
        if matches!(answer, Answer::Permission(PermissionChoice::AlwaysAllow)) {
            let session = self
                .sessions
                .get(&held.session)
                .ok_or(StoreError::NotFound("session"))?;
            let workstream = session
                .setup
                .workstream
                .clone()
                .ok_or_else(|| conflict("a rule needs its session's workstream"))?;
            let role = session.setup.role;
            self.rules.push(RuleRow {
                workstream,
                role,
                rule: held.rule.clone().unwrap_or_default(),
                made_at: at.max(held.asked_at),
                ask: held.id.clone(),
            });
        }
        // The next record is always written: it refuses one still naming this ask.
        let withdrawn = self.save_in(next, at)?;
        let mut changes = AskChanges::default();
        changes.removed.push(answered.clone());
        changes.removed.extend(withdrawn);
        Ok(AskSaved {
            ask: answered,
            changes,
        })
    }

    /// A withdrawal (`expire` false) or an expiry.
    pub(super) fn end_ask(
        &mut self,
        id: &AskId,
        expire: bool,
        at: Timestamp,
        next: Option<&SessionRecord>,
    ) -> Result<AskSaved, StoreError> {
        let i = self.ask_at(id).ok_or(StoreError::NotFound("ask"))?;
        let held = self.asks[i].clone();
        if expire && !held.is_permission() {
            return Err(conflict("a question doesn't expire"));
        }
        if next.is_some_and(|r| r.id != held.session) {
            return Err(invalid("session", "the ask's own session"));
        }
        if !held.waits() {
            return Ok(AskSaved {
                ask: self.row(&held),
                changes: AskChanges::default(),
            });
        }
        let ended = if expire {
            self.end_row(i, |at| AskState::Expired { at }, at)
        } else {
            self.end_row(i, |at| AskState::Withdrawn { at }, at)
        };
        let mut changes = AskChanges::default();
        changes.removed.push(ended.clone());
        if let Some(r) = next {
            changes.removed.extend(self.save_in(r, at)?);
        }
        self.names_a_waiting_ask(&held.session)?;
        Ok(AskSaved {
            ask: ended,
            changes,
        })
    }

    pub(super) fn ask_row(&self, id: &AskId) -> Option<AskRow> {
        self.ask_at(id).map(|i| self.row(&self.asks[i]))
    }

    pub(super) fn agent_rules(&self, workstream: &WorkstreamId, role: Role) -> Vec<String> {
        self.rules
            .iter()
            .filter(|r| &r.workstream == workstream && r.role == role)
            .map(|r| r.rule.clone())
            .collect()
    }
}

fn name(s: &SessionState) -> &'static str {
    match s {
        SessionState::Queued { .. } => "queued",
        SessionState::Working { .. } => "working",
        SessionState::NeedsYou { .. } => "needs_you",
        SessionState::Idle => "idle",
        SessionState::Live { .. } => "live",
        SessionState::Done { .. } => "done",
        SessionState::Failed { .. } => "failed",
        SessionState::Stopped => "stopped",
    }
}

/// Whether a session may go from `from` (`None`: it is new) to `to`: core's `allowed`.
fn allowed(from: Option<&SessionState>, to: &SessionState) -> bool {
    use SessionState as S;
    let Some(from) = from else {
        return matches!(to, S::Queued { .. });
    };
    match from {
        S::Queued { .. } => matches!(
            to,
            S::Queued { .. } | S::Working { .. } | S::Failed { .. } | S::Stopped
        ),
        S::Working { .. } => true,
        S::NeedsYou { .. } => matches!(
            to,
            S::NeedsYou { .. }
                | S::Working { .. }
                | S::Queued { .. }
                | S::Failed { .. }
                | S::Stopped
                | S::Live { .. }
        ),
        S::Idle => matches!(to, S::Idle | S::Queued { .. } | S::Live { .. } | S::Stopped),
        S::Live { .. } => matches!(to, S::Live { .. } | S::Queued { .. } | S::Working { .. }),
        S::Done { .. } | S::Failed { .. } | S::Stopped => {
            matches!(to, S::Queued { .. } | S::Live { .. })
        }
    }
}

/// What `a` may be, before the store is read.
fn check(a: &NewAsk) -> Result<(), StoreError> {
    if a.key.is_empty() || a.key.len() > MAX_ASK_KEY_BYTES {
        return Err(invalid("key", format!("1 to {MAX_ASK_KEY_BYTES} bytes")));
    }
    let mut whole = AskRow {
        id: a.id.clone(),
        session: a.session.clone(),
        role: agent_role(Role::Assistant),
        workstream: None,
        asked_at: a.asked_at,
        what: a.what.clone(),
        state: AskState::Waiting,
        needs_you: true,
    };
    whole.fit();
    if whole.what != a.what {
        return Err(invalid("what", "an ask is shown whole: it is over a bound"));
    }
    let offers = match &a.what {
        AskWhat::Permission(p) => p.always_allow.is_some(),
        AskWhat::Question(q) => {
            if let Err(problems) = q.check() {
                let first = problems.into_iter().next();
                return Err(invalid(
                    "what",
                    first.map_or_else(String::new, |p| format!("{}: {}", p.path, p.message)),
                ));
            }
            if a.by_rule {
                return Err(invalid(
                    "by_rule",
                    "a rule answers only a permission request",
                ));
            }
            false
        }
    };
    match &a.rule {
        Some(_) if !offers => Err(invalid(
            "rule",
            "a rule exactly when the ask offers \"Always allow\"",
        )),
        None if offers => Err(invalid(
            "rule",
            "an ask that offers \"Always allow\" carries its rule",
        )),
        Some(rule) if rule.len() > MAX_RULE_BYTES => {
            Err(invalid("rule", format!("at most {MAX_RULE_BYTES} bytes")))
        }
        Some(rule) if serde_json::from_str::<serde::de::IgnoredAny>(rule).is_err() => {
            Err(invalid("rule", "JSON"))
        }
        _ => Ok(()),
    }
}

/// What `answer` may be for `ask`.
fn check_answer(ask: &AskRec, answer: &Answer) -> Result<(), StoreError> {
    let first = |problems: Vec<armageddon_proto::error::Problem>| {
        let p = problems.into_iter().next();
        p.map_or_else(
            || invalid("answer", "refused"),
            |p| invalid(&p.path, p.message),
        )
    };
    match (&ask.what, answer) {
        (AskWhat::Permission(_), Answer::Permission(choice)) => {
            let call = AnswerPermission {
                ask: ask.id.clone(),
                choice: choice.clone(),
            };
            call.check().map_err(first)?;
            if matches!(choice, PermissionChoice::AlwaysAllow) && ask.rule.is_none() {
                return Err(conflict("this ask offers no rule to always allow"));
            }
            Ok(())
        }
        (AskWhat::Question(q), Answer::Question(given)) => {
            let call = AnswerQuestion {
                ask: ask.id.clone(),
                answer: given.clone(),
            };
            call.check().map_err(first)?;
            if let QuestionAnswer::Choice { index } = given
                && usize::try_from(*index).map_or(true, |i| i >= q.choices.len())
            {
                return Err(invalid(
                    "answer.index",
                    format!("the question has {} choices", q.choices.len()),
                ));
            }
            Ok(())
        }
        (AskWhat::Permission(_), Answer::Question(_)) => Err(invalid(
            "answer",
            "a permission request is answered with a choice",
        )),
        (AskWhat::Question(_), Answer::Permission(_)) => Err(invalid(
            "answer",
            "a question is answered with a choice or words",
        )),
    }
}
