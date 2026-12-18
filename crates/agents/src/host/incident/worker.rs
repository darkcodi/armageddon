//! One task from claim through settlement. Stop cancels capacity and
//! delivery waits. Bounded writer jobs finish in order before we acknowledge.
use super::*;
use crate::{
    governor::{
        RunId,
        wrap::{IncidentReclaim, IncidentSlot, IncidentTicket},
    },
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
        let received = tokio::select! {
            biased;
            _=self.closing.wait_for(|v|*v)=>None,
            cmd=self.commands.recv()=>Some(cmd),
        };
        match received {
            None => {
                self.drain();
                None
            }
            Some(Some(Cmd::Stop(reply))) => {
                self.stop = Some(reply);
                None
            }
            Some(other) => other,
        }
    }

    /// The daemon is closing. A Stop the person sent before it still stops the run.
    fn drain(&mut self) {
        while let Ok(cmd) = self.commands.try_recv() {
            match cmd {
                Cmd::Stop(reply) => self.stop = Some(reply),
                other => other.reply(Err(unavailable())),
            }
        }
    }

    /// Whether the daemon's closing alone, with no Stop, ended a wait.
    fn left(&self) -> bool {
        self.stop.is_none() && *self.closing.borrow()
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
            // An uncertain begin remains owned by this claim until recovery.
            match closed(slot, result, inbox).await? {
                Some(outcome) => outcome,
                None => return Ok(()),
            }
        }
    };
    let outcome = match outcome {
        Outcome::Stopped if inbox.stop.is_none() => Outcome::Interrupted,
        other => other,
    };
    finish(shared, writer, job, outcome).await
}

/// Charges the run's slot, then the outcome as it stands once that is written.
///
/// None: the daemon's closing alone ended the begun run's wait. Its slot is freed and
/// nothing is written, so the session, its permission, its read and its ledger run stay
/// as a daemon that stopped leaves them, for the next start to resume.
async fn closed(
    slot: IncidentSlot,
    result: Result<Outcome, HostError>,
    inbox: &mut Inbox,
) -> Result<Option<Outcome>, HostError> {
    if matches!(result, Ok(Outcome::Stopped)) && inbox.left() {
        slot.leave_open();
        return Ok(None);
    }
    let failed = !matches!(result, Ok(Outcome::Observed | Outcome::Searched(_)));
    let settled = tokio::time::timeout(WRITE, slot.finish(failed)).await;
    let outcome = result?;
    // An outcome already reached stands through the daemon's closing: only a Stop ends it.
    let stopped = inbox.stop.is_some()
        || (inbox.wait(std::future::ready(())).await.is_none() && !inbox.left());
    Ok(Some(if !matches!(settled, Ok(Ok(()))) {
        Outcome::Failed
    } else if stopped {
        Outcome::Stopped
    } else {
        outcome
    }))
}

/// What a resumed run had done before the restart, from its frozen plan.
struct Resume {
    at: Timestamp,
    window: Window,
    key: String,
    ask: Option<Box<AskRow>>,
    reserved: bool,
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
    proceed(shared, writer, job, run, &snapshot, None, inbox).await
}

/// From a begun run to its one read, fresh or, after a restart, from where it was.
async fn proceed(
    shared: &Shared,
    writer: &dyn IncidentStore,
    job: &mut Pending,
    run: Run,
    snapshot: &Snapshot,
    resume: Option<Resume>,
    inbox: &mut Inbox,
) -> Result<Outcome, HostError> {
    let c = &job.claim;
    let active = || settings(shared).as_ref() == Ok(&c.candidate.role);
    let Some(search) = &snapshot.search else {
        return Ok(Outcome::Observed);
    };
    let (at, window) = match &resume {
        Some(r) => (r.at, r.window),
        None => {
            let Some(window) = window(&snapshot.current) else {
                return Ok(Outcome::Failed);
            };
            (snapshot.current.as_of(), window)
        }
    };
    let Some(plan) = snapshot.plan(&run, window) else {
        return Ok(Outcome::Failed);
    };
    let asked = resume.as_ref().and_then(|r| r.ask.as_deref());
    let ask = match asked {
        Some(row) => Some(row.id.clone()),
        None if snapshot.settings.investigator_ask.contains(&c.key.bridge) => {
            let Ok(id) = shared.parts.store.new_ask_id() else {
                return Ok(Outcome::Failed);
            };
            Some(id)
        }
        None => None,
    };
    let Ok(prepared) = plan.prepare_at(ask.clone(), at) else {
        return Ok(Outcome::Failed);
    };
    let key = prepared.key().to_owned();
    let reserved = resume.as_ref().is_some_and(|r| r.reserved);
    if resume.as_ref().is_some_and(|r| r.key != key) {
        return Ok(Outcome::Failed);
    }
    if let (Some(id), Some(what), false) = (&ask, prepared.permission(), reserved) {
        let prompt = NewAsk {
            id: id.clone(),
            session: job.record.id.clone(),
            key: key.clone(),
            what: what.clone(),
            rule: None,
            asked_at: at,
            by_rule: false,
        };
        // Answered before the restart: AllowOnce is the only answer that resumes.
        let answered = asked.is_some_and(|row| !row.needs_you);
        if answered
            && !asked.is_some_and(|row| {
                matches!(
                    &row.state,
                    AskState::Answered {
                        answer: Answer::Permission(PermissionChoice::AllowOnce),
                        ..
                    }
                )
            })
        {
            return Ok(Outcome::Failed);
        }
        if !answered {
            if inbox.wait(std::future::ready(())).await.is_none() {
                return Ok(Outcome::Stopped);
            }
            if !active() || shared.parts.wall.now() >= search.deadline.as_jiff() {
                return Ok(Outcome::Failed);
            }
            match permission(shared, &job.record, prompt, search.deadline, asked, inbox).await {
                Ok(None) => {}
                Ok(Some(outcome)) => return Ok(outcome),
                Err(_) => return Ok(Outcome::Failed),
            }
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
    let dispatch = if reserved {
        write(writer.redeliver(reservation)).await
    } else {
        write(writer.reserve(reservation)).await
    };
    let Ok(Some(dispatch)) = dispatch else {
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

/// Asks, or after a restart waits again on the `asked` row, until the person answers, the
/// permission's own time runs out or the deadline passes.
async fn permission(
    shared: &Shared,
    record: &SessionRecord,
    prompt: NewAsk,
    deadline: Timestamp,
    asked: Option<&AskRow>,
    inbox: &mut Inbox,
) -> Result<Option<Outcome>, HostError> {
    let store = &shared.parts.store;
    let matches = |row: &AskRow| {
        row.id == prompt.id
            && row.session == record.id
            && row.workstream.as_ref().map(|w| &w.id) == record.setup.workstream.as_ref()
            && row.role == armageddon_proto::local_api::AgentRole::Investigator
            && row.asked_at == prompt.asked_at
            && row.what == prompt.what
    };
    let wall = &shared.parts.wall;
    let mut expire_after = shared.parts.permissions.config.expire_after;
    let row = match asked {
        Some(row) => {
            // Its own time ran on while the daemon was down.
            let gone = wall.now().duration_since(prompt.asked_at.as_jiff());
            expire_after = expire_after.saturating_sub(gone.try_into().unwrap_or_default());
            row.clone()
        }
        None => {
            let mut waiting = record.clone();
            waiting.state = SessionState::NeedsYou {
                ask: Box::new(AskBrief {
                    id: prompt.id.clone(),
                    what: prompt.what.clone(),
                }),
            };
            write(store.ask(prompt.clone(), Some(waiting))).await?.ask
        }
    };
    if !matches(&row) || !row.needs_you || row.state != AskState::Waiting {
        return Ok(Some(Outcome::Failed));
    }
    let timeout = tokio::time::sleep(expire_after);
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

/// After a restart. A claim that never began ends interrupted. A begun run takes its own
/// ledger run back and resumes where it was, if the writer still allows it; otherwise it
/// ends as the writer found it. Every run no incident took back is then charged as any
/// run left open.
pub(in crate::host) async fn interrupt(shared: &Arc<Shared>) -> Result<(), HostError> {
    let result = recover(shared).await;
    let charged = shared.parts.runtime.charge_left_open().await;
    result?;
    charged.map_err(|_| unavailable())
}

async fn recover(shared: &Arc<Shared>) -> Result<(), HostError> {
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
            resume(shared, writer, p).await?;
        }
    }
}

async fn resume(
    shared: &Arc<Shared>,
    writer: &dyn IncidentStore,
    mut p: Pending,
) -> Result<(), HostError> {
    let Some(run) = p.run.clone() else {
        return finish(shared, writer, p, Outcome::Interrupted).await;
    };
    let ticket = IncidentTicket(p.claim.candidate.claude.clone());
    let reclaim = run.0.split_once('/').and_then(|(_, ledger)| {
        shared
            .parts
            .runtime
            .reclaim_incident(&ticket, &RunId::kept(ledger.to_owned()))
    });
    let Some(reclaim) = reclaim else {
        return finish(shared, writer, p, Outcome::Interrupted).await;
    };
    let recovery = write(writer.recover(p.claim.clone(), run))
        .await
        .unwrap_or(Recovery::Interrupted);
    // The run's own record. A waiting permission was only its NeedsYou on top.
    p.record.state = SessionState::Working { doing: None };
    let outcome = match recovery {
        Recovery::Resume(r) => return resumed(shared, p, *r, reclaim).await,
        Recovery::Interrupted => Outcome::Interrupted,
        Recovery::Failed => Outcome::Failed,
        Recovery::Denied => Outcome::Denied,
        Recovery::Expired(row) => expired(shared, &p.record, &row).await,
    };
    // Charged nothing, as the run that ends now.
    let _ = tokio::time::timeout(WRITE, reclaim.settle(true)).await;
    finish(shared, writer, p, outcome).await
}

/// The expiry path for a permission the restart left past its deadline.
async fn expired(shared: &Shared, record: &SessionRecord, row: &AskRow) -> Outcome {
    let ended = |row: &AskRow| {
        row.session == record.id && !row.needs_you && matches!(row.state, AskState::Expired { .. })
    };
    if ended(row) {
        return Outcome::Expired;
    }
    if row.state != AskState::Waiting {
        return Outcome::Failed;
    }
    let now = shared.parts.wall.now().into();
    match write(
        shared
            .parts
            .store
            .expire_ask(row.id.clone(), now, Some(record.clone())),
    )
    .await
    {
        Ok(saved) if ended(&saved.ask) => Outcome::Expired,
        _ => Outcome::Failed,
    }
}

/// Runs a recovered run on, as its own task, once its slot is back.
async fn resumed(
    shared: &Arc<Shared>,
    p: Pending,
    r: Resumed,
    reclaim: IncidentReclaim,
) -> Result<(), HostError> {
    let writer = shared.parts.store.incidents().ok_or_else(unavailable)?;
    let Ok(capacity) = shared.incidents.0.clone().try_acquire_owned() else {
        let _ = tokio::time::timeout(WRITE, reclaim.settle(true)).await;
        return finish(shared, writer, p, Outcome::Interrupted).await;
    };
    let session = p.claim.candidate.session.clone();
    let registered = {
        let mut tasks = shared.tasks();
        if *shared.closing.borrow() || tasks.contains_key(&session) {
            None
        } else {
            let (sender, commands) = mpsc::channel(16);
            tasks.insert(session.clone(), sender);
            shared.running.fetch_add(1, Ordering::SeqCst);
            Some((
                commands,
                Active(shared.clone(), session),
                Counted(shared.clone()),
            ))
        }
    };
    let Some((commands, active, counted)) = registered else {
        if *shared.closing.borrow() {
            reclaim.keep();
            return Ok(());
        }
        let _ = tokio::time::timeout(WRITE, reclaim.settle(true)).await;
        return finish(shared, writer, p, Outcome::Interrupted).await;
    };
    tokio::spawn(async move {
        let _counted = counted;
        let _capacity = capacity;
        let mut inbox = Inbox {
            commands,
            closing: active.0.closing.subscribe(),
            stop: None,
        };
        let result = drive_resumed(&active.0, p, r, reclaim, &mut inbox).await;
        if let Some(reply) = inbox.stop {
            let _ = reply.send(result);
        }
    });
    Ok(())
}

async fn drive_resumed(
    shared: &Shared,
    mut job: Pending,
    r: Resumed,
    mut reclaim: IncidentReclaim,
    inbox: &mut Inbox,
) -> Result<(), HostError> {
    let writer = shared.parts.store.incidents().ok_or_else(unavailable)?;
    // A source is published again only by its bridge's next hello, after the restart.
    // Past the deadline the run carries on to end as its deadline says.
    let source = match r.snapshot.search.as_ref() {
        Some(search) => inbox
            .wait(writer.published(job.claim.clone(), search.deadline))
            .await
            .is_some(),
        None => true,
    };
    let admitted = if source {
        inbox.wait(reclaim.admit()).await
    } else {
        None
    };
    let outcome = match admitted {
        // Closing before its slot is back: the run stays open for the next start.
        None if inbox.left() => {
            reclaim.keep();
            return Ok(());
        }
        None => {
            let _ = tokio::time::timeout(WRITE, reclaim.settle(true)).await;
            Outcome::Stopped
        }
        Some(Err(_)) => Outcome::Failed,
        Some(Ok(slot)) => {
            let result = carry_on(shared, writer, &mut job, &slot, r, inbox).await;
            match closed(slot, result, inbox).await? {
                Some(outcome) => outcome,
                None => return Ok(()),
            }
        }
    };
    let outcome = match outcome {
        Outcome::Stopped if inbox.stop.is_none() => Outcome::Interrupted,
        other => other,
    };
    finish(shared, writer, job, outcome).await
}

/// The same run under the same ledger run, from its frozen plan.
async fn carry_on(
    shared: &Shared,
    writer: &dyn IncidentStore,
    job: &mut Pending,
    slot: &IncidentSlot,
    r: Resumed,
    inbox: &mut Inbox,
) -> Result<Outcome, HostError> {
    let c = &job.claim;
    let Some(id) = job.run.clone() else {
        return Ok(Outcome::Failed);
    };
    if id.0 != format!("{}/{}", c.candidate.session, slot.run().as_str())
        || settings(shared).as_ref() != Ok(&c.candidate.role)
        || !c.matches(&r.snapshot)
        || r.snapshot.search.is_some() != r.plan.is_some()
        || r.at > r.snapshot.current.as_of()
    {
        return Ok(Outcome::Failed);
    }
    let run = Run {
        claim: c.clone(),
        id,
    };
    let resume = r.plan.map(|(window, key)| Resume {
        at: r.at,
        window,
        key,
        ask: r.ask,
        reserved: r.reserved,
    });
    proceed(shared, writer, job, run, &r.snapshot, resume, inbox).await
}
