//! The application owns one coordinator from open to close. Commands and worker
//! results are serialized here. Workers cannot publish or mutate UI state.
mod agents;
mod bridges;
pub(crate) mod claude;
mod code;
pub(crate) mod demo;
mod discover;
mod imports;
mod mcp;
mod native;
mod notifications;
pub(crate) mod protocol;
mod questions;
mod review;
mod routing;
mod setup;
mod signals;
mod splunk;
mod stale;
pub(crate) mod start;
mod store;
#[cfg(test)]
pub(crate) mod tests;
mod told;
mod tools;
mod undelivered;
mod vault;
mod web;
mod workspace;
use crate::{domain::*, providers};
use bridges::SCANNING;
use crossbeam_channel::{Receiver, Sender, bounded};
use eframe::egui::Context;
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};
use store::Store;
use workspace::terminal;

enum Update {
    Claude(Id, claude::Request),
    Wire(Box<protocol::Message>),
    Turn(Id, Records<Connection>, Box<Result<agents::Turn, String>>),
    Progress(Id, String),
    Action(Id, Result<String, String>),
    /// What the search in the stored events says, for the turn of a review.
    Search(Id, Box<discover::News>),
    Agent(crate::setup::Readiness),
}
struct Job {
    cancel: Arc<AtomicBool>,
    handle: JoinHandle<()>,
    local: bool,
}
/// What the coordinator hands to the window.
#[derive(Default)]
struct Shared {
    latest: Mutex<Option<Arc<State>>>,
    notifier: Option<notifications::Notifier>,
}
type View = Arc<Shared>;
pub struct Backend {
    commands: Option<Sender<Command>>,
    closing: Arc<AtomicBool>,
    update: View,
    thread: Option<JoinHandle<()>>,
    ended: Option<tokio::sync::oneshot::Receiver<()>>,
}
impl Backend {
    pub fn start(ctx: Context) -> Result<(Self, Arc<State>), String> {
        let show = notifications::desktop();
        let (mut backend, state) = Self::launch(ctx, &store::profile()?, Some(show))?;
        if let Some(ended) = backend.ended.take() {
            signals::watch(backend.closing.clone(), ended, Duration::from_secs(15));
        }
        Ok((backend, state))
    }
    #[cfg(test)]
    fn open(ctx: Context, dir: &std::path::Path) -> Result<(Self, Arc<State>), String> {
        Self::launch(ctx, dir, None)
    }
    fn launch(
        ctx: Context,
        dir: &std::path::Path,
        show: Option<notifications::Show>,
    ) -> Result<(Self, Arc<State>), String> {
        let (store, initial) = open_profile(dir)?;
        let (tx, rx) = bounded(128);
        let closing = Arc::new(AtomicBool::new(false));
        let notifier = show.and_then(|show| {
            notifications::Notifier::start(ctx.clone(), &initial, closing.clone(), show)
        });
        let shared: View = Arc::new(Shared {
            notifier,
            ..Default::default()
        });
        let view = shared.clone();
        let s = initial.clone();
        let shutdown = closing.clone();
        let dir = dir.to_owned();
        let (running, ended) = tokio::sync::oneshot::channel();
        let handle = thread::Builder::new()
            .name("workspace".into())
            .spawn(move || {
                // Dropped after the engine, so its bridges have ended and its profile is closed.
                let _running = running;
                let (out, results) = bounded(64);
                let mut engine = Engine::new(dir, store, s, out, shutdown, view, ctx);
                engine.run(rx, results);
            })
            .map_err(|e| e.to_string())?;
        Ok((
            Self {
                commands: Some(tx),
                closing,
                update: shared,
                thread: Some(handle),
                ended: Some(ended),
            },
            initial,
        ))
    }
    /// The state to draw if it's a new one. Called for each frame that is drawn.
    pub fn poll(&self) -> Option<Arc<State>> {
        if let Some(notifier) = &self.update.notifier {
            notifier.drawn();
        }
        self.update
            .latest
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
    }
    pub fn submit(&self, c: Command) -> Result<(), Box<Command>> {
        let Some(commands) = &self.commands else {
            return Err(Box::new(c));
        };
        commands.try_send(c).map_err(|e| Box::new(e.into_inner()))
    }
}
impl Drop for Backend {
    fn drop(&mut self) {
        self.closing.store(true, Ordering::Release);
        self.commands.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
/// A stored profile as it is after a start.
fn open_profile(dir: &std::path::Path) -> Result<(Store, Arc<State>), String> {
    let (mut store, mut state) = Store::open(dir)?;
    let old = state.clone();
    state.recover();
    state.pause_direct_connections();
    store.commit(&old, &state)?;
    Ok((store, Arc::new(state)))
}
const INTERRUPTED: &str = "Timer interrupted. Review before sending.";
impl State {
    fn hold(&mut self) {
        for p in &mut self.proposals {
            if matches!(p.status, Status::Countdown(_)) {
                p.status = Status::Pending;
                p.revision += 1;
                p.note = INTERRUPTED.into();
            }
        }
    }
    fn recover(&mut self) {
        self.hold();
        for p in &mut self.proposals {
            if matches!(p.change, Change::Permission(_)) && p.status == Status::Pending {
                workspace::stale(p, "Session interrupted");
            }
        }
        // Start at the head once, before any bridge can deliver catch-up.
        // On later starts pending rows are unfinished work, even below the cursor.
        if self.intake_cursor.is_none() {
            let mut head = 0;
            for event in &mut self.events {
                head = head.max(event.id).max(event.changed);
                event.pending = false;
            }
            self.intake_cursor = Some(head);
        }
        // Upgrade the original 0.4 records without changing task IDs or
        // granting write access to any previously read-only task.
        for m in &mut self.messages {
            if matches!(m.author.as_str(), "Investigator" | "Reviewer" | "Coder") {
                m.author = "Subagent".into();
            }
        }
        let mut cut_off = vec![];
        for t in &mut self.tasks {
            if matches!(t.role.as_str(), "Investigator" | "Reviewer" | "Coder") {
                t.capability = if t.role == "Coder" {
                    SubagentCapability::WriteFolders
                } else {
                    SubagentCapability::ReadOnly
                };
                t.role = "Subagent".into();
            }
            if !terminal(&t.status)
                && t.status != "Awaiting approval"
                && (t.status != "Queued" || t.role == "Sort")
            {
                t.status = "Interrupted".into();
                cut_off.push(t.id);
            }
        }
        // Drop retired connections before scheduling work. Keep their events and links.
        self.connections.retain(|c| {
            Source::BUILT_INS.contains(&c.source)
                || c.source == Source::Protocol && c.wire.is_some()
        });
        // Token-based Slack connections used a different team/account identity.
        // Keep history and the old key reference until explicit disconnect.
        let mut retired = vec![];
        for c in &mut self.connections {
            c.moved = c.moved.min(c.revision);
            if let Some(reg) = &mut c.wire {
                reg.online = false;
                reg.settings = None;
                if c.enabled {
                    c.status = "Starting bridge…".into();
                }
            }
            if c.source == Source::Slack && !c.credential.is_empty() {
                if c.enabled || c.status != "Paused" {
                    c.status = providers::RECONNECT.into();
                }
                if c.enabled {
                    c.enabled = false;
                    c.revision += 1;
                }
                retired.push(c.id);
            }
            c.prepare_scans(now(), false);
            if c.status == SCANNING {
                c.status = "Interrupted".into();
                c.last_scan = 0;
            }
        }
        let mut lost = vec![];
        for (idx, p) in self.proposals.iter_mut().enumerate() {
            if web::obsolete(p) {
                workspace::stale(p, web::CHANGED);
            }
            if p.status == Status::Sending {
                p.status = if matches!(p.change, Change::Read(_)) {
                    lost.push(idx);
                    Status::Failed
                } else {
                    Status::Unknown
                };
                p.revision += 1;
                p.note = "Interrupted. Check the destination before taking further action.".into();
            }
        }
        for id in retired {
            self.invalidate(id);
        }
        self.recover_reviews(&cut_off, &lost);
        self.date_drafts();
        self.review_changes(None);
        self.report_children();
        self.resume_setup();
        self.refresh_deadline()
    }
    fn command(&mut self, c: Command) -> Result<(), String> {
        if !matches!(c, Command::Draft(..)) {
            self.notice.clear();
        }
        let last = self.reviews.last().map(|r| r.id);
        let finds = matches!(c, Command::FindWork { .. });
        match c {
            Command::Connect { .. }
            | Command::Scan(_)
            | Command::Enable(..)
            | Command::Disconnect(_)
            | Command::Import(..)
            | Command::CancelImport(_)
            | Command::Policy(..) => self.bridge(c)?,
            Command::Setup(m) => self.move_setup(m)?,
            Command::CheckAgent => self.ask_agent(),
            Command::FindWork { .. }
            | Command::FindRelated { .. }
            | Command::EditReview { .. }
            | Command::UndoReview { .. }
            | Command::AskReview { .. }
            | Command::WidenReview { .. }
            | Command::RetryReview(_)
            | Command::StopReview(_)
            | Command::CloseReview(_)
            | Command::ConfirmReview { .. } => self.review_command(c)?,
            _ => self.workspace(c)?,
        }
        if finds
            && let Some(new) = self.reviews.last().map(|r| r.id)
            && Some(new) != last
        {
            self.setup_review(new);
        }
        self.follow_setup();
        Ok(())
    }
}

struct Engine {
    protocol: protocol::Manager,
    sessions: std::path::PathBuf,
    closing: Arc<AtomicBool>,
    store: Store,
    state: Arc<State>,
    view: View,
    ctx: Context,
    jobs: HashMap<Id, Job>,
    permissions: HashMap<Id, tokio::sync::oneshot::Sender<bool>>,
    /// Asks Claude Code whether it is signed in.
    check: Option<JoinHandle<()>>,
    out: Sender<Update>,
    sort_retry: Time,
    last_tick: Time,
    halted: bool,
    /// When the app started, and the last ID from before.
    started: (Time, Id),
}
impl Engine {
    fn new(
        dir: std::path::PathBuf,
        store: Store,
        state: Arc<State>,
        out: Sender<Update>,
        closing: Arc<AtomicBool>,
        view: View,
        ctx: Context,
    ) -> Self {
        let started = (now(), state.next);
        Self {
            protocol: protocol::Manager::new(dir.join("bridges"), out.clone(), &state),
            sessions: dir.join("lead-sessions"),
            closing,
            store,
            state,
            view,
            ctx,
            jobs: HashMap::new(),
            permissions: HashMap::new(),
            check: None,
            out,
            sort_retry: 0,
            last_tick: now(),
            halted: false,
            started,
        }
    }
    /// Does what the window asks for.
    fn obey(&mut self, c: Command) {
        match c {
            Command::ConnectBuiltin {
                source,
                name,
                previous,
                settings,
                history,
            } => self.connect(source, name, previous, *settings, history),
            Command::BridgeSettings(id, rev, put) => self.configure(id, rev, *put),
            Command::Scan(id) => self.scan_bridge(id),
            Command::CancelImport(id) => self.cancel_import(id),
            Command::ReviewDiff {
                id,
                revision,
                explicit,
            } => self.review_diff(id, revision, explicit),
            c => {
                self.change(|s| s.command(c));
            }
        }
    }
    fn run(&mut self, rx: Receiver<Command>, results: Receiver<Update>) {
        loop {
            crossbeam_channel::select! {
                recv(rx)->cmd=>match cmd {
                    Ok(c)=>self.obey(c),
                    Err(_)=>break
                },
                recv(results)->event=>if let Ok(e)=event{self.handle(e)},
                default(Duration::from_millis(350))=>{}
            }
            // After a signal the window is still there and could send commands.
            if self.closing.load(Ordering::Acquire) && rx.is_empty() {
                break;
            }
            // Persist buffered commands (especially drafts) without
            // launching new work during shutdown.
            if !self.halted && !self.closing.load(Ordering::Acquire) {
                self.tick();
            }
        }
        self.close(results);
    }
    /// Ends what still runs, and saves how everything is without it.
    fn close(&mut self, results: Receiver<Update>) {
        for job in self.jobs.values() {
            job.cancel.store(true, Ordering::Release);
        }
        drop(results);
        for (_, job) in self.jobs.drain() {
            if job.local || job.handle.is_finished() {
                let _ = job.handle.join();
            }
        }
        if let Some(check) = self.check.take() {
            let _ = check.join();
        }
        if !self.halted {
            self.change(|s| {
                s.recover();
                Ok(())
            });
        }
    }
    fn publish(&mut self, s: State) {
        self.state = Arc::new(s);
        // The window gets this state only once the notifier knows when it came.
        let mut latest = self
            .view
            .latest
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *latest = Some(self.state.clone());
        if let Some(notifier) = &self.view.notifier {
            notifier.update(&self.state);
        }
        drop(latest);
        if !self.closing.load(Ordering::Acquire) {
            self.ctx.request_repaint();
        }
    }
    fn change(&mut self, f: impl FnOnce(&mut State) -> Result<(), String>) -> bool {
        if self.halted {
            return false;
        }
        let mut next = (*self.state).clone();
        if let Err(e) = f(&mut next) {
            let mut old = (*self.state).clone();
            old.notice = e;
            self.publish(old);
            return false;
        }
        if !next.tasks.unchanged(&self.state.tasks) {
            next.report_children();
        }
        if !next.tasks.unchanged(&self.state.tasks)
            || !next.proposals.unchanged(&self.state.proposals)
        {
            next.settle_reviews();
        }
        if (!next.events.unchanged(&self.state.events)
            || self.state.sorting && !next.tasks.unchanged(&self.state.tasks))
            && let Err(e) = next.cached_logs(now())
        {
            let mut old = (*self.state).clone();
            old.notice = e;
            self.publish(old);
            return false;
        }
        if next.reviews_affected(&self.state) {
            next.refresh_reviews();
        }
        if !next.events.unchanged(&self.state.events) || !next.tasks.unchanged(&self.state.tasks) {
            next.refresh_deadline();
        }
        next.sort_at = next.sort_at.map(|at| at.max(self.sort_retry));
        if let Err(e) = self.store.commit(&self.state, &next) {
            for job in self.jobs.values() {
                job.cancel.store(true, Ordering::Release);
            }
            for key in removed_keys(&next, &self.state) {
                let _ = bridges::forget(key);
            }
            self.halted = true;
            let mut old = (*self.state).clone();
            old.notice = format!("{e}. Work stopped. Reopen after fixing storage.");
            self.publish(old);
            return false;
        }
        // Stop child processes before deleting their keyring entries.
        self.protocol.retire(&next);
        let failed = removed_keys(&self.state, &next)
            .filter_map(|key| bridges::forget(key).err())
            .last();
        if let Some(e) = failed {
            next.notice = e;
        }
        self.publish(next);
        true
    }
    fn handle(&mut self, u: Update) {
        if let Update::Claude(id, req) = u {
            self.claude_request(id, req);
            return;
        }
        if let Update::Wire(m) = u {
            self.receive_wire(*m);
            return;
        }
        if let Update::Agent(found) = u {
            self.agent_checked(found);
            return;
        }
        if let Update::Search(id, news) = u {
            self.change(|s| {
                s.searched_for(id, *news);
                Ok(())
            });
            return;
        }
        let id = match &u {
            Update::Claude(..) => return,
            Update::Wire(_) | Update::Agent(_) | Update::Search(..) => return,
            Update::Progress(id, msg) => {
                let mut next = (*self.state).clone();
                if let Some(t) = next
                    .tasks
                    .iter_mut()
                    .find(|t| t.id == *id && !terminal(&t.status))
                {
                    if (msg.starts_with("Using ") || msg == "Context compacted")
                        && t.activity.len() < 256
                    {
                        t.activity.push(msg.chars().take(180).collect());
                    }
                    t.status = msg.clone();
                    self.publish(next);
                }
                return;
            }
            Update::Turn(id, ..) | Update::Action(id, _) => *id,
        };
        if let Some(j) = self.jobs.remove(&id) {
            let _ = j.handle.join();
        }
        if matches!(&u, Update::Turn(..))
            && self
                .state
                .tasks
                .iter()
                .any(|t| t.id == id && t.role == "Sort")
        {
            self.sort_retry = now() + 300;
        }
        self.change(move |s| {
            match u {
                Update::Turn(id, sources, r) => {
                    let checked = r.and_then(|turn| {
                        s.check_permissions(&sources, &turn.output)?;
                        Ok(turn)
                    });
                    s.complete(id, checked);
                }
                Update::Action(id, r) => s.dispatched(id, r),
                Update::Claude(..)
                | Update::Wire(_)
                | Update::Agent(_)
                | Update::Search(..)
                | Update::Progress(..) => {
                    return Err("Unexpected progress update".into());
                }
            }
            Ok(())
        });
        if self
            .state
            .tasks
            .iter()
            .any(|t| t.id == id && t.role == "Sort" && t.status == "Completed")
        {
            self.sort_retry = 0;
            let mut next = (*self.state).clone();
            next.refresh_deadline();
            self.publish(next);
        }
    }
    fn start(
        &mut self,
        id: Id,
        local: bool,
        run: impl FnOnce(&AtomicBool, &Sender<Update>) -> Update + Send + 'static,
    ) {
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let closing = self.closing.clone();
        let tx = self.out.clone();
        let handle = thread::spawn(move || {
            if closing.load(Ordering::Acquire) {
                return;
            }
            let reply = run(&flag, &tx);
            let _ = tx.send(reply);
        });
        self.jobs.insert(
            id,
            Job {
                cancel,
                handle,
                local,
            },
        );
    }
    fn tick(&mut self) {
        self.settle_permissions();
        self.check_agent();
        self.tick_bridges();
        self.notice_bridges(std::time::Instant::now());
        let at = now();
        self.tick_imports(at);
        let elapsed = at - self.last_tick;
        self.last_tick = at;
        if !(0..=3).contains(&elapsed) {
            self.change(|s| {
                s.hold();
                Ok(())
            });
        }
        for (&id, j) in &self.jobs {
            let s = &self.state;
            if !s.tasks.iter().any(|t| t.id == id && !terminal(&t.status))
                && !s
                    .proposal(id)
                    .is_some_and(|p| p.status == Status::Sending && s.check_dispatch(p).is_ok())
            {
                j.cancel.store(true, Ordering::Release);
            }
        }
        if self
            .state
            .log_wakes
            .iter()
            .any(|w| w.due.is_some_and(|due| due <= at))
        {
            self.change(|s| {
                s.flush_logs(at);
                Ok(())
            });
        }
        if !self.state.sorting
            && at >= self.sort_retry
            && self.state.sort_at.is_some_and(|due| due <= at)
        {
            self.change(|s| s.begin_sort());
        }
        if self
            .state
            .proposals
            .iter()
            .any(|p| matches!(p.status,Status::Countdown(d) if d<=at))
        {
            self.change(|s| {
                let due: Vec<_> = s
                    .proposals
                    .iter()
                    .filter(|p| matches!(p.status,Status::Countdown(d) if d<=at))
                    .map(|p| (p.id, p.revision))
                    .collect();
                for (id, rev) in due {
                    if let Err(e) = s.decide_countdown(id, rev) {
                        let away = s.proposal(id).is_some_and(|p| s.away(p).is_some());
                        let p = s
                            .proposals
                            .iter_mut()
                            .find(|p| p.id == id)
                            .ok_or("Proposal missing")?;
                        if away {
                            p.status = Status::Pending;
                            p.note = INTERRUPTED.into();
                        } else {
                            // It was due and didn't go out, like any other failed send.
                            p.status = Status::Sending;
                            s.dispatched(id, Err(e));
                        }
                    }
                }
                Ok(())
            });
        }
        // A review has room of its own. It never waits for the other agents, nor they for it.
        if let Some(id) = self.next_review_turn().filter(|_| !self.halted) {
            self.launch(id);
        }
        if self.halted {
            return;
        }
        // Nor does what is asked of a bridge, which takes none of the room for jobs.
        let to_send = |p: &&Proposal| {
            p.status == Status::Sending
                && !p.payload["wire"].is_object()
                && !self.jobs.contains_key(&p.id)
        };
        let calls = |p: &Proposal| matches!(p.change, Change::Action(_) | Change::Read(_));
        let mut waiting = self.state.proposals.iter().filter(to_send);
        if let Some(p) = waiting.find(|p| calls(p)).cloned() {
            if let Err(err) = self.start_bridge_call(&p) {
                self.change(|s| {
                    s.dispatched(p.id, Err(err));
                    Ok(())
                });
            }
            return;
        }
        if self.busy() >= 6 {
            return;
        }
        if let Some(p) = self.state.proposals.iter().find(to_send).cloned() {
            let s = self.state.clone();
            self.start(
                p.id,
                matches!(p.change, Change::Push | Change::Tool(_)),
                move |cancel, _| Update::Action(p.id, dispatch(&s, &p, cancel)),
            );
        }
        if self.halted || self.busy() >= 6 {
            return;
        }
        let tasks = &self.state.tasks;
        let running: Vec<_> = tasks
            .iter()
            .filter(|t| t.review.is_none() && self.jobs.contains_key(&t.id))
            .collect();
        if running.len() >= self.state.settings.concurrency {
            return;
        }
        if let Some(t) = tasks.iter().find(|t| {
            t.status == "Queued"
                && t.review.is_none()
                && if t.role == "Subagent" {
                    running.iter().filter(|r| r.role == "Subagent").count()
                        < self.state.settings.children.max(1)
                        && !running.iter().any(|r| {
                            t.session
                                .as_ref()
                                .is_some_and(|a| r.session.as_ref().is_some_and(|b| a.id == b.id))
                        })
                } else {
                    !running
                        .iter()
                        .any(|r| r.stream == t.stream && r.role != "Subagent")
                }
        }) {
            let id = t.id;
            if self
                .state
                .stream(t.stream)
                .is_some_and(|w| w.folders.is_empty() && !w.files.is_empty())
                && self.state.needs_consent(t)
            {
                self.change(|s| s.file_consent(id));
                return;
            }
            if t.role == "Subagent" && self.state.settings.children == 0 {
                self.change(|s| {
                    s.complete(id, Err("Subagents are disabled".into()));
                    Ok(())
                });
                return;
            }
            self.launch(id);
        }
    }

    /// How much is going on besides the reviews.
    fn busy(&self) -> usize {
        let reviews = self.state.tasks.iter().filter(|t| t.review.is_some());
        let reviews = reviews.filter(|t| self.jobs.contains_key(&t.id));
        self.jobs.len() - reviews.count()
    }

    /// Starts a turn that waits for it.
    fn launch(&mut self, id: Id) {
        let Some(task) = self.state.tasks.iter().find(|t| t.id == id).cloned() else {
            return;
        };
        let mut input = self.state.input(&task);
        if let Some(w) = self.state.stream(task.stream) {
            input.settings.tools.extend(w.overrides.clone());
        }
        let sessions = self.sessions.clone();
        let sources = self.state.connections.clone();
        if !self.change(|s| {
            let row = s
                .tasks
                .iter_mut()
                .find(|t| t.id == id)
                .ok_or("Task missing")?;
            row.status = "Running".into();
            Ok(())
        }) {
            return;
        }
        let state = self.state.clone();
        self.start(id, true, move |cancel, tx| {
            let turn = if task.review.is_some() {
                discover::run(task, input, state, &sessions, cancel, tx)
            } else if !matches!(task.role.as_str(), "Lead" | "Subagent")
                || !input
                    .streams
                    .iter()
                    .any(|w| w.folders.is_empty() && !w.files.is_empty())
            {
                drop(state);
                claude::run(task, input, &sessions, cancel, tx)
            } else {
                drop(state);
                agents::run(input, &sessions, cancel, |status| {
                    let _ = tx.try_send(Update::Progress(id, status));
                })
            };
            Update::Turn(id, sources, Box::new(turn))
        });
    }
}
fn removed_keys<'a>(old: &'a State, new: &'a State) -> impl Iterator<Item = &'a str> {
    old.connections
        .iter()
        .map(|c| c.credential.as_str())
        .filter(|k| !k.is_empty() && !new.connections.iter().any(|n| n.credential == *k))
}
fn dispatch(s: &State, p: &Proposal, cancel: &AtomicBool) -> Result<String, String> {
    s.check_dispatch(p)?;
    if let Change::Tool(key) = &p.change {
        return tools::execute(s, key, p, cancel);
    }
    if matches!(p.change, Change::Push) {
        return code::execute(s.stream(p.stream).ok_or("Workstream removed")?, p, cancel);
    }
    Err("Unsupported local action".into())
}
