//! The store: the app's one [`Client`] as a GPUI entity, read by every window, and the task that
//! keeps it connected.
//!
//! The task connects (on the background executor), lets the client say hello and subscribe,
//! then pumps: it awaits the connection's channel, drains whatever else is queued, and applies
//! the batch in one update. Views get one notify for state changes and a separate
//! [`Notification`] for each fresh notice. When the connection ends, or none can be made, it
//! waits (0.25, 0.5, 1, 2, then 5 s at most) and tries again, for as long as the app runs.
//! Start, or a hello answered, starts the waits over.
//!
//! Everything that acts reads one switch, [`acting`], against the list of acting buttons,
//! [`ACTING`]: Ready only when the daemon is live and granted the capability its method needs.

use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use armageddon_proto::BridgeId;
use armageddon_proto::local_api::bridges::{GetSettings, LogPage, PutSettings, Settings};
use armageddon_proto::local_api::coverage::{CoverageReport, GetCoverage};
use armageddon_proto::local_api::paths::{self, PathError};
use armageddon_proto::local_api::proposals::{GetProposal, Proposal};
use armageddon_proto::local_api::{
    ApiError, ApiErrorCode, Call, Capability, Method, Notice, ProposalBrief, ProposalId, Topic,
};
use armageddon_proto::settings::{SettingsPut, SettingsPutReply};
use futures::future::Either;
use gpui::{App, AppContext as _, AsyncApp, Context, Entity, Global, Task, WeakEntity};
use jiff::Timestamp;

use super::client::{self, CallError, Client, Flow, Updated};
use super::conn::{Conn, Event};
use super::inbox::InboxState;
use super::restart::{self, Binary};
use super::{cache, dev, start};
use crate::clock::Clock;
use crate::ui::ButtonState;
use crate::{fixture, model};

/// Every button that acts, on the pages that exist, with the method it calls: its capability is
/// the method's, so the two can't drift apart. A button reads its state through [`acting`], by
/// its id here; one not listed is never Ready.
pub const ACTING: &[(&str, Method)] = &[
    // Settings › Bridges (frames `bridges`, `bridges-empty`).
    ("add-bridge", Method::BridgesRegister),
    // Add bridge (frames `bridge-add-*`): Continue registers or updates; Try again restarts a
    // command bridge and tests a URL one. Its token's buttons are the page's.
    ("add-continue", Method::BridgesRegister),
    ("add-restart", Method::BridgesRestart),
    ("add-test", Method::BridgesTest),
    // A bridge's page (frames `bridge-overview`, `bridge-coverage`).
    ("bridge-enabled", Method::BridgesSetEnabled),
    ("bridge-test", Method::BridgesTest),
    ("bridge-scan", Method::BridgesScanNow),
    ("bridge-restart", Method::BridgesRestart),
    ("bridge-remove", Method::BridgesRemove),
    ("token-reveal", Method::BridgesToken),
    ("token-copy", Method::BridgesToken),
    ("token-regenerate", Method::BridgesRegenerateToken),
    // A bridge's Settings (frames `bridge-settings`, `bridge-settings-full`): Save, the
    // Restart required bar's Restart, the Changed elsewhere bar's Reload, a secret's Replace…
    // and Clear (they change nothing until Save), and Show log.
    ("settings-save", Method::BridgesSettingsPut),
    ("settings-secret", Method::BridgesSettingsPut),
    ("settings-restart", Method::BridgesRestart),
    ("settings-reload", Method::BridgesSettingsGet),
    ("show-log", Method::BridgesLog),
];

/// The waits between tries to connect: each failure waits the next, the last again and again.
pub const BACKOFF: [Duration; 5] = [
    Duration::from_millis(250),
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(5),
];

/// How long Start waits for the daemon to answer before it says it couldn't.
pub const START_PATIENCE: Duration = Duration::from_secs(10);

/// The most often the cache is written while live.
pub const CACHE_EVERY: Duration = Duration::from_secs(1);

/// Starts the daemon; its pid.
pub type Starter = Arc<dyn Fn() -> io::Result<u32> + Send + Sync>;

/// Where and how the store runs.
pub struct Config {
    /// The daemon's socket, or why there is none.
    pub socket: Result<PathBuf, PathError>,
    /// The cache file; `None` keeps no cache.
    pub cache: Option<PathBuf>,
    pub backoff: Vec<Duration>,
    pub start_patience: Duration,
    pub starter: Starter,
    /// The app's binary as it started, for Restart; `None` offers no Restart.
    pub binary: Option<Binary>,
}

impl Config {
    /// This host's: the platform's socket and cache, or a debug build's own
    /// ([`dev::SOCKET`], [`dev::CACHE`]).
    pub fn host() -> Self {
        Self {
            socket: match dev::var(dev::SOCKET) {
                Some(socket) => Ok(socket.into()),
                None => paths::host_socket(),
            },
            cache: cache::host_file(),
            backoff: BACKOFF.to_vec(),
            start_patience: START_PATIENCE,
            starter: Arc::new(start::start_development_daemon),
            binary: Binary::at_start(),
        }
    }
}

/// Where Start is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Starting {
    Idle,
    /// Missing or disabled. Only an explicit confirmation may set it up.
    Setup,
    /// Started; waiting for the daemon to answer.
    Starting,
    /// It didn't start, or didn't answer in time.
    Failed,
}

/// What the pill says, when it shows (DESIGN §Behaviour, Offline).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pill {
    /// The daemon isn't answering: the window shows what was true at `known_at` (`None` when
    /// nothing is known), and Start starts it.
    Offline {
        known_at: Option<Timestamp>,
        start: Starting,
    },
    /// The app or the daemon was updated. `restart`: restarting would run a new binary, so the
    /// pill offers it ([`super::restart`]).
    Updated { restart: bool },
}

enum Mode {
    Live,
    /// Fixture mode: no daemon, and nothing offline; everything acts, as the frames draw it.
    Fixture,
}

pub struct Store {
    /// A start can outlive its card or the window that requested it.
    pub(crate) investigating: Option<gpui::EntityId>,
    /// A decision may be visible in both Inbox and Agents before its push.
    pub(crate) answering: HashMap<armageddon_proto::local_api::AskId, gpui::EntityId>,
    client: Client,
    mode: Mode,
    starter: Option<Starter>,
    service: Option<start::Service>,
    /// A single worker owns armctl until it has been reaped.
    worker: Option<Task<()>>,
    cancel: Option<flume::Sender<()>>,
    attempt: u64,
    start: Starting,
    start_patience: Duration,
    /// Wakes the connecting task before its wait is out.
    wake: Option<flume::Sender<()>>,
    /// Tells the pump a request went out, so it times the new deadline too.
    rearm: Option<flume::Sender<()>>,
    cache: Option<PathBuf>,
    caching: Option<Task<()>>,
    /// The client's generation last drawn.
    seen: u64,
    was_live: bool,
    binary: Option<Binary>,
    /// Whether restarting would run a new binary, as last looked.
    restart: bool,
    /// Looks at the binary while the pill says updated.
    looking: Option<Task<()>>,
    /// Each bridge's coverage over the last 24 hours, as last fetched (or as the fixture has
    /// it): what its page draws.
    reports: HashMap<BridgeId, CoverageReport>,
    /// Fixture mode's daemon: each bridge's settings, and its log.
    fixture_settings: HashMap<BridgeId, Settings>,
    fixture_logs: HashMap<BridgeId, LogPage>,
    /// Fixture mode's daemon: each proposal as `proposals.get` answers it.
    fixture_proposals: Vec<Proposal>,
    _supervisor: Option<Task<()>>,
    _starting: Option<Task<()>>,
}

/// A moment on the live socket. Before acting on delayed work, check that
/// the store's client still has this connection.
#[derive(Clone, PartialEq)]
pub struct Notification {
    pub connection: u64,
    pub seq: u64,
    pub notice: Notice,
}

impl gpui::EventEmitter<Notification> for Store {}

/// The app's one store.
pub struct StoreHandle(pub Entity<Store>);

impl Global for StoreHandle {}

impl Store {
    /// The live store: starts from the cache, and connects.
    pub fn live(config: Config, cx: &mut Context<Self>) -> Self {
        Self::with_service(config, None, cx)
    }

    pub(crate) fn with_service(
        config: Config,
        service: Option<start::Service>,
        cx: &mut Context<Self>,
    ) -> Self {
        let executor = cx.background_executor().clone();
        let mut client =
            Client::with_clock(env!("CARGO_PKG_VERSION"), Box::new(move || executor.now()));
        if let Some(cached) = config.cache.as_deref().and_then(cache::read) {
            client.restore(cached.data, cached.known_at);
        }
        // A refused subscribe is asked again as a lost connection is.
        client.set_retry(config.backoff.clone());
        let (wake, woken) = flume::bounded(1);
        let (rearm, rearmed) = flume::bounded(1);
        let supervisor = match config.socket {
            Ok(socket) => {
                let backoff = config.backoff;
                Some(cx.spawn(async move |this, cx| {
                    supervise(this, socket, woken, rearmed, backoff, cx).await
                }))
            }
            Err(e) => {
                super::log(format_args!("no daemon to connect to: {e}"));
                client.unreachable();
                None
            }
        };
        Self {
            investigating: None,
            answering: HashMap::new(),
            seen: client.generation(),
            client,
            mode: Mode::Live,
            starter: Some(config.starter),
            service,
            worker: None,
            cancel: None,
            attempt: 0,
            start: Starting::Idle,
            start_patience: config.start_patience,
            wake: Some(wake),
            rearm: Some(rearm),
            cache: config.cache,
            caching: None,
            was_live: false,
            binary: config.binary,
            restart: false,
            looking: None,
            reports: HashMap::new(),
            fixture_settings: HashMap::new(),
            fixture_logs: HashMap::new(),
            fixture_proposals: Vec::new(),
            _supervisor: supervisor,
            _starting: None,
        }
    }

    /// Fixture mode's store: what the fixture's daemon says, as if it had said it, with no
    /// daemon. The pages read it as they read a live store.
    pub fn fixture(api: fixture::Api, now: Timestamp) -> Self {
        let mut client = Client::new(env!("CARGO_PKG_VERSION"));
        let mut reports: HashMap<BridgeId, CoverageReport> = HashMap::new();
        if let Some(report) = &api.coverage {
            for scope in &report.scopes {
                reports
                    .entry(scope.bridge.clone())
                    .or_insert_with(|| CoverageReport {
                        from: report.from,
                        to: report.to,
                        scopes: Vec::new(),
                    })
                    .scopes
                    .push(scope.clone());
            }
        }
        let coverage = api
            .coverage
            .as_ref()
            .map(|report| report.scopes.iter().map(|s| s.summary()).collect())
            .unwrap_or_default();
        client.restore(
            client::Data {
                bridges: api.bridges,
                coverage,
                inbox: api.inbox.map(|inbox| InboxState::snapshot(inbox, None)),
                workstreams: api.workstreams,
                ..client::Data::default()
            },
            now,
        );
        Self {
            investigating: None,
            answering: HashMap::new(),
            client,
            mode: Mode::Fixture,
            starter: None,
            service: None,
            worker: None,
            cancel: None,
            attempt: 0,
            start: Starting::Idle,
            start_patience: START_PATIENCE,
            wake: None,
            rearm: None,
            cache: None,
            caching: None,
            seen: 0,
            was_live: false,
            binary: None,
            restart: false,
            looking: None,
            reports,
            fixture_settings: api.settings,
            fixture_logs: api.logs,
            fixture_proposals: api.proposals,
            _supervisor: None,
            _starting: None,
        }
    }

    /// The app's store, when it has one.
    pub fn global(cx: &App) -> Option<Entity<Store>> {
        cx.try_global::<StoreHandle>().map(|h| h.0.clone())
    }

    pub(crate) fn sessions_mut(&mut self) -> &mut crate::agents::data::Sessions {
        &mut self.client.sessions
    }

    pub fn client(&self) -> &Client {
        &self.client
    }

    /// The one switch: whether something needing `capability` can act now.
    pub fn can(&self, capability: Capability) -> bool {
        match self.mode {
            Mode::Fixture => true,
            Mode::Live => self.client.can(capability),
        }
    }

    /// What the pill says, or `None` when it doesn't show.
    pub fn pill(&self) -> Option<Pill> {
        if matches!(self.mode, Mode::Fixture) {
            return None;
        }
        if self.client.updated().is_some() {
            return Some(Pill::Updated {
                restart: self.restart,
            });
        }
        self.client.offline().then(|| Pill::Offline {
            known_at: self
                .client
                .known()
                .then(|| self.client.known_at())
                .flatten(),
            start: self.start,
        })
    }

    /// The main window's pill: "showing …" only while something read from the daemon is on
    /// it (the Inbox, the workstreams). The cache keeps bridges alone, which only Settings
    /// shows: started with no daemon, the main window shows nothing read, and says no time.
    pub fn main_pill(&self) -> Option<Pill> {
        let data = self.client.data();
        let read = data.inbox.is_some() || data.workstreams.is_some();
        match self.pill()? {
            Pill::Offline { start, .. } if !read => Some(Pill::Offline {
                known_at: None,
                start,
            }),
            pill => Some(pill),
        }
    }

    pub fn updated(&self) -> Option<Updated> {
        self.client.updated()
    }

    /// The shell's snapshot: `base` (a fixture's, or empty) with the bridges the daemon last
    /// described, once any are known.
    pub fn snapshot(&self, base: &model::Snapshot) -> model::Snapshot {
        let offline = matches!(self.pill(), Some(Pill::Offline { .. }));
        if !self.client.known() {
            return model::Snapshot {
                offline,
                ..base.clone()
            };
        }
        let data = self.client.data();
        let inbox = match &data.inbox {
            Some(inbox) => model::Inbox {
                needs_you: inbox.summary.needs_you,
            },
            None => base.inbox.clone(),
        };
        let behind = data.inbox.as_ref().map(|inbox| {
            crate::inbox::words::sources_behind_named(&inbox.summary.behind, &data.bridges)
        });
        let workstreams = match &data.workstreams {
            Some(list) => model::Workstream::sidebar(&list.workstreams),
            None => base.workstreams.clone(),
        };
        model::Snapshot {
            bridges: data.bridges.iter().map(model::Bridge::from_api).collect(),
            inbox,
            workstreams,
            offline,
            behind,
            ..base.clone()
        }
    }

    /// The Inbox, once its snapshot came: live, or the fixture's.
    pub fn inbox(&self) -> Option<&InboxState> {
        self.client.data().inbox.as_ref()
    }

    /// The daemon's words while it refuses the Inbox's subscribe.
    pub fn inbox_refused(&self) -> Option<&ApiError> {
        self.client.refused(&Topic::Inbox)
    }

    /// An action's answer, for a call sent at the Inbox's `mark`.
    pub fn answer_row(&mut self, brief: ProposalBrief, mark: u64, cx: &mut Context<Self>) {
        self.client.answer_row(brief, mark);
        self.changed(cx);
    }

    /// A bridge's coverage over the last 24 hours, as last fetched.
    pub fn coverage(&self, bridge: &BridgeId) -> Option<&CoverageReport> {
        self.reports.get(bridge)
    }

    /// Asks the daemon for a bridge's coverage over the last 24 hours, kept once it answers. A
    /// fixture has its own, and no daemon.
    pub fn fetch_coverage(&mut self, bridge: BridgeId, cx: &mut Context<Self>) {
        if matches!(self.mode, Mode::Fixture) {
            return;
        }
        let ask = GetCoverage {
            bridge: Some(bridge.clone()),
            ..GetCoverage::default()
        };
        let answer = self.call(&ask);
        cx.spawn(async move |this, cx| match answer.await {
            Ok(report) => {
                this.update(cx, |this, cx| {
                    this.reports.insert(bridge, report);
                    cx.notify();
                })
                .ok();
            }
            Err(e) => super::log(format_args!(
                "couldn't fetch {}'s coverage: {}",
                bridge.as_str(),
                super::words::call_error(&e)
            )),
        })
        .detach();
    }

    /// The bridges as the daemon last described them, live or cached; none while unknown.
    pub fn bridges(&self) -> &[armageddon_proto::local_api::Bridge] {
        if self.client.known() {
            &self.client.data().bridges
        } else {
            &[]
        }
    }

    /// Whether the bridges are known, live or cached: an empty list then means none.
    pub fn knows_bridges(&self) -> bool {
        matches!(self.mode, Mode::Fixture) || self.client.known()
    }

    /// Whether the bridges come from the daemon now, not from the cache or nothing yet: the
    /// bridges topic's snapshot has come since the connection.
    pub fn has_bridges_snapshot(&self) -> bool {
        matches!(self.mode, Mode::Fixture) || self.client.has_snapshot(&Topic::Bridges)
    }

    pub(crate) fn has_inbox_snapshot(&self) -> bool {
        matches!(self.mode, Mode::Fixture) || self.client.has_snapshot(&Topic::Inbox)
    }

    pub(crate) fn has_home_snapshot(&self) -> bool {
        matches!(self.mode, Mode::Fixture) || self.client.has_snapshot(&Topic::Home)
    }

    pub(crate) fn home_proposals(
        &self,
    ) -> &[armageddon_proto::local_api::workstreams::WorkstreamProposal] {
        self.client.home_proposals()
    }

    pub(crate) fn workstream_heads(
        &self,
    ) -> &[armageddon_proto::local_api::workstreams::WorkstreamHead] {
        self.client
            .data()
            .workstreams
            .as_ref()
            .map_or(&[], |l| l.workstreams.as_slice())
    }

    /// `workstreams.create`: create a new local workstream.
    pub fn create_workstream(
        &mut self,
        params: &armageddon_proto::local_api::workstreams::CreateWorkstream,
    ) -> impl Future<
        Output = Result<armageddon_proto::local_api::workstreams::WorkstreamHead, CallError>,
    >
    + 'static
    + use<> {
        self.call(params)
    }

    /// `workstreams.update`: update a workstream's title, goal, state, or priority.
    pub fn update_workstream(
        &mut self,
        params: &armageddon_proto::local_api::workstreams::UpdateWorkstream,
    ) -> impl Future<
        Output = Result<armageddon_proto::local_api::workstreams::WorkstreamHead, CallError>,
    >
    + 'static
    + use<> {
        self.call(params)
    }

    /// `workstreams.delete`: delete a workstream.
    pub fn delete_workstream(
        &mut self,
        params: &armageddon_proto::local_api::workstreams::DeleteWorkstream,
    ) -> impl Future<Output = Result<armageddon_proto::local_api::Empty, CallError>> + 'static + use<>
    {
        self.call(params)
    }

    /// `workstreams.set_folders`: replace the local write folders granted to a workstream.
    pub fn set_workstream_folders(
        &mut self,
        params: &armageddon_proto::local_api::workstreams::SetWorkstreamFolders,
    ) -> impl Future<
        Output = Result<armageddon_proto::local_api::workstreams::WorkstreamHead, CallError>,
    >
    + 'static
    + use<> {
        self.call(params)
    }

    /// `workstreams.tools_get`: read a workstream's tool & MCP overrides alongside global defaults.
    pub fn get_workstream_tools(
        &mut self,
        params: &armageddon_proto::local_api::tools::GetWorkstreamTools,
    ) -> impl Future<Output = Result<armageddon_proto::local_api::tools::WorkstreamTools, CallError>>
    + 'static
    + use<> {
        self.call(params)
    }

    /// `workstreams.tools_set`: replace a workstream's tool & MCP overrides.
    pub fn set_workstream_tools(
        &mut self,
        params: &armageddon_proto::local_api::tools::SetWorkstreamTools,
    ) -> impl Future<Output = Result<armageddon_proto::local_api::tools::WorkstreamTools, CallError>>
    + 'static
    + use<> {
        self.call(params)
    }

    /// `commitments.add`: add a promise to a workstream.
    pub fn add_commitment(
        &mut self,
        params: &armageddon_proto::local_api::workstreams::AddCommitment,
    ) -> impl Future<
        Output = Result<armageddon_proto::local_api::workstreams::Commitment, CallError>,
    >
    + 'static
    + use<> {
        self.call(params)
    }

    /// `commitments.update`: edit a promise or mark it done.
    pub fn update_commitment(
        &mut self,
        params: &armageddon_proto::local_api::workstreams::UpdateCommitment,
    ) -> impl Future<
        Output = Result<armageddon_proto::local_api::workstreams::Commitment, CallError>,
    >
    + 'static
    + use<> {
        self.call(params)
    }

    /// `commitments.delete`: delete a promise.
    pub fn delete_commitment(
        &mut self,
        params: &armageddon_proto::local_api::workstreams::DeleteCommitment,
    ) -> impl Future<Output = Result<armageddon_proto::local_api::Empty, CallError>> + 'static + use<>
    {
        self.call(params)
    }

    /// `workstream_proposals.list`: fetch pending categorizer proposals.
    pub fn list_workstream_proposals(
        &mut self,
        params: &armageddon_proto::local_api::workstreams::ListWorkstreamProposals,
    ) -> impl Future<
        Output = Result<
            armageddon_proto::local_api::workstreams::WorkstreamProposalList,
            CallError,
        >,
    >
    + 'static
    + use<> {
        self.call(params)
    }

    /// `workstream_proposals.approve`: accept a proposed workstream.
    pub fn approve_workstream_proposal(
        &mut self,
        params: &armageddon_proto::local_api::workstreams::ApproveWorkstreamProposal,
    ) -> impl Future<
        Output = Result<armageddon_proto::local_api::workstreams::WorkstreamHead, CallError>,
    >
    + 'static
    + use<> {
        self.call(params)
    }

    /// `workstream_proposals.merge`: fold a proposal's events into an existing workstream.
    pub fn merge_workstream_proposal(
        &mut self,
        params: &armageddon_proto::local_api::workstreams::MergeWorkstreamProposal,
    ) -> impl Future<
        Output = Result<armageddon_proto::local_api::workstreams::WorkstreamHead, CallError>,
    >
    + 'static
    + use<> {
        self.call(params)
    }

    /// `workstream_proposals.discard`: discard a proposed workstream.
    pub fn discard_workstream_proposal(
        &mut self,
        params: &armageddon_proto::local_api::workstreams::DiscardWorkstreamProposal,
    ) -> impl Future<Output = Result<armageddon_proto::local_api::Empty, CallError>> + 'static + use<>
    {
        self.call(params)
    }

    /// `events.list`: list stored bridge events with optional filters.
    pub fn list_events(
        &mut self,
        params: &armageddon_proto::local_api::events::ListEvents,
    ) -> impl Future<Output = Result<armageddon_proto::local_api::events::EventListPage, CallError>>
    + 'static
    + use<> {
        self.call(params)
    }

    /// `events.relink`: replace workstream links for one event.
    pub fn relink_event(
        &mut self,
        params: &armageddon_proto::local_api::events::RelinkEvent,
    ) -> impl Future<Output = Result<armageddon_proto::local_api::events::EventRow, CallError>>
    + 'static
    + use<> {
        self.call(params)
    }

    /// `agents.compact`: compact an agent session's context.
    pub fn compact_agent(
        &mut self,
        params: &armageddon_proto::local_api::agents::CompactAgent,
    ) -> impl Future<Output = Result<armageddon_proto::local_api::agents::SessionBrief, CallError>>
    + 'static
    + use<> {
        self.call(params)
    }

    /// A proposal whole: `proposals.get`, or the fixture's.
    pub fn get_proposal(
        &mut self,
        id: &ProposalId,
    ) -> impl Future<Output = Result<Proposal, CallError>> + 'static + use<> {
        if matches!(self.mode, Mode::Fixture) {
            let got = self
                .fixture_proposals
                .iter()
                .find(|p| &p.brief.id == id)
                .cloned()
                .ok_or_else(|| {
                    CallError::Api(ApiError::new(ApiErrorCode::NotFound, "not in the fixture"))
                });
            return Either::Left(std::future::ready(got));
        }
        Either::Right(self.call(&GetProposal { id: id.clone() }))
    }

    /// A bridge's settings and their schema: `bridges.settings_get`, or the fixture's.
    pub fn get_settings(
        &mut self,
        id: &BridgeId,
    ) -> impl Future<Output = Result<Settings, CallError>> + 'static + use<> {
        if matches!(self.mode, Mode::Fixture) {
            let got = self.fixture_settings.get(id).cloned().ok_or_else(|| {
                CallError::Api(ApiError::new(ApiErrorCode::NotFound, "not in the fixture"))
            });
            return Either::Left(std::future::ready(got));
        }
        Either::Right(self.call(&GetSettings { id: id.clone() }))
    }

    /// Saves a bridge's settings: `bridges.settings_put`, its secrets sent once and dropped with
    /// `put` here. The fixture keeps what is saved at the next revision, as a bridge would.
    pub fn put_settings(
        &mut self,
        id: &BridgeId,
        put: SettingsPut,
    ) -> impl Future<Output = Result<SettingsPutReply, CallError>> + 'static + use<> {
        if matches!(self.mode, Mode::Fixture) {
            return Either::Left(std::future::ready(self.fixture_put(id, put)));
        }
        Either::Right(self.call(&PutSettings {
            id: id.clone(),
            put,
        }))
    }

    fn fixture_put(
        &mut self,
        id: &BridgeId,
        put: SettingsPut,
    ) -> Result<SettingsPutReply, CallError> {
        let Some(known) = self.fixture_settings.get_mut(id) else {
            return Err(CallError::Api(ApiError::new(
                ApiErrorCode::NotFound,
                "not in the fixture",
            )));
        };
        if put.base_revision != known.settings.revision {
            return Err(CallError::Api(ApiError::new(
                ApiErrorCode::Conflict,
                "changed",
            )));
        }
        let next: u64 = known
            .settings
            .revision
            .as_str()
            .trim_start_matches('r')
            .parse()
            .unwrap_or(0)
            + 1;
        let revision = armageddon_proto::ids::Revision::try_from(format!("r{next}"))
            .map_err(|_| CallError::TooLarge)?;
        known.settings.revision = revision.clone();
        known.settings.values = put.values;
        for (name, secret) in put.secrets {
            known.settings.secrets_set.retain(|n| *n != name);
            if secret.is_some() {
                known.settings.secrets_set.push(name);
            }
        }
        Ok(SettingsPutReply {
            revision,
            restart_required: false,
        })
    }

    /// A page shows `topic`. In fixture mode a bridge's log is the fixture's.
    pub fn watch(&mut self, topic: Topic, cx: &mut Context<Self>) {
        if let (Mode::Fixture, Topic::BridgeLog(id)) = (&self.mode, &topic)
            && let Some(page) = self.fixture_logs.get(id)
        {
            self.client.restore_log(id.clone(), page.clone());
        }
        self.client.watch(topic);
        self.rearm();
        self.changed(cx);
    }

    /// A pin as a press answered it: newer than the one known, it replaces it.
    pub fn pin_answered(
        &mut self,
        pin: armageddon_proto::local_api::pins::Pin,
        cx: &mut Context<Self>,
    ) {
        self.client.pin_answered(pin);
        self.changed(cx);
    }

    /// A page stopped showing `topic`.
    pub fn unwatch(&mut self, topic: &Topic, cx: &mut Context<Self>) {
        self.client.unwatch(topic);
        self.rearm();
        self.changed(cx);
    }

    /// Calls a method; the future gives its answer.
    pub fn call<C: Call>(
        &mut self,
        params: &C,
    ) -> impl Future<Output = Result<C::Result, CallError>> + 'static + use<C> {
        let answer = self.client.call(params);
        self.rearm();
        async move { client::answer::<C>(answer?).await }
    }

    /// A request went out: the pump looks at the deadlines again.
    fn rearm(&self) {
        if let Some(rearm) = &self.rearm {
            // Full means a look is already due.
            let _ = rearm.try_send(());
        }
    }

    /// The pill's Start can never authorize installation.
    pub fn start_daemon(&mut self, cx: &mut Context<Self>) {
        if !self.client.offline()
            || self.client.connected()
            || self.start == Starting::Starting
            || self.worker.is_some()
        {
            return;
        }
        if self.service.is_some() {
            self.launch(start::Operation::Start, cx);
        } else if let Some(starter) = &self.starter {
            if starter().is_ok() {
                self.begin_start(cx);
                self.wake_connector();
            } else {
                self.start = Starting::Failed;
                cx.notify();
            }
        }
    }

    /// A confirmation is valid only for the exact offline attempt which offered it.
    pub(crate) fn setup_offer(&self) -> Option<u64> {
        (self.start == Starting::Setup
            && self.service.is_some()
            && self.worker.is_none()
            && self.client.offline()
            && !self.client.connected())
        .then_some(self.attempt)
    }

    pub(crate) fn install_service(&mut self, offer: u64, cx: &mut Context<Self>) {
        if self.setup_offer() == Some(offer) {
            self.launch(start::Operation::Install, cx);
        }
    }

    fn launch(&mut self, operation: start::Operation, cx: &mut Context<Self>) {
        let Some(service) = self.service.clone() else {
            return;
        };
        self.attempt += 1;
        self.begin_start(cx);
        let (stop, cancel) = flume::bounded(1);
        let (tx, result) = flume::bounded(1);
        self.cancel = Some(stop);
        // A blocked helper must not occupy the UI or the socket executor.
        let _ = std::thread::Builder::new()
            .name("service".into())
            .spawn(move || {
                let _ = tx.send(service(operation, cancel));
            });
        self.worker = Some(cx.spawn(async move |this, cx| {
            let outcome = result.recv_async().await.unwrap_or(start::Outcome::Failed);
            let _ = this.update(cx, |this, cx| {
                this.worker = None;
                if this.cancel.take().is_some() {
                    match outcome {
                        start::Outcome::Waiting => this.wake_connector(),
                        start::Outcome::Setup => this.start = Starting::Setup,
                        start::Outcome::Failed => this.start = Starting::Failed,
                    }
                }
                cx.notify();
            });
        }));
    }

    fn wake_connector(&self) {
        if let Some(wake) = &self.wake {
            let _ = wake.try_send(());
        }
    }

    /// One deadline from the click through the service manager and hello.
    fn begin_start(&mut self, cx: &mut Context<Self>) {
        self.start = Starting::Starting;
        let timeout = cx.background_executor().timer(self.start_patience);
        self._starting = Some(cx.spawn(async move |this, cx| {
            timeout.await;
            let _ = this.update(cx, |this, cx| {
                if this.start == Starting::Starting && !this.client.live() {
                    this.cancel = None;
                    this.start = Starting::Failed;
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    /// A read batch belongs to one socket. If it ends here (including by
    /// timeout), its notices must not reach a listener on the next connection.
    fn batch(&mut self, batch: Vec<Event>, cx: &mut Context<Self>) -> Flow {
        let now = Clock::current(cx);
        let mut notices = Vec::new();
        for event in batch {
            if self.client.handle_with_notices(event, now, |seq, notice| {
                notices.push((seq, notice));
            }) == Flow::Closed
            {
                return Flow::Closed;
            }
        }
        let flow = self.client.expire(now);
        if let Some(connection) = self.client.connection() {
            for (seq, notice) in notices {
                cx.emit(Notification {
                    connection,
                    seq,
                    notice,
                });
            }
        }
        flow
    }

    /// After the client changed: draw, note a start that worked, and keep the cache.
    fn changed(&mut self, cx: &mut Context<Self>) {
        let generation = self.client.generation();
        if generation == self.seen {
            return;
        }
        self.seen = generation;
        let live = self.client.live();
        let client = &self.client;
        self.answering.retain(|id, _| {
            live && (client
                .data()
                .inbox
                .as_ref()
                .is_some_and(|i| i.asks.iter().any(|a| &a.id == id))
                || client
                    .sessions
                    .open
                    .values()
                    .any(|s| client.sessions.waiting(&s.head.id, id)))
        });
        if live || self.client.updated().is_some() {
            self.start = Starting::Idle;
            self._starting = None;
        }
        // What changed while live, and the moment it stopped being live.
        if live || self.was_live {
            self.keep(cx);
        }
        self.was_live = live;
        self.look_at_binary(cx);
        cx.notify();
    }

    /// While the pill says updated, looks at the app's binary every [`restart::LOOK_EVERY`]:
    /// Restart shows once a new one is in place.
    fn look_at_binary(&mut self, cx: &mut Context<Self>) {
        let replaced = |this: &Self| this.binary.as_ref().is_some_and(Binary::replaced);
        if self.client.updated().is_none() {
            self.looking = None;
            self.restart = false;
            return;
        }
        if self.looking.is_some() {
            return;
        }
        self.restart = replaced(self);
        self.looking = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(restart::LOOK_EVERY).await;
                let looked = this.update(cx, |this, cx| {
                    let now = replaced(this);
                    if now != this.restart {
                        this.restart = now;
                        cx.notify();
                    }
                });
                if looked.is_err() {
                    return;
                }
            }
        }));
    }

    /// Writes the cache, at most once every [`CACHE_EVERY`], always with the latest state.
    fn keep(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.cache.clone() else {
            return;
        };
        if self.caching.is_some() {
            return;
        }
        self.caching = Some(cx.spawn(async move |this, cx| {
            loop {
                let Ok((bytes, generation)) = this.update(cx, |this, cx| {
                    let known_at = this.client.known_at().unwrap_or_else(|| Clock::current(cx));
                    let bytes = cache::encode(this.client.data(), known_at);
                    (bytes, this.client.generation())
                }) else {
                    return;
                };
                match bytes {
                    Ok(bytes) => {
                        let path = path.clone();
                        let written = cx
                            .background_spawn(async move { cache::write(&path, &bytes) })
                            .await;
                        if let Err(e) = written {
                            super::log(format_args!("couldn't keep the cache: {e}"));
                        }
                    }
                    Err(e) => super::log(format_args!("couldn't keep the cache: {e}")),
                }
                cx.background_executor().timer(CACHE_EVERY).await;
                let again = this
                    .update(cx, |this, _| {
                        let again = this.client.generation() != generation;
                        if !again {
                            this.caching = None;
                        }
                        again
                    })
                    .unwrap_or(false);
                if !again {
                    return;
                }
            }
        }));
    }
}

/// An acting button's state, from the one switch: Ready only when its capability can act now.
/// A button not in [`ACTING`], or a window with no store, is Disabled.
pub fn acting(id: &str, cx: &App) -> ButtonState {
    let capability = ACTING
        .iter()
        .find(|(i, _)| *i == id)
        .map(|(_, method)| method.capability());
    match (capability, Store::global(cx)) {
        (Some(capability), Some(store)) if store.read(cx).can(capability) => ButtonState::Ready,
        _ => ButtonState::Disabled,
    }
}

/// Connects, pumps, and connects again, until the store is gone.
async fn supervise(
    this: WeakEntity<Store>,
    socket: PathBuf,
    woken: flume::Receiver<()>,
    rearmed: flume::Receiver<()>,
    backoff: Vec<Duration>,
    cx: &mut AsyncApp,
) {
    let mut tries = 0usize;
    // Only the first connection attempt can cause an automatic Start.
    // No restarts on reconnect, denial, a slow hello or version mismatch.
    let mut first = true;
    loop {
        let path = socket.clone();
        let connected = cx
            .background_spawn(async move { Conn::connect(&path) })
            .await;
        let initial = std::mem::take(&mut first);
        match connected {
            Ok((conn, events)) => {
                if this
                    .update(cx, |this, cx| {
                        // Even an old or slow daemon owns the socket now.
                        // Discard the offer and any outstanding manager result.
                        this.cancel = None;
                        if this.start == Starting::Setup {
                            this.start = Starting::Idle;
                            cx.notify();
                        }
                        this.client.attach(conn);
                        this.changed(cx);
                    })
                    .is_err()
                {
                    return;
                }
                let mut was_live = false;
                loop {
                    // The next event, the first request still waiting running out of time, or a
                    // new request, whose deadline may come first: whichever comes first.
                    let Ok(due) = this.update(cx, |this, _| this.client.due()) else {
                        return;
                    };
                    let executor = cx.background_executor().clone();
                    let deadline = match due {
                        Some(due) => Either::Left(
                            executor.timer(due.saturating_duration_since(executor.now())),
                        ),
                        None => Either::Right(futures::future::pending::<()>()),
                    };
                    let next = events.recv_async();
                    let rearm = rearmed.recv_async();
                    futures::pin_mut!(next, deadline, rearm);
                    let wait = futures::future::select(deadline, rearm);
                    let batch: Vec<Event> = match futures::future::select(next, wait).await {
                        Either::Left((Ok(first), _)) => {
                            std::iter::once(first).chain(events.try_iter()).collect()
                        }
                        Either::Left((Err(_), _)) => break,
                        Either::Right(_) => Vec::new(),
                    };
                    let Ok(flow) = this.update(cx, |this, cx| {
                        let flow = this.batch(batch, cx);
                        was_live |= this.client.live();
                        this.changed(cx);
                        flow
                    }) else {
                        return;
                    };
                    if flow == Flow::Closed {
                        break;
                    }
                }
                // The reader always ends on `Closed`; should it not, the client closes here.
                if this
                    .update(cx, |this, cx| {
                        if this.client.connected() {
                            let now = Clock::current(cx);
                            this.client.close(now);
                            this.changed(cx);
                        }
                    })
                    .is_err()
                {
                    return;
                }
                if was_live {
                    tries = 0;
                }
            }
            Err(error) => {
                if this
                    .update(cx, |this, cx| {
                        this.client.unreachable();
                        this.changed(cx);
                        if initial
                            && this.service.is_some()
                            && matches!(
                                error.kind(),
                                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                            )
                        {
                            this.start_daemon(cx);
                        }
                    })
                    .is_err()
                {
                    return;
                }
            }
        }
        let wait = backoff
            .get(tries.min(backoff.len().saturating_sub(1)))
            .copied()
            .unwrap_or(Duration::from_secs(5));
        tries += 1;
        let timer = cx.background_executor().timer(wait);
        let wake = woken.recv_async();
        futures::pin_mut!(timer, wake);
        if let Either::Right((Ok(()), _)) = futures::future::select(timer, wake).await {
            tries = 0;
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::Path;
    use std::sync::Mutex;

    use gpui::TestAppContext;
    use serde_json::json;

    use armageddon_proto::local_api::wire::Response;

    use super::super::fake::FakeDaemon;
    use super::*;

    fn now() -> Timestamp {
        "2026-12-15T11:23:00Z".parse().unwrap()
    }

    pub(super) fn never() -> Starter {
        Arc::new(|| Err(io::Error::other("no daemon here")))
    }

    pub(super) fn config(dir: &Path, starter: Starter) -> Config {
        Config {
            socket: Ok(dir.join("api.sock")),
            cache: Some(dir.join("cache").join(cache::FILE)),
            backoff: vec![Duration::from_millis(250), Duration::from_millis(500)],
            start_patience: START_PATIENCE,
            starter,
            binary: None,
        }
    }

    /// The app's store, live, on `config`, with real threads let wake its tasks.
    fn open(config: Config, cx: &mut TestAppContext) -> Entity<Store> {
        cx.executor().allow_parking();
        cx.update(|cx| {
            cx.set_global(Clock::Fixed(now()));
            let store = cx.new(|cx| Store::live(config, cx));
            cx.set_global(StoreHandle(store.clone()));
            store
        })
    }

    /// Waits, parked, until `done` holds of the store: what wakes it comes from the
    /// connection's threads. The test's own timeout ends a wait that never ends.
    pub(crate) async fn until(
        store: &Entity<Store>,
        cx: &mut TestAppContext,
        done: impl Fn(&Store) -> bool,
    ) {
        let (tx, rx) = flume::unbounded();
        let _changes = cx.update(|cx| {
            cx.observe(store, move |_, _| {
                let _ = tx.send(());
            })
        });
        loop {
            cx.run_until_parked();
            if store.read_with(cx, |store, _| done(store)) {
                return;
            }
            let _ = rx.recv_async().await;
        }
    }

    fn live(store: &Store) -> bool {
        let data = store.client().data();
        store.client().live() && data.bridges.len() == 5 && data.coverage.len() == 8
    }

    #[gpui::test]
    async fn fresh_notices_are_events_once_in_order_even_after_reconnecting(
        cx: &mut TestAppContext,
    ) {
        use super::super::conn::Why;
        use armageddon_proto::local_api::Subscribed;
        use armageddon_proto::local_api::wire::{Incoming, Lagged, Push, encode_line};

        let dir = tempfile::tempdir().unwrap();
        cached(dir.path(), now());
        let fake = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
        let store = open(config(dir.path(), never()), cx);
        let (send, received) = flume::unbounded();
        let _listener = cx.update(|cx| {
            cx.new(|cx: &mut Context<()>| {
                cx.subscribe(&store, move |_, source, event: &Notification, cx| {
                    assert_eq!(
                        source.read(cx).client().connection(),
                        Some(event.connection)
                    );
                    send.send(event.clone()).unwrap();
                })
                .detach();
            })
        });
        // The cache can populate the sidebar before either subscription is ready.
        let ready = |s: &Store| {
            s.client().has_snapshot(&Topic::Bridges)
                && s.client().has_snapshot(&Topic::Notifications)
        };
        until(&store, cx, ready).await;
        let connection = store.read_with(cx, |s, _| s.client().connection().unwrap());
        let subscribed = |r: &&armageddon_proto::local_api::wire::Request| {
            r.method == "subscribe" && r.params["topic"] == "notifications"
        };
        assert!(fake.wait(|calls| calls.iter().filter(subscribed).count() == 1));
        let pushes: Vec<Push> = fake
            .goldens()
            .pushes("notifications")
            .iter()
            .map(|line| serde_json::from_slice(line).unwrap())
            .collect();
        let mut burst = Vec::new();
        for push in &pushes {
            burst.extend(encode_line(push).unwrap());
            burst.extend(encode_line(push).unwrap());
        }
        // Same content at a new sequence is a new event.
        let mut next = pushes[0].clone();
        next.seq = pushes.last().unwrap().seq + 1;
        burst.extend(encode_line(&next).unwrap());
        // A later line on the same socket lets us check what was emitted,
        // including a missing event, without waiting for that event itself.
        let after = &fake.goldens().pushes("bridges")[0];
        let caught_up = |s: &Store| s.client().seq(&Topic::Bridges) == Some(413);
        burst.extend(after);
        fake.send(&burst).unwrap();
        until(&store, cx, caught_up).await;
        for push in pushes.iter().chain([&next]) {
            let event = received.try_recv().unwrap();
            assert_eq!((event.connection, event.seq), (connection, push.seq));
            assert_eq!(
                event.notice,
                serde_json::from_value::<Notice>(push.data.clone()).unwrap()
            );
        }

        // A subscribe left unanswered on the old socket must not rewind or
        // advance the new one, even if its reply arrives after the new [].
        fake.silence("subscribe");
        store.update(cx, |s, cx| {
            s.batch(
                vec![Event::Line(Incoming::Lagged(Lagged {
                    topic: Topic::Notifications,
                    missed: 1,
                }))],
                cx,
            );
        });
        assert!(fake.wait(|calls| calls.iter().filter(subscribed).count() == 2));
        let old_id = fake.received().iter().filter(subscribed).nth(1).unwrap().id;
        fake.hang_up();
        until(&store, cx, |s| s.client().offline()).await;
        assert!(received.is_empty());
        fake.speak("subscribe");
        let empty = |seq| Subscribed {
            topic: Topic::Notifications,
            seq,
            snapshot: json!([]),
        };
        let stale = encode_line(&Response::ok(old_id, &empty(100)).unwrap()).unwrap();
        next.seq = 1;
        let first = encode_line(&next).unwrap();
        fake.handle("subscribe", move |request| {
            (request.params["topic"] == "notifications").then(|| {
                (
                    Response::ok(request.id, &empty(0)).unwrap(),
                    vec![stale.clone(), first.clone()],
                )
            })
        });
        cx.executor().advance_clock(Duration::from_millis(250));
        until(&store, cx, ready).await;
        assert!(fake.wait(|calls| calls.iter().filter(subscribed).count() == 3));
        fake.send(after).unwrap();
        until(&store, cx, caught_up).await;
        let event = received.try_recv().unwrap();
        assert_ne!(event.connection, connection);
        assert_eq!(event.seq, 1);
        assert_eq!(
            event.notice,
            serde_json::from_value::<Notice>(next.data.clone()).unwrap()
        );

        // Force EOF into the very same batch, independent of thread scheduling.
        next.seq = 2;
        store.update(cx, |s, cx| {
            assert_eq!(
                s.batch(
                    vec![Event::Line(Incoming::Push(next)), Event::Closed(Why::Eof)],
                    cx
                ),
                Flow::Closed
            );
        });
        cx.run_until_parked();
        assert!(received.is_empty());
    }

    /// The API examples' bridges and coverage in the cache at `dir`, true at `at`.
    pub(crate) fn cached(dir: &Path, at: Timestamp) {
        let goldens = super::super::fake::Goldens::repo().unwrap();
        let snapshot = |topic| goldens.snapshot(topic).unwrap().snapshot.clone();
        let data = super::super::client::Data {
            bridges: serde_json::from_value(snapshot("bridges")).unwrap(),
            coverage: serde_json::from_value(snapshot("coverage")).unwrap(),
            ..Default::default()
        };
        let path = dir.join("cache").join(cache::FILE);
        cache::write(&path, &cache::encode(&data, at).unwrap()).unwrap();
    }

    #[gpui::test]
    async fn a_daemon_that_never_answers_hello_is_offline_once_its_patience_runs_out(
        cx: &mut TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let nine: Timestamp = "2026-12-15T09:00:00Z".parse().unwrap();
        cached(dir.path(), nine);
        // It listens and never accepts: the kernel takes the connection into its backlog, as
        // for a wedged daemon.
        let _wedged = std::os::unix::net::UnixListener::bind(dir.path().join("api.sock")).unwrap();
        let store = open(config(dir.path(), never()), cx);
        cx.run_until_parked();
        store.read_with(cx, |s, _| {
            assert!(s.client().connected() && !s.client().live());
            assert_eq!(s.pill(), None, "waiting for hello, within its patience");
        });
        cx.executor()
            .advance_clock(client::ANSWER_PATIENCE - Duration::from_millis(1));
        cx.run_until_parked();
        assert_eq!(store.read_with(cx, |s, _| s.pill()), None);

        cx.executor().advance_clock(Duration::from_millis(1));
        cx.run_until_parked();
        let pill = store.read_with(cx, |s, _| s.pill());
        assert_eq!(
            pill,
            Some(Pill::Offline {
                known_at: Some(nine),
                start: Starting::Idle
            })
        );
        let words = crate::offline::words(pill.unwrap(), now(), &jiff::tz::TimeZone::UTC);
        assert_eq!(words.showing.as_deref(), Some("· showing 09:00"));
        assert_eq!(
            store.read_with(cx, |s, _| s.client().data().bridges.len()),
            5
        );
    }

    #[gpui::test]
    async fn a_subscribe_never_answered_leaves_it_offline_not_half_live(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let fake = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
        fake.silence("subscribe");
        let store = open(config(dir.path(), never()), cx);
        until(&store, cx, |s| s.client().live()).await;
        assert!(fake.wait_for("subscribe", 2));
        assert_eq!(store.read_with(cx, |s, _| s.pill()), None);

        cx.executor().advance_clock(client::ANSWER_PATIENCE);
        cx.run_until_parked();
        store.read_with(cx, |s, _| {
            assert!(!s.client().connected());
            assert_eq!(
                s.pill(),
                Some(Pill::Offline {
                    known_at: Some(now()),
                    start: Starting::Idle
                })
            );
        });
    }

    /// Calls `params` on a fake that never answers `method`, and gives back the store and the
    /// call's result, which is `None` until it comes.
    async fn unanswered<C: Call + 'static>(
        method: &str,
        params: C,
        cx: &mut TestAppContext,
    ) -> (
        Entity<Store>,
        Arc<Mutex<Option<Result<C::Result, CallError>>>>,
        tempfile::TempDir,
        FakeDaemon,
    )
    where
        C::Result: Send,
    {
        let dir = tempfile::tempdir().unwrap();
        let fake = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
        fake.silence(method);
        let store = open(config(dir.path(), never()), cx);
        until(&store, cx, live).await;
        let call = store.update(cx, |s, _| s.call(&params));
        let result = Arc::new(Mutex::new(None));
        let put = result.clone();
        cx.spawn(async move |_| *put.lock().unwrap() = Some(call.await))
            .detach();
        assert!(fake.wait_for(method, 1));
        cx.run_until_parked();
        (store, result, dir, fake)
    }

    #[gpui::test]
    async fn a_call_never_answered_fails_at_its_deadline_and_the_app_is_offline(
        cx: &mut TestAppContext,
    ) {
        use armageddon_proto::local_api::bridges::GetBridge;
        let get = GetBridge {
            id: "slack".parse().unwrap(),
        };
        let (store, result, _dir, _fake) = unanswered("bridges.get", get, cx).await;
        cx.executor()
            .advance_clock(client::ANSWER_PATIENCE - Duration::from_millis(1));
        cx.run_until_parked();
        assert!(result.lock().unwrap().is_none());
        assert!(store.read_with(cx, |s, _| s.client().live()));

        cx.executor().advance_clock(Duration::from_millis(1));
        cx.run_until_parked();
        assert_eq!(
            result.lock().unwrap().take().map(|r| r.map(|_| ())),
            Some(Err(CallError::Timeout))
        );
        assert!(matches!(
            store.read_with(cx, |s, _| s.pill()),
            Some(Pill::Offline { .. })
        ));
    }

    #[gpui::test]
    async fn a_keyring_call_waits_past_the_daemons_120_s(cx: &mut TestAppContext) {
        use armageddon_proto::local_api::bridges::RevealToken;
        let reveal = RevealToken {
            id: "splunk".parse().unwrap(),
        };
        let (store, result, _dir, _fake) = unanswered("bridges.token", reveal, cx).await;
        cx.executor().advance_clock(Duration::from_secs(120));
        cx.run_until_parked();
        assert!(result.lock().unwrap().is_none());
        assert!(store.read_with(cx, |s, _| s.client().live()));

        cx.executor()
            .advance_clock(client::KEYRING_PATIENCE - Duration::from_secs(120));
        cx.run_until_parked();
        assert_eq!(
            result.lock().unwrap().take().map(|r| r.map(|_| ())),
            Some(Err(CallError::Timeout))
        );
        assert!(!store.read_with(cx, |s, _| s.client().connected()));
    }

    #[gpui::test]
    async fn offline_the_sidebar_names_no_source_as_behind(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let fake = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
        let store = open(config(dir.path(), never()), cx);
        until(&store, cx, live).await;
        let line = |cx: &mut TestAppContext| {
            store.read_with(cx, |s, _| {
                s.snapshot(&model::Snapshot::default()).health_line()
            })
        };
        // GitLab and Splunk are behind in the API's examples.
        assert_eq!(line(cx).as_deref(), Some("2 sources are behind"));

        fake.hang_up();
        drop(fake);
        until(&store, cx, |s| s.client().offline()).await;
        assert_eq!(line(cx), None);
    }

    #[gpui::test]
    async fn the_daemon_goes_away_and_comes_back_with_no_restart(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let fake = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
        let store = open(config(dir.path(), never()), cx);
        until(&store, cx, live).await;
        assert_eq!(store.read_with(cx, |s, _| s.pill()), None);

        drop(fake);
        until(&store, cx, |s| s.client().offline()).await;
        assert_eq!(
            store.read_with(cx, |s, _| s.pill()),
            Some(Pill::Offline {
                known_at: Some(now()),
                start: Starting::Idle
            })
        );
        // Tried again while it's gone: still offline, what was known still shown.
        cx.executor().advance_clock(Duration::from_millis(250));
        cx.run_until_parked();
        assert!(store.read_with(cx, |s, _| s.client().offline()));
        assert_eq!(
            store.read_with(cx, |s, _| s.client().data().bridges.len()),
            5
        );

        let fake = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
        cx.executor().advance_clock(Duration::from_millis(500));
        until(&store, cx, live).await;
        assert_eq!(store.read_with(cx, |s, _| s.pill()), None);
        assert_eq!(fake.connections(), 1);
    }

    #[gpui::test]
    async fn going_offline_keeps_the_state_on_disk_and_the_next_start_shows_it(
        cx: &mut TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let fake = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
        let store = open(config(dir.path(), never()), cx);
        until(&store, cx, live).await;
        drop(fake);
        until(&store, cx, |s| s.client().offline()).await;
        cx.executor().advance_clock(CACHE_EVERY);
        cx.run_until_parked();
        let cached = cache::read(&dir.path().join("cache").join(cache::FILE)).unwrap();
        assert_eq!(cached.known_at, now());
        assert_eq!(cached.data.bridges.len(), 5);
        assert_eq!(
            cached.data.coverage.len(),
            8,
            "every scope's coverage, always watched"
        );

        // The next app, with no daemon: offline, showing what was known.
        let next = cx.update(|cx| cx.new(|cx| Store::live(config(dir.path(), never()), cx)));
        until(&next, cx, |s| s.client().offline()).await;
        next.read_with(cx, |s, _| {
            assert_eq!(s.client().data().bridges.len(), 5);
            assert!(s.knows_bridges());
            assert_eq!(
                s.pill(),
                Some(Pill::Offline {
                    known_at: Some(now()),
                    start: Starting::Idle
                })
            );
            // The main window shows nothing read: no time.
            assert_eq!(
                s.main_pill(),
                Some(Pill::Offline {
                    known_at: None,
                    start: Starting::Idle
                })
            );
        });
    }

    #[gpui::test]
    async fn start_runs_the_daemon_and_connects_without_waiting(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let started: Arc<Mutex<Option<FakeDaemon>>> = Arc::default();
        let socket = dir.path().join("api.sock");
        let starter: Starter = {
            let started = started.clone();
            Arc::new(move || {
                let fake = FakeDaemon::serve(&socket)?;
                *started.lock().unwrap() = Some(fake);
                Ok(1)
            })
        };
        let store = open(config(dir.path(), starter), cx);
        until(&store, cx, |s| s.client().offline()).await;
        // Its waits grown long: Start doesn't wait them out.
        cx.executor().advance_clock(Duration::from_millis(250));
        cx.run_until_parked();
        store.update(cx, |s, cx| s.start_daemon(cx));
        assert_eq!(
            store.read_with(cx, |s, _| s.pill()),
            Some(Pill::Offline {
                known_at: None,
                start: Starting::Starting
            })
        );
        until(&store, cx, live).await;
        assert_eq!(
            store.read_with(cx, |s, _| (s.pill(), s.start)),
            (None, Starting::Idle)
        );
        assert!(started.lock().unwrap().is_some());
    }

    #[gpui::test]
    async fn a_start_that_fails_or_doesnt_answer_says_it_couldnt(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let store = open(config(dir.path(), never()), cx);
        until(&store, cx, |s| s.client().offline()).await;
        store.update(cx, |s, cx| s.start_daemon(cx));
        assert_eq!(store.read_with(cx, |s, _| s.start), Starting::Failed);

        // Started, and nothing answers within its patience.
        let silent = tempfile::tempdir().unwrap();
        let store = open(config(silent.path(), Arc::new(|| Ok(1))), cx);
        until(&store, cx, |s| s.client().offline()).await;
        store.update(cx, |s, cx| s.start_daemon(cx));
        cx.run_until_parked();
        assert_eq!(store.read_with(cx, |s, _| s.start), Starting::Starting);
        cx.executor().advance_clock(START_PATIENCE);
        cx.run_until_parked();
        assert_eq!(store.read_with(cx, |s, _| s.start), Starting::Failed);
    }

    #[gpui::test]
    async fn every_acting_button_reads_the_one_switch(cx: &mut TestAppContext) {
        assert!(!ACTING.is_empty());
        let states = |cx: &mut TestAppContext| -> Vec<(Capability, ButtonState)> {
            cx.update(|cx| {
                ACTING
                    .iter()
                    .map(|(id, m)| (m.capability(), acting(id, cx)))
                    .collect()
            })
        };
        // No store at all: nothing acts.
        assert!(states(cx).iter().all(|(_, s)| *s == ButtonState::Disabled));

        let dir = tempfile::tempdir().unwrap();
        let store = open(config(dir.path(), never()), cx);
        until(&store, cx, |s| s.client().offline()).await;
        assert!(
            states(cx).iter().all(|(_, s)| *s == ButtonState::Disabled),
            "offline"
        );

        let fake = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
        cx.executor().advance_clock(Duration::from_millis(250));
        until(&store, cx, live).await;
        assert!(
            states(cx).iter().all(|(_, s)| *s == ButtonState::Ready),
            "live"
        );

        // The daemon refuses Decide: the app's binary changed under it.
        fake.set_hello(Response {
            id: 0,
            outcome: Ok(json!({
                "daemon_version": "0.1.0",
                "api_version": 1,
                "capabilities": ["read", "operate"],
                "decide_refused": "binary_changed",
            })),
        });
        fake.hang_up();
        until(&store, cx, |s| !s.client().live()).await;
        cx.executor().advance_clock(Duration::from_millis(250));
        until(&store, cx, |s| s.updated().is_some()).await;
        for (capability, state) in states(cx) {
            let expected = if capability == Capability::Decide {
                ButtonState::Disabled
            } else {
                ButtonState::Ready
            };
            assert_eq!(state, expected, "{capability:?}");
        }
        assert_eq!(
            cx.update(|cx| acting("add-bridge", cx)),
            ButtonState::Disabled
        );
        assert_eq!(
            store.read_with(cx, |s, _| s.pill()),
            Some(Pill::Updated { restart: false })
        );

        // Read alone: nothing acts, Operate's buttons included; what only reads still does.
        let kinds: std::collections::HashSet<_> =
            ACTING.iter().map(|(_, m)| m.capability()).collect();
        assert!(kinds.contains(&Capability::Operate) && kinds.contains(&Capability::Decide));
        fake.set_hello(Response {
            id: 0,
            outcome: Ok(json!({
                "daemon_version": "0.1.0",
                "api_version": 1,
                "capabilities": ["read"],
            })),
        });
        fake.hang_up();
        until(&store, cx, |s| !s.client().live()).await;
        cx.executor().advance_clock(Duration::from_millis(250));
        until(&store, cx, |s| s.client().live()).await;
        let read_only = |c: &Capability| {
            if *c == Capability::Read {
                ButtonState::Ready
            } else {
                ButtonState::Disabled
            }
        };
        assert!(
            states(cx).iter().all(|(c, s)| *s == read_only(c)),
            "read only: {:?}",
            states(cx)
        );
    }

    #[gpui::test]
    async fn restart_is_offered_once_a_new_binary_is_in_place(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("armageddon");
        std::fs::write(&exe, b"the app as it started").unwrap();
        let fake = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
        fake.set_hello(Response {
            id: 0,
            outcome: Ok(json!({
                "daemon_version": "0.1.0",
                "api_version": 1,
                "capabilities": ["read", "operate"],
                "decide_refused": "binary_changed",
            })),
        });
        let config = Config {
            binary: Binary::of(exe.clone()),
            ..config(dir.path(), never())
        };
        let store = open(config, cx);
        until(&store, cx, |s| s.updated().is_some()).await;
        // The same file: a restart would come back to the same answer.
        assert_eq!(
            store.read_with(cx, |s, _| s.pill()),
            Some(Pill::Updated { restart: false })
        );
        cx.executor().advance_clock(restart::LOOK_EVERY);
        cx.run_until_parked();
        assert_eq!(
            store.read_with(cx, |s, _| s.pill()),
            Some(Pill::Updated { restart: false })
        );

        // An install puts a new file at the path.
        std::fs::write(dir.path().join("new"), b"the app as installed").unwrap();
        std::fs::rename(dir.path().join("new"), &exe).unwrap();
        cx.executor().advance_clock(restart::LOOK_EVERY);
        cx.run_until_parked();
        assert_eq!(
            store.read_with(cx, |s, _| s.pill()),
            Some(Pill::Updated { restart: true })
        );
    }

    /// A failed read records the Inbox refusal without exposing the daemon's diagnostic. The next
    /// snapshot after backoff fills the list.
    #[gpui::test]
    async fn a_refused_inbox_shows_its_words_then_the_list_once_it_answers(
        cx: &mut TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let fake = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
        let refused = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let once = refused.clone();
        fake.handle("subscribe", move |request| {
            (request.params["topic"] == "inbox"
                && !once.swap(true, std::sync::atomic::Ordering::SeqCst))
            .then(|| {
                let words = ApiError::new(ApiErrorCode::Internal, "private diagnostic");
                (Response::error(request.id, words), Vec::new())
            })
        });
        let store = open(config(dir.path(), never()), cx);
        until(&store, cx, |s| s.inbox_refused().is_some()).await;
        store.read_with(cx, |s, _| {
            assert_eq!(s.inbox_refused().unwrap().code, ApiErrorCode::Internal);
            assert!(s.inbox().is_none());
        });
        cx.executor().advance_clock(Duration::from_millis(250));
        until(&store, cx, |s| s.inbox().is_some()).await;
        store.read_with(cx, |s, _| {
            assert_eq!(s.inbox().unwrap().rows.len(), 8);
            assert!(s.inbox_refused().is_none());
        });
    }

    /// A cold start with no daemon: the Inbox isn't known (I3), however warm the cache of bridges.
    #[gpui::test]
    async fn no_daemon_and_no_inbox_says_the_inbox_shows_once_running(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        cached(dir.path(), now());
        let store = open(config(dir.path(), never()), cx);
        until(&store, cx, |s| s.client().offline()).await;
        store.read_with(cx, |s, _| {
            assert_eq!(s.client().data().bridges.len(), 5, "the cache shows");
            assert!(s.inbox().is_none());
            assert!(s.client().offline());
        });
    }

    /// The sidebar's amber count is the summary's, rows left out included, not the rows'.
    #[gpui::test]
    fn the_needs_you_count_is_the_summarys(cx: &mut TestAppContext) {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/app");
        let mut f = crate::fixture::load(&dir.join("cards.json")).unwrap();
        if let Some(inbox) = &mut f.api.inbox {
            inbox.summary.needs_you = 41;
        }
        let store = cx.new(|_| Store::fixture(f.api, f.now));
        let shown = store.read_with(cx, |s, _| s.snapshot(&f.snapshot));
        assert_eq!(shown.inbox.needs_you, 41);
        assert_eq!(store.read_with(cx, |s, _| s.inbox().unwrap().rows.len()), 8);
    }

    #[gpui::test]
    fn a_fixture_draws_with_everything_ready_and_no_pill(cx: &mut TestAppContext) {
        let store = cx.update(|cx| {
            let store = cx.new(|_| {
                Store::fixture(Default::default(), "2026-12-15T11:24:00Z".parse().unwrap())
            });
            cx.set_global(StoreHandle(store.clone()));
            store
        });
        assert_eq!(store.read_with(cx, |s, _| s.pill()), None);
        cx.update(|cx| {
            for (id, _) in ACTING {
                assert_eq!(acting(id, cx), ButtonState::Ready, "{id}");
            }
        });
    }
}

#[cfg(test)]
mod service_tests {
    use super::super::{
        fake::FakeDaemon,
        start::{Operation, Outcome},
    };
    use super::tests::{config, never, until};
    use super::*;
    use gpui::TestAppContext;
    use std::path::Path;

    fn open(dir: &Path, service: start::Service, cx: &mut TestAppContext) -> Entity<Store> {
        cx.executor().allow_parking();
        cx.update(|cx| cx.new(|cx| Store::with_service(config(dir, never()), Some(service), cx)))
    }

    #[gpui::test]
    async fn service_attempts_start_once_and_install_only_on_fresh_consent(
        cx: &mut TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let (tx, rx) = flume::unbounded();
        let service = Arc::new(move |op, _| {
            tx.send(op).unwrap();
            if op == Operation::Start {
                Outcome::Setup
            } else {
                Outcome::Failed
            }
        });
        let store = open(dir.path(), service, cx);
        until(&store, cx, |s| s.setup_offer().is_some()).await;
        for _ in 0..5 {
            cx.executor().advance_clock(Duration::from_secs(1));
            cx.run_until_parked();
        }
        assert_eq!(rx.drain().collect::<Vec<_>>(), [Operation::Start]);
        let first = store.read_with(cx, |s, _| s.setup_offer().unwrap());
        store.update(cx, |s, cx| {
            s.install_service(first, cx);
            s.install_service(first, cx);
            s.start_daemon(cx);
        });
        until(&store, cx, |s| s.start == Starting::Failed).await;
        assert_eq!(rx.drain().collect::<Vec<_>>(), [Operation::Install]);
        store.update(cx, |s, cx| s.start_daemon(cx));
        until(&store, cx, |s| s.setup_offer().is_some()).await;
        assert_eq!(rx.try_recv(), Ok(Operation::Start));
        store.update(cx, |s, cx| {
            s.install_service(first, cx);
            assert!(s.worker.is_none(), "an old dialog still authorized setup");
            assert_ne!(s.setup_offer(), Some(first));
        });
    }

    #[gpui::test]
    async fn service_one_deadline_includes_manager_and_hello(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let (release, gate) = flume::bounded(1);
        let service = Arc::new(move |_, _| {
            gate.recv_timeout(Duration::from_secs(5)).unwrap();
            Outcome::Waiting
        });
        let store = open(dir.path(), service, cx);
        until(&store, cx, |s| s.worker.is_some()).await;
        cx.executor().advance_clock(Duration::from_secs(7));
        release.send(()).unwrap();
        until(&store, cx, |s| s.worker.is_none()).await;
        assert_eq!(store.read_with(cx, |s, _| s.start), Starting::Starting);
        cx.executor().advance_clock(Duration::from_secs(3));
        cx.run_until_parked();
        assert_eq!(store.read_with(cx, |s, _| s.start), Starting::Failed);
    }

    #[gpui::test]
    async fn service_late_result_cannot_undo_a_manual_connection_or_restart_it(
        cx: &mut TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let (tx, rx) = flume::unbounded();
        let (release, gate) = flume::bounded(1);
        let service = Arc::new(move |op, cancel: flume::Receiver<()>| {
            tx.send((op, cancel)).unwrap();
            gate.recv_timeout(Duration::from_secs(5)).unwrap();
            Outcome::Setup
        });
        let store = open(dir.path(), service, cx);
        let (op, cancel) = rx.recv_async().await.unwrap();
        assert_eq!(op, Operation::Start);
        let daemon = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
        cx.executor().advance_clock(Duration::from_secs(1));
        until(&store, cx, |s| s.client.live()).await;
        assert!(cancel.is_disconnected());
        assert_eq!(store.read_with(cx, |s, _| s.start), Starting::Idle);
        drop(daemon);
        until(&store, cx, |s| s.client.offline()).await;
        // A live batch must not be what clears a stale setup offer.
        release.send(()).unwrap();
        until(&store, cx, |s| s.worker.is_none()).await;
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        assert_eq!(store.read_with(cx, |s, _| s.start), Starting::Idle);
        assert!(rx.is_empty());
    }

    #[gpui::test]
    async fn service_never_starts_after_an_initial_connection_even_without_hello(
        cx: &mut TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let listener = std::os::unix::net::UnixListener::bind(dir.path().join("api.sock")).unwrap();
        let (tx, rx) = flume::unbounded();
        let store = open(
            dir.path(),
            Arc::new(move |op, _| {
                tx.send(op).unwrap();
                Outcome::Failed
            }),
            cx,
        );
        cx.run_until_parked();
        assert!(store.read_with(cx, |s, _| s.client.connected()));
        drop(listener);
        until(&store, cx, |s| s.client.offline()).await;
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        assert!(store.read_with(cx, |s, _| s.worker.is_none() && s.start == Starting::Idle));
        assert!(rx.is_empty());
    }
}
