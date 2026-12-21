//! The live topics, including the agents and watched sessions (plan §3.3): one
//! task, their only publisher. [`live`](super::live) and [`agents`] read the marked
//! topics in a single store job and keep their last published images.
//!
//! Every fact a bridge's status or coverage is made of marks it in [`Changes`]. The task takes
//! the marks, recomputes what they touch, and pushes what changed. A status is recomputed on
//! every fact, not only when asked, so ok → unreachable → ok gets a fresh `since` each time. A
//! scope going stale, Focus ending or a calendar boundary can wake the task.
//!
//! The proposals and the workstreams are marked the same way, inside the store job that changed
//! them. The Inbox is also read again for coverage, changes to Attention or event evidence,
//! and at the calendar deadlines (including midnight for `decided_today`). A change of a
//! bridge's status can change the summary's `behind`.
//!
//! A subscribe, and every read of the bridges, is a message to the task. It first takes what is
//! marked, then answers from what it keeps, so a snapshot's `seq` is atomic with the pushes: the
//! subscriber gets every push after it, and none it already has. `notifications`' snapshot is
//! empty: notices are moments.
//!
//! `pins` pushes the changes each pin write queued in its own store job, in the order they were
//! committed; a subscribe's snapshot is read in the job that drains them.
//!
//! **The lag rule.** Each topic is a broadcast of [`TOPIC_CAPACITY`] encoded lines, shared by
//! its subscribers. One more than that behind, a subscriber is told `lagged` and its
//! subscription ends (the connection's forwarder does that). Nothing waits on a subscriber: a
//! send to a broadcast never blocks, and a topic holds at most its capacity of lines.

mod agents;
mod health;

use std::collections::{BTreeMap, BTreeSet};
use std::future::pending;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use armageddon_proto::local_api::activity::ActivityPage;
use armageddon_proto::local_api::pins::PinList;
use armageddon_proto::local_api::topics::{HomeChange, Topic};
use armageddon_proto::local_api::wire::encode_line;
use armageddon_proto::local_api::workstreams::{WorkstreamProposal, WorkstreamProposalList};
use armageddon_proto::local_api::{
    ApiError, ApiErrorCode, Bridge, BridgeStatus, BridgesChange, CoverageChange, Notice, Push,
    PushData, ScopeSummary, SessionId, Snapshot, WorkstreamProposalId,
};
use armageddon_proto::{BridgeId, ScopeId, Timestamp};
use tokio::sync::{broadcast, mpsc, oneshot, watch};

use super::live::{self, Live, Lost};
use super::peer::Verdict;
use super::permissions::withhold_push;
use super::settled::{Settled, Tell};
use super::view;
use crate::changes::Changes;
use crate::executor::Executor;
use crate::registry::Registry;
use crate::store::StoreHandle;
use crate::timer::{RECHECK, Timer};

/// How many pushes a subscriber may be behind before it is told `lagged` (plan §3.3).
pub const TOPIC_CAPACITY: usize = 1024;

/// A push and its sequence number. Only search permissions need two views.
#[derive(Clone)]
pub struct Line {
    pub seq: u64,
    bytes: Arc<[u8]>,
    app: Option<Arc<[u8]>>,
    /// Not a push: the topic's set changed in a way its pushes can't say. Each subscriber is
    /// told `lagged`, and its subscription ends.
    pub reset: bool,
}

/// One topic's pushes.
pub struct Hub {
    tx: broadcast::Sender<Line>,
    seq: AtomicU64,
}

fn internal(message: impl Into<String>) -> ApiError {
    ApiError::new(ApiErrorCode::Internal, message)
}

impl Line {
    pub(super) fn for_peer(self, peer: Verdict) -> Arc<[u8]> {
        match (peer, self.app) {
            (Verdict::App, Some(bytes)) => bytes,
            _ => self.bytes,
        }
    }

    fn encode(seq: u64, mut data: PushData) -> Result<Self, String> {
        let encode = |data: &PushData| {
            let push = Push::new(seq, data).map_err(|e| e.to_string())?;
            encode_line(&push)
                .map(Arc::<[u8]>::from)
                .map_err(|e| e.to_string())
        };
        let mut bytes = encode(&data)?;
        let app = if withhold_push(&mut data) {
            Some(std::mem::replace(&mut bytes, encode(&data)?))
        } else {
            None
        };
        Ok(Self {
            seq,
            bytes,
            app,
            reset: false,
        })
    }
}

impl Hub {
    fn subscribe(
        self: &Arc<Self>,
        snapshot: Snapshot,
        lease: Option<Arc<agents::Lease>>,
    ) -> Result<Subscription, ApiError> {
        Ok(Subscription {
            seq: self.seq(),
            snapshot,
            lines: self.tx.subscribe(),
            hub: self.clone(),
            lease,
        })
    }

    fn new(capacity: usize) -> Self {
        Self {
            tx: broadcast::channel(capacity.max(1)).0,
            seq: AtomicU64::new(0),
        }
    }

    /// The `seq` of its newest push.
    pub fn seq(&self) -> u64 {
        self.seq.load(Ordering::SeqCst)
    }

    /// Encodes and sends a push. A push too long for a line isn't sent (a bridge's view never
    /// comes near 16 MiB): the next change of the same thing is.
    fn publish(&self, data: PushData) {
        let seq = self.seq() + 1;
        match Line::encode(seq, data) {
            Ok(line) => {
                self.seq.store(seq, Ordering::SeqCst);
                // An error means nobody subscribes: nothing to do.
                let _ = self.tx.send(line);
            }
            Err(e) => tracing::error!(error = %e, "a push couldn't be encoded"),
        }
    }

    /// Ends every subscription to the topic with `lagged`: they subscribe again.
    fn reset(&self) {
        // An error means nobody subscribes: nothing to do.
        let _ = self.tx.send(Line {
            seq: self.seq(),
            bytes: Arc::from(Vec::new()),
            app: None,
            reset: true,
        });
    }
}

/// Tests only: holds the topics task while `held` reads true. It takes no marks and answers
/// nothing meanwhile; the asks that come wait, counted in `waiting`, and are answered once it
/// is let go, after the marks.
#[derive(Clone)]
pub struct Hold {
    pub held: watch::Receiver<bool>,
    pub waiting: Arc<watch::Sender<usize>>,
}

/// A new subscription: its answer, and the pushes after it.
pub struct Subscription {
    pub seq: u64,
    pub snapshot: Snapshot,
    pub lines: broadcast::Receiver<Line>,
    pub hub: Arc<Hub>,
    pub(super) lease: Option<Arc<agents::Lease>>,
}

/// A topic the task publishes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Which {
    Agents,
    Agent(SessionId),
    Bridges,
    Coverage,
    Inbox,
    Workstreams,
    Notifications,
    Home,
    Activity,
    Pins,
}

impl Which {
    /// The task's topic; `None` for one it doesn't publish.
    pub fn of(topic: &Topic) -> Option<Self> {
        match topic {
            Topic::Bridges => Some(Self::Bridges),
            Topic::Coverage => Some(Self::Coverage),
            Topic::Inbox => Some(Self::Inbox),
            Topic::Workstreams => Some(Self::Workstreams),
            Topic::Notifications => Some(Self::Notifications),
            Topic::Activity => Some(Self::Activity),
            Topic::Agents => Some(Self::Agents),
            Topic::Agent(id) => Some(Self::Agent(id.clone())),
            Topic::Home => Some(Self::Home),
            Topic::Pins => Some(Self::Pins),
            Topic::BridgeLog(_) => None,
        }
    }
}

enum Ask {
    Subscribe {
        which: Which,
        reply: oneshot::Sender<Result<Subscription, ApiError>>,
    },
    Bridges(oneshot::Sender<Vec<Bridge>>),
    Bridge(BridgeId, oneshot::Sender<Option<Bridge>>),
    Scopes(oneshot::Sender<Vec<ScopeSummary>>),
}

/// The way to the topics task.
#[derive(Clone)]
pub struct Topics {
    asks: mpsc::Sender<Ask>,
}

/// The topics task has ended: the daemon is stopping.
#[derive(Debug, thiserror::Error)]
#[error("the daemon is stopping")]
pub struct Stopping;

impl Topics {
    /// Starts the task. It ends when `stop` turns true. `hold`: tests only.
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        registry: Arc<Registry>,
        store: StoreHandle,
        executor: Arc<Executor>,
        timer: Arc<dyn Timer>,
        changes: Arc<Changes>,
        capacity: usize,
        stop: watch::Receiver<bool>,
        hold: Option<Hold>,
    ) -> (Self, tokio::task::JoinHandle<()>) {
        let (asks, rx) = mpsc::channel(64);
        let started = timer.now().into();
        let task = Task {
            registry,
            store,
            timer,
            changes,
            bridges_hub: Arc::new(Hub::new(capacity)),
            coverage_hub: Arc::new(Hub::new(capacity)),
            inbox_hub: Arc::new(Hub::new(capacity)),
            workstreams_hub: Arc::new(Hub::new(capacity)),
            notices_hub: Arc::new(Hub::new(capacity)),
            activity_hub: Arc::new(Hub::new(capacity)),
            home_hub: Arc::new(Hub::new(capacity)),
            home_proposals: BTreeMap::new(),
            home_loaded: false,
            pins_hub: Arc::new(Hub::new(capacity)),
            pin_list: None,
            executor,
            settled: Settled::new(started),
            health: health::Health::default(),
            page: None,
            bridges: BTreeMap::new(),
            scopes: BTreeMap::new(),
            stale_at: BTreeMap::new(),
            live: Live::default(),
            agents: agents::Agents::new(capacity),
            hold,
        };
        let handle = tokio::spawn(task.run(rx, stop));
        (Self { asks }, handle)
    }

    async fn ask<T>(&self, ask: impl FnOnce(oneshot::Sender<T>) -> Ask) -> Result<T, Stopping> {
        let (tx, rx) = oneshot::channel();
        self.asks.send(ask(tx)).await.map_err(|_| Stopping)?;
        rx.await.map_err(|_| Stopping)
    }

    /// Subscribes to `which`.
    pub async fn subscribe(
        &self,
        which: Which,
    ) -> Result<Result<Subscription, ApiError>, Stopping> {
        self.ask(|reply| Ask::Subscribe { which, reply }).await
    }

    /// Every bridge, by id, as last pushed.
    pub async fn bridges(&self) -> Result<Vec<Bridge>, Stopping> {
        self.ask(Ask::Bridges).await
    }

    pub async fn bridge(&self, id: &BridgeId) -> Result<Option<Bridge>, Stopping> {
        let id = id.clone();
        self.ask(|reply| Ask::Bridge(id, reply)).await
    }

    /// Every scope, as last pushed.
    pub async fn scopes(&self) -> Result<Vec<ScopeSummary>, Stopping> {
        self.ask(Ask::Scopes).await
    }
}

struct Task {
    registry: Arc<Registry>,
    store: StoreHandle,
    timer: Arc<dyn Timer>,
    changes: Arc<Changes>,
    bridges_hub: Arc<Hub>,
    coverage_hub: Arc<Hub>,
    /// Each bridge as last pushed.
    bridges: BTreeMap<BridgeId, Bridge>,
    /// Each bridge's scopes as last pushed.
    scopes: BTreeMap<BridgeId, BTreeMap<ScopeId, ScopeSummary>>,
    /// When each bridge's first fresh scope goes stale by time alone.
    stale_at: BTreeMap<BridgeId, Timestamp>,
    inbox_hub: Arc<Hub>,
    workstreams_hub: Arc<Hub>,
    notices_hub: Arc<Hub>,
    activity_hub: Arc<Hub>,
    home_hub: Arc<Hub>,
    home_proposals: BTreeMap<WorkstreamProposalId, WorkstreamProposal>,
    home_loaded: bool,
    pins_hub: Arc<Hub>,
    /// The pins, read for the subscribes `respond` answers now in the job that drained their
    /// changes; `Err` holds the words to refuse them with.
    pin_list: Option<Result<PinList, String>>,
    /// The Inbox and the workstreams as last pushed.
    live: Live,
    agents: agents::Agents,
    /// Tells core each bridge's settled status, through the executor.
    executor: Arc<Executor>,
    settled: Settled,
    health: health::Health,
    /// Activity's newest page, read for the subscribes `respond` answers now; `Err` holds the
    /// words to refuse them with.
    page: Option<Result<ActivityPage, String>>,
    hold: Option<Hold>,
}

impl Task {
    async fn run(mut self, mut asks: mpsc::Receiver<Ask>, mut stop: watch::Receiver<bool>) {
        for bridge in self.registry.list() {
            self.changes.bridge(&bridge.registration.id);
            self.changes.coverage(&bridge.registration.id);
        }
        self.changes.proposals();
        self.changes.home();
        self.changes.workstreams();
        // Keep the running-time recheck across requests. Wall time might
        // jump backwards, or the system zone change, before the next edge.
        let mut recheck = self.timer.sleep(RECHECK);
        loop {
            if *stop.borrow_and_update() {
                return;
            }
            let Some(waiting) = self.held(&mut stop, &mut asks).await else {
                return;
            };
            self.respond(waiting).await;
            let wake = self
                .stale_at
                .values()
                .min()
                .copied()
                .into_iter()
                .chain(self.live.next_attention_wake())
                .min();
            let timer = self.timer.clone();
            let sleep = async move {
                match wake {
                    Some(at) => timer.sleep_until(at.as_jiff()).await,
                    None => pending().await,
                }
            };
            tokio::select! {
                biased;
                changed = stop.changed() => {
                    if changed.is_err() {
                        return;
                    }
                }
                () = &mut recheck => {
                    recheck = self.timer.sleep(RECHECK);
                }
                ask = asks.recv() => match ask {
                    Some(ask) => self.respond(vec![ask]).await,
                    None => return,
                },
                () = self.changes.changed() => {}
                () = tokio::time::sleep_until(self.agents.next_flush), if self.changes.entries_pending() => {}
                // apply checks all deadlines, regardless of which wake won.
                () = sleep => {}
            }
        }
    }

    /// Waits while the hold reads true, keeping the asks that come: those to answer. `None`:
    /// the daemon is stopping.
    async fn held(
        &mut self,
        stop: &mut watch::Receiver<bool>,
        asks: &mut mpsc::Receiver<Ask>,
    ) -> Option<Vec<Ask>> {
        let mut waiting = Vec::new();
        let Some(hold) = &mut self.hold else {
            return Some(waiting);
        };
        while *hold.held.borrow_and_update() {
            tokio::select! {
                changed = hold.held.changed() => {
                    if changed.is_err() {
                        break;
                    }
                }
                changed = stop.changed() => {
                    if changed.is_err() || *stop.borrow() {
                        return None;
                    }
                }
                ask = asks.recv() => match ask {
                    Some(ask) => {
                        waiting.push(ask);
                        hold.waiting.send_replace(waiting.len());
                    }
                    None => return None,
                },
            }
        }
        hold.waiting.send_replace(0);
        Some(waiting)
    }

    /// Takes what is marked, then answers each ask: a snapshot is the state the pushes before
    /// its `seq` made.
    ///
    /// A subscribe to `inbox` or `workstreams` while the task holds no good read of it reads
    /// it again first: the read at start, or every read since, may have failed. A subscribe to
    /// `activity` reads Activity's newest page, in the job that drains its items.
    ///
    /// Then core is told each bridge's settled status that is due.
    async fn respond(&mut self, asks: Vec<Ask>) {
        self.agents.reap(&self.changes);
        self.apply(&asks).await;
        for ask in asks {
            self.answer(ask);
        }
        self.agents.reap(&self.changes);
        self.page = None;
        self.pin_list = None;
        self.settle().await;
    }

    fn requested(&self, asks: &[Ask]) -> (bool, bool, bool) {
        let asked = |want: Which| {
            asks.iter()
                .any(|a| matches!(a, Ask::Subscribe { which, .. } if *which == want))
        };
        let inbox = asked(Which::Inbox) && self.live.inbox().is_none();
        let workstreams = asked(Which::Workstreams) && self.live.workstreams().is_none();
        let page = asked(Which::Activity);
        (inbox, workstreams, page)
    }

    /// Tells core what is due of each bridge's settled status. One that fails stays due, for
    /// the next settle (each apply's), never retried here. Its failure is logged once, until
    /// it is told.
    async fn settle(&mut self) {
        for tell in self.settled.due(&self.bridges) {
            let told = match &tell {
                Tell::NeedsSettings(id, needs) => {
                    self.executor
                        .bridge_needs_settings(id.clone(), *needs)
                        .await
                }
            };
            match told {
                Ok(()) => {
                    if self.settled.told(tell.clone()) {
                        tracing::info!(
                            bridge = tell.bridge().as_str(),
                            "core is told the bridge's status again"
                        );
                    }
                }
                Err(e) => {
                    if self.settled.failed(&tell) {
                        tracing::error!(
                            bridge = tell.bridge().as_str(),
                            error = %e,
                            "couldn't tell core the bridge's status; it is told again at the \
                             next change"
                        );
                    }
                }
            }
        }
    }

    /// Answers from what the task keeps. A read of the bridges rebuilds them first (a status
    /// can be read without a fact having changed: `bridges.get` right after `register`), and
    /// pushes what that changed.
    fn answer(&mut self, ask: Ask) {
        match &ask {
            Ask::Subscribe {
                which: Which::Bridges,
                ..
            }
            | Ask::Bridges(_) => {
                let ids: BTreeSet<BridgeId> = self
                    .registry
                    .list()
                    .into_iter()
                    .map(|b| b.registration.id)
                    .chain(self.bridges.keys().cloned())
                    .collect();
                for id in ids {
                    self.refresh(id);
                }
            }
            Ask::Bridge(id, _) => self.refresh(id.clone()),
            Ask::Subscribe { .. } | Ask::Scopes(_) => {}
        }
        // The refreshes may have turned a bridge's status.
        self.runtime_behind();
        // A reply's receiver gone means the caller stopped waiting: nothing to do.
        match ask {
            Ask::Subscribe { which, reply } => {
                // A topic the task holds no good read of is refused, never answered empty. The
                // words are the daemon's own: nothing of the store's error.
                let (hub, snapshot) = match which {
                    Which::Home => {
                        if !self.home_loaded {
                            let _ = reply.send(Err(internal("Home couldn't be read")));
                            return;
                        }
                        let mut proposals: Vec<WorkstreamProposal> =
                            self.home_proposals.values().cloned().collect();
                        proposals.sort_by(|a, b| (b.updated_at, &b.id).cmp(&(a.updated_at, &a.id)));
                        (
                            &self.home_hub,
                            Snapshot::Home(WorkstreamProposalList { proposals }),
                        )
                    }
                    Which::Agents => {
                        let _ = reply.send(self.agents.subscribe());
                        return;
                    }
                    Which::Agent(id) => {
                        let _ = reply.send(self.agents.session(id, &self.changes));
                        return;
                    }
                    Which::Bridges => (&self.bridges_hub, Snapshot::Bridges(self.listed())),
                    Which::Coverage => (&self.coverage_hub, Snapshot::Coverage(self.all_scopes())),
                    Which::Inbox => match self.live.inbox() {
                        Some(inbox) => (&self.inbox_hub, Snapshot::Inbox(Box::new(inbox))),
                        None => {
                            let _ = reply.send(Err(internal("the Inbox couldn't be read")));
                            return;
                        }
                    },
                    Which::Workstreams => match self.live.workstreams() {
                        Some(list) => (&self.workstreams_hub, Snapshot::Workstreams(list)),
                        None => {
                            let _ = reply.send(Err(internal("the workstreams couldn't be read")));
                            return;
                        }
                    },
                    Which::Notifications => {
                        (&self.notices_hub, Snapshot::Notifications(Vec::new()))
                    }
                    Which::Pins => match &self.pin_list {
                        Some(Ok(list)) => (&self.pins_hub, Snapshot::Pins(Box::new(list.clone()))),
                        Some(Err(why)) => {
                            let _ = reply.send(Err(internal(why.clone())));
                            return;
                        }
                        None => {
                            let _ = reply.send(Err(internal("the pins couldn't be read")));
                            return;
                        }
                    },
                    Which::Activity => match &self.page {
                        Some(Ok(page)) => (&self.activity_hub, Snapshot::Activity(page.clone())),
                        Some(Err(why)) => {
                            let _ = reply.send(Err(internal(why.clone())));
                            return;
                        }
                        None => {
                            let _ = reply.send(Err(internal("Activity couldn't be read")));
                            return;
                        }
                    },
                };
                let _ = reply.send(hub.subscribe(snapshot, None));
            }
            Ask::Bridges(reply) => {
                let _ = reply.send(self.listed());
            }
            Ask::Bridge(id, reply) => {
                let _ = reply.send(self.bridges.get(&id).cloned());
            }
            Ask::Scopes(reply) => {
                let _ = reply.send(self.all_scopes());
            }
        }
    }

    /// Every bridge, in the order they were added, the oldest first (the app's order, which a
    /// relaunch keeps); bridges added at the same time by id.
    fn listed(&self) -> Vec<Bridge> {
        let mut bridges: Vec<Bridge> = self.bridges.values().cloned().collect();
        bridges.sort_by(|a, b| (a.registered_at, &a.id).cmp(&(b.registered_at, &b.id)));
        bridges
    }

    fn all_scopes(&self) -> Vec<ScopeSummary> {
        self.scopes
            .values()
            .flat_map(|s| s.values().cloned())
            .collect()
    }

    /// Takes what is marked, and pushes what changed: coverage first, since a bridge's view
    /// holds its counts; then the Inbox, whose summary holds what is behind, and the
    /// workstreams.
    async fn apply(&mut self, asks: &[Ask]) {
        let mut dirty = self.changes.take();
        let pins_asked = asks.iter().any(|a| {
            matches!(
                a,
                Ask::Subscribe {
                    which: Which::Pins,
                    ..
                }
            )
        });
        let home_asked = asks.iter().any(|a| {
            matches!(
                a,
                Ask::Subscribe {
                    which: Which::Home,
                    ..
                }
            )
        });
        if std::mem::take(&mut dirty.home) || (home_asked && !self.home_loaded) {
            self.refresh_home().await;
        }
        if std::mem::take(&mut dirty.pins) || pins_asked {
            self.pins(pins_asked).await;
        }
        // After a sleep, a bridge read or subscription may run before the
        // timer branch. Refresh expired scopes before answering that read.
        let now = self.timer.now();
        for (id, at) in &self.stale_at {
            if at.as_jiff() <= now {
                dirty.coverage.insert(id.clone());
            }
        }
        let (requested_inbox, requested_workstreams, page) = self.requested(asks);
        let requested_inbox = requested_inbox || self.live.attention_changed(now);
        let plan = self
            .agents
            .plan(asks, dirty.agents || dirty.workstreams, &self.changes);
        if dirty.is_empty() && !requested_inbox && !requested_workstreams && !page && !plan.needed()
        {
            return;
        }
        // The summary's behind is core's too: a scope stale or failing, of an enabled bridge.
        // What changes that reads it again: a proposal, coverage (a report, a hello, or a
        // scope's time to go stale), a bridge removed, or one turned on or off.
        let mut inbox = requested_inbox
            || dirty.workstreams
            || dirty.proposals
            || !dirty.coverage.is_empty()
            || !dirty.removed.is_empty();
        self.health.reset(&dirty);
        let mut health = Vec::new();
        let mut touched: BTreeSet<BridgeId> = dirty.bridges;
        // A registration may already have replaced the one removed.
        dirty.coverage.extend(dirty.removed);
        for id in dirty.coverage {
            self.recount(&id, &mut health).await;
            touched.insert(id);
        }
        for id in touched {
            let was = self.bridges.get(&id).map(|b| b.enabled);
            let key = id.clone();
            self.refresh(id);
            let is = self.bridges.get(&key).map(|b| b.enabled);
            // The registry turns it after the store: the read finds it turned.
            inbox |= was.zip(is).is_some_and(|(was, is)| was != is);
            match self.bridges.get(&key) {
                Some(b) if b.enabled && !matches!(b.status, BridgeStatus::Removing { .. }) => {
                    if let Some(status) = self.settled.settled(b) {
                        let lag = super::settled::lag(status).map(|(lag, _)| lag);
                        health.extend(self.health.runtime(&key, lag, self.timer.now().into()));
                    }
                }
                _ => self.health.forget(&key),
            }
        }
        self.runtime_behind();
        // Even a runtime-only edge needs the current notification policy.
        inbox |= !health.is_empty();
        let workstreams = dirty.workstreams || requested_workstreams;
        if inbox || workstreams || dirty.activity || page || plan.needed() {
            self.reread(inbox, workstreams, page, plan, health).await;
        }
        // After the pushes read before it: Activity's set changed, and each subscriber takes a
        // fresh snapshot.
        if dirty.activity_reset {
            self.activity_hub.reset();
        }
    }

    /// The summary's runtime part from the bridges' views, pushed if that changes it.
    fn runtime_behind(&mut self) {
        let bridges: Vec<&Bridge> = self.bridges.values().collect();
        if let Some(change) = self.live.set_runtime(&bridges) {
            self.inbox_hub.publish(PushData::Inbox(change));
        }
    }

    /// Reads the Inbox (when `inbox`) and the workstreams (when `workstreams`) in one store job,
    /// with the queued notices and Activity items, and Activity's newest page (when `page`, kept
    /// in `self.page` for the subscribes answered next). Read the agents in the same
    /// job. On failure, drop the affected images and reset their subscribers.
    async fn reread(
        &mut self,
        inbox: bool,
        workstreams: bool,
        page: bool,
        plan: agents::Plan,
        health: Vec<Notice>,
    ) {
        let shown = self.live.shown();
        let changes = self.changes.clone();
        let timer = self.timer.clone();
        let read = self
            .store
            .call(move |s| {
                Ok((
                    live::read(s, &changes, timer.now(), &shown, inbox, workstreams, page),
                    plan.read(s, &changes),
                ))
            })
            .await;
        let (mut read, agents) = match read {
            Ok(read) => read,
            Err(e) => {
                // Failed whole: each topic it was reading is lost, as a part that fails is.
                self.agents.lose(&self.changes);
                let lost = self.live.lose_all(inbox, workstreams, &e);
                if page {
                    self.page = Some(Err("Activity couldn't be read".to_owned()));
                }
                self.reset(lost);
                return;
            }
        };
        // The store's words go to the log alone.
        match agents {
            Ok(read) => self.agents.take(read, &self.changes),
            Err(e) => {
                tracing::error!(error=%e,"couldn't read agent topics");
                self.agents.lose(&self.changes);
            }
        }
        let page = read.page.take();
        read.notices.extend(health);
        let mut pushes = self.live.take(read);
        self.page = page.map(|page| match page {
            Ok(page) => {
                self.live.activity_reads();
                Ok(page)
            }
            Err(e) => {
                pushes.lost.activity |= self.live.lose_activity(&e);
                Err("Activity couldn't be read".to_owned())
            }
        });
        for change in pushes.inbox {
            self.inbox_hub.publish(PushData::Inbox(change));
        }
        for change in pushes.workstreams {
            self.workstreams_hub.publish(PushData::Workstreams(change));
        }
        for notice in pushes.notices {
            if let Notice::Health { bridge, scope, .. } = &notice
                && !self.changes.still_watching(bridge, scope.as_ref())
            {
                continue;
            }
            self.notices_hub
                .publish(PushData::Notifications(Box::new(notice)));
        }
        for item in pushes.activity {
            self.activity_hub
                .publish(PushData::Activity(Box::new(item)));
        }
        self.reset(pushes.lost);
    }

    /// Pushes the pin changes queued, in the order they were committed, and reads the pins for
    /// the subscribes asked (when `list`) in the same store job: a snapshot answered at the
    /// hub's `seq` holds exactly the changes pushed before it. A failed read, or changes
    /// dropped, tells each subscriber to start again.
    async fn refresh_home(&mut self) {
        match self.store.call(|s| s.list_workstream_proposals()).await {
            Ok(list) => {
                let next: BTreeMap<WorkstreamProposalId, WorkstreamProposal> = list
                    .proposals
                    .into_iter()
                    .map(|p| (p.id.clone(), p))
                    .collect();
                let removed: Vec<WorkstreamProposalId> = self
                    .home_proposals
                    .keys()
                    .filter(|id| !next.contains_key(*id))
                    .cloned()
                    .collect();
                for id in removed {
                    self.home_hub
                        .publish(PushData::Home(HomeChange::Removed { id }));
                }
                for (id, proposal) in &next {
                    if self.home_proposals.get(id) != Some(proposal) {
                        self.home_hub.publish(PushData::Home(HomeChange::Changed {
                            proposal: Box::new(proposal.clone()),
                        }));
                    }
                }
                self.home_proposals = next;
                self.home_loaded = true;
            }
            Err(e) => {
                tracing::error!(error = %e, "couldn't read workstream proposals for Home");
                self.home_loaded = false;
                self.home_hub.reset();
            }
        }
    }

    async fn pins(&mut self, list: bool) {
        let changes = self.changes.clone();
        let read = self
            .store
            .call(move |s| Ok((changes.take_pins(), list.then(|| s.pins()))))
            .await;
        let refused = || "the pins couldn't be read".to_owned();
        match read {
            Ok((queued, read)) => {
                for change in queued.changes {
                    self.pins_hub.publish(PushData::Pins(change));
                }
                if queued.reset {
                    self.pins_hub.reset();
                }
                self.pin_list = read.map(|read| {
                    read.map_err(|e| {
                        tracing::error!(error = %e, "couldn't read the pins");
                        refused()
                    })
                });
            }
            Err(e) => {
                tracing::error!(error = %e, "couldn't take the pin changes");
                self.pins_hub.reset();
                self.pin_list = list.then(|| Err(refused()));
            }
        }
    }

    /// Tells each subscriber of a topic `lost` to start again (`lagged`): what it holds can't
    /// be vouched for, and a subscribe is refused until the topic reads again.
    fn reset(&self, lost: Lost) {
        if lost.inbox {
            self.inbox_hub.reset();
        }
        if lost.workstreams {
            self.workstreams_hub.reset();
        }
        if lost.activity {
            self.activity_hub.reset();
        }
    }

    /// Rebuilds a bridge's view and pushes it if it changed; a bridge the registry no longer
    /// has is pushed `removed`, and its scopes `bridge_removed`.
    fn refresh(&mut self, id: BridgeId) {
        let coverage =
            view::bridge_coverage(self.scopes.get(&id).into_iter().flat_map(|s| s.values()));
        match view::bridge(&self.registry, &id, coverage) {
            Some(bridge) => {
                if self.bridges.get(&id) != Some(&bridge) {
                    self.bridges_hub
                        .publish(PushData::Bridges(BridgesChange::Changed {
                            bridge: Box::new(bridge.clone()),
                        }));
                    self.bridges.insert(id, bridge);
                }
            }
            None => {
                if self.bridges.remove(&id).is_some() {
                    self.bridges_hub
                        .publish(PushData::Bridges(BridgesChange::Removed { id: id.clone() }));
                }
                self.stale_at.remove(&id);
                if self.scopes.remove(&id).is_some_and(|s| !s.is_empty()) {
                    self.coverage_hub
                        .publish(PushData::Coverage(CoverageChange::BridgeRemoved {
                            bridge: id,
                        }));
                }
            }
        }
    }

    /// Reads the bridge's scopes now, and pushes each that changed. A scope gone (only a removal,
    /// or a declared scope with no report that a new hello leaves out) is said by
    /// `bridge_removed`, then each of the bridge's scopes again.
    async fn recount(&mut self, id: &BridgeId, health: &mut Vec<Notice>) {
        let now = self.timer.now();
        let bridge = id.clone();
        let scopes = match self.store.call(move |s| s.coverage_now(&bridge, now)).await {
            Ok(scopes) => scopes,
            Err(e) => {
                tracing::error!(bridge = id.as_str(), error = %e, "couldn't read a bridge's coverage");
                return;
            }
        };
        if self
            .registry
            .get(id)
            .is_some_and(|b| b.registration.enabled && !b.registration.removing)
        {
            self.health.coverage(id, &scopes, now.into(), health);
        }
        let mut next = BTreeMap::new();
        let mut stale_at: Option<Timestamp> = None;
        for scope in scopes {
            if let Some(at) = scope.stale_at {
                stale_at = Some(stale_at.map_or(at, |s| s.min(at)));
            }
            next.insert(scope.summary.scope.clone(), scope.summary);
        }
        match stale_at {
            Some(at) => self.stale_at.insert(id.clone(), at),
            None => self.stale_at.remove(id),
        };
        let old = self.scopes.remove(id).unwrap_or_default();
        let gone = old.keys().any(|scope| !next.contains_key(scope));
        if gone {
            self.coverage_hub
                .publish(PushData::Coverage(CoverageChange::BridgeRemoved {
                    bridge: id.clone(),
                }));
        }
        for (scope, summary) in &next {
            if gone || old.get(scope) != Some(summary) {
                self.coverage_hub
                    .publish(PushData::Coverage(CoverageChange::Changed {
                        scope: summary.clone(),
                    }));
            }
        }
        if !next.is_empty() {
            self.scopes.insert(id.clone(), next);
        }
    }
}
