//! The bridge SDK: a bridge's author describes the bridge and writes its hooks; the SDK makes
//! it a conforming bridge (SPEC §20.1). It
//! - serves SPEC §9 on `127.0.0.1`, checking the token on every call in constant time;
//! - says hello at start, even unconfigured, and after every change (§7.4, §7.5);
//! - keeps the settings and their secrets (§9.2, §9.3, §14);
//! - pushes through a durable outbox, at least once and in order (§17.1);
//! - performs actions at most once per key, across restarts too, never after their deadline,
//!   and `test.echo` itself (§9.4, §9.5, §12);
//! - answers requests, up to `max_in_flight` at once, and `scan` and `test.ping` itself, and
//!   stops one that is cancelled (§9.6, §9.8, §13);
//! - scans each scope on its interval, picking the windows and resuming where the last
//!   complete one ended (§11, §21.6), and past windows beside that, for an import (§11.5).
//!
//! ```no_run
//! use armageddon_bridge::sdk::{self, Bridge, Configured, Ctx, Describe, Settings};
//!
//! struct Echoes;
//!
//! impl Bridge for Echoes {
//!     fn describe(&self) -> Describe {
//!         Describe::new("Echoes", "0.1.0", "echo").event_kinds(["message.channel"])
//!     }
//!
//!     async fn configure(&self, _settings: &Settings, _ctx: &Ctx) -> Configured {
//!         Configured::needs_settings("Set a room")
//!     }
//! }
//!
//! #[tokio::main]
//! async fn main() -> std::process::ExitCode {
//!     sdk::run(Echoes).await
//! }
//! ```
//!
//! `examples/echoes.rs` is a whole bridge.
//!
//! # Its own state
//!
//! In `ARMAGEDDON_STATE_DIR`: `settings.json`, `secrets.json`, `outbox/`, `actions/`,
//! `requests/` and `scans.json`, all owner-only. The folder is one copy's alone (SPEC §7.2):
//! the SDK holds `lock` there for the bridge's life, taken before anything else in the folder
//! is opened, and a copy that finds it held exits `75` having touched nothing.
//!
//! # Its log
//!
//! Each line on stderr is `<level> <text>` ([`Log`]). It says what the SDK did and why, and
//! never holds a token or a secret.

mod actions;
mod auth;
mod bridge;
mod clock;
mod daemon;
mod env;
mod faults;
mod fsutil;
mod guard;
mod hello;
mod history;
mod journal;
mod keys;
mod lock;
mod log;
mod outbox;
mod points;
mod push;
mod remote_text;
mod requests;
mod scans;
mod server;
mod settings;
mod shared;

use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use armageddon_proto::LoopbackUrl;
use armageddon_proto::error::Problem;
use tokio::task::JoinHandle;

pub use actions::Acted;
pub use bridge::{Bridge, CheckOutcome, Configured, Ctx, Describe, Options};
pub use clock::{Clock, SystemClock};
pub use env::{
    EX_CONFIG, EX_TEMPFAIL, Env, EnvError, Token, VAR_BRIDGE_ID, VAR_PROTOCOL, VAR_STATE_DIR,
    VAR_TOKEN, VAR_URL,
};
#[cfg(feature = "faults")]
pub use faults::Faults;
pub use keys::SettleError;
pub use log::{Level, Log};
pub use outbox::{DEFAULT_CAP, MAX_ITEM_BYTES, PushError};
pub use points::{CrashPoint, PAUSE_VAR};
pub use requests::Answered;
pub use scans::{Past, Scanned};
pub use settings::{FileSecrets, SecretStore, Settings};

use auth::TokenCheck;
use clock::SharedClock;
use daemon::Daemon;
use keys::KeyStore;
use outbox::Outbox;
use points::Points;
use requests::RequestStore;
use scans::Scans;
use settings::SettingsStore;
use shared::Shared;

/// How long a stopping bridge keeps pushing, inside the daemon's 10 s before `SIGKILL` (SPEC
/// §7.2). What is left stays in the outbox for the next start.
pub const SHUTDOWN_DRAIN: Duration = Duration::from_secs(8);

/// Why a bridge couldn't start. Each is one log line, and an exit code.
#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error("{0}")]
    Env(#[from] EnvError),
    #[error("the bridge describes itself wrongly: {}", problems(.0))]
    Describe(Vec<Problem>),
    #[error("the state folder can't be used: {0}")]
    StateDir(std::io::Error),
    /// Another copy of the bridge holds its state folder.
    #[error("another copy holds the state folder {}{}", .dir.display(), match .holder {
        Some(pid) => format!(" (pid {pid})"),
        None => " (its pid isn't known)".to_owned(),
    })]
    StateHeld {
        dir: std::path::PathBuf,
        holder: Option<u32>,
    },
    #[error("the settings can't be read: {0}")]
    Settings(std::io::Error),
    /// The bridge's starting settings don't pass its own checks.
    #[error("the starting settings are refused: {}", problems(.0))]
    Starting(Vec<Problem>),
    #[error("the outbox can't be opened: {0}")]
    Outbox(std::io::Error),
    #[error("the actions' journal can't be opened: {0}")]
    Actions(std::io::Error),
    #[error("the requests' journal can't be opened: {0}")]
    Requests(std::io::Error),
    #[error("the daemon's client can't be made: {0}")]
    Client(String),
    #[error("can't serve on 127.0.0.1:{port}: {error}")]
    Bind { port: u16, error: std::io::Error },
}

fn problems(problems: &[Problem]) -> String {
    problems
        .iter()
        .map(|p| format!("{}: {}", p.path, p.message))
        .collect::<Vec<_>>()
        .join("; ")
}

impl StartError {
    /// `78` for what this environment or this bridge's own description makes impossible, which
    /// a restart can't mend (SPEC §7.2); `75` for a state folder another copy holds; `1`
    /// otherwise.
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::StateHeld { .. } => EX_TEMPFAIL,
            Self::Env(_)
            | Self::Describe(_)
            | Self::StateDir(_)
            | Self::Settings(_)
            | Self::Starting(_) => EX_CONFIG,
            Self::Outbox(_)
            | Self::Actions(_)
            | Self::Requests(_)
            | Self::Client(_)
            | Self::Bind { .. } => 1,
        }
    }
}

/// Runs a command-mode bridge (SPEC §7.2): reads the environment, serves, says hello, pushes,
/// and stops on `SIGTERM` or `SIGINT`. Missing or wrong variables exit `78`.
pub async fn run<B: Bridge>(bridge: B) -> ExitCode {
    match Env::from_process() {
        Ok(env) => run_with(bridge, env).await,
        Err(e) => {
            Log::stderr().error(e.to_string());
            ExitCode::from(EX_CONFIG)
        }
    }
}

/// Runs a bridge with `env` given: how a URL-mode bridge starts (SPEC §7.3).
pub async fn run_with<B: Bridge>(bridge: B, env: Env) -> ExitCode {
    Sdk::new(bridge, env).run().await
}

async fn stop_signal() -> std::io::Result<()> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    tokio::select! {
        _ = terminate.recv() => {}
        _ = interrupt.recv() => {}
    }
    Ok(())
}

/// A bridge about to start, with the clock and log it runs on.
pub struct Sdk<B> {
    secrets: Option<Box<dyn SecretStore>>,
    bridge: B,
    env: Env,
    clock: SharedClock,
    log: Log,
    points: Points,
    faults: faults::Faults,
}

impl<B: Bridge> Sdk<B> {
    /// Override the default file store when embedding a provider in a desktop host.
    pub fn secret_store(mut self, store: impl SecretStore) -> Self {
        self.secrets = Some(Box::new(store));
        self
    }

    pub fn new(bridge: B, env: Env) -> Self {
        Self {
            secrets: None,
            bridge,
            env,
            clock: SharedClock::new(SystemClock::new()),
            log: Log::stderr(),
            points: Points::from_env(),
            faults: faults::Faults::default(),
        }
    }

    /// The rules this bridge is to break, for checking the checker (plan M1).
    #[cfg(feature = "faults")]
    pub fn faults(mut self, faults: Faults) -> Self {
        self.faults = faults;
        self
    }

    /// Runs `hook` at each [`CrashPoint`] the bridge passes, in the SDK's own thread: a test
    /// moves its clock there, say.
    #[cfg(feature = "crash-points")]
    pub fn at_points(mut self, hook: impl Fn(CrashPoint) + Send + Sync + 'static) -> Self {
        self.points = self.points.with_hook(Arc::new(hook));
        self
    }

    /// The clock every wait and every time runs on: tests pass a virtual one.
    pub fn clock(mut self, clock: impl Clock) -> Self {
        self.clock = SharedClock::new(clock);
        self
    }

    pub fn log(mut self, log: Log) -> Self {
        self.log = log;
        self
    }

    /// Starts, and runs until `SIGTERM` or `SIGINT`, as [`run_with`] does, on this clock and
    /// log: a bridge that plays its own time, as the mock with `--now`.
    pub async fn run(self) -> ExitCode {
        let log = self.log.clone();
        let running = match self.start().await {
            Ok(running) => running,
            Err(e) => {
                log.error(e.to_string());
                return ExitCode::from(e.exit_code());
            }
        };
        if let Err(e) = stop_signal().await {
            log.error(format!("the stop signals can't be watched: {e}"));
            running.stop(Duration::ZERO).await;
            return ExitCode::FAILURE;
        }
        log.info("stopping");
        running.stop(SHUTDOWN_DRAIN).await;
        ExitCode::SUCCESS
    }

    /// Opens the state, starts serving on `127.0.0.1`, configures the bridge and says hello.
    pub async fn start(self) -> Result<Running, StartError> {
        let Self {
            secrets,
            bridge,
            env,
            clock,
            log,
            points,
            faults,
        } = self;
        let options = bridge.options();
        let mut described = bridge
            .describe()
            .check(&options)
            .map_err(StartError::Describe)?;
        described.faults = faults;
        fsutil::ensure_dir(&env.state_dir).map_err(StartError::StateDir)?;
        // Before anything else in the folder is opened: a copy that finds it held touches
        // nothing.
        let state_lock = lock::StateLock::take(&env.state_dir).map_err(|e| match e {
            lock::LockError::Held { holder } => StartError::StateHeld {
                dir: env.state_dir.clone(),
                holder,
            },
            lock::LockError::Io(e) => StartError::StateDir(e),
        })?;
        let secrets = secrets
            .or_else(|| bridge.secrets())
            .unwrap_or_else(|| Box::new(FileSecrets::new(&env.state_dir)));
        let settings =
            SettingsStore::open(&env.state_dir, described.settings_schema.as_ref(), secrets)
                .map_err(StartError::Settings)?;
        if let Some(starting) = &described.starting {
            settings
                .start_with(starting, |s| bridge.validate(s))
                .map_err(|e| match e {
                    settings::PutError::Invalid(problems) => StartError::Starting(problems),
                    settings::PutError::Io(e) => StartError::Settings(e),
                    settings::PutError::Conflict { current } => {
                        StartError::Settings(std::io::Error::other(format!("already at {current}")))
                    }
                })?;
        }
        let state_dir = env.state_dir.clone();
        let outbox = tokio::task::spawn_blocking({
            let dir = state_dir.join("outbox");
            let log = log.clone();
            move || Outbox::open(&dir, options.outbox_cap, log)
        })
        .await
        .map_err(|e| StartError::Outbox(std::io::Error::other(e)))?
        .map_err(StartError::Outbox)?;
        let outbox = Arc::new(outbox);
        let (queue, queued) = tokio::sync::mpsc::unbounded_channel();
        let keys = tokio::task::spawn_blocking({
            let dir = state_dir.join("actions");
            let log = log.clone();
            let outbox = outbox.clone();
            let points = points.clone();
            let now = clock.now();
            move || KeyStore::open(&dir, log, outbox, points, queue, now)
        })
        .await
        .map_err(|e| StartError::Actions(std::io::Error::other(e)))?
        .map_err(StartError::Actions)?;
        let (asked, asks) = tokio::sync::mpsc::unbounded_channel();
        let (requests, scans) = tokio::task::spawn_blocking({
            let dir = state_dir.clone();
            let log = log.clone();
            let outbox = outbox.clone();
            let now = clock.now();
            let max_concurrent_scans = options.max_concurrent_scans;
            move || {
                let scans = Scans::open(&dir, &log, max_concurrent_scans);
                RequestStore::open(&dir.join("requests"), log, outbox, asked, now)
                    .map(|requests| (requests, scans))
            }
        })
        .await
        .map_err(|e| StartError::Requests(std::io::Error::other(e)))?
        .map_err(StartError::Requests)?;
        let daemon = Daemon::new(env.daemon.clone(), &env.token).map_err(StartError::Client)?;

        let listener = tokio::net::TcpListener::bind(("127.0.0.1", env.port))
            .await
            .map_err(|error| StartError::Bind {
                port: env.port,
                error,
            })?;
        let port = listener
            .local_addr()
            .map_err(|error| StartError::Bind {
                port: env.port,
                error,
            })?
            .port();
        let base_url = LoopbackUrl::try_from(format!("http://127.0.0.1:{port}"))
            .map_err(|e| StartError::Client(e.to_string()))?;

        let shared = Arc::new(Shared::new(
            clock,
            log.clone(),
            state_dir,
            outbox,
            daemon,
            settings,
            Arc::new(keys),
            Arc::new(requests),
            scans,
            points,
            described,
            base_url.clone(),
        ));
        // The hello the bridge will send must be one the daemon can take.
        shared.hello().map_err(StartError::Describe)?;

        let bridge = Arc::new(bridge);
        let router = server::router(shared.clone(), bridge.clone(), TokenCheck::new(&env.token));
        let (stop_serving, stopped) = tokio::sync::oneshot::channel::<()>();
        let server = tokio::spawn({
            let log = log.clone();
            async move {
                let serving = axum::serve(listener, router).with_graceful_shutdown(async {
                    let _ = stopped.await;
                });
                if let Err(e) = serving.await {
                    log.error(format!("serving stopped: {e}"));
                }
            }
        });
        log.info(format!("listening on {base_url}"));

        shared.request_configure();
        // Each of these finishes its running work within the drain when the bridge stops.
        let draining = vec![
            tokio::spawn(actions::executor(shared.clone(), bridge.clone(), queued)),
            tokio::spawn(requests::runner(shared.clone(), bridge.clone(), asks)),
            tokio::spawn(scans::scheduler(shared.clone(), bridge.clone())),
        ];
        let tasks = vec![
            tokio::spawn(hello::announcer(shared.clone(), bridge)),
            tokio::spawn(push::pusher(shared.clone())),
            tokio::spawn(push::status_pusher(shared.clone())),
        ];
        Ok(Running {
            base_url,
            ctx: Ctx::new(shared),
            server: Some(server),
            stop_serving: Some(stop_serving),
            draining,
            tasks,
            _state_lock: state_lock,
        })
    }
}

/// A started bridge.
pub struct Running {
    base_url: LoopbackUrl,
    ctx: Ctx,
    server: Option<JoinHandle<()>>,
    stop_serving: Option<tokio::sync::oneshot::Sender<()>>,
    /// The actions' executor, the requests' runner and the scan scheduler.
    draining: Vec<JoinHandle<()>>,
    tasks: Vec<JoinHandle<()>>,
    /// The state folder, held until the bridge has stopped: dropped last, with `self`.
    _state_lock: lock::StateLock,
}

impl std::fmt::Debug for Running {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Running")
            .field("base_url", &self.base_url)
            .finish_non_exhaustive()
    }
}

impl Running {
    /// Where it serves: `http://127.0.0.1:<port>`, as hello announces it.
    pub fn base_url(&self) -> &LoopbackUrl {
        &self.base_url
    }

    pub fn ctx(&self) -> &Ctx {
        &self.ctx
    }

    /// Stops serving, and begins no new action, request or scan. Within `drain`, those running
    /// finish and what waits in the outbox is pushed; then it stops. What still runs then is
    /// cut off: an action is `unknown` at the next start, a request runs again, a scan's
    /// window comes again. A `history` request isn't waited for: it runs again. Actions and requests not begun, and what the outbox still holds,
    /// wait for the next start.
    pub async fn stop(mut self, drain: Duration) {
        if let Some(stop) = self.stop_serving.take() {
            let _ = stop.send(());
        }
        let shared = &self.ctx.shared;
        let deadline = tokio::time::Instant::now() + drain;
        shared.stopping.send_replace(true);
        for worker in &mut self.draining {
            let _ = tokio::time::timeout_at(deadline, worker).await;
        }
        // Waits for pushes on their way, never for a daemon that isn't taking them: what
        // stays in the outbox goes at the next start.
        while !shared.outbox.is_empty() && tokio::time::Instant::now() < deadline {
            if !*shared.gate.borrow() || shared.push_stalled.load(Ordering::SeqCst) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        // Work still running is cut off when `self` drops, below.
        for task in &self.tasks {
            task.abort();
        }
        if let Some(server) = self.server.take() {
            let _ = tokio::time::timeout(Duration::from_secs(1), server).await;
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        for task in self.draining.iter().chain(&self.tasks) {
            task.abort();
        }
        if let Some(server) = &self.server {
            server.abort();
        }
    }
}
