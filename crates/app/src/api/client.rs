//! What the app knows from the daemon, and the rules that keep it true: the client's state, with
//! no GPUI and no socket of its own. The store ([`super::store`]) drives it from the
//! connection's events; the tests drive it from a fake daemon.
//!
//! - **Hello first.** A connection says hello before anything else, and the capabilities hello
//!   grants are the one switch every acting button reads ([`Client::can`]).
//! - **Snapshots by seq.** A topic's `subscribe` reply is a snapshot and the seq it reflects. A
//!   push at the next seq applies; one at or below it is already in the snapshot; one beyond
//!   it, or a `lagged`, throws the topic's seq away and subscribes again. Nothing is patched
//!   over a gap: until the fresh snapshot comes, the old one stays and takes no pushes.
//! - **Offline keeps what it knew.** When the connection ends, the data stays as it was then,
//!   with that time, and every call fails until hello again.
//! - **Answers in time.** Every request is answered within its method's [`deadline`] or the
//!   connection is closed as offline, and a call past it fails with [`CallError::Timeout`]: a
//!   daemon that accepts and never answers (wedged, or stopped with its socket still listening)
//!   shows the pill, not old data as if it were current.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use armageddon_proto::BridgeId;
use armageddon_proto::local_api::bridges::{LOG_PAGE, LogPage};
use armageddon_proto::local_api::briefings::DueBriefing;
use armageddon_proto::local_api::topics::{Subscribe, Unsubscribe};
use armageddon_proto::local_api::wire::{
    ApiError, ApiErrorCode, EncodeError, Incoming, Lagged, Push, Request, Response, encode_line,
};
use armageddon_proto::local_api::workstreams::WorkstreamList;
use armageddon_proto::local_api::{
    Bridge, BridgesChange, Call, Capability, ClientHello, ClientKind, CoverageChange,
    DecideRefused, HelloResult, Method, Notice, PinId, ProposalBrief, PushData, ScopeSummary,
    Snapshot, Subscribed, Topic, WorkstreamsChange,
};
use futures::channel::oneshot;
use jiff::Timestamp;

use super::conn::{Conn, Event, SendError, Why};
use super::inbox::InboxState;

/// What the daemon last said, as the app shows it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Data {
    pub bridges: Vec<Bridge>,
    pub coverage: Vec<ScopeSummary>,
    /// Each watched bridge's log, its lines as they came (M3-bridges words them).
    pub logs: HashMap<BridgeId, LogPage>,
    /// The Inbox, once its snapshot came. Never cached: its rows hold a source's words.
    pub inbox: Option<InboxState>,
    /// The workstreams' heads, once their snapshot came. Never cached, as the Inbox.
    pub workstreams: Option<WorkstreamList>,
}

/// Why the app and the daemon don't fit: one of them was updated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Updated {
    /// The app's binary was replaced since it started (`decide_refused: binary_changed`): it
    /// reads and operates live, and decides again once it restarts.
    BinaryChanged,
    /// Hello said `unsupported_version`. `daemon_api` is the version the daemon speaks, when it
    /// said.
    Unsupported { daemon_api: Option<u32> },
}

/// How a call failed. Each is worded by the app ([`super::words`]).
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum CallError {
    /// The daemon answered with an error.
    #[error("{}", .0.code)]
    Api(ApiError),
    /// No connection, or no hello yet.
    #[error("offline")]
    Offline,
    /// The connection doesn't have the method's capability.
    #[error("not allowed")]
    NotAllowed,
    /// The daemon isn't reading its requests.
    #[error("busy")]
    Busy,
    /// The connection ended before the answer.
    #[error("disconnected")]
    Disconnected,
    /// The request would be over the line limit.
    #[error("too large")]
    TooLarge,
    /// No answer within the method's [`deadline`]: the connection was closed as offline.
    #[error("timed out")]
    Timeout,
}

/// How long most requests may wait for their answer: hello, subscribe, and calls the daemon
/// answers from what it has.
pub const ANSWER_PATIENCE: Duration = Duration::from_secs(10);

/// A call the daemon answers by calling the bridge: past the bridge's own connect (2 s) and
/// answer (10 s) limits, with room for the answer.
pub const BRIDGE_PATIENCE: Duration = Duration::from_secs(20);

/// A call that may wait on the keyring, which can ask the person (a macOS keychain prompt): the
/// daemon gives the keyring up to 120 s, and this leaves room for its answer.
pub const KEYRING_PATIENCE: Duration = Duration::from_secs(150);

/// How long `method` may wait for its answer.
pub fn deadline(method: Method) -> Duration {
    match method {
        Method::BridgesRegister
        | Method::BridgesUpdate
        | Method::BridgesEditConnection
        | Method::BridgesRegenerateToken
        | Method::BridgesRemove
        | Method::BridgesToken
        | Method::BridgesSettingsPut => KEYRING_PATIENCE,
        Method::BridgesTest | Method::BridgesSettingsGet => BRIDGE_PATIENCE,
        _ => ANSWER_PATIENCE,
    }
}

/// The client's monotonic clock: the executor's in the app, so tests can advance it.
pub type Monotonic = Box<dyn Fn() -> Instant>;

/// Whether the connection is still open after an event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flow {
    Open,
    Closed,
}

/// One answer on its way: the daemon's reply to one call.
pub type Answer = oneshot::Receiver<Result<Response, CallError>>;

enum Pending {
    Hello,
    Subscribe(Topic),
    /// An unsubscribe's answer, which nothing waits for.
    Quiet,
    Call(oneshot::Sender<Result<Response, CallError>>),
}

struct Watch {
    /// How many pages show it.
    count: usize,
    /// The seq the topic's data reflects; `None` until its snapshot comes.
    seq: Option<u64>,
}

/// How long after a refused subscribe it is asked again, by default: as reconnects go.
const RETRY: [Duration; 4] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(10),
];

/// A subscribe the daemon refused.
struct Refusal {
    error: ApiError,
    /// Refusals in a row.
    tries: usize,
    /// When to ask again; `None` while asked.
    again: Option<Instant>,
}

pub struct Client {
    version: String,
    clock: Monotonic,
    /// Each request still waiting: by id, its method and when it runs out of time.
    asked: HashMap<u64, (Method, Instant)>,
    /// Every call sent, in order: what the tests count on their own clock.
    #[cfg(test)]
    sent: Vec<Method>,
    connection: u64,
    conn: Option<Conn>,
    next_id: u64,
    pending: HashMap<u64, Pending>,
    hello: Option<HelloResult>,
    /// Kept from one hello to the next, so a connection that comes and goes while the daemon
    /// still refuses doesn't flicker.
    updated: Option<Updated>,
    /// A connection was tried, and failed or ended.
    tried: bool,
    watched: HashMap<Topic, Watch>,
    /// The notices hub survives lag and resubscription. An older snapshot on
    /// this connection must never make a moment deliverable twice.
    notices_through: u64,
    // Never part of Data or the offline cache. A new snapshot is a new review
    // even when it repeats the same seq and occurrence after lag.
    due: Option<DueBriefing>,
    due_epoch: u64,
    data: Data,
    pub(crate) activity: crate::activity::data::Feed,
    pub(crate) sessions: crate::agents::data::Sessions,
    /// Every pin, while the Pins page watches them: kept through a disconnect, so the page
    /// still shows them, and dropped when it stops watching.
    pub(crate) pins: Option<armageddon_proto::local_api::pins::PinList>,
    /// Per-pin wake count, bumped when a live push or replacement snapshot confirms `!resting`.
    pin_wakes: HashMap<PinId, u64>,
    /// When the data was last true: `None` while live, or when nothing is known.
    known_at: Option<Timestamp>,
    /// Whether any data is known at all, live or cached.
    known: bool,
    /// Bumped on every change the views show.
    generation: u64,
    /// How many times each bridge's log has been replaced by a snapshot: a `lagged` one shows
    /// as a new count, and a log view shows that snapshot in place of what it showed.
    log_snapshots: HashMap<BridgeId, u64>,
    /// Topics whose subscribe the daemon refused, until their snapshot comes.
    refused: HashMap<Topic, Refusal>,
    /// [`RETRY`], or the store's backoff.
    retry: Vec<Duration>,
}

impl Client {
    /// A client that knows nothing yet, saying hello as `version`.
    pub fn new(version: impl Into<String>) -> Self {
        Self::with_clock(version, Box::new(Instant::now))
    }

    /// A client that knows nothing yet, timing its answers by `clock`.
    pub fn with_clock(version: impl Into<String>, clock: Monotonic) -> Self {
        // Always watched: the bridges, for the sidebar's health line and Settings' nav, and
        // every scope's coverage, both of which the cache keeps; the Inbox and the
        // workstreams, for the main window, and notices even with no page open.
        let watched = [
            Topic::Bridges,
            Topic::Coverage,
            Topic::Inbox,
            Topic::Workstreams,
            Topic::Notifications,
        ]
        .into_iter()
        .map(|topic| {
            (
                topic,
                Watch {
                    count: 1,
                    seq: None,
                },
            )
        })
        .collect();
        Self {
            version: version.into(),
            clock,
            asked: HashMap::new(),
            #[cfg(test)]
            sent: Vec::new(),
            connection: 0,
            conn: None,
            next_id: 1,
            pending: HashMap::new(),
            hello: None,
            updated: None,
            tried: false,
            watched,
            notices_through: 0,
            due: None,
            due_epoch: 0,
            data: Data::default(),
            activity: Default::default(),
            sessions: Default::default(),
            pins: None,
            pin_wakes: HashMap::new(),
            known_at: None,
            known: false,
            generation: 0,
            log_snapshots: HashMap::new(),
            refused: HashMap::new(),
            retry: RETRY.to_vec(),
        }
    }

    /// How long after a refused subscribe it is asked again: each in turn, then the last.
    pub fn set_retry(&mut self, retry: Vec<Duration>) {
        self.retry = retry;
    }

    /// The daemon's error, while it refuses `topic`'s subscribe (an Inbox it can't read).
    pub fn refused(&self, topic: &Topic) -> Option<&ApiError> {
        self.refused.get(topic).map(|r| &r.error)
    }

    /// An action's answer, for a call sent when the Inbox's [`InboxState::mark`] was `mark`:
    /// it replaces its row unless the daemon said something newer of it.
    pub fn answer_row(&mut self, brief: ProposalBrief, mark: u64) {
        if let Some(inbox) = &mut self.data.inbox
            && inbox.answer(brief, mark)
        {
            self.generation += 1;
        }
    }

    /// Starts from a cache: what was known at `known_at`.
    pub fn restore(&mut self, data: Data, known_at: Timestamp) {
        self.data = data;
        self.known_at = Some(known_at);
        self.known = true;
        self.generation += 1;
    }

    pub fn data(&self) -> &Data {
        &self.data
    }

    /// A bridge's log as it is known with no daemon (fixture mode).
    pub fn restore_log(&mut self, id: BridgeId, page: LogPage) {
        *self.log_snapshots.entry(id.clone()).or_default() += 1;
        self.data.logs.insert(id, page);
        self.generation += 1;
    }

    /// How many snapshots of `id`'s log have come: each replaced the one before.
    pub fn log_snapshots(&self, id: &BridgeId) -> u64 {
        self.log_snapshots.get(id).copied().unwrap_or(0)
    }

    /// Whether `topic`'s snapshot has come on this connection.
    pub fn has_snapshot(&self, topic: &Topic) -> bool {
        self.live() && self.watched.get(topic).is_some_and(|w| w.seq.is_some())
    }

    /// Whether anything is known, live or cached.
    pub fn known(&self) -> bool {
        self.known
    }

    /// When what is shown was last true; `None` while live.
    pub fn known_at(&self) -> Option<Timestamp> {
        self.known_at
    }

    pub(crate) fn due_briefing(&self) -> Option<(u64, DueBriefing)> {
        if !self.has_snapshot(&Topic::Briefings) {
            return None;
        }
        Some((self.due_epoch, self.due.clone()?))
    }

    /// How many times a live push or replacement snapshot has confirmed `id` is active.
    pub(crate) fn pin_wake(&self, id: &PinId) -> u64 {
        self.pin_wakes.get(id).copied().unwrap_or(0)
    }

    /// The last seq applied of `topic`, once its snapshot came.
    pub(crate) fn seq(&self, topic: &Topic) -> Option<u64> {
        self.watched.get(topic).and_then(|w| w.seq)
    }

    /// Live handovers belong to the authenticated socket that offered them.
    pub(crate) fn connection(&self) -> Option<u64> {
        self.live().then_some(self.connection)
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Whether a connection is open, hello answered or not.
    pub fn connected(&self) -> bool {
        self.conn.is_some()
    }

    /// Whether hello has answered on an open connection.
    pub fn live(&self) -> bool {
        self.conn.is_some() && self.hello.is_some()
    }

    /// The daemon isn't answering: a connection was tried and none is live.
    pub fn offline(&self) -> bool {
        self.tried && !self.live() && self.updated.is_none()
    }

    pub fn updated(&self) -> Option<Updated> {
        self.updated
    }

    /// The one switch for everything that acts: live, and granted `capability`.
    pub fn can(&self, capability: Capability) -> bool {
        self.live() && self.hello.as_ref().is_some_and(|h| h.grants(capability))
    }

    /// A connection opened: say hello on it.
    pub fn attach(&mut self, conn: Conn) {
        self.close_quietly();
        self.connection += 1;
        self.conn = Some(conn);
        let hello = ClientHello::new(ClientKind::App, self.version.clone());
        if self.send(&hello, Pending::Hello).is_err() {
            self.close_quietly();
        }
    }

    /// A connection couldn't be made.
    pub fn unreachable(&mut self) {
        if !self.tried {
            self.tried = true;
            self.generation += 1;
        }
    }

    /// Applies one event to client state, ignoring transient notices.
    pub fn handle(&mut self, event: Event, now: Timestamp) -> Flow {
        self.handle_with_notices(event, now, |_, _| {})
    }

    /// Deliver a fresh notice directly to the current batch. No later call
    /// can retrieve it from the client, even before the next push.
    pub(super) fn handle_with_notices(
        &mut self,
        event: Event,
        now: Timestamp,
        notice: impl FnOnce(u64, Notice),
    ) -> Flow {
        if self.conn.is_none() {
            return Flow::Closed;
        }
        match event {
            Event::Line(Incoming::Reply(response)) => self.reply(response, now),
            Event::Line(Incoming::Push(push)) => {
                self.push(push, notice);
                Flow::Open
            }
            Event::Line(Incoming::Lagged(Lagged { topic, .. })) => {
                self.resubscribe(&topic);
                Flow::Open
            }
            Event::Closed(why) => {
                if !matches!(why, Why::Eof) {
                    super::log(format_args!("the connection to the daemon ended: {why}"));
                }
                self.close(now);
                Flow::Closed
            }
        }
    }

    /// Ends the connection, keeping what was known, as of `now` if it was live.
    pub fn close(&mut self, now: Timestamp) {
        if self.live() {
            self.known_at = Some(now);
        }
        self.close_quietly();
        self.tried = true;
        self.generation += 1;
    }

    fn close_quietly(&mut self) {
        self.conn = None;
        self.hello = None;
        self.notices_through = 0;
        self.due = None;
        // Every waiting caller gets `Disconnected` as its sender goes.
        self.pending.clear();
        self.asked.clear();
        for watch in self.watched.values_mut() {
            watch.seq = None;
        }
    }

    /// When the first request still waiting runs out of time, or a refused subscribe is to be
    /// asked again, whichever is first.
    pub fn due(&self) -> Option<Instant> {
        let asked = self.asked.values().map(|(_, due)| *due);
        let again = self.refused.values().filter_map(|r| r.again);
        asked.chain(again).min()
    }

    /// Closes the connection as offline, at `now`, if an answer is overdue: the calls past their
    /// deadline fail with [`CallError::Timeout`], the rest as on any close. What was known is
    /// kept, with the time it was last true.
    pub fn expire(&mut self, now: Timestamp) -> Flow {
        if self.conn.is_none() {
            return Flow::Closed;
        }
        let at = (self.clock)();
        self.ask_again(at);
        let overdue: Vec<(u64, Method)> = self
            .asked
            .iter()
            .filter(|(_, (_, due))| *due <= at)
            .map(|(id, (method, _))| (*id, *method))
            .collect();
        let Some((_, first)) = overdue.first() else {
            return Flow::Open;
        };
        super::log(format_args!(
            "the daemon didn't answer {} within {} s",
            first.as_str(),
            deadline(*first).as_secs()
        ));
        for (id, _) in &overdue {
            if let Some(Pending::Call(tx)) = self.pending.remove(id) {
                let _ = tx.send(Err(CallError::Timeout));
            }
        }
        self.close(now);
        Flow::Closed
    }

    /// Subscribes again to each refused topic whose wait is over.
    fn ask_again(&mut self, at: Instant) {
        if !self.live() {
            return;
        }
        let due: Vec<Topic> = self
            .refused
            .iter()
            .filter(|(topic, r)| {
                r.again.is_some_and(|t| t <= at) && self.watched.contains_key(*topic)
            })
            .map(|(topic, _)| topic.clone())
            .collect();
        for topic in due {
            self.subscribe(topic);
        }
    }

    /// A page shows `topic`: subscribe, if it's the first.
    pub fn watch(&mut self, topic: Topic) {
        let watch = self.watched.entry(topic.clone()).or_insert(Watch {
            count: 0,
            seq: None,
        });
        watch.count += 1;
        if watch.count == 1 && self.live() {
            self.subscribe(topic);
        }
    }

    /// A page stopped showing `topic`: unsubscribe after the last.
    pub fn unwatch(&mut self, topic: &Topic) {
        let Some(watch) = self.watched.get_mut(topic) else {
            return;
        };
        watch.count = watch.count.saturating_sub(1);
        if watch.count > 0 {
            return;
        }
        self.watched.remove(topic);
        self.refused.remove(topic);
        match topic {
            Topic::Activity => self.activity = Default::default(),
            Topic::Briefings => self.due = None,
            Topic::Agents => self.sessions.list_snapshot(None),
            Topic::Agent(_) => self.sessions.session_snapshot(None),
            Topic::Pins => {
                self.pins = None;
                self.pin_wakes.clear();
            }
            _ => {}
        }
        // A quick return to the same page must not accept the old watch's answer.
        for pending in self.pending.values_mut() {
            if matches!(pending, Pending::Subscribe(t) if t == topic) {
                *pending = Pending::Quiet;
            }
        }
        if let Topic::BridgeLog(id) = topic {
            self.data.logs.remove(id);
            self.generation += 1;
        }
        if self.live() {
            let _ = self.send(
                &Unsubscribe {
                    topic: topic.clone(),
                },
                Pending::Quiet,
            );
        }
    }

    /// A pin as a press answered it: kept when it is newer than the one known, as a push that
    /// follows would make it.
    pub fn pin_answered(&mut self, pin: armageddon_proto::local_api::pins::Pin) {
        if let Some(list) = &mut self.pins
            && crate::pins::data::newer(list, pin)
        {
            self.generation += 1;
        }
    }

    /// How many calls of `method` it has handed its connection: sent, as far as the app goes,
    /// whether or not the daemon has read them yet.
    #[cfg(test)]
    pub fn sent(&self, method: Method) -> usize {
        self.sent.iter().filter(|m| **m == method).count()
    }

    /// How many calls still wait for their answer.
    #[cfg(test)]
    pub fn waiting(&self) -> usize {
        self.pending
            .values()
            .filter(|p| matches!(p, Pending::Call(_)))
            .count()
    }

    /// Calls a method. The answer comes on the receiver; see [`answer`].
    pub fn call<C: Call>(&mut self, params: &C) -> Result<Answer, CallError> {
        if !self.live() {
            return Err(CallError::Offline);
        }
        if !self.can(C::METHOD.capability()) {
            return Err(CallError::NotAllowed);
        }
        let (tx, rx) = oneshot::channel();
        self.send(params, Pending::Call(tx))?;
        Ok(rx)
    }

    fn send<C: Call>(&mut self, params: &C, pending: Pending) -> Result<(), CallError> {
        let Some(conn) = &self.conn else {
            return Err(CallError::Offline);
        };
        let id = self.next_id;
        self.next_id += 1;
        let request = Request::new(id, params).map_err(|_| CallError::TooLarge)?;
        let line = encode_line(&request).map_err(|e| match e {
            EncodeError::TooLong { .. } | EncodeError::Json(_) => CallError::TooLarge,
        })?;
        conn.send(line).map_err(|e| match e {
            SendError::Full => CallError::Busy,
            SendError::Closed => CallError::Offline,
        })?;
        self.asked
            .insert(id, (C::METHOD, (self.clock)() + deadline(C::METHOD)));
        #[cfg(test)]
        self.sent.push(C::METHOD);
        self.pending.insert(id, pending);
        Ok(())
    }

    fn subscribe(&mut self, topic: Topic) {
        if let Some(watch) = self.watched.get_mut(&topic) {
            watch.seq = None;
        }
        // Asked now: a refusal's wait is over.
        if let Some(refusal) = self.refused.get_mut(&topic) {
            refusal.again = None;
        }
        if let Err(e) = self.send(
            &Subscribe {
                topic: topic.clone(),
            },
            Pending::Subscribe(topic),
        ) {
            super::log(format_args!("couldn't subscribe: {e}"));
        }
    }

    /// The topic's seq is lost: throw it away and take a fresh snapshot.
    fn resubscribe(&mut self, topic: &Topic) {
        // A gap may be followed by lagged from the same subscription. Don't
        // replace a pending subscribe or interrupt a refusal's backoff.
        if matches!(topic, Topic::Notifications | Topic::Briefings) && !self.has_snapshot(topic) {
            return;
        }
        if self.watched.contains_key(topic) && self.live() {
            self.subscribe(topic.clone());
            // Decision controls must go read-only during the gap itself.
            if matches!(topic, Topic::Inbox | Topic::Agent(_) | Topic::Briefings) {
                self.generation += 1;
            }
        }
    }

    fn reply(&mut self, response: Response, now: Timestamp) -> Flow {
        self.asked.remove(&response.id);
        let Some(pending) = self.pending.remove(&response.id) else {
            return Flow::Open;
        };
        match pending {
            Pending::Hello => self.hello(response, now),
            Pending::Subscribe(topic) => {
                self.subscribed(topic, response);
                Flow::Open
            }
            Pending::Quiet => Flow::Open,
            Pending::Call(tx) => {
                let _ = tx.send(Ok(response));
                Flow::Open
            }
        }
    }

    fn hello(&mut self, response: Response, now: Timestamp) -> Flow {
        match response.result::<ClientHello>() {
            Ok(hello) => {
                self.updated = (hello.decide_refused == Some(DecideRefused::BinaryChanged))
                    .then_some(Updated::BinaryChanged);
                self.hello = Some(hello);
                self.known_at = None;
                self.known = true;
                self.generation += 1;
                let topics: Vec<Topic> = self.watched.keys().cloned().collect();
                for topic in topics {
                    self.subscribe(topic);
                }
                Flow::Open
            }
            Err(e) => {
                if e.code == ApiErrorCode::UnsupportedVersion {
                    // TODO(M2-service): when the daemon is the older side, restarting the app
                    // won't mend it; the service will restart the daemon.
                    self.updated = Some(Updated::Unsupported {
                        daemon_api: e.details.api_version,
                    });
                } else {
                    super::log(format_args!("hello failed: {}", e.code));
                }
                self.close(now);
                Flow::Closed
            }
        }
    }

    fn subscribed(&mut self, topic: Topic, response: Response) {
        if !self.watched.contains_key(&topic) {
            return;
        }
        let result = response.result::<Subscribe>().and_then(|subscribed| {
            if (topic == Topic::Briefings || subscribed.topic == Topic::Briefings)
                && (subscribed.topic != topic || subscribed.snapshot().is_err())
            {
                return Err(ApiError::new(
                    ApiErrorCode::Internal,
                    "invalid briefings snapshot",
                ));
            }
            if (topic == Topic::Notifications || subscribed.topic == Topic::Notifications)
                && (subscribed.topic != topic
                    || !subscribed.snapshot.as_array().is_some_and(Vec::is_empty))
            {
                return Err(ApiError::new(
                    ApiErrorCode::Internal,
                    "unexpected topic snapshot",
                ));
            }
            Ok(subscribed)
        });
        let subscribed: Subscribed = match result {
            Ok(subscribed) => subscribed,
            Err(e) => {
                super::log(format_args!("couldn't subscribe to {topic}: {}", e.code));
                let tries = self.refused.get(&topic).map_or(0, |r| r.tries);
                let wait = self
                    .retry
                    .get(tries.min(self.retry.len().saturating_sub(1)))
                    .copied()
                    .unwrap_or(Duration::from_secs(10));
                self.refused.insert(
                    topic,
                    Refusal {
                        error: e,
                        tries: tries + 1,
                        again: Some((self.clock)() + wait),
                    },
                );
                self.generation += 1;
                return;
            }
        };
        self.refused.remove(&topic);
        let snapshot = match subscribed.snapshot() {
            Ok(snapshot) => snapshot,
            Err(e) => {
                super::log(format_args!("{topic}'s snapshot doesn't read: {}", e.code));
                return;
            }
        };
        let mut seq = subscribed.seq;
        match snapshot {
            Snapshot::Agents(list) => self.sessions.list_snapshot(Some(*list)),
            Snapshot::Agent(id, session) if id == session.head.id => {
                self.sessions.session_snapshot(Some(*session))
            }
            Snapshot::Agent(..) => return,
            Snapshot::Bridges(bridges) => self.data.bridges = bridges,
            Snapshot::Coverage(scopes) => self.data.coverage = scopes,
            Snapshot::BridgeLog(id, page) => {
                *self.log_snapshots.entry(id.clone()).or_default() += 1;
                self.data.logs.insert(id, page);
            }
            Snapshot::Inbox(inbox) => {
                self.data.inbox = Some(InboxState::snapshot(*inbox, self.data.inbox.as_ref()));
            }
            Snapshot::Workstreams(list) => self.data.workstreams = Some(list),
            Snapshot::Activity(page) => self.activity.snapshot(page),
            Snapshot::Notifications(_) => {
                self.notices_through = self.notices_through.max(seq);
                seq = self.notices_through;
            }
            Snapshot::Briefings(page) => {
                self.due = page.due;
                self.due_epoch += 1;
            }
            Snapshot::Pins(list) => {
                crate::pins::data::snapshot(self.pins.as_ref(), &mut self.pin_wakes, &list);
                self.pins = Some(*list);
            }
        }
        if let Some(watch) = self.watched.get_mut(&topic) {
            watch.seq = Some(seq);
        }
        self.generation += 1;
    }

    fn push(&mut self, push: Push, notice: impl FnOnce(u64, Notice)) {
        let Some(watch) = self.watched.get_mut(&push.topic) else {
            return;
        };
        if push.topic == Topic::Notifications {
            // Even a skipped notice is in the past when we resubscribe.
            self.notices_through = self.notices_through.max(push.seq);
        }
        let Some(seq) = watch.seq else {
            // Before its snapshot: the snapshot covers it.
            return;
        };
        if push.seq <= seq {
            return;
        }
        if push.seq > seq + 1 {
            super::log(format_args!(
                "{}: seq {} after {seq}; taking a fresh snapshot",
                push.topic, push.seq
            ));
            return self.resubscribe(&push.topic);
        }
        let Ok(data) = push.decode() else {
            super::log(format_args!(
                "{}: a push that doesn't read; taking a fresh snapshot",
                push.topic
            ));
            return self.resubscribe(&push.topic);
        };
        watch.seq = Some(push.seq);
        if let PushData::Notifications(n) = data {
            notice(push.seq, *n);
            return;
        }
        if let PushData::Briefings(page) = data {
            if page.due != self.due {
                self.due = page.due;
                self.due_epoch += 1;
                self.generation += 1;
            }
            return;
        }
        if let PushData::Pins(change) = data {
            if let Some(list) = &mut self.pins {
                crate::pins::data::apply(list, &mut self.pin_wakes, change);
            }
            self.generation += 1;
            return;
        }
        if apply(&mut self.data, &mut self.sessions, &mut self.activity, data) {
            self.resubscribe(&push.topic);
        }
        self.generation += 1;
    }
}

/// One change, applied to what is known. True if we need a fresh snapshot.
fn apply(
    data: &mut Data,
    sessions: &mut crate::agents::data::Sessions,
    activity: &mut crate::activity::data::Feed,
    change: PushData,
) -> bool {
    match change {
        PushData::Bridges(BridgesChange::Changed { bridge }) => {
            match data.bridges.iter_mut().find(|b| b.id == bridge.id) {
                Some(known) => *known = *bridge,
                None => data.bridges.push(*bridge),
            }
        }
        PushData::Bridges(BridgesChange::Removed { id }) => {
            data.bridges.retain(|b| b.id != id);
            data.logs.remove(&id);
        }
        PushData::Coverage(CoverageChange::Changed { scope }) => {
            match data
                .coverage
                .iter_mut()
                .find(|s| s.bridge == scope.bridge && s.scope == scope.scope)
            {
                Some(known) => *known = scope,
                None => data.coverage.push(scope),
            }
        }
        PushData::Coverage(CoverageChange::BridgeRemoved { bridge }) => {
            data.coverage.retain(|s| s.bridge != bridge);
        }
        PushData::BridgeLog(id, line) => {
            if let Some(page) = data.logs.get_mut(&id) {
                page.lines.push(line);
                // A page as long as the snapshot's, and no longer: older lines are a call away.
                let over = page.lines.len().saturating_sub(LOG_PAGE as usize);
                if over > 0 {
                    page.lines.drain(..over);
                    page.more = true;
                }
            }
        }
        PushData::Inbox(change) => {
            if let armageddon_proto::local_api::inbox::InboxChange::AskRemoved { ask } = &change {
                sessions.end_ask(&ask.session, &ask.id);
            }
            if let Some(inbox) = &mut data.inbox {
                inbox.apply(change);
            }
        }
        PushData::Workstreams(change) => {
            if let Some(list) = &mut data.workstreams {
                match change {
                    WorkstreamsChange::Changed { workstream } => {
                        match list.workstreams.iter_mut().find(|w| w.id == workstream.id) {
                            Some(known) => *known = workstream,
                            None => list.workstreams.push(workstream),
                        }
                    }
                    WorkstreamsChange::Removed { id } => {
                        list.workstreams.retain(|w| w.id != id);
                    }
                    WorkstreamsChange::Done { done } => list.done = Some(done),
                }
            }
        }
        PushData::Agents(change) => return sessions.change(change),
        PushData::Agent(id, change) => sessions.push(&id, change),
        PushData::Activity(item) => activity.push(item),
        PushData::Notifications(_) | PushData::Briefings(_) | PushData::Pins(_) => {}
    }
    false
}

/// The answer to a call, as its method's type.
pub async fn answer<C: Call>(answer: Answer) -> Result<C::Result, CallError> {
    let response = answer.await.map_err(|_| CallError::Disconnected)??;
    response.result::<C>().map_err(CallError::Api)
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::{Duration, Instant};

    use armageddon_proto::local_api::wire::{ApiError, ApiErrorCode, MAX_LINE};
    use armageddon_proto::local_api::{Method, Params};
    use serde_json::{Value, json};

    use super::super::conn::Conn;
    use super::super::fake::{FakeDaemon, Goldens};
    use super::*;

    fn now() -> Timestamp {
        "2026-12-15T11:23:00Z".parse().unwrap()
    }

    fn read(path: &Path) -> Value {
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
    }

    /// A client connected to a fake daemon in a folder of its own.
    struct Rig {
        client: Client,
        events: flume::Receiver<Event>,
        fake: FakeDaemon,
        // Last: the fake goes while its socket is still there.
        _dir: tempfile::TempDir,
    }

    impl Rig {
        fn new() -> Self {
            Self::with(|_| {})
        }

        /// With `setup` run on the fake before the client connects.
        fn with(setup: impl FnOnce(&FakeDaemon)) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let fake = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
            setup(&fake);
            let (conn, events) = Conn::connect(fake.path()).unwrap();
            let mut client = Client::new("0.1.0");
            client.attach(conn);
            let mut rig = Self {
                _dir: dir,
                fake,
                client,
                events,
            };
            rig.pump_until(|c| c.live() || !c.connected());
            rig
        }

        /// Applies what the connection brings until `done`; false after ten seconds.
        fn pump_until(&mut self, done: impl Fn(&Client) -> bool) -> bool {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !done(&self.client) {
                let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                    return false;
                };
                match self.events.recv_timeout(left) {
                    Ok(event) => {
                        self.client.handle(event, now());
                    }
                    Err(_) => return false,
                }
            }
            true
        }

        /// Calls `params`, and gives the answer's result back as JSON.
        fn round<C: Call>(&mut self, params: &C) -> Value {
            let mut answer = self.client.call(params).unwrap();
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                if let Ok(Some(response)) = answer.try_recv() {
                    let result = response.unwrap().result::<C>().unwrap();
                    return serde_json::to_value(result).unwrap();
                }
                let left = deadline.checked_duration_since(Instant::now()).unwrap();
                let event = self.events.recv_timeout(left).unwrap();
                self.client.handle(event, now());
            }
        }

        /// Waits until the client has every watched topic's snapshot.
        fn settled(&mut self) -> bool {
            self.pump_until(|c| c.watched.values().all(|w| w.seq.is_some()))
        }

        fn seq(&self, topic: &Topic) -> Option<u64> {
            self.client.watched.get(topic).and_then(|w| w.seq)
        }
    }

    #[test]
    fn editing_a_connection_allows_time_for_a_keyring_prompt() {
        assert_eq!(deadline(Method::BridgesEditConnection), KEYRING_PATIENCE);
    }

    #[test]
    fn hello_then_every_method_round_trips_as_its_types() {
        let mut rig = Rig::new();
        assert!(rig.client.live());
        assert!(rig.client.can(Capability::Decide));
        let hello = &rig.fake.received()[0];
        assert_eq!(hello.method, "hello");
        assert_eq!(hello.params["client"], "app");
        assert_eq!(hello.params["api_version"], 1);

        let dir = Goldens::dir().join("methods");
        let mut files: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        files.sort();
        assert_eq!(files.len(), Method::ALL.len(), "one example per method");
        for file in files {
            let golden = read(&file);
            let request: Request = serde_json::from_value(golden["request"].clone()).unwrap();
            let params = Params::parse(&request).unwrap();
            macro_rules! round {
                ($($variant:ident),*) => {
                    match &params {
                        $(Params::$variant(p) => rig.round(p),)*
                    }
                };
            }
            let result = round!(
                Hello,
                Status,
                BridgesList,
                BridgesGet,
                BridgesRegister,
                BridgesUpdate,
                BridgesEditConnection,
                BridgesSetEnabled,
                BridgesRegenerateToken,
                BridgesRemove,
                BridgesToken,
                BridgesTest,
                BridgesScanNow,
                BridgesRestart,
                BridgesLog,
                BridgesSettingsGet,
                BridgesSettingsPut,
                Coverage,
                EventsSearch,
                EventsGet,
                EventsTriage,
                TriageList,
                TriageDismissEvent,
                Subscribe,
                Unsubscribe,
                WorkstreamsList,
                WorkstreamsGet,
                WorkstreamsTimeline,
                ProposalsGet,
                ProposalsList,
                ActivityList,
                AutonomyGet,
                BridgesRecent,
                ProposalsDefer,
                ProposalsReject,
                ProposalsDismiss,
                ProposalsRestore,
                ProposalsFeedback,
                ProposalsCancelCountdown,
                ProposalsSaveDraft,
                ProposalsRecheck,
                WorkstreamsNote,
                WorkstreamsWatch,
                WorkstreamsMarkLooked,
                WorkstreamsMarkShown,
                WorkstreamsCreate,
                WorkstreamsSetState,
                WorkstreamsMove,
                CommitmentsAdd,
                BridgesCheckAction,
                DevPropose,
                ProposalsApprove,
                ProposalsEditAndApprove,
                ProposalsApproveGroup,
                ProposalsApproveWorkstream,
                ProposalsAnswerUnknown,
                SuggestionsAccept,
                AutonomySet,
                AutonomyRemoveOverride,
                AutonomyApply,
                AgentsList,
                AgentsGet,
                AgentsWaiting,
                AgentsTranscript,
                AgentsSettingsGet,
                AgentsStop,
                AgentsAnswerPermission,
                AgentsAnswerQuestion,
                AgentsMessage,
                AgentsOpenLive,
                AgentsLiveStarted,
                AgentsHandBack,
                AgentsRetry,
                AgentsSettingsPut,
                AgentsInvestigate,
                AgentsAssistant,
                AgentsAsk,
                AgentsAskDetails,
                ProposalsPreviewDeferSuggestions,
                ProposalsDeferSuggestions,
                ProposalsUndoDefer,
                ProposalsSuggestionDeferral,
                AgentsReviewProjects,
                AgentsApplyReviewProject,
                AgentsIncidentSettings,
                AgentsApplyIncidentSettings,
                AgentsCoderProjects,
                AgentsApplyCoderProject,
                Search,
                AttentionGet,
                BriefingsGet,
                FocusStop,
                FocusStart,
                AttentionSet,
                BriefingsSeen,
                FirstRunDone,
                PinsList,
                PinsUnpin,
                PinsPress,
                RulesList,
                RulesHistory,
                RulesAdd,
                RulesEdit,
                RulesSetEnabled,
                RulesRemove,
                RulesUndo,
                MemoriesHistory,
                MemoriesAdd,
                MemoriesEdit,
                MemoriesRemove,
                MemoriesUndo
            );
            let name = file.display();
            assert_eq!(result, golden["response"]["result"], "{name}: the result");
            // What went out is what the example sends.
            let sent = rig.fake.received().pop().unwrap();
            assert_eq!(sent.method, request.method, "{name}");
            // An empty params may go as `{}` or be left out: compared as their types.
            assert_eq!(Params::parse(&sent).unwrap(), params, "{name}: the params");
        }
    }

    #[test]
    fn the_snapshot_then_its_pushes_apply_in_order() {
        let mut rig = Rig::new();
        assert!(rig.settled());
        assert_eq!(rig.seq(&Topic::Bridges), Some(412));
        let ids = |c: &Client| -> Vec<String> {
            c.data().bridges.iter().map(|b| b.id.to_string()).collect()
        };
        assert_eq!(
            ids(&rig.client),
            ["slack", "jira", "gitlab", "splunk", "confluence"]
        );
        let gitlab_before = rig.client.data().bridges[2].status.clone();
        // 413 changes gitlab, 414 removes confluence.
        for line in rig.fake.goldens().pushes("bridges") {
            rig.fake.send(&line).unwrap();
        }
        assert!(rig.pump_until(|c| c.watched[&Topic::Bridges].seq == Some(414)));
        assert_eq!(ids(&rig.client), ["slack", "jira", "gitlab", "splunk"]);
        assert_ne!(rig.client.data().bridges[2].status, gitlab_before);
    }

    #[test]
    fn a_push_already_in_the_snapshot_is_dropped() {
        let mut rig = Rig::new();
        assert!(rig.settled());
        let pushes = rig.fake.goldens().pushes("bridges");
        rig.fake.send(&pushes[0]).unwrap();
        assert!(rig.pump_until(|c| c.watched[&Topic::Bridges].seq == Some(413)));
        let generation = rig.client.generation();
        // 413 again: no change.
        rig.fake.send(&pushes[0]).unwrap();
        rig.fake.send(&pushes[1]).unwrap();
        assert!(rig.pump_until(|c| c.watched[&Topic::Bridges].seq == Some(414)));
        assert_eq!(
            rig.client.generation(),
            generation + 1,
            "only 414 changed it"
        );
    }

    fn subscribes(fake: &FakeDaemon, topic: &str) -> usize {
        fake.received()
            .iter()
            .filter(|r| r.method == "subscribe" && r.params["topic"] == topic)
            .count()
    }

    fn lagged() -> Event {
        Event::Line(Incoming::Lagged(Lagged {
            topic: Topic::Notifications,
            missed: 1,
        }))
    }

    #[test]
    fn notices_skip_gaps_and_coalesce_lagged_even_with_an_older_snapshot() {
        use super::super::cache;
        let mut rig = Rig::new();
        let topic = Topic::Notifications;
        let first: Push =
            serde_json::from_slice(&rig.fake.goldens().pushes("notifications")[0]).unwrap();
        let push = |seq| {
            Event::Line(Incoming::Push(Push {
                seq,
                ..first.clone()
            }))
        };
        let sent = rig.client.sent(Method::Subscribe);
        let mut seen = Vec::new();
        let mut accept = |client: &mut Client, event| {
            assert_eq!(
                client.handle_with_notices(event, now(), |n, _| seen.push(n)),
                Flow::Open
            );
        };
        assert_eq!(rig.seq(&topic), None);
        accept(&mut rig.client, push(61));
        assert!(rig.settled());
        assert_eq!(rig.seq(&topic), Some(61));
        let cached = cache::encode(rig.client.data(), now()).unwrap();
        // Only 62 arrives intact. While a replacement is pending, a burst
        // from the old subscription must neither show nor subscribe again.
        for e in [
            push(61),
            push(62),
            push(62),
            push(64),
            lagged(),
            push(65),
            lagged(),
        ] {
            accept(&mut rig.client, e);
        }
        assert_eq!(rig.seq(&topic), None);
        assert_eq!(rig.client.sent(Method::Subscribe), sent + 1);
        assert!(rig.settled());
        // The fake returns its original [] at 61. Nothing through 65 can replay.
        for n in 62..=66 {
            accept(&mut rig.client, push(n));
        }
        accept(&mut rig.client, lagged());
        accept(&mut rig.client, lagged());
        assert!(rig.settled());
        assert_eq!(rig.client.sent(Method::Subscribe), sent + 2);
        accept(
            &mut rig.client,
            Event::Line(Incoming::Push(Push {
                seq: 67,
                data: json!({}),
                ..first.clone()
            })),
        );
        assert!(rig.settled());
        accept(&mut rig.client, push(67));
        accept(&mut rig.client, push(68));
        assert_eq!(rig.seq(&topic), Some(68));
        assert_eq!(seen, [62, 66, 68]);
        assert_eq!(subscribes(&rig.fake, "notifications"), 4);
        assert_eq!(cache::encode(rig.client.data(), now()).unwrap(), cached);
    }

    #[test]
    fn a_nonempty_notice_snapshot_is_refused_and_lag_cannot_skip_backoff() {
        let mut rig = Rig::with(|fake| {
            let push: Push =
                serde_json::from_slice(&fake.goldens().pushes("notifications")[0]).unwrap();
            fake.handle("subscribe", move |request| {
                (request.params["topic"] == "notifications").then(|| {
                    let snapshot = Subscribed {
                        topic: Topic::Notifications,
                        seq: 61,
                        snapshot: json!([push.data]),
                    };
                    (Response::ok(request.id, &snapshot).unwrap(), vec![])
                })
            });
        });
        let topic = Topic::Notifications;
        assert!(rig.pump_until(|c| c.refused(&topic).is_some() || c.has_snapshot(&topic)));
        assert!(rig.client.refused(&topic).is_some());
        let sent = rig.client.sent(Method::Subscribe);
        rig.client.handle(lagged(), now());
        assert_eq!(rig.client.sent(Method::Subscribe), sent);
        assert_eq!(rig.seq(&topic), None);
    }

    #[test]
    fn briefing_gap_immediately_invalidates_the_view_even_before_the_reply() {
        let mut rig = Rig::new();
        rig.client.watch(Topic::Briefings);
        assert!(rig.settled());
        let (epoch, first) = rig.client.due_briefing().unwrap();
        let update = Push {
            topic: Topic::Briefings,
            seq: 42,
            data: json!({}),
        };
        let before = rig.client.generation();
        rig.client
            .handle(Event::Line(Incoming::Push(update)), now());
        assert!(!rig.client.has_snapshot(&Topic::Briefings));
        assert!(rig.client.generation() > before);
        assert!(rig.client.due_briefing().is_none());
        assert!(rig.settled());
        let (next, same) = rig.client.due_briefing().unwrap();
        assert_eq!(first, same);
        assert!(next > epoch);
        let pushes = rig.fake.goldens().pushes("briefings");
        rig.fake.send(&pushes[0]).unwrap();
        assert!(rig.pump_until(|c| c.due_briefing().is_none()));
        rig.fake.send(&pushes[1]).unwrap();
        assert!(rig.pump_until(|c| c.due_briefing().is_some()));
        assert_ne!(rig.client.due_briefing().unwrap().1.kind, first.kind);
    }

    #[test]
    fn a_seq_gap_takes_a_fresh_snapshot() {
        let mut rig = Rig::new();
        assert!(rig.settled());
        assert_eq!(subscribes(&rig.fake, "bridges"), 1);
        // 414 without 413.
        let pushes = rig.fake.goldens().pushes("bridges");
        rig.fake.send(&pushes[1]).unwrap();
        assert!(rig.pump_until(|c| c.watched[&Topic::Bridges].seq.is_none()));
        assert!(rig.settled());
        assert_eq!(subscribes(&rig.fake, "bridges"), 2);
        assert_eq!(rig.seq(&Topic::Bridges), Some(412));
        assert_eq!(
            rig.client.data().bridges.len(),
            5,
            "414's removal wasn't applied"
        );
    }

    /// The Inbox: its snapshot, then its pushes in order (the reaction sending, sent and
    /// removed, Dana's reply sending, the Splunk ask leaving and coming back, a summary after
    /// each count).
    #[test]
    fn the_inbox_snapshot_then_its_pushes() {
        let mut rig = Rig::new();
        assert!(rig.settled());
        let inbox = rig.client.data().inbox.as_ref().unwrap();
        assert_eq!(inbox.rows.len(), 8);
        assert_eq!(inbox.asks.len(), 1);
        assert_eq!(inbox.summary.needs_you, 8, "seven rows and the ask");
        assert_eq!(
            rig.client
                .data()
                .workstreams
                .as_ref()
                .unwrap()
                .workstreams
                .len(),
            5
        );
        for line in rig.fake.goldens().pushes("inbox") {
            rig.fake.send(&line).unwrap();
        }
        assert!(rig.pump_until(|c| c.watched[&Topic::Inbox].seq == Some(5129)));
        let inbox = rig.client.data().inbox.as_ref().unwrap();
        let reaction = "prop_01JFP000000000000000000005".parse().unwrap();
        assert!(!inbox.rows.iter().any(|r| r.id == reaction), "removed");
        assert!(inbox.find(&reaction).is_some(), "kept for its card");
        assert_eq!(inbox.rows.len(), 7);
        assert_eq!(inbox.asks.len(), 1);
        assert_eq!(inbox.summary.needs_you, 7);
        assert!(matches!(
            inbox
                .rows
                .iter()
                .find(|r| r.id.as_str() == "prop_01JFP000000000000000000001")
                .unwrap()
                .state,
            armageddon_proto::local_api::ProposalState::Sending { .. }
        ));
    }

    /// A gap in the Inbox's pushes takes its snapshot again, with nothing patched over it.
    #[test]
    fn an_inbox_seq_gap_takes_a_fresh_snapshot() {
        let mut rig = Rig::new();
        assert!(rig.settled());
        let pushes = rig.fake.goldens().pushes("inbox");
        // 5122 without 5121.
        rig.fake.send(&pushes[1]).unwrap();
        assert!(rig.pump_until(|c| c.watched[&Topic::Inbox].seq.is_none()));
        assert!(rig.settled());
        assert_eq!(subscribes(&rig.fake, "inbox"), 2);
        assert_eq!(rig.client.data().inbox.as_ref().unwrap().rows.len(), 8);
    }

    /// The daemon refuses the Inbox's subscribe while it can't read its store: the client keeps
    /// its words and no Inbox, and asks again once its wait is over; the next snapshot fills it.
    #[test]
    fn a_refused_inbox_subscribe_is_asked_again() {
        let refusals = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = refusals.clone();
        let mut rig = Rig::with(move |fake| {
            fake.handle("subscribe", move |request| {
                let first = request.params["topic"] == "inbox"
                    && counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0;
                first.then(|| {
                    let refused =
                        ApiError::new(ApiErrorCode::Internal, "the Inbox couldn't be read");
                    (Response::error(request.id, refused), Vec::new())
                })
            });
        });
        rig.client.set_retry(vec![Duration::from_millis(20)]);
        assert!(rig.pump_until(|c| c.refused(&Topic::Inbox).is_some()));
        assert_eq!(
            rig.client.refused(&Topic::Inbox).unwrap().message,
            "the Inbox couldn't be read"
        );
        assert!(
            rig.client.data().inbox.is_none(),
            "no Inbox, not an empty one"
        );
        let again = rig.client.due().unwrap();
        std::thread::sleep(again.saturating_duration_since(Instant::now()));
        assert_eq!(rig.client.expire(now()), Flow::Open);
        assert!(rig.pump_until(|c| c.data().inbox.is_some()));
        assert!(rig.client.refused(&Topic::Inbox).is_none());
        assert_eq!(subscribes(&rig.fake, "inbox"), 2);
    }

    #[test]
    fn lagged_takes_a_fresh_snapshot() {
        let mut rig = Rig::new();
        assert!(rig.settled());
        let lagged = read(&Goldens::dir().join("topics/lagged.json"));
        rig.fake
            .send(&encode_line(&lagged["line"]).unwrap())
            .unwrap();
        assert!(rig.pump_until(|c| c.watched[&Topic::Bridges].seq.is_none()));
        assert!(rig.settled());
        assert_eq!(subscribes(&rig.fake, "bridges"), 2);
    }

    #[test]
    fn a_watched_log_subscribes_and_its_lines_follow() {
        let mut rig = Rig::new();
        assert!(rig.settled());
        let slack = Topic::BridgeLog("slack".parse().unwrap());
        rig.client.watch(slack.clone());
        assert!(rig.settled());
        assert_eq!(rig.seq(&slack), Some(9120));
        let id: BridgeId = "slack".parse().unwrap();
        let before = rig.client.data().logs[&id].lines.len();
        for line in rig.fake.goldens().pushes("bridge_log:slack") {
            rig.fake.send(&line).unwrap();
        }
        assert!(rig.pump_until(|c| c.watched[&slack].seq == Some(9121)));
        assert_eq!(rig.client.data().logs[&id].lines.len(), before + 1);
        // Unwatched: the lines go, and the daemon is told.
        rig.client.unwatch(&slack);
        assert!(rig.client.data().logs.is_empty());
        assert!(rig.fake.wait_for("unsubscribe", 1));
    }

    #[test]
    fn a_reply_over_16_mib_closes_it_and_the_app_is_offline() {
        let mut rig = Rig::new();
        assert!(rig.settled());
        // MAX_LINE + 1 bytes with no newline: the line is too long before it ends.
        let mut line = vec![b' '; MAX_LINE + 1];
        line.push(b'\n');
        let _ = rig.fake.send(&line);
        assert!(rig.pump_until(|c| !c.connected()));
        assert!(rig.client.offline());
        assert!(!rig.client.can(Capability::Read));
        assert_eq!(rig.client.known_at(), Some(now()));
        assert_eq!(rig.client.data().bridges.len(), 5, "what was known is kept");
    }

    #[test]
    fn a_line_that_doesnt_parse_closes_it() {
        let mut rig = Rig::new();
        assert!(rig.settled());
        rig.fake.send(b"{\"id\":\"secret words\"}\n").unwrap();
        assert!(rig.pump_until(|c| !c.connected()));
        assert!(rig.client.offline());
    }

    #[test]
    fn binary_changed_grants_no_decide_and_says_updated() {
        let mut rig = Rig::with(|fake| {
            let hello = json!({
                "daemon_version": "0.1.0",
                "api_version": 1,
                "capabilities": ["read", "operate"],
                "decide_refused": "binary_changed",
            });
            fake.set_hello(Response {
                id: 0,
                outcome: Ok(hello),
            });
        });
        assert!(rig.client.live());
        assert!(rig.client.can(Capability::Operate));
        assert!(!rig.client.can(Capability::Decide));
        assert_eq!(rig.client.updated(), Some(Updated::BinaryChanged));
        assert!(!rig.client.offline());
        let remove = armageddon_proto::local_api::bridges::RemoveBridge {
            id: "slack".parse().unwrap(),
        };
        assert!(matches!(
            rig.client.call(&remove),
            Err(CallError::NotAllowed)
        ));
        assert!(rig.settled(), "it still reads");
    }

    #[test]
    fn another_api_version_says_updated_and_closes() {
        let rig = Rig::with(|fake| {
            let mut error = ApiError::new(ApiErrorCode::UnsupportedVersion, "speaks 2");
            error.details.api_version = Some(2);
            fake.set_hello(Response::error(0, error));
        });
        assert!(!rig.client.connected());
        assert_eq!(
            rig.client.updated(),
            Some(Updated::Unsupported {
                daemon_api: Some(2)
            })
        );
        assert!(!rig.client.offline(), "the pill says updated, not offline");
    }

    #[test]
    fn closing_fails_every_waiting_call_and_offline_calls_fail_at_once() {
        let mut rig = Rig::new();
        assert!(rig.settled());
        rig.fake.silence("status");
        let answer = rig
            .client
            .call(&armageddon_proto::local_api::status::GetStatus::default())
            .unwrap();
        assert!(rig.fake.wait_for("status", 1));
        rig.fake.hang_up();
        assert!(rig.pump_until(|c| !c.connected()));
        let mut answer = answer;
        assert!(
            answer.try_recv().is_err(),
            "its sender is gone: Disconnected"
        );
        assert!(matches!(
            rig.client
                .call(&armageddon_proto::local_api::status::GetStatus::default()),
            Err(CallError::Offline)
        ));
    }

    #[test]
    fn a_cache_shows_until_the_daemon_answers_then_live_data() {
        let mut client = Client::new("0.1.0");
        let at: Timestamp = "2026-12-15T10:58:00Z".parse().unwrap();
        client.restore(Data::default(), at);
        assert!(client.known());
        assert_eq!(client.known_at(), Some(at));
        assert!(
            !client.offline(),
            "not offline before a connection was tried"
        );
        client.unreachable();
        assert!(client.offline());
        assert_eq!(
            client.known_at(),
            Some(at),
            "an unreachable daemon changes nothing known"
        );
    }
}
