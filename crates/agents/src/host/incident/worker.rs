//! One task from claim through settlement. Stop cancels capacity and
//! delivery waits. Bounded writer jobs finish in order before we acknowledge.
use super::*;
use crate::{
    governor::wrap::{IncidentSlot, IncidentTicket},
    host::{Cmd, Host, HostError, NewAsk, Reply, Shared, session::Counted},
};
use armageddon_proto::local_api::agents::{
    Failure,
    asks::{Answer, AskBrief, AskState, PermissionChoice},
    settings::MAX_ROLE_AT_ONCE,
};
use std::{
    sync::{Arc, atomic::Ordering},
    time::Duration,
};
use tokio::sync::{Semaphore, mpsc, oneshot, watch};

const WRITE: Duration = Duration::from_secs(10);
const PAGE: usize = 8;

pub(in crate::host) struct Workers(Arc<Semaphore>);
impl Default for Workers {
    fn default() -> Self {
        Self(Arc::new(Semaphore::new(MAX_ROLE_AT_ONCE as usize)))
    }
}

fn unavailable() -> HostError {
    HostError::Conflict("Incident investigation unavailable")
}

async fn write<T>(f: Write<'_, T>) -> Result<T, HostError> {
    tokio::time::timeout(WRITE, f)
        .await
        .map_err(|_| unavailable())?
        .map_err(|_| unavailable())
}

fn settings(s: &Shared) -> Result<RoleSettings, HostError> {
    (s.settings)(Role::Investigator)
        .filter(|r| {
            r.role == armageddon_proto::local_api::AgentRole::Investigator
                && (1..=MAX_ROLE_AT_ONCE).contains(&r.at_once)
        })
        .ok_or_else(unavailable)
}

struct Active(Arc<Shared>, HostSessionId);
impl Drop for Active {
    fn drop(&mut self) {
        self.0.tasks().remove(&self.1);
    }
}

impl Host {
    /// Called only after a durable serious-incident generation exists.
    /// Losing the caller affects only the receipt.
    pub async fn start_incident(&self, key: IncidentKey) -> Result<HostSessionId, HostError> {
        let shared = &self.0;
        let store = &shared.parts.store;
        store.incidents().ok_or_else(unavailable)?;
        let capacity = shared
            .incidents
            .0
            .clone()
            .try_acquire_owned()
            .map_err(|_| HostError::Busy)?;
        let candidate = Candidate {
            session: store.new_id().map_err(|_| unavailable())?,
            claude: SessionId::random(),
            role: settings(shared)?,
            at: shared.parts.wall.now().into(),
        };
        let (tx, rx) = oneshot::channel();
        {
            let mut tasks = shared.tasks();
            if *shared.closing.borrow() {
                return Err(HostError::Gone);
            }
            if tasks.contains_key(&candidate.session) {
                return Err(HostError::Busy);
            }
            let (sender, commands) = mpsc::channel(16);
            tasks.insert(candidate.session.clone(), sender);
            let active = Active(shared.clone(), candidate.session.clone());
            shared.running.fetch_add(1, Ordering::SeqCst);
            let counted = Counted(shared.clone());
            tokio::spawn(async move {
                let _counted = counted;
                let _capacity = capacity;
                let mut inbox = Inbox {
                    commands,
                    closing: active.0.closing.subscribe(),
                    stop: None,
                };
                let result = drive(&active.0, key, candidate, tx, &mut inbox).await;
                if let Some(reply) = inbox.stop {
                    let _ = reply.send(result);
                }
            });
        }
        rx.await.map_err(|_| unavailable())?
    }
}

struct Inbox {
    commands: mpsc::Receiver<Cmd>,
    closing: watch::Receiver<bool>,
    stop: Option<Reply>,
}

impl Inbox {
    async fn command(&mut self) -> Option<Cmd> {
        tokio::select! {
            biased;
            _=self.closing.wait_for(|v|*v)=>None,
            cmd=self.commands.recv()=>match cmd {
                Some(Cmd::Stop(reply))=>{self.stop=Some(reply);None}
                other=>other,
            }
        }
    }

    /// Never start the next phase if Stop arrived during a writer job.
    async fn wait<T>(&mut self, f: impl Future<Output = T>) -> Option<T> {
        tokio::pin!(f);
        loop {
            tokio::select! {
                biased;
                cmd=self.command()=>cmd?.reply(Err(unavailable())),
                value=&mut f=>return Some(value),
            }
        }
    }
}

async fn drive(
    shared: &Shared,
    key: IncidentKey,
    candidate: Candidate,
    reply: oneshot::Sender<Result<HostSessionId, HostError>>,
    inbox: &mut Inbox,
) -> Result<(), HostError> {
    let writer = shared.parts.store.incidents().ok_or_else(unavailable)?;
    let claim = match write(writer.claim(key.clone(), candidate.clone())).await? {
        Claimed::Existing(id) => {
            let existing = write(shared.parts.store.session(id.clone()))
                .await?
                .ok_or_else(unavailable)?;
            if existing.id != id || existing.check_incident_marker(true).is_err() {
                return Err(unavailable());
            }
            let _ = reply.send(Ok(id));
            return Ok(());
        }
        Claimed::New(c) if c.valid() && c.key == key && c.candidate == candidate => *c,
        _ => return Err(unavailable()),
    };
    let _ = reply.send(Ok(candidate.session.clone()));
    let mut job = Pending {
        record: claim.record(),
        claim,
        run: None,
        waiting: None,
    };
    let admission = shared
        .parts
        .runtime
        .admit_incident(IncidentTicket(candidate.claude));
    let outcome = match inbox.wait(admission).await {
        None => Outcome::Stopped,
        Some(Err(_)) => Outcome::Failed,
        Some(Ok(slot)) => {
            let result = execute(shared, writer, &mut job, &slot, inbox).await;
            let failed = !matches!(result, Ok(Outcome::Observed | Outcome::Searched(_)));
            let settled = tokio::time::timeout(WRITE, slot.finish(failed)).await;
            // An uncertain begin remains owned by this claim until recovery.
            let outcome = result?;
            if !matches!(settled, Ok(Ok(()))) {
                Outcome::Failed
            } else if inbox.stop.is_some() || inbox.wait(std::future::ready(())).await.is_none() {
                Outcome::Stopped
            } else {
                outcome
            }
        }
    };
    let outcome = match outcome {
        Outcome::Stopped if inbox.stop.is_none() => Outcome::Interrupted,
        other => other,
    };
    finish(shared, writer, job, outcome).await
}

async fn execute(
    shared: &Shared,
    writer: &dyn IncidentStore,
    job: &mut Pending,
    slot: &IncidentSlot,
    inbox: &mut Inbox,
) -> Result<Outcome, HostError> {
    let c = &job.claim;
    let active = || settings(shared).as_ref() == Ok(&c.candidate.role);
    if !active() {
        return Ok(Outcome::Failed);
    }
    let run = Run {
        claim: c.clone(),
        id: RunRef(format!("{}/{}", c.candidate.session, slot.run().as_str())),
    };
    let mut record = job.record.clone();
    record.state = SessionState::Working { doing: None };
    record.running_since = Some(shared.parts.wall.now().into());
    let Some(snapshot) = write(writer.begin(Begin {
        run: run.clone(),
        record: record.clone(),
    }))
    .await?
    else {
        return Ok(Outcome::Failed);
    };
    job.record = record;
    job.run = Some(run.id.clone());
    let at = snapshot.current.as_of();
    if !active()
        || !c.matches(&snapshot)
        || at > shared.parts.wall.now().into()
        || job.record.running_since.is_some_and(|since| at < since)
    {
        return Ok(Outcome::Failed);
    }
    let Some(search) = &snapshot.search else {
        return Ok(Outcome::Observed);
    };
    let Some(window) = window(&snapshot.current) else {
        return Ok(Outcome::Failed);
    };
    let Some(plan) = snapshot.plan(&run, window) else {
        return Ok(Outcome::Failed);
    };
    let ask = if snapshot.settings.investigator_ask.contains(&c.key.bridge) {
        let Ok(id) = shared.parts.store.new_ask_id() else {
            return Ok(Outcome::Failed);
        };
        Some(id)
    } else {
        None
    };
    let Ok(prepared) = plan.prepare(ask.clone()) else {
        return Ok(Outcome::Failed);
    };
    let key = prepared.key().to_owned();
    if let (Some(id), Some(what)) = (&ask, prepared.permission()) {
        let prompt = NewAsk {
            id: id.clone(),
            session: job.record.id.clone(),
            key: key.clone(),
            what: what.clone(),
            rule: None,
            asked_at: at,
            by_rule: false,
        };
        if inbox.wait(std::future::ready(())).await.is_none() {
            return Ok(Outcome::Stopped);
        }
        if !active() || shared.parts.wall.now() >= search.deadline.as_jiff() {
            return Ok(Outcome::Failed);
        }
        match permission(shared, &job.record, prompt, search.deadline, inbox).await {
            Ok(None) => {}
            Ok(Some(outcome)) => return Ok(outcome),
            Err(_) => return Ok(Outcome::Failed),
        }
    }
    if inbox.wait(std::future::ready(())).await.is_none() {
        return Ok(Outcome::Stopped);
    }
    if !active() || shared.parts.wall.now() >= search.deadline.as_jiff() {
        return Ok(Outcome::Failed);
    }
    let reservation = Reservation {
        run: run.clone(),
        window,
        prepared,
        ask: ask.clone(),
    };
    let Ok(Some(dispatch)) = write(writer.reserve(reservation)).await else {
        return Ok(Outcome::Failed);
    };
    let wall = shared.parts.wall.as_ref();
    if dispatch.run() != &run
        || dispatch.ask() != ask.as_ref()
        || dispatch.key() != key
        || dispatch.window() != window
        || dispatch.authorized.started_at().as_jiff() > wall.now()
        || wall.now() >= search.deadline.as_jiff()
        || !active()
    {
        return Ok(Outcome::Failed);
    }
    let resolved = inbox
        .wait(async {
            tokio::select! {
                biased;
                _=wall.sleep_until(search.deadline.as_jiff())=>false,
                result=writer.resolve(&dispatch)=>matches!(result,Ok(true)),
            }
        })
        .await;
    Ok(match resolved {
        None => Outcome::Stopped,
        Some(true) if active() => Outcome::Searched(Box::new(dispatch)),
        _ => Outcome::Failed,
    })
}

async fn permission(
    shared: &Shared,
    record: &SessionRecord,
    prompt: NewAsk,
    deadline: Timestamp,
    inbox: &mut Inbox,
) -> Result<Option<Outcome>, HostError> {
    let store = &shared.parts.store;
    let mut waiting = record.clone();
    waiting.state = SessionState::NeedsYou {
        ask: Box::new(AskBrief {
            id: prompt.id.clone(),
            what: prompt.what.clone(),
        }),
    };
    let saved = write(store.ask(prompt.clone(), Some(waiting))).await?;
    let matches = |row: &AskRow| {
        row.id == prompt.id
            && row.session == record.id
            && row.workstream.as_ref().map(|w| &w.id) == record.setup.workstream.as_ref()
            && row.role == armageddon_proto::local_api::AgentRole::Investigator
            && row.asked_at == prompt.asked_at
            && row.what == prompt.what
    };
    if !matches(&saved.ask) || !saved.ask.needs_you || saved.ask.state != AskState::Waiting {
        return Ok(Some(Outcome::Failed));
    }
    let wall = &shared.parts.wall;
    let timeout = tokio::time::sleep(shared.parts.permissions.config.expire_after);
    tokio::pin!(timeout);
    let expiry = wall.sleep_until(deadline.as_jiff());
    tokio::pin!(expiry);
    loop {
        let cmd = tokio::select! {
            biased;
            _=&mut timeout=>break,
            _=&mut expiry=>break,
            cmd=inbox.command()=>cmd,
        };
        let Some(cmd) = cmd else {
            return Ok(Some(Outcome::Stopped));
        };
        match cmd {
            Cmd::Answer(id, Answer::Permission(choice), at, reply)
                if id == prompt.id
                    && at >= prompt.asked_at
                    && at < deadline
                    && at.as_jiff() <= wall.now()
                    && !matches!(choice, PermissionChoice::AlwaysAllow) =>
            {
                let allow = choice == PermissionChoice::AllowOnce;
                let answer = Answer::Permission(choice);
                let result = write(store.answer_ask(id, answer.clone(), at, record.clone())).await;
                let valid = result.is_ok_and(|s| {
                    matches(&s.ask)
                        && !s.ask.needs_you
                        && s.ask.state == AskState::Answered { answer, at }
                });
                let _ = reply.send(if valid { Ok(()) } else { Err(unavailable()) });
                if !valid {
                    return Ok(Some(Outcome::Failed));
                }
                return Ok((!allow).then_some(Outcome::Denied));
            }
            other => other.reply(Err(unavailable())),
        }
    }
    let ended =
        write(store.expire_ask(prompt.id.clone(), wall.now().into(), Some(record.clone()))).await?;
    Ok(Some(
        if matches(&ended.ask)
            && !ended.ask.needs_you
            && matches!(ended.ask.state, AskState::Expired { .. })
        {
            Outcome::Expired
        } else {
            Outcome::Failed
        },
    ))
}

async fn finish(
    shared: &Shared,
    writer: &dyn IncidentStore,
    job: Pending,
    outcome: Outcome,
) -> Result<(), HostError> {
    let Pending {
        claim,
        run,
        mut record,
        waiting: _,
    } = job;
    let now = shared.parts.wall.now();
    if let Some(since) = record.running_since.take() {
        let ms = now
            .as_millisecond()
            .saturating_sub(since.as_jiff().as_millisecond());
        record.ran_ms = record.ran_ms.saturating_add(ms.try_into().unwrap_or(0));
    }
    record.ended_at = Some(now.into());
    record.cost_micros = Some(0);
    let done = |summary: &str| SessionState::Done {
        summary: Some(summary.into()),
    };
    record.state = match &outcome {
        Outcome::Observed => done("Alert observed. No search configured."),
        Outcome::Denied => done("Search declined."),
        Outcome::Expired => done("Search permission expired."),
        Outcome::Searched(_) => done("Search completed."),
        Outcome::Stopped => SessionState::Stopped,
        Outcome::Interrupted => SessionState::Failed {
            why: Failure::Interrupted,
            retry: false,
        },
        Outcome::Failed => SessionState::Failed {
            why: Failure::Error {
                text: "Could not complete this investigation.".into(),
            },
            retry: false,
        },
    };
    write(writer.finish(Finish {
        claim,
        run,
        record,
        outcome,
    }))
    .await
}

// The only possible records before finish are the untouched queued claim,
// the working run and its permission wait. Reject mixed phases before writing.
fn recoverable(p: &Pending) -> bool {
    if p.record.check_incident_marker(true).is_err() {
        return false;
    }
    match (&p.record.state, p.waiting.as_deref()) {
        (SessionState::NeedsYou { ask }, Some(row)) => {
            if row.id != ask.id
                || row.what != ask.what
                || !row.needs_you
                || row.state != AskState::Waiting
                || row.session != p.record.id
                || row.role != p.claim.candidate.role.role
                || row.workstream.as_ref().map(|w| &w.id) != Some(&p.claim.workstream)
                || p.record.running_since.is_none_or(|at| row.asked_at < at)
                || p.claim.mapping_revision.is_none()
                || !matches!(&row.what, AskWhat::Permission(prompt)
                    if matches!(&prompt.call, Call::Bridge { bridge, .. } if bridge == &p.claim.key.bridge))
            {
                return false;
            }
        }
        (SessionState::NeedsYou { .. }, None) | (_, Some(_)) => return false,
        (_, None) => {}
    }
    let mut expected = p.claim.record();
    if let Some(run) = &p.run {
        let Some((id, ledger)) = run.0.split_once('/') else {
            return false;
        };
        if id != expected.id.as_str()
            || uuid::Uuid::parse_str(ledger).is_err()
            || p.record
                .running_since
                .is_none_or(|at| at < expected.started_at)
        {
            return false;
        }
        expected.state = p.record.state.clone();
        expected.running_since = p.record.running_since;
    }
    p.claim.valid() && p.record == expected
}

/// Nothing is relaunched, even when the only durable fact is a claim.
pub(in crate::host) async fn interrupt(shared: &Shared) -> Result<(), HostError> {
    let Some(writer) = shared.parts.store.incidents() else {
        return Ok(());
    };
    let mut after = None;
    loop {
        let rows = write(writer.pending(after.clone(), PAGE)).await?;
        if rows.is_empty() {
            return Ok(());
        }
        if rows.len() > PAGE {
            return Err(unavailable());
        }
        for p in rows {
            let id = &p.record.id;
            if !recoverable(&p) || after.as_ref().is_some_and(|prev| prev >= id) {
                return Err(unavailable());
            }
            after = Some(id.clone());
            finish(shared, writer, p, Outcome::Interrupted).await?;
        }
    }
}
