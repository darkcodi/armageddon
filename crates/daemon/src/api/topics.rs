//! The `bridges` and `coverage` topics (plan §3.3): one task, their only publisher.
//!
//! Every fact a bridge's status or coverage is made of marks it in [`Changes`]. The task takes
//! the marks, recomputes what they touch, and pushes what changed. A status is recomputed on
//! every fact, not only when asked, so ok → unreachable → ok gets a fresh `since` each time. A
//! scope that goes stale by time alone is woken for: the task sleeps until the earliest
//! `stale_at`.
//!
//! A subscribe, and every read of the bridges, is a message to the task. It first takes what is
//! marked, then answers from what it keeps, so a snapshot's `seq` is atomic with the pushes: the
//! subscriber gets every push after it, and none it already has.
//!
//! **The lag rule.** Each topic is a broadcast of [`TOPIC_CAPACITY`] encoded lines, shared by
//! its subscribers. One more than that behind, a subscriber is told `lagged` and its
//! subscription ends (the connection's forwarder does that). Nothing waits on a subscriber: a
//! send to a broadcast never blocks, and a topic holds at most its capacity of lines.

use std::collections::{BTreeMap, BTreeSet};
use std::future::pending;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use armageddon_proto::local_api::wire::encode_line;
use armageddon_proto::local_api::{
    Bridge, BridgesChange, CoverageChange, Push, PushData, ScopeSummary, Snapshot, Subscribed,
};
use armageddon_proto::{BridgeId, ScopeId, Timestamp};
use tokio::sync::{broadcast, mpsc, oneshot, watch};

use super::view;
use crate::changes::Changes;
use crate::registry::Registry;
use crate::store::StoreHandle;
use crate::timer::Timer;

/// How many pushes a subscriber may be behind before it is told `lagged` (plan §3.3).
pub const TOPIC_CAPACITY: usize = 1024;

/// A push, encoded once, with its `seq`.
#[derive(Clone, Debug)]
pub struct Line {
    pub seq: u64,
    pub bytes: Arc<[u8]>,
}

/// One topic's pushes.
pub struct Hub {
    tx: broadcast::Sender<Line>,
    seq: AtomicU64,
}

impl Hub {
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
    fn publish(&self, data: &PushData) {
        let seq = self.seq() + 1;
        let line = Push::new(seq, data)
            .map_err(|e| e.to_string())
            .and_then(|push| encode_line(&push).map_err(|e| e.to_string()));
        match line {
            Ok(bytes) => {
                self.seq.store(seq, Ordering::SeqCst);
                // An error means nobody subscribes: nothing to do.
                let _ = self.tx.send(Line {
                    seq,
                    bytes: bytes.into(),
                });
            }
            Err(e) => tracing::error!(error = %e, "a push couldn't be encoded"),
        }
    }
}

/// A new subscription: its answer, and the pushes after it.
pub struct Subscription {
    pub subscribed: Subscribed,
    pub lines: broadcast::Receiver<Line>,
    pub hub: Arc<Hub>,
}

enum Ask {
    Subscribe {
        coverage: bool,
        reply: oneshot::Sender<Result<Subscription, String>>,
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
    /// Starts the task. It ends when `stop` turns true.
    pub fn start(
        registry: Arc<Registry>,
        store: StoreHandle,
        timer: Arc<dyn Timer>,
        changes: Arc<Changes>,
        capacity: usize,
        stop: watch::Receiver<bool>,
    ) -> (Self, tokio::task::JoinHandle<()>) {
        let (asks, rx) = mpsc::channel(64);
        let task = Task {
            registry,
            store,
            timer,
            changes,
            bridges_hub: Arc::new(Hub::new(capacity)),
            coverage_hub: Arc::new(Hub::new(capacity)),
            bridges: BTreeMap::new(),
            scopes: BTreeMap::new(),
            stale_at: BTreeMap::new(),
        };
        let handle = tokio::spawn(task.run(rx, stop));
        (Self { asks }, handle)
    }

    async fn ask<T>(&self, ask: impl FnOnce(oneshot::Sender<T>) -> Ask) -> Result<T, Stopping> {
        let (tx, rx) = oneshot::channel();
        self.asks.send(ask(tx)).await.map_err(|_| Stopping)?;
        rx.await.map_err(|_| Stopping)
    }

    /// Subscribes to `bridges`, or to `coverage`.
    pub async fn subscribe(
        &self,
        coverage: bool,
    ) -> Result<Result<Subscription, String>, Stopping> {
        self.ask(|reply| Ask::Subscribe { coverage, reply }).await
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
}

impl Task {
    async fn run(mut self, mut asks: mpsc::Receiver<Ask>, mut stop: watch::Receiver<bool>) {
        for bridge in self.registry.list() {
            self.changes.bridge(&bridge.registration.id);
            self.changes.coverage(&bridge.registration.id);
        }
        loop {
            if *stop.borrow_and_update() {
                return;
            }
            self.apply().await;
            let wake = self.stale_at.values().min().copied();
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
                ask = asks.recv() => match ask {
                    Some(ask) => {
                        self.apply().await;
                        self.answer(ask);
                    }
                    None => return,
                },
                () = self.changes.changed() => {}
                () = sleep => {
                    let now: Timestamp = self.timer.now().into();
                    for (bridge, _) in self.stale_at.iter().filter(|(_, at)| **at <= now) {
                        self.changes.coverage(bridge);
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
                coverage: false, ..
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
            Ask::Subscribe { coverage: true, .. } | Ask::Scopes(_) => {}
        }
        // A reply's receiver gone means the caller stopped waiting: nothing to do.
        match ask {
            Ask::Subscribe { coverage, reply } => {
                let (hub, snapshot) = if coverage {
                    (&self.coverage_hub, Snapshot::Coverage(self.all_scopes()))
                } else {
                    (&self.bridges_hub, Snapshot::Bridges(self.listed()))
                };
                let subscribed = Subscribed::new(hub.seq(), &snapshot)
                    .map(|subscribed| Subscription {
                        subscribed,
                        lines: hub.tx.subscribe(),
                        hub: hub.clone(),
                    })
                    .map_err(|e| e.to_string());
                let _ = reply.send(subscribed);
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
    /// holds its counts.
    async fn apply(&mut self) {
        let dirty = self.changes.take();
        if dirty.is_empty() {
            return;
        }
        let mut touched: BTreeSet<BridgeId> = dirty.bridges;
        touched.extend(dirty.removed);
        for id in dirty.coverage {
            self.recount(&id).await;
            touched.insert(id);
        }
        for id in touched {
            self.refresh(id);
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
                        .publish(&PushData::Bridges(BridgesChange::Changed {
                            bridge: Box::new(bridge.clone()),
                        }));
                    self.bridges.insert(id, bridge);
                }
            }
            None => {
                if self.bridges.remove(&id).is_some() {
                    self.bridges_hub
                        .publish(&PushData::Bridges(BridgesChange::Removed {
                            id: id.clone(),
                        }));
                }
                self.stale_at.remove(&id);
                if self.scopes.remove(&id).is_some_and(|s| !s.is_empty()) {
                    self.coverage_hub
                        .publish(&PushData::Coverage(CoverageChange::BridgeRemoved {
                            bridge: id,
                        }));
                }
            }
        }
    }

    /// Reads the bridge's scopes now, and pushes each that changed. A scope gone (only a removal,
    /// or a declared scope with no report that a new hello leaves out) is said by
    /// `bridge_removed`, then each of the bridge's scopes again.
    async fn recount(&mut self, id: &BridgeId) {
        let now = self.timer.now();
        let bridge = id.clone();
        let scopes = match self.store.call(move |s| s.coverage_now(&bridge, now)).await {
            Ok(scopes) => scopes,
            Err(e) => {
                tracing::error!(bridge = id.as_str(), error = %e, "couldn't read a bridge's coverage");
                return;
            }
        };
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
                .publish(&PushData::Coverage(CoverageChange::BridgeRemoved {
                    bridge: id.clone(),
                }));
        }
        for (scope, summary) in &next {
            if gone || old.get(scope) != Some(summary) {
                self.coverage_hub
                    .publish(&PushData::Coverage(CoverageChange::Changed {
                        scope: summary.clone(),
                    }));
            }
        }
        if !next.is_empty() {
            self.scopes.insert(id.clone(), next);
        }
    }
}
