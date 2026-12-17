//! `armageddond`, the daemon (plan §3). It runs until SIGTERM or SIGINT, then stops its bridges
//! and closes its store.
//!
//! The data folder and the port come from a flag, else `config.toml` (see `config`), else the
//! default. Under systemd (`Type=notify`) it says `READY=1` once its API serves.
//!
//! Exit codes, for the service to tell "don't restart" from "try again":
//!
//! | Code | Meaning |
//! | --- | --- |
//! | 0 | stopped by SIGTERM or SIGINT |
//! | 64 | the flags are wrong |
//! | 78 | a configuration it can't use: config.toml can't be read or names a key or value it can't use, no folder for its data or its socket, a folder open to other accounts, a port that isn't loopback |
//! | 69 | another daemon runs on this data folder or socket, or the port is taken |
//! | 70 | anything else |
//!
//! Run by launchd as Armageddon's agent, it exits 0 after a 78 or a 69, having written why
//! (see `service_exit`): `KeepAlive` would otherwise start it again every 30 s for ever.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use armageddon_proto::local_api::paths::Os;
use armageddond::config;
use armageddond::daemon::{Config, DEFAULT_DAEMON_PORT, Daemon, Tuning, default_data_dir};
use armageddond::keyring::{DEFAULT_SERVICE, KeyringSecrets};
use armageddond::notify::Notifier;
use armageddond::service_exit::{self, ExitNote, Manager};
use armageddond::timer::SystemTimer;
use clap::Parser;
use tokio::signal::unix::{SignalKind, signal};

const EXIT_CODES: &str = "\
Exit codes:
  0   stopped by SIGTERM or SIGINT
  64  the flags are wrong
  78  a configuration it can't use: config.toml can't be read or names a
      key or value it can't use, no folder for its data or its socket,
      a folder open to other accounts, a port that isn't loopback
  69  another daemon runs on this data folder or socket, or the port is taken
  70  anything else";

const EX_USAGE: u8 = 64;
const EX_SOFTWARE: u8 = 70;
const EX_CONFIG: u8 = 78;

/// The Armageddon daemon.
#[derive(Parser)]
#[command(name = "armageddond", version, after_help = EXIT_CODES)]
struct Flags {
    /// The config file [default: $XDG_CONFIG_HOME/armageddon/config.toml,
    /// ~/.config/armageddon/config.toml, or ~/Library/Application
    /// Support/Armageddon/config.toml on macOS]
    #[arg(long, value_name = "FILE")]
    config: Option<PathBuf>,
    /// The data folder, over config.toml's data_dir [default: $XDG_DATA_HOME/armageddon,
    /// ~/.local/share/armageddon, or ~/Library/Application Support/Armageddon on macOS]
    #[arg(long, value_name = "FOLDER")]
    data_dir: Option<PathBuf>,
    /// The local API's socket [default: $XDG_RUNTIME_DIR/armageddon/api.sock, or
    /// ~/Library/Application Support/Armageddon/api.sock on macOS]
    #[arg(long, value_name = "PATH")]
    socket: Option<PathBuf>,
    /// The loopback port bridges push to, over config.toml's port; 0 takes a free one
    /// [default: 47821]
    #[arg(long)]
    port: Option<u16>,
    /// The keyring service the bridges' tokens are kept under. A custom service disables agents.
    #[arg(long, default_value = DEFAULT_SERVICE, value_name = "NAME")]
    keyring_service: String,
    /// Serves `dev.propose`, the injector that stands in for an agent: for development only
    #[arg(long)]
    dev: bool,
    /// Disable agent discovery, intake and runs (also disabled by --dev).
    #[arg(long)]
    no_agents: bool,
    /// error, warn, info, debug or trace
    #[arg(long, default_value = "info", value_name = "LEVEL")]
    log_level: tracing::Level,
}

impl Flags {
    fn agents(&self, dev_socket: bool) -> bool {
        !self.dev && !self.no_agents && !dev_socket && self.keyring_service == DEFAULT_SERVICE
    }
}

#[test]
fn only_normal_launches_enable_agents() {
    let flags = |args: &[&str]| {
        Flags::parse_from(std::iter::once("armageddond").chain(args.iter().copied()))
    };
    assert!(flags(&[]).agents(false));
    assert!(!flags(&[]).agents(true));
    for args in [
        &["--no-agents"][..],
        &["--dev"],
        &["--keyring-service", "test"],
    ] {
        assert!(!flags(args).agents(false));
    }
}

fn main() -> ExitCode {
    let flags = match Flags::try_parse() {
        Ok(flags) => flags,
        Err(e) => {
            let _ = e.print();
            return if e.use_stderr() {
                ExitCode::from(EX_USAGE)
            } else {
                ExitCode::SUCCESS
            };
        }
    };
    let var = |name: &str| std::env::var_os(name);
    let agents = flags
        .agents(var("ARMAGEDDON_DEV_SOCKET").is_some())
        .then_some(armageddond::agents::Config::Production);
    let agent_log: Vec<PathBuf> = default_data_dir(var)
        .map(|data| data.join(armageddond::log::AGENT_LOG))
        .into_iter()
        .collect();
    let stderr = armageddond::log::Stderr::new(&agent_log);
    if let Err(e) = armageddond::log::init(flags.log_level, stderr) {
        eprintln!("armageddond: couldn't start its log: {e}");
        return ExitCode::from(EX_SOFTWARE);
    }
    let failing = Failing::new(&var);
    let home = var("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute());
    let file = match flags
        .config
        .clone()
        .or_else(|| config::default_file(Os::HOST, var))
    {
        Some(file) => match config::read(&file, flags.config.is_some(), home.as_deref()) {
            Ok(file) => file,
            Err(e) => {
                // The file's own name: --config may name another.
                let name = file.file_name().map_or_else(
                    || file.display().to_string(),
                    |n| n.to_string_lossy().into_owned(),
                );
                tracing::error!(error = %e, "{name} can't be used");
                return failing.exit(EX_CONFIG, &e.to_string());
            }
        },
        None => config::FileConfig::default(),
    };
    let Some(data_dir) = config::choose(flags.data_dir, file.data_dir, || default_data_dir(var))
    else {
        let why = "no data folder: HOME isn't set; give --data-dir";
        tracing::error!("{why}");
        return failing.exit(EX_CONFIG, why);
    };
    let port = config::choose(flags.port, file.port, || None).unwrap_or(DEFAULT_DAEMON_PORT);
    let socket = match flags.socket {
        Some(socket) => socket,
        None => match armageddon_proto::local_api::paths::host_socket() {
            Ok(socket) => socket,
            Err(e) => {
                tracing::error!(error = %e, "no socket path; give --socket");
                return failing.exit(EX_CONFIG, &format!("no socket path: {e}"));
            }
        },
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            tracing::error!(error = %e, "couldn't start the runtime");
            return ExitCode::from(EX_SOFTWARE);
        }
    };
    let config = Config {
        data_dir,
        socket,
        listen: SocketAddr::from(([127, 0, 0, 1], port)),
        secrets: Arc::new(KeyringSecrets::new(flags.keyring_service)),
        timer: Arc::new(SystemTimer),
        app_path: None,
        tuning: Tuning {
            dev: flags.dev,
            agents,
            ..Tuning::default()
        },
    };
    let notifier = Notifier::from_env(var);
    armageddond::daemon::run_on(
        runtime,
        run(config, notifier, failing),
        armageddond::daemon::RUNTIME_END,
    )
}

async fn run(config: Config, notifier: Notifier, failing: Failing) -> ExitCode {
    let (mut term, mut int) = match (
        signal(SignalKind::terminate()),
        signal(SignalKind::interrupt()),
    ) {
        (Ok(term), Ok(int)) => (term, int),
        (Err(e), _) | (_, Err(e)) => {
            tracing::error!(error = %e, "couldn't listen for signals");
            return ExitCode::from(EX_SOFTWARE);
        }
    };
    let running = match Daemon::start(config).await {
        Ok(running) => running,
        Err(e) => {
            tracing::error!(error = %e, "the daemon didn't start");
            return failing.exit(e.exit_code(), &e.to_string());
        }
    };
    // Its API serves: a `systemctl start` waiting on it may return.
    notifier.ready();
    tokio::select! {
        _ = term.recv() => tracing::info!("SIGTERM: stopping"),
        _ = int.recv() => tracing::info!("SIGINT: stopping"),
    }
    notifier.stopping();
    running.stop().await;
    ExitCode::SUCCESS
}

/// How a start that fails ends: run as Armageddon's service, a 78 or a 69 leaves why in the exit
/// file for `armctl service status`, and under launchd ends 0 so it isn't started again.
struct Failing {
    manager: Option<Manager>,
    file: Option<PathBuf>,
}

impl Failing {
    /// Removes an earlier start's note: a stop from here on never shows its reason.
    fn new(var: &impl Fn(&str) -> Option<std::ffi::OsString>) -> Self {
        let manager =
            service_exit::manager(var, || std::fs::read_to_string("/proc/self/cgroup").ok());
        let file = manager
            .and_then(|_| default_data_dir(var))
            .map(|data| service_exit::file_in(&data));
        if let Some(file) = &file {
            service_exit::remove(file);
        }
        Self { manager, file }
    }

    fn exit(&self, code: u8, why: &str) -> ExitCode {
        let Some(file) = self.file.as_ref().filter(|_| matches!(code, 69 | 78)) else {
            return ExitCode::from(code);
        };
        let note = ExitNote {
            exit: code,
            why: armageddon_core::token::mask_all(why).into_owned(),
            at: jiff::Timestamp::now().to_string(),
        };
        if let Err(e) = service_exit::write(file, &note) {
            tracing::warn!(error = %e, file = %file.display(), "couldn't write why it stopped");
            return ExitCode::from(code);
        }
        if self.manager == Some(Manager::Launchd) {
            tracing::info!(
                "exited 0 so launchd doesn't start it again; `armctl service status` says why"
            );
            return ExitCode::SUCCESS;
        }
        ExitCode::from(code)
    }
}
