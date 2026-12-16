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

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use armageddon_proto::local_api::paths::Os;
use armageddond::config;
use armageddond::daemon::{Config, DEFAULT_DAEMON_PORT, Daemon, Tuning, default_data_dir};
use armageddond::keyring::{DEFAULT_SERVICE, KeyringSecrets};
use armageddond::notify::Notifier;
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
    /// The keyring service the bridges' tokens are kept under
    #[arg(long, default_value = DEFAULT_SERVICE, value_name = "NAME")]
    keyring_service: String,
    /// error, warn, info, debug or trace
    #[arg(long, default_value = "info", value_name = "LEVEL")]
    log_level: tracing::Level,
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
    let agent_log: Vec<PathBuf> = default_data_dir(var)
        .map(|data| data.join(armageddond::log::AGENT_LOG))
        .into_iter()
        .collect();
    let stderr = armageddond::log::Stderr::new(&agent_log);
    if let Err(e) = armageddond::log::init(flags.log_level, stderr) {
        eprintln!("armageddond: couldn't start its log: {e}");
        return ExitCode::from(EX_SOFTWARE);
    }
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
                tracing::error!(error = %e, "config.toml can't be used");
                return ExitCode::from(EX_CONFIG);
            }
        },
        None => config::FileConfig::default(),
    };
    let Some(data_dir) = config::choose(flags.data_dir, file.data_dir, || default_data_dir(var))
    else {
        tracing::error!("no data folder: HOME isn't set; give --data-dir");
        return ExitCode::from(EX_CONFIG);
    };
    let port = config::choose(flags.port, file.port, || None).unwrap_or(DEFAULT_DAEMON_PORT);
    let socket = match flags.socket {
        Some(socket) => socket,
        None => match armageddon_proto::local_api::paths::host_socket() {
            Ok(socket) => socket,
            Err(e) => {
                tracing::error!(error = %e, "no socket path; give --socket");
                return ExitCode::from(EX_CONFIG);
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
        tuning: Tuning::default(),
    };
    let notifier = Notifier::from_env(var);
    armageddond::daemon::run_on(
        runtime,
        run(config, notifier),
        armageddond::daemon::RUNTIME_END,
    )
}

async fn run(config: Config, notifier: Notifier) -> ExitCode {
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
            return ExitCode::from(e.exit_code());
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
