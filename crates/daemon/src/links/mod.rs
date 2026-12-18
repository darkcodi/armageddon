//! The daemon calling its bridges (SPEC §9): health every 60 s, Test, settings, requests, Scan
//! now, and each bridge's state for the app (§7.4).
//!
//! A bridge is called by what its latest accepted hello says (its `base_url`, its kinds and
//! schemas, its `max_in_flight`) with the token the registry gives. A command bridge is called
//! only once its current process has said hello: before that, the hello on record is the last
//! process's, and its port is gone. A URL bridge is called by its stored hello after a restart
//! of the daemon or an enable, since nothing tells it to say hello again. The stored hello
//! describes how to call it, but its state is from the previous run. Check health as soon
//! as its token is available and wait for a current report or answer.
//! Changing the endpoint, command or credentials retires the declaration.
//! An action then needs a fresh hello, even if the same URL is reused.
//!
//! Every call holds one of the bridge's `max_in_flight` permits (§9). Health takes one only if
//! one is free, and skips the check otherwise: a busy bridge isn't an unhealthy one.
//!
//! # Locks and waits
//!
//! - `bridges`, `previous` and `seen` are std mutexes. No guard of them is held across an
//!   `.await`, nor while calling the supervisor, the store or the status board. Callers may
//!   take `previous` and `seen` under `bridges`. The pending times are taken
//!   under `seen`, never the reverse.
//! - The registry calls Links under its own per-bridge lock; Links never calls the registry.
//!   The supervisor is read before `bridges` is taken.
//! - [`Links::hello_accepted`] runs on the store's writer thread. It takes `bridges` briefly
//!   and spawns through the runtime [`Handle`] Links keeps: no await, no network, nothing slow.
//!   Since no holder of `bridges` waits on the store, the writer thread can't deadlock on it.
//! - To stop a bridge's tasks, its link is taken out of the map (or its tasks out of the link)
//!   under the guard, the guard is dropped, and only then are the tasks aborted and awaited.

mod calls;
pub(crate) mod coders;
mod fixed;
pub(crate) mod fixes;
mod health;
mod heard;
pub(crate) mod incident_search;
pub(crate) mod incidents;
mod requests;
pub(crate) mod reviews;

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use crate::dispatch::{Authority, Lifetime};
use armageddon_bridge::{BridgeClient, Timeouts};
use armageddon_core::bridge_state::{self, Facts, Health, Process, Reported};
use armageddon_core::store::{Mode, Registration, StoredHello};
use armageddon_core::token::Token;
use armageddon_proto::local_api::bridges::{BlockedReason, HelloFacts, HelloRefused};
use armageddon_proto::local_api::{ApiError, ApiErrorCode, BridgeStatus, KeyringFailure};
use armageddon_proto::vocab::RequestKind;
use armageddon_proto::{
    BridgeId, BridgeState, Hello, LoopbackUrl, Revision, ScopeId, SettingsSchema,
};
use jiff::Timestamp;
use serde_json::Value;
use tokio::runtime::Handle;
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore};
use tokio::task::{JoinHandle, JoinSet};

pub use requests::check_result;

use crate::changes::Changes;
use crate::ingest::StatusBoard;
use crate::ingest::hello::Schemas;
use crate::store::StoreHandle;
use crate::supervisor::{LAST_LINES, RunState, Supervisor};
use crate::timer::Timer;

/// How often a bridge's health is checked (SPEC §9.1).
pub const HEALTH_EVERY: Duration = Duration::from_secs(60);

/// How many requests a bridge may have open (created or sent) at once; past it, a new one is
/// `unavailable`. Bounds the tasks and rows one bridge can make the daemon hold.
pub const MAX_OPEN_REQUESTS: u32 = 64;

#[derive(Clone, Debug)]
pub struct LinksConfig {
    pub health_every: Duration,
    pub max_open_requests: u32,
    pub timeouts: Timeouts,
    /// The daemon's own ingest port, if known: refused as a command bridge's `base_url`.
    pub daemon_port: Option<u16>,
    /// Told of every fact of a bridge's state Links keeps: hello, health, enabled, settings.
    pub changes: Arc<Changes>,
}

impl Default for LinksConfig {
    fn default() -> Self {
        Self {
            health_every: HEALTH_EVERY,
            max_open_requests: MAX_OPEN_REQUESTS,
            timeouts: Timeouts::default(),
            daemon_port: None,
            changes: Arc::new(Changes::new()),
        }
    }
}

/// What a bridge's latest hello says that calling it needs.
#[derive(Debug)]
pub struct Known {
    /// When the daemon accepted it.
    pub at: Timestamp,
    pub base_url: LoopbackUrl,
    pub state: BridgeState,
    pub message: Option<String>,
    pub max_in_flight: u32,
    pub request_kinds: HashSet<RequestKind>,
    pub scopes: Vec<ScopeId>,
    pub settings_schema: Option<Value>,
    /// Where the settings schema's secrets are, as names from the top (`["server", "token"]`):
    /// never in what `bridges.settings_get` answers, whatever the bridge's `values` hold.
    pub secret_places: Vec<Vec<String>>,
    /// The bridge's log has been told, since this hello, that its settings held a secret.
    pub told_secret_in_settings: AtomicBool,
    pub schemas: Schemas,
    /// What the local API shows of it.
    pub facts: HelloFacts,
}

impl Known {
    fn same_sender(&self, hello: &Hello) -> bool {
        self.facts.system == hello.system
            && self.facts.account.as_ref().map(|a| &a.id) == hello.account.as_ref().map(|a| &a.id)
            && self.base_url.endpoint("") == hello.base_url.endpoint("")
    }

    pub fn new(hello: &Hello, schemas: Schemas, at: Timestamp) -> Self {
        Self {
            at,
            base_url: hello.base_url.clone(),
            state: hello.state,
            message: hello.message.clone(),
            max_in_flight: hello.max_in_flight().max(1),
            request_kinds: hello.request_kinds.iter().map(|r| r.kind.clone()).collect(),
            scopes: hello.scopes.iter().map(|s| s.id.clone()).collect(),
            settings_schema: hello.settings_schema.clone(),
            secret_places: hello
                .settings_schema
                .as_ref()
                .map(|schema| SettingsSchema::read(schema).secret_places())
                .unwrap_or_default(),
            told_secret_in_settings: AtomicBool::new(false),
            schemas,
            facts: HelloFacts::from_hello(hello, at.into()),
        }
    }
}

/// One bridge, as Links knows it.
struct Link {
    url_mode: bool,
    enabled: bool,
    /// When it last became able to start: registered, enabled, or the daemon started.
    waiting_since: Timestamp,
    token: Option<Token>,
    known: Option<Arc<Known>>,
    /// Present for a verified sender. A suspended URL can reuse its identity
    /// on enable, but the old authority stays retired for all queued calls.
    sender: Option<Authority>,
    /// A hello committed but its caller or process retired before publication.
    /// Its stored declaration can't stand in for a fresh hello in this run.
    unpublished: bool,
    /// Only a stored hello describes this URL bridge. Its timestamp can equal or
    /// follow the start of this run if the clock stood still or moved back.
    restored_url: bool,
    /// Built from `known.base_url` and `token`; rebuilt only when either changes, so the health
    /// counter it holds survives a hello that changes neither.
    client: Option<Arc<BridgeClient>>,
    permits: Arc<Semaphore>,
    /// One permit: the bridge's schema checks (its params and its results) run one at a time,
    /// so a bridge that sends many outcomes at once holds one blocking thread, not one per push.
    checks: Arc<Semaphore>,
    health: Health,
    /// Command mode: the start of the process that answered `restart_required` (SPEC §9.3).
    restart_required: Option<Timestamp>,
    /// The newest settings revision a settings call saw (local_api's `settings_revision`).
    settings_revision: Option<Revision>,
    /// The last hello refused since one was taken. Kept in memory only: a restart forgets it.
    refused: Option<HelloRefused>,
    /// A URL bridge regenerated and waiting for its hello with the new token: since when. The
    /// hello it said before isn't one with the token it has now. Cleared by the next hello
    /// taken, which can only be with the new token: the old one is refused from the moment it
    /// was replaced. Kept in memory only, as `refused` is.
    regenerated_at: Option<Timestamp>,
    /// Pokes the health loop to check now rather than at its next round.
    check_now: Arc<Notify>,
    health_task: Option<JoinHandle<()>>,
    requests: JoinSet<()>,
}

impl Link {
    fn retire(&mut self) {
        if let Some(sender) = self.sender.take() {
            sender.retire();
        }
    }

    fn new(url_mode: bool, enabled: bool, since: Timestamp) -> Self {
        Self {
            url_mode,
            enabled,
            waiting_since: since,
            token: None,
            known: None,
            sender: None,
            unpublished: false,
            restored_url: false,
            client: None,
            permits: Arc::new(Semaphore::new(1)),
            checks: Arc::new(Semaphore::new(1)),
            health: Health::default(),
            restart_required: None,
            settings_revision: None,
            refused: None,
            regenerated_at: None,
            check_now: Arc::new(Notify::new()),
            health_task: None,
            requests: JoinSet::new(),
        }
    }
}

/// A bridge ready to be called: its client, its permits and its hello.
#[derive(Clone)]
struct Callable {
    sender: Option<Authority>,
    client: Arc<BridgeClient>,
    permits: Arc<Semaphore>,
    known: Arc<Known>,
    /// Command mode: when its process started.
    process_since: Option<Timestamp>,
}

/// A bridge's client and permits, for one action call.
pub struct ActionCaller {
    pub(crate) sender: Authority,
    pub client: Arc<BridgeClient>,
    pub permits: Arc<Semaphore>,
}

/// What the registry knows of a bridge, for its state.
#[derive(Clone, Debug)]
pub struct Registered {
    pub url_mode: bool,
    pub enabled: bool,
    pub removing: bool,
    pub blocked: Option<BlockedReason>,
    /// With `blocked: keyring_unavailable`, what the keyring did.
    pub keyring: Option<KeyringFailure>,
    pub registered_at: Timestamp,
}

/// A bridge's state and the facts beside it (local_api's `Bridge`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkStatus {
    pub status: BridgeStatus,
    pub restart_required: bool,
    pub process_started_at: Option<Timestamp>,
    pub last_seen_at: Option<Timestamp>,
}

pub struct Links {
    me: Weak<Links>,
    config: LinksConfig,
    timer: Arc<dyn Timer>,
    store: StoreHandle,
    board: Arc<StatusBoard>,
    supervisor: Arc<Supervisor>,
    runtime: Handle,
    bridges: Mutex<HashMap<BridgeId, Link>>,
    /// The state each bridge was last given, for its `since`.
    previous: Mutex<HashMap<BridgeId, BridgeStatus>>,
    /// The latest time each bridge was heard from: a hello, a push of any kind (events, scans,
    /// outcomes, status) or a health answer. "Last heard from" never goes back, though what it
    /// is the latest of can be forgotten (a regenerate resets the health, an update the hello and
    /// the pushes). Each of those times is the daemon's own clock when it
    /// heard, so a bridge's clock can't push it ahead. Kept until the bridge is removed, and in
    /// the store's `bridges.last_heard_at` (written by the [`heard`] keeper), which
    /// [`Links::restore`] reads back: a restart never shows an older time.
    seen: Mutex<HashMap<BridgeId, Arc<Timestamp>>>,
    /// The times heard not yet in the store, and the task that writes them ([`heard`]).
    unkept: heard::Pending,
    keep: Arc<Notify>,
    keeper: Mutex<Option<JoinHandle<()>>>,
    /// Wakes the sweeper: a request with an earlier deadline than it sleeps for.
    sweep: Arc<Notify>,
    review_publication: tokio::sync::watch::Sender<()>,
    sweeper: Mutex<Option<JoinHandle<()>>>,
    /// The bridges' tasks running: health loops and requests.
    tasks: Arc<AtomicUsize>,
    /// Set by [`Links::shutdown`]: nothing new starts.
    closed: AtomicBool,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Counts a task while it lives, however it ends.
struct Counted(Arc<AtomicUsize>);

impl Counted {
    fn new(tasks: &Arc<AtomicUsize>) -> Self {
        tasks.fetch_add(1, Ordering::SeqCst);
        Self(tasks.clone())
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Links {
    /// Starts the request sweeper. Called inside the daemon's runtime, whose handle it keeps.
    pub fn new(
        config: LinksConfig,
        timer: Arc<dyn Timer>,
        store: StoreHandle,
        board: Arc<StatusBoard>,
        supervisor: Arc<Supervisor>,
    ) -> Arc<Self> {
        let runtime = Handle::current();
        let links = Arc::new_cyclic(|me| Self {
            me: me.clone(),
            config,
            timer,
            store,
            board,
            supervisor,
            runtime,
            bridges: Mutex::new(HashMap::new()),
            previous: Mutex::new(HashMap::new()),
            seen: Mutex::new(HashMap::new()),
            unkept: heard::Pending::default(),
            keep: Arc::new(Notify::new()),
            keeper: Mutex::new(None),
            sweep: Arc::new(Notify::new()),
            review_publication: tokio::sync::watch::Sender::new(()),
            sweeper: Mutex::new(None),
            tasks: Arc::new(AtomicUsize::new(0)),
            closed: AtomicBool::new(false),
        });
        let sweeper = links.runtime.spawn(requests::sweeper(
            links.timer.clone(),
            links.store.clone(),
            links.sweep.clone(),
            links.changes().clone(),
        ));
        *lock(&links.sweeper) = Some(sweeper);
        let keeper = links.runtime.spawn(heard::keeper(
            links.store.clone(),
            links.unkept.clone(),
            links.keep.clone(),
        ));
        *lock(&links.keeper) = Some(keeper);
        links
    }

    /// Ends the sweeper and every bridge's tasks, and returns once they have ended. Nothing new
    /// starts after it. The daemon calls it as it stops, before closing the store: the tasks
    /// hold the store's handle.
    pub async fn shutdown(&self) {
        self.closed.store(true, Ordering::SeqCst);
        // Ended first, before anything here waits: what it hasn't written yet the end writes.
        let keeper = lock(&self.keeper).take();
        if let Some(task) = &keeper {
            task.abort();
        }
        let sweeper = lock(&self.sweeper).take();
        let mut health = Vec::new();
        let mut requests = Vec::new();
        for link in lock(&self.bridges).values_mut() {
            link.retire();
            health.extend(link.health_task.take());
            requests.push(std::mem::take(&mut link.requests));
        }
        for task in sweeper.into_iter().chain(health) {
            task.abort();
            let _ = task.await;
        }
        for mut set in requests {
            set.abort_all();
            while set.join_next().await.is_some() {}
        }
        // The last times heard, written once more, within a bound: a stalled store doesn't
        // hold the stop.
        if let Some(task) = keeper {
            let _ = task.await;
        }
        let _ = tokio::time::timeout(heard::FLUSH, heard::flush(&self.store, &self.unkept)).await;
    }

    fn closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// How many of the bridges' tasks are running: health loops and requests being sent.
    pub fn tasks(&self) -> usize {
        self.tasks.load(Ordering::SeqCst)
    }

    /// A bridge the registry has: registered, or loaded at start.
    /// The bridge's turn to check a value against its schemas (see `Link::checks`), once the
    /// checks before it have ended; `None` for a bridge Links doesn't know. The caller bounds the
    /// wait: one check takes at most a few seconds (`crate::schema`'s bound).
    pub async fn check_turn(&self, id: &BridgeId) -> Option<OwnedSemaphorePermit> {
        let checks = lock(&self.bridges).get(id)?.checks.clone();
        checks.acquire_owned().await.ok()
    }

    pub fn add(&self, id: &BridgeId, url_mode: bool, enabled: bool, since: Timestamp) {
        lock(&self.bridges)
            .entry(id.clone())
            .or_insert_with(|| Link::new(url_mode, enabled, since));
        self.config.changes.bridge(id);
    }

    /// The bridge runs another way, or at another address (`bridges.update`): what Links knew
    /// of it goes, its hello included, as when it was registered. Its token stays.
    pub async fn reset(&self, id: &BridgeId, url_mode: bool, enabled: bool, since: Timestamp) {
        let token = lock(&self.bridges).get(id).and_then(|l| l.token.clone());
        self.end(id).await;
        self.add(id, url_mode, enabled, since);
        self.set_token(id, token);
        self.config.changes.reset_health(id);
    }

    /// Where the bridges' changes are told.
    pub fn changes(&self) -> &Arc<Changes> {
        &self.config.changes
    }

    /// The hellos on record at start, with their schemas compiled: what a URL bridge is called
    /// by until it says hello again. Its old state is left out, as is a whole hello that
    /// no longer passes the daemon's checks.
    pub async fn restore(&self, registered: Vec<(BridgeId, armageddon_core::store::Mode)>) {
        match self.store.call(|s| s.heard()).await {
            Ok(heard) => {
                let mut seen = lock(&self.seen);
                for (bridge, at) in heard {
                    let at = at.as_jiff();
                    if seen.get(&bridge).is_none_or(|was| **was < at) {
                        seen.insert(bridge, Arc::new(at));
                    }
                }
            }
            Err(e) => {
                tracing::error!(error = %e, "couldn't read when the bridges were last heard from")
            }
        }
        let hellos = match self.store.call(|s| s.hellos()).await {
            Ok(hellos) => hellos,
            Err(e) => {
                tracing::error!(error = %e, "couldn't read the bridges' hellos");
                return;
            }
        };
        let modes: HashMap<BridgeId, armageddon_core::store::Mode> =
            registered.into_iter().collect();
        for StoredHello {
            bridge,
            hello,
            received_at,
        } in hellos
        {
            let Some(mode) = modes.get(&bridge).cloned() else {
                continue;
            };
            let daemon_port = self.config.daemon_port;
            let checked = tokio::task::spawn_blocking(move || {
                crate::ingest::hello::check_for_port(&hello, &mode, daemon_port)
                    .map(|schemas| (hello, schemas))
            })
            .await;
            match checked {
                Ok(Ok((hello, schemas))) => {
                    self.set_known(&bridge, &hello, schemas, received_at, true, None)
                }
                Ok(Err(_)) | Err(_) => tracing::warn!(
                    bridge = bridge.as_str(),
                    "the hello on record no longer passes the daemon's checks; waiting for a new one"
                ),
            }
        }
    }

    /// The token the bridge is called with: the registry's, whenever it maps one.
    pub fn set_token(&self, id: &BridgeId, token: Option<Token>) {
        let mut bridges = lock(&self.bridges);
        let Some(link) = bridges.get_mut(id) else {
            return;
        };
        if link.token.as_ref().map(Token::expose) != token.as_ref().map(Token::expose) {
            link.token = token;
            self.rebuild(link);
            self.review_publication.send_replace(());
        }
        self.ensure_health(id, link);
    }

    /// The bridge is enabled again: it may be called once it can be, and its health is checked.
    pub fn enable(&self, id: &BridgeId) {
        let now = self.timer.now();
        let mut bridges = lock(&self.bridges);
        let Some(link) = bridges.get_mut(id) else {
            return;
        };
        if !link.enabled {
            link.enabled = true;
            if link.url_mode && link.sender.is_some() {
                link.sender = Some(Authority::new(None));
            }
            link.waiting_since = now;
            link.health = Health::default();
            self.rebuild(link);
        }
        self.ensure_health(id, link);
        drop(bridges);
        self.config.changes.bridge(id);
    }

    /// The bridge is disabled: its health loop ends, and nothing calls it. Returns once the loop
    /// has ended. Requests being sent finish as they would.
    pub async fn disable(&self, id: &BridgeId) {
        let task = {
            let mut bridges = lock(&self.bridges);
            let Some(link) = bridges.get_mut(id) else {
                return;
            };
            link.enabled = false;
            if let Some(sender) = &link.sender {
                sender.retire();
            }
            link.health_task.take()
        };
        self.config.changes.bridge(id);
        if let Some(task) = task {
            task.abort();
            let _ = task.await;
        }
    }

    /// The daemon heard from `id` at `at`, its own clock at receipt: a hello, a push of any kind
    /// or a health answer. "Last heard from" moves to it, and never back; when it moves, the
    /// keeper writes it to the store, and the caller doesn't wait for that.
    pub fn heard(&self, id: &BridgeId, at: Timestamp) {
        let mut seen = lock(&self.seen);
        if seen.get(id).is_none_or(|was| **was < at) {
            let latest = Arc::new(at);
            heard::add(&self.unkept, id, &latest);
            seen.insert(id.clone(), latest);
            self.keep.notify_one();
        }
    }

    /// The bridge is removed: everything of it ends, requests being sent included. Returns once
    /// all of it has.
    pub async fn forget(&self, id: &BridgeId) {
        self.end(id).await;
        lock(&self.seen).remove(id);
        self.config.changes.removed(id);
    }

    /// Ends what Links holds of the bridge, and the status pushes it made.
    async fn end(&self, id: &BridgeId) {
        let link = lock(&self.bridges).remove(id);
        lock(&self.previous).remove(id);
        self.board.forget(id);
        if let Some(mut link) = link {
            link.retire();
            if let Some(task) = link.health_task.take() {
                task.abort();
                let _ = task.await;
            }
            link.requests.abort_all();
            while link.requests.join_next().await.is_some() {}
        }
    }

    /// A hello was accepted. Runs on the store's writer thread, inside the job that stored it.
    /// A bridge whose health checks were failing is checked at once: the hello says it runs,
    /// and only a check says the daemon reaches it, so its state is brought to the present now
    /// rather than at the next round.
    pub fn hello_accepted(&self, id: &BridgeId, hello: &Hello, schemas: Schemas, at: Timestamp) {
        self.publish_hello(id, hello, schemas, at, self.process(id));
    }

    pub(crate) fn process(&self, id: &BridgeId) -> Option<Lifetime> {
        self.supervisor.process(id)
    }

    /// Close the old sender before a different identity can be committed.
    /// If the write fails only another successful hello can rearm it.
    pub(crate) fn before_hello(&self, id: &BridgeId, hello: &Hello) {
        if let Some(link) = lock(&self.bridges).get_mut(id)
            && link
                .known
                .as_ref()
                .is_some_and(|known| !known.same_sender(hello))
        {
            link.retire();
        }
    }

    /// Split queued calls from a registration write before touching SQLite.
    /// On rollback the old declaration remains usable by subsequent calls.
    /// On success the writer retires the replacement too, before any queued
    /// final admission check can run.
    pub(crate) fn fence_calls(&self, id: &BridgeId) {
        if let Some(sender) = lock(&self.bridges)
            .get_mut(id)
            .and_then(|l| l.sender.as_mut())
            && sender.live()
        {
            sender.replace();
        }
    }

    pub(crate) fn review_publication(&self) -> tokio::sync::watch::Receiver<()> {
        self.review_publication.subscribe()
    }

    /// Wake recovered reviews when the writer revokes a prerequisite,
    /// even if the bridge will never publish another hello.
    pub(crate) fn review_binding_changed(&self) {
        self.review_publication.send_replace(());
    }

    /// Retire queued calls in the writer, before the async reset or restart.
    pub(crate) fn suspend_sender(&self, id: &BridgeId) {
        if let Some(sender) = lock(&self.bridges).get(id).and_then(|l| l.sender.as_ref()) {
            sender.retire();
        }
        self.review_binding_changed();
    }

    pub(crate) fn retire_sender(&self, id: &BridgeId) {
        if let Some(link) = lock(&self.bridges).get_mut(id) {
            link.retire();
        }
        self.review_binding_changed();
    }

    pub(crate) fn publish_hello(
        &self,
        id: &BridgeId,
        hello: &Hello,
        schemas: Schemas,
        at: Timestamp,
        process: Option<Lifetime>,
    ) {
        self.set_known(id, hello, schemas, at, false, process);
        if let Some(link) = lock(&self.bridges).get(id)
            && link.health.failures > 0
        {
            link.check_now.notify_one();
        }
    }

    /// The writer committed a different declaration, but cannot publish it
    /// with the retired caller. Forget the old account and the client built
    /// for it. A later accepted hello cannot interleave on the same writer.
    /// Preserve any refusal already received from the new caller.
    pub(crate) fn hello_unpublished(&self, id: &BridgeId) {
        self.board.forget(id);
        let mut bridges = lock(&self.bridges);
        let Some(link) = bridges.get_mut(id) else {
            return;
        };
        link.retire();
        link.unpublished = true;
        link.known = None;
        link.restored_url = false;
        link.settings_revision = None;
        link.restart_required = None;
        self.rebuild(link);
        drop(bridges);
        self.review_binding_changed();
        self.config.changes.bridge(id);
        self.config.changes.coverage(id);
    }

    pub(crate) fn needs_fresh_hello(&self, id: &BridgeId) -> bool {
        lock(&self.bridges)
            .get(id)
            .is_some_and(|link| link.unpublished)
    }

    /// A URL bridge's token was regenerated: it is waiting to connect until it says hello with
    /// the new one, whatever it said before.
    pub fn regenerated(&self, id: &BridgeId) {
        let now = self.timer.now();
        match lock(&self.bridges).get_mut(id) {
            Some(link) if link.url_mode => link.regenerated_at = Some(now),
            _ => return,
        }
        self.config.changes.bridge(id);
    }

    /// A hello was refused: the bridge's status shows why until a hello is taken.
    pub fn hello_refused(&self, id: &BridgeId, refusal: HelloRefused) {
        match lock(&self.bridges).get_mut(id) {
            Some(link) => link.refused = Some(refusal),
            None => return,
        }
        self.config.changes.bridge(id);
    }

    fn set_known(
        &self,
        id: &BridgeId,
        hello: &Hello,
        schemas: Schemas,
        at: Timestamp,
        restored: bool,
        process: Option<Lifetime>,
    ) {
        let known = Arc::new(Known::new(hello, schemas, at));
        let mut bridges = lock(&self.bridges);
        let Some(link) = bridges.get_mut(id) else {
            return;
        };
        if link
            .known
            .as_ref()
            .is_none_or(|old| !old.same_sender(hello))
            || link.sender.as_ref().is_none_or(|sender| !sender.live())
        {
            link.retire();
            if link.url_mode || process.is_some() {
                link.sender = Some(Authority::new(process));
            }
        }
        link.restored_url = restored && link.url_mode;
        link.unpublished = false;
        if !restored {
            link.regenerated_at = None;
        }
        link.refused = None;
        let moved = link
            .known
            .as_ref()
            .is_none_or(|k| k.base_url != known.base_url);
        if link
            .known
            .as_ref()
            .is_none_or(|k| k.max_in_flight != known.max_in_flight)
        {
            // Calls holding the old permits finish on them.
            link.permits = Arc::new(Semaphore::new(known.max_in_flight as usize));
        }
        if link
            .known
            .as_ref()
            .is_some_and(|old| old.scopes != known.scopes)
        {
            self.config.changes.declared(id, &known.scopes);
        }
        link.known = Some(known);
        if moved {
            self.rebuild(link);
        }
        self.ensure_health(id, link);
        drop(bridges);
        self.review_publication.send_replace(());
        self.config.changes.bridge(id);
        self.config.changes.coverage(id);
    }

    /// The newest settings revision a settings call saw.
    pub fn settings_revision(&self, id: &BridgeId) -> Option<Revision> {
        lock(&self.bridges)
            .get(id)
            .and_then(|l| l.settings_revision.clone())
    }

    /// Keeps a settings revision a call saw, and tells the local API if it is new.
    fn saw_revision(&self, id: &BridgeId, caller: &Callable, revision: Revision) {
        let changed = match lock(&self.bridges).get_mut(id) {
            Some(link)
                if link
                    .client
                    .as_ref()
                    .is_some_and(|c| Arc::ptr_eq(c, &caller.client))
                    && link.settings_revision.as_ref() != Some(&revision) =>
            {
                link.settings_revision = Some(revision);
                true
            }
            _ => false,
        };
        if changed {
            self.config.changes.bridge(id);
        }
    }

    /// A new client for the link's address and token, or none while either is missing.
    fn rebuild(&self, link: &mut Link) {
        link.client = match (&link.known, &link.token) {
            (Some(known), Some(token)) => {
                match BridgeClient::with_timeouts(
                    known.base_url.clone(),
                    token.expose(),
                    self.config.timeouts,
                ) {
                    Ok(client) => Some(Arc::new(client)),
                    Err(e) => {
                        tracing::error!(error = %e, "couldn't make a client for a bridge");
                        None
                    }
                }
            }
            _ => None,
        };
        link.health = Health::default();
    }

    /// Starts the health loop of an enabled link with a hello, unless it runs already.
    fn ensure_health(&self, id: &BridgeId, link: &mut Link) {
        let running = link.health_task.as_ref().is_some_and(|t| !t.is_finished());
        if running || !link.enabled || link.known.is_none() || self.closed() {
            return;
        }
        if link.restored_url {
            // Restore precedes the keyring read. Start and poke the loop together
            // once the client exists, even if the token arrives after startup.
            if link.client.is_none() {
                return;
            }
            link.check_now.notify_one();
        }
        let counted = Counted::new(&self.tasks);
        link.health_task = Some(self.runtime.spawn(health::run(
            self.me.clone(),
            id.clone(),
            self.timer.clone(),
            self.config.health_every,
            link.check_now.clone(),
            counted,
        )));
    }

    /// The bridge, if it can be called now, or why not.
    fn callable(&self, id: &BridgeId) -> Result<Callable, ApiError> {
        let run = self.supervisor.status(id);
        let bridges = lock(&self.bridges);
        let link = bridges
            .get(id)
            .ok_or_else(|| ApiError::new(ApiErrorCode::NotFound, format!("no bridge {id}")))?;
        let unavailable = |why: &str| ApiError::new(ApiErrorCode::Unavailable, why);
        if self.closed() {
            return Err(unavailable("the daemon is stopping"));
        }
        if !link.enabled {
            return Err(unavailable("the bridge is stopped"));
        }
        let known = link
            .known
            .clone()
            .ok_or_else(|| unavailable("the bridge hasn't said hello yet"))?;
        let client = link
            .client
            .clone()
            .ok_or_else(|| unavailable("the bridge's token isn't known yet"))?;
        let process_since = if link.url_mode {
            None
        } else {
            match run {
                // A child can say hello before its pid is recorded, or after
                // the wall clock rolls back. Its lifetime is unique either way.
                Some(RunState::Running { since, .. })
                    if link.sender.as_ref().is_some_and(Authority::live) =>
                {
                    Some(since)
                }
                Some(RunState::Running { .. }) => {
                    return Err(unavailable("the bridge is starting: no hello yet"));
                }
                _ => return Err(unavailable("the bridge isn't running")),
            }
        };
        Ok(Callable {
            sender: link.sender.clone(),
            client,
            permits: link.permits.clone(),
            known,
            process_since,
        })
    }

    /// What the executor calls a bridge's actions through: its client, at its hello's address
    /// with its own token, and its permits (SPEC §8.1's `limits.max_in_flight`). Refused, with
    /// the reason, when the bridge can't be called: `not_found` for a bridge it doesn't have
    /// (never registered, or removed), `unavailable` for one stopped, not running, or with no
    /// hello since its process started. Nothing reached the bridge then.
    pub fn action_caller(&self, id: &BridgeId) -> Result<ActionCaller, ApiError> {
        let callable = self.callable(id)?;
        let sender = callable.sender.filter(Authority::live).ok_or_else(|| {
            ApiError::new(
                ApiErrorCode::Unavailable,
                "Waiting for a fresh bridge hello.",
            )
        })?;
        Ok(ActionCaller {
            sender,
            client: callable.client,
            permits: callable.permits,
        })
    }

    pub(crate) fn sender_published(&self, id: &BridgeId) -> bool {
        lock(&self.bridges)
            .get(id)
            .and_then(|l| l.sender.as_ref())
            .is_some_and(Authority::live)
    }

    /// The hello's facts, for checking results: `None` before a hello.
    pub fn known(&self, id: &BridgeId) -> Option<Arc<Known>> {
        lock(&self.bridges).get(id).and_then(|l| l.known.clone())
    }

    /// Registry publishes a change of mode or enablement before Links.
    /// Check agreement here. Core rejects a disabled member as a conflict.
    /// A regenerated URL still shows the previous account until its first
    /// hello with the new token.
    pub(crate) fn approval_hello(&self, registration: &Registration) -> Option<Arc<Known>> {
        self.published_hello(registration, false)
    }

    /// A new connection needs a live sender with a hello from this run.
    pub(crate) fn review_hello(&self, registration: &Registration) -> Option<Arc<Known>> {
        self.published_hello(registration, true)
    }

    fn published_hello(&self, registration: &Registration, connecting: bool) -> Option<Arc<Known>> {
        let bridges = lock(&self.bridges);
        let link = bridges.get(&registration.id)?;
        if link.url_mode != matches!(registration.mode, Mode::Url(_))
            || link.enabled != registration.enabled
            || link.regenerated_at.is_some()
            || (connecting
                && (!link.enabled
                    || link.restored_url
                    || link.unpublished
                    || link.client.is_none()))
            || (link.enabled && !link.sender.as_ref().is_some_and(Authority::live))
        {
            return None;
        }
        link.known.clone()
    }

    /// Whether a command bridge's settings wait for a restart: from a `restart_required` answer
    /// until its process next starts. Always false for a URL bridge.
    pub fn restart_required(&self, id: &BridgeId) -> bool {
        let run = self.supervisor.status(id);
        let asked = lock(&self.bridges)
            .get(id)
            .filter(|l| !l.url_mode)
            .and_then(|l| l.restart_required);
        let Some(asked) = asked else {
            return false;
        };
        match run {
            Some(RunState::Running { since, .. }) => since == asked,
            Some(RunState::Exited { started_at, .. }) => started_at == asked,
            _ => true,
        }
    }

    /// Where the bridge stands, and the facts beside it.
    pub fn status(&self, id: &BridgeId, registered: &Registered) -> LinkStatus {
        let now = self.timer.now();
        let (process, process_started_at) = if registered.url_mode {
            (None, None)
        } else {
            match self.supervisor.status(id) {
                Some(RunState::Starting { since }) => (Some(Process::Starting { since }), None),
                Some(RunState::Running { since, .. }) => {
                    (Some(Process::Running { since }), Some(since))
                }
                Some(RunState::Exited {
                    exit,
                    started_at,
                    ended_at,
                    restart_at,
                }) => (
                    Some(Process::Exited {
                        exit,
                        started_at,
                        ended_at,
                        restart_at,
                        last_lines: self.supervisor.tail(id, LAST_LINES),
                    }),
                    // Its last process's, as `bridges.get`'s golden shows an exited one.
                    Some(started_at),
                ),
                Some(RunState::Stopping | RunState::Stopped) | None => (Some(Process::Idle), None),
            }
        };
        let restart_required = self.restart_required(id);
        let pushed = self.board.get(id).map(|b| Reported {
            at: b.at,
            state: b.state,
            message: b.message,
            until: b.until.map(|u| u.as_jiff()),
        });
        let bridges = lock(&self.bridges);
        let link = bridges.get(id);
        let said = link.and_then(|l| l.known.as_ref()).map(|k| Reported {
            at: k.at,
            state: k.state,
            message: k.message.clone(),
            until: None,
        });
        // Regenerated, a URL bridge has said no hello with its token until one is taken.
        let regenerated_at = link.and_then(|l| l.regenerated_at);
        let restored_url = link.is_some_and(|l| l.restored_url) && regenerated_at.is_none();
        let hello = said
            .clone()
            .filter(|_| regenerated_at.is_none() && !restored_url);
        let waiting_since = link.map_or(registered.registered_at, |l| l.waiting_since);
        let facts = Facts {
            now,
            enabled: registered.enabled,
            removing: registered.removing,
            blocked: registered.blocked,
            keyring: registered.keyring.clone(),
            hello_refused: link.and_then(|l| l.refused.clone()),
            process,
            waiting_since: regenerated_at.map_or(waiting_since, |at| at.max(waiting_since)),
            restored_url,
            reported: newest(pushed.clone(), hello.clone()),
            hello: hello.clone(),
            health: link.map(|l| l.health.clone()).unwrap_or_default(),
        };
        let heard = [
            said.map(|h| h.at),
            pushed.map(|p| p.at),
            link.and_then(|l| l.health.last.as_ref().map(|h| h.at)),
        ]
        .into_iter()
        .flatten()
        .max();
        // Read only: each of these went through `heard`, which keeps the time; moving `seen`
        // here would let `heard` see no move, and the store never get it.
        let last_seen_at = heard.max(lock(&self.seen).get(id).map(|at| **at));
        let mut previous = lock(&self.previous);
        let status = bridge_state::status(&facts, previous.get(id));
        previous.insert(id.clone(), status.clone());
        LinkStatus {
            status,
            restart_required,
            process_started_at,
            last_seen_at,
        }
    }
}

/// The newer of two reports.
fn newest(a: Option<Reported>, b: Option<Reported>) -> Option<Reported> {
    match (a, b) {
        (Some(a), Some(b)) => Some(if b.at > a.at { b } else { a }),
        (a, b) => a.or(b),
    }
}

impl Drop for Links {
    fn drop(&mut self) {
        if let Some(sweeper) = lock(&self.sweeper).take() {
            sweeper.abort();
        }
        if let Some(keeper) = lock(&self.keeper).take() {
            keeper.abort();
        }
        for link in lock(&self.bridges).values_mut() {
            if let Some(task) = link.health_task.take() {
                task.abort();
            }
            link.requests.abort_all();
        }
    }
}
