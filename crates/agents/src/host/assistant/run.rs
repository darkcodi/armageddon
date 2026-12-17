//! One admission, one input and one terminal transaction per accepted turn.

use super::{
    AssistantFinish, AssistantOutcome, AssistantPending, AssistantPreview, Message, Reply, Shared,
    StoreError, Worker, restore,
};
use crate::{
    AgentEvent, Budget, Role, RoleSpec, SessionHandle,
    governor::{Ticket, day::micros},
    mcp::RunRef,
    playbook::ask::Prepared,
};
use armageddon_proto::local_api::agents::{Failure, SessionState};
use std::{sync::Arc, time::Duration};

type End = Result<AssistantOutcome, Failure>;

fn failure(message: &str) -> Failure {
    Failure::Error {
        text: message.into(),
    }
}

fn history(resumed: bool) -> Failure {
    failure(if resumed {
        "Could not resume the Ask conversation. Its saved history may be unavailable."
    } else {
        "Could not start the Ask conversation."
    })
}

impl Worker {
    pub(super) async fn drive(&mut self, mut pending: AssistantPending) {
        let mut stop = None;
        let result = self.execute(&mut pending, &mut stop).await;
        if *self.shared.closing.borrow() && pending.run.is_none() && stop.is_none() {
            // No process started. Leave this turn queued for recovery.
            return;
        }
        let (outcome, why) = match result {
            Ok(o) => (o, None),
            Err(Failure::Interrupted) => (AssistantOutcome::Interrupted, None),
            Err(why) => (AssistantOutcome::Failed, Some(why)),
        };
        let finish = completion(&self.shared, pending, outcome, why);
        let saved = commit(&self.shared, finish, &mut stop).await;
        if let Some(tx) = stop {
            let _ = tx.send(saved.map_err(Into::into));
        }
    }

    // During a run only exact replays can succeed. The durable transaction
    // checks the key first, then rejects any other outstanding submission.
    async fn command(&self, msg: Option<Message>, stop: &mut Option<Reply>) -> Option<End> {
        match msg {
            None => Some(Err(Failure::Interrupted)),
            Some(Message::Stop(id, tx)) if self.shared.panel.owns(&id) => {
                *stop = Some(tx);
                Some(Ok(AssistantOutcome::Stopped))
            }
            Some(other) => {
                self.accept(other).await;
                None
            }
        }
    }

    // A Stop queued during a writer round trip must take effect before
    // launching a process or sending evidence to one.
    async fn before_input(&mut self, stop: &mut Option<Reply>) -> Option<End> {
        for _ in 0..self.rx.len() {
            let msg = self.rx.try_recv().ok()?;
            if let Some(end) = self.command(Some(msg), stop).await {
                return Some(end);
            }
        }
        (*self.shared.closing.borrow()).then_some(Err(Failure::Interrupted))
    }

    async fn execute(&mut self, p: &mut AssistantPending, stop: &mut Option<Reply>) -> End {
        let prepared = restore(&p.session, p).map_err(|_| Failure::Interrupted)?;
        let resumed = p.session.claude_started;
        let (model, limit) = self
            .shared
            .snapshot(Role::Assistant)
            .unwrap_or_else(|| (RoleSpec::of(Role::Assistant).default_model.into(), None));
        let budget = limit
            .map(Budget::usd)
            .transpose()
            .map_err(|_| failure("Invalid Ask budget."))?;
        let ticket = Ticket {
            role: Role::Assistant,
            session: p.session.claude.clone(),
            budget,
            resumed,
        };
        let runtime = self.shared.parts.runtime.clone();
        let mut admit = runtime.admit(ticket);
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        let store = self.shared.parts.store.clone();
        let admitted = loop {
            tokio::select! {
                msg = self.rx.recv() => {
                    if let Some(end) = self.command(msg, stop).await {
                        return end;
                    }
                }
                a = &mut admit => break a.map_err(|_| failure("Ask could not get a run permit."))?,
                _ = tick.tick() => {
                    let why = super::super::session::held(runtime.waiting(p.session.claude.as_str()));
                    if let SessionState::Queued { why: was, since } = p.session.state && was != why {
                        p.session.state = SessionState::Queued { why, since };
                        store.save(p.session.clone(), self.now()).await
                            .map_err(|_| failure("Could not save the Ask queue."))?;
                    }
                }
            }
        };
        if *self.shared.closing.borrow() {
            return Err(Failure::Interrupted);
        }
        if let Some(end) = self.before_input(stop).await {
            return end;
        }
        let ledger = admitted.run().ok_or(Failure::Interrupted)?;
        let run = RunRef(format!("{}/{}", p.session.id, ledger.as_str()));
        store
            .start_run(p.session.id.clone(), run.clone(), self.now())
            .await
            .map_err(|_| failure("Could not open the Ask run."))?;
        p.run = Some(run);
        if let Some(end) = self.before_input(stop).await {
            return end;
        }
        let mut handle = admitted
            .start_assistant(
                p.session.setup.cwd.clone(),
                model.clone(),
                prepared.system().to_owned(),
            )
            .await
            .map_err(|_| history(resumed))?;
        p.session.state = SessionState::Working { doing: None };
        p.session.model = model;
        p.session.running_since = Some(self.now());
        p.session.claude_started = true;
        p.session.queued_turn = None;
        let saved = store.save(p.session.clone(), self.now()).await;
        let outcome = if saved.is_err() {
            Err(failure("Could not save the Ask run."))
        } else if let Some(end) = self.before_input(stop).await {
            end
        } else if handle.send(prepared.user()).await.is_err() {
            Err(history(resumed))
        } else {
            self.listen(p, stop, &mut handle, prepared, resumed, budget)
                .await
        };
        // Drain the driver through Exited, also on Stop, a protocol error
        // or a refused preview. The governor settles before forwarding it.
        if !matches!(outcome, Ok(AssistantOutcome::Answer { .. })) {
            let mut park = handle.park();
            loop {
                tokio::select! {
                    () = &mut park => park = Box::pin(std::future::pending()),
                    event = handle.next_event() => match event {
                        Some(AgentEvent::Exited { .. }) | None => break,
                        Some(AgentEvent::Result(result)) => {
                            if let Some(cost) = result.cost_usd.and_then(micros) {
                                p.session.cost_micros = Some(cost);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        outcome
    }

    async fn listen(
        &mut self,
        p: &mut AssistantPending,
        stop: &mut Option<Reply>,
        handle: &mut SessionHandle,
        prepared: Prepared,
        resumed: bool,
        budget: Option<Budget>,
    ) -> End {
        let mut preview = prepared.stream();
        let mut answer = None;
        let mut initialized = false;
        let invalid = || failure("The assistant returned an invalid answer.");
        let store = &self.shared.parts.store;
        loop {
            let event = tokio::select! {
                msg = self.rx.recv() => {
                    if let Some(end) = self.command(msg, stop).await {
                        return end;
                    }
                    continue;
                }
                e = handle.next_event() => e,
            };
            match event {
                Some(AgentEvent::Init {
                    session_id,
                    model,
                    tools,
                    mcp_servers,
                    ..
                }) if !initialized
                    && answer.is_none()
                    && session_id == p.session.claude.as_str()
                    && tools.is_empty()
                    && mcp_servers.is_empty() =>
                {
                    initialized = true;
                    if !model.is_empty() && model != p.session.model {
                        armageddon_proto::local_api::ids::ModelName::try_from(model.as_str())
                            .map_err(|_| invalid())?;
                        if (p.mask)(&model) != model {
                            return Err(invalid());
                        }
                        p.session.model = model;
                        store
                            .save(p.session.clone(), self.now())
                            .await
                            .map_err(|_| failure("Could not save the Ask model."))?;
                    }
                }
                Some(AgentEvent::TextDelta { text }) if initialized && answer.is_none() => {
                    if let Some(words) = preview.push(&text, p.mask).map_err(|_| invalid())? {
                        let n = store
                            .preview_assistant(AssistantPreview {
                                session: p.session.id.clone(),
                                question_n: p.question_n,
                                run: p.run.clone().ok_or_else(invalid)?,
                                words_n: p.words_n,
                                at: self.now(),
                                text: words.to_owned(),
                            })
                            .await
                            .map_err(|_| failure("Could not save the Ask preview."))?;
                        if n <= p.question_n || p.words_n.is_some_and(|old| old != n) {
                            return Err(invalid());
                        }
                        p.words_n = Some(n);
                    }
                }
                Some(AgentEvent::Result(r)) if answer.is_none() => {
                    if let Some(cost) = r.cost_usd.and_then(micros) {
                        p.session.cost_micros = Some(cost);
                    }
                    if !initialized {
                        return Err(history(resumed));
                    }
                    if r.session_id
                        .as_deref()
                        .is_some_and(|id| id != p.session.claude.as_str())
                    {
                        return Err(invalid());
                    }
                    if r.subtype == "error_max_budget_usd" {
                        return Err(Failure::Budget {
                            most_micros: budget.and_then(|b| micros(b.as_usd())).unwrap_or(0),
                        });
                    }
                    if resumed && (r.is_error || r.subtype != "success") {
                        return Err(history(true));
                    }
                    answer = Some(prepared.finish(&r, p.mask).map_err(|_| invalid())?);
                    let _ = handle.close_input().await;
                }
                Some(AgentEvent::Exited {
                    code: Some(0),
                    signal: None,
                }) => {
                    let a = answer.ok_or_else(|| history(resumed))?;
                    return Ok(AssistantOutcome::Answer {
                        text: a.text,
                        citations: a.citations,
                        steps: a.steps,
                    });
                }
                Some(AgentEvent::Exited { .. }) | None => return Err(history(resumed)),
                Some(
                    AgentEvent::Diagnostic { .. } | AgentEvent::Usage(_) | AgentEvent::Text { .. },
                ) => {}
                // There is deliberately no permission host or tool task.
                _ => return Err(invalid()),
            }
        }
    }
}

pub(super) fn completion(
    shared: &Arc<Shared>,
    p: AssistantPending,
    outcome: AssistantOutcome,
    why: Option<Failure>,
) -> AssistantFinish {
    let mut record = p.session;
    let at = shared.parts.wall.now();
    if let Some(since) = record.running_since.take() {
        let elapsed = at
            .as_millisecond()
            .saturating_sub(since.as_jiff().as_millisecond());
        record.ran_ms = record
            .ran_ms
            .saturating_add(u64::try_from(elapsed).unwrap_or(0));
    }
    record.queued_turn = None;
    record.state = match outcome {
        AssistantOutcome::Answer { .. } => SessionState::Idle,
        AssistantOutcome::Stopped => SessionState::Stopped,
        AssistantOutcome::Failed | AssistantOutcome::Interrupted => SessionState::Failed {
            why: why.unwrap_or(Failure::Interrupted),
            retry: false,
        },
    };
    record.ended_at = record.state.ended().then(|| at.into());
    AssistantFinish {
        session: record.id.clone(),
        record,
        question_n: p.question_n,
        words_n: p.words_n,
        run: p.run,
        at: at.into(),
        outcome,
    }
}

async fn commit(
    shared: &Shared,
    finish: AssistantFinish,
    stop: &mut Option<Reply>,
) -> Result<(), StoreError> {
    let backoff = shared.parts.permissions.backoff;
    let mut wait = backoff.first;
    loop {
        match shared.parts.store.finish_assistant(finish.clone()).await {
            Err(e @ StoreError::Failed(_)) if !*shared.closing.borrow() => {
                if let Some(tx) = stop.take() {
                    let _ = tx.send(Err(e.into()));
                }
                tokio::time::sleep(wait).await;
                wait = backoff.next(wait);
            }
            result => return result,
        }
    }
}
