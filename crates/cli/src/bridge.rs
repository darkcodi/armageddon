//! `armctl bridge`: the built-in bridges (`run`), the mock bridge (`mock`), which plays a
//! scenario from `fixtures/scenarios/` as a real bridge would, for the app, the daemon and QA to
//! work against; and the checker (`check`), which plays the daemon and drives a bridge through
//! SPEC §20.2's checks.

use std::process::ExitCode;

use armageddon_bridge::sdk::{Bridge, Env, Log, Sdk};
use armageddon_mock::{Fault, Mock, Outcome, Scenario, StoryClock, another_story, queue, story_in};
use armageddon_proto::local_api::BuiltinBridge;
use clap::Subcommand;

/// The exit code for what a restart can't mend (SPEC §7.2).
const EX_CONFIG: u8 = 78;

#[derive(Debug, clap::Args)]
pub struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run a built-in bridge, as the daemon runs a command-mode bridge. Reads ARMAGEDDON_URL,
    /// ARMAGEDDON_BRIDGE_ID, ARMAGEDDON_TOKEN, ARMAGEDDON_PROTOCOL (1) and ARMAGEDDON_STATE_DIR.
    Run {
        /// Which built-in bridge to run (gitlab, jira, sentry, slack, splunk).
        #[arg(value_name = "BRIDGE")]
        bridge: BuiltinBridge,
    },
    /// Check a bridge against SPEC §20.2. The checker plays the daemon on a port of its own and
    /// drives the bridge through the fourteen checks, one line each: pass, FAIL with what it
    /// saw, or not run with why. It exits 1 when a check fails. It sends no action but
    /// test.echo, and it writes the bridge's settings (check 4): check a bridge with a state of
    /// its own.
    Check {
        /// Start the bridge: its program and arguments, split as a shell would, so quotes and
        /// backslashes keep spaces ("'/Applications/My Bridge/bridge' --flag"). Nothing else of
        /// a shell's applies. It runs in a fresh folder of the checker's, kept when a check
        /// fails, with the environment the daemon gives a bridge.
        #[arg(
            long,
            value_name = "COMMAND",
            required_unless_present = "url",
            conflicts_with = "url"
        )]
        command: Option<String>,
        /// Check a URL-mode bridge serving at this address. The checker prints its own address
        /// and a token first: start the bridge with them as ARMAGEDDON_URL and ARMAGEDDON_TOKEN.
        #[arg(long, value_name = "BASE_URL")]
        url: Option<String>,
        /// A JSON file, {"values": {…}, "secrets": {…}}: the settings check 4 sets, so a bridge
        /// that needs them is configured for checks 12 and 13. Without it, check 4 sets the
        /// values it finds and a test secret.
        #[arg(long, value_name = "FILE")]
        settings: Option<std::path::PathBuf>,
        /// The token the bridge is started with [default: a new one].
        #[arg(long, value_name = "TOKEN")]
        token: Option<String>,
        /// The checker's port [default: one the system picks].
        #[arg(long, value_name = "PORT", default_value_t = 0)]
        port: u16,
        /// Seconds the first hello may take [default: 30 with --command, 300 with --url].
        #[arg(long, value_name = "SECONDS")]
        wait: Option<u64>,
    },
    /// Run the mock bridge, as the daemon runs a bridge. It reads ARMAGEDDON_URL (the
    /// daemon's), ARMAGEDDON_BRIDGE_ID, ARMAGEDDON_TOKEN, ARMAGEDDON_PROTOCOL (1) and
    /// ARMAGEDDON_STATE_DIR (its own folder, which keeps its story). Under that folder's mock/,
    /// executions.json counts its executions per key, and next/<kind>/ holds the outcomes
    /// queued for its next calls (see mock-next): both are for tests in other processes.
    Mock {
        /// A built-in scenario's name (slack, jira, gitlab, splunk, confluence), or a scenario
        /// file's path.
        #[arg(long, value_name = "NAME|PATH")]
        scenario: String,
        /// Play the story from this time rather than now: RFC 3339, or a time of the story's
        /// day (`11:24`). Only on a fresh state folder.
        #[arg(long, value_name = "TIME")]
        now: Option<String>,
        /// End every call of action KIND as SPEC says: `succeeded`, `failed:<code>[:<words>]`,
        /// `retryable:<code>[:<words>]` (failed, worth trying again), `unknown[:<words>]`,
        /// `hold:<seconds>[:<then>]`, or `settle:<seconds>:<then>` (unknown, then settled as
        /// `then`, succeeded, failed or retryable, while the mock runs).
        #[arg(long, value_name = "KIND=SPEC", value_parser = outcome_for_kind)]
        outcome: Vec<(String, Outcome)>,
        /// Serve on this port, as a URL-mode bridge the person registered (SPEC §7.3), rather
        /// than on one the system picks.
        #[arg(long, value_name = "PORT")]
        port: Option<u16>,
        /// Break one rule of SPEC §20.1 on purpose, for `armctl bridge check` to catch:
        /// unstable-ids, report-before-events, double-execute, ignore-precondition, no-retry or
        /// leak-secret. Repeat it for more than one.
        #[arg(long, value_name = "NAME")]
        fault: Vec<Fault>,
    },
    /// Queue how a running mock's next call of an action ends.
    MockNext {
        /// The mock's state folder: its ARMAGEDDON_STATE_DIR.
        #[arg(long, value_name = "DIR")]
        state_dir: std::path::PathBuf,
        /// The action kind, one the mock's scenario declares (message.reply, say): a kind it
        /// doesn't declare is never called, and its outcome waits unused.
        kind: String,
        /// How that call ends: `succeeded`, `failed:<code>[:<words>]`,
        /// `retryable:<code>[:<words>]`, `unknown[:<words>]`, `hold:<seconds>[:<then>]` or
        /// `settle:<seconds>:<then>`.
        #[arg(value_parser = parse_outcome)]
        outcome: Outcome,
    },
}

/// What a test.echo outcome is refused with: the mock never sees the kind.
const ECHO_IS_THE_SDKS: &str = "test.echo always succeeds: the SDK performs it, not the mock";

fn parse_outcome(text: &str) -> Result<Outcome, String> {
    text.parse()
}

fn outcome_for_kind(text: &str) -> Result<(String, Outcome), String> {
    let (kind, outcome) = text
        .split_once('=')
        .ok_or_else(|| format!("{text}: KIND=SPEC, as message.reply=unknown"))?;
    if kind == "test.echo" {
        return Err(ECHO_IS_THE_SDKS.to_owned());
    }
    Ok((kind.to_owned(), outcome.parse()?))
}

pub fn run(args: Args) -> ExitCode {
    match args.command {
        Command::Run { bridge } => run_builtin(bridge),
        Command::Check {
            command,
            url,
            settings,
            token,
            port,
            wait,
        } => check(command, url, settings, token, port, wait),
        Command::Mock {
            scenario,
            now,
            outcome,
            port,
            fault,
        } => mock(&scenario, now.as_deref(), outcome, port, &fault),
        Command::MockNext {
            state_dir,
            kind,
            outcome,
        } => mock_next(&state_dir, &kind, &outcome),
    }
}

/// The most a `--settings` file may hold.
const MAX_SETTINGS_FILE: u64 = 1 << 20;

fn run_builtin(kind: BuiltinBridge) -> ExitCode {
    match kind {
        BuiltinBridge::Gitlab => run_sdk(gitlab_bridge::GitLabBridge::new()),
        BuiltinBridge::Jira => run_sdk(jira_bridge::JiraBridge::new()),
        BuiltinBridge::Sentry => run_sdk(sentry_bridge::SentryBridge::new()),
        BuiltinBridge::Slack => run_sdk(slack_bridge::SlackBridge::new()),
        BuiltinBridge::Splunk => run_sdk(splunk_bridge::SplunkBridge::new()),
    }
}

fn run_sdk<B: Bridge>(bridge: B) -> ExitCode {
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            Log::stderr().error(format!("the runtime can't start: {e}"));
            return ExitCode::FAILURE;
        }
    };
    runtime.block_on(armageddon_bridge::sdk::run(bridge))
}

fn check(
    command: Option<String>,
    url: Option<String>,
    settings: Option<std::path::PathBuf>,
    token: Option<String>,
    port: u16,
    wait: Option<u64>,
) -> ExitCode {
    let refuse = |message: String| {
        eprintln!("armctl: {message}");
        ExitCode::from(EX_CONFIG)
    };
    let target = match (command, url) {
        (Some(command), _) => {
            let Some(words) = shlex::split(&command) else {
                return refuse(format!(
                    "--command {command}: a quote isn't closed, or it ends in a backslash"
                ));
            };
            if words.is_empty() {
                return refuse("--command is empty".to_owned());
            }
            armageddon_check::Target::Command(words)
        }
        (None, Some(url)) => match armageddon_proto::LoopbackUrl::try_from(url.as_str()) {
            Ok(url) => armageddon_check::Target::Url(url),
            Err(e) => return refuse(format!("--url {url}: {e}")),
        },
        (None, None) => return refuse("give --command or --url".to_owned()),
    };
    let settings = match settings {
        None => None,
        Some(path) => match read_settings(&path) {
            Ok(value) => Some(value),
            Err(e) => return refuse(format!("--settings {}: {e}", path.display())),
        },
    };
    let url_mode = matches!(target, armageddon_check::Target::Url(_));
    let options = armageddon_check::Options {
        target,
        settings,
        token,
        port,
        wait: wait.map(std::time::Duration::from_secs),
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => return refuse(format!("the runtime can't start: {e}")),
    };
    let report = runtime.block_on(armageddon_check::run(options, |listening| {
        if url_mode {
            // Each as a shell takes it: the state folder's path may hold a space.
            let vars: Vec<String> = listening
                .env
                .iter()
                .map(|(name, value)| {
                    let value = shlex::try_quote(value)
                        .map_or_else(|_| value.clone(), std::borrow::Cow::into_owned);
                    format!("{name}={value}")
                })
                .collect();
            outln!(
                "the checker listens at {}: start the bridge with {}",
                listening.url,
                vars.join(" ")
            );
        }
    }));
    match report {
        Ok(report) => {
            out!("{}", report.lines());
            if report.failed() {
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            }
        }
        Err(e) => refuse(e.to_string()),
    }
}

/// A `--settings` file: one JSON object with `values` and `secrets`, each an object.
fn read_settings(path: &std::path::Path) -> Result<serde_json::Value, String> {
    use std::io::Read as _;
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut text = Vec::new();
    file.take(MAX_SETTINGS_FILE + 1)
        .read_to_end(&mut text)
        .map_err(|e| e.to_string())?;
    if text.len() as u64 > MAX_SETTINGS_FILE {
        return Err(format!("over {MAX_SETTINGS_FILE} bytes"));
    }
    let value: serde_json::Value = serde_json::from_slice(&text).map_err(|e| e.to_string())?;
    for field in ["values", "secrets"] {
        if !value[field].is_object() && !value[field].is_null() {
            return Err(format!("{field} must be an object"));
        }
    }
    let mut value = value;
    for field in ["values", "secrets"] {
        if value[field].is_null() {
            value[field] = serde_json::json!({});
        }
    }
    Ok(value)
}

/// Queues an outcome where a mock has run, and says what it queued, so a typo shows.
fn mock_next(state_dir: &std::path::Path, kind: &str, outcome: &Outcome) -> ExitCode {
    match story_in(state_dir) {
        Ok(Some(_)) => {}
        Ok(None) => {
            eprintln!(
                "armctl: no mock has run in {}: start it first, or check --state-dir",
                state_dir.display()
            );
            return ExitCode::from(EX_CONFIG);
        }
        Err(e) => {
            eprintln!("armctl: the mock's state can't be read: {e}");
            return ExitCode::from(EX_CONFIG);
        }
    }
    match queue(state_dir, kind, outcome) {
        Ok(()) => {
            outln!("{kind}'s next call {}", outcome.describe());
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("armctl: {kind}'s next outcome can't be queued: {e}");
            ExitCode::FAILURE
        }
    }
}

fn mock(
    name: &str,
    now: Option<&str>,
    outcomes: Vec<(String, Outcome)>,
    port: Option<u16>,
    faults: &[Fault],
) -> ExitCode {
    let log = Log::stderr();
    // A parser's mistake comes on several lines: each is a line of the log.
    let refuse = |message: String| {
        for line in message.lines() {
            log.error(line);
        }
        ExitCode::from(EX_CONFIG)
    };
    // An unknown name says which there are; a mistake in a file is about that file.
    let scenario = match Scenario::find(name) {
        Ok(scenario) => scenario,
        Err(e) => return refuse(e.to_string()),
    };
    let mut env = match Env::from_process() {
        Ok(env) => env,
        Err(e) => return refuse(e.to_string()),
    };
    if let Some(port) = port {
        env.port = port;
    }
    let begun = match story_in(&env.state_dir) {
        Ok(begun) => begun,
        Err(e) => return refuse(format!("the mock's state can't be read: {e}")),
    };
    if let Some(refused) = begun.as_ref().and_then(|b| another_story(b, &scenario)) {
        return refuse(format!("--scenario {name}: {refused}"));
    }
    let clock = match now {
        None => None,
        Some(text) => {
            let at = match scenario.time(text) {
                Ok(at) => at,
                Err(e) => return refuse(format!("--now {e}")),
            };
            // On a story already played, the clock would go back to before what it holds.
            if let Some(begun) = &begun {
                return refuse(format!(
                    "--now needs a fresh state folder; this one has a story at {}",
                    begun.at.display()
                ));
            }
            Some(at)
        }
    };
    // An outcome for a kind nobody calls would never be used, and a check would pass for the
    // wrong reason.
    let declared: Vec<&str> = scenario
        .action_kinds()
        .filter(|k| *k != "test.echo")
        .collect();
    for (kind, _) in &outcomes {
        if !declared.contains(&kind.as_str()) {
            return refuse(format!(
                "--outcome {kind}: the scenario declares no such action; it has {}",
                declared.join(", ")
            ));
        }
    }
    let mut mock = Mock::new(scenario);
    for (kind, outcome) in outcomes {
        mock = mock.outcome(kind, outcome);
    }
    if faults.contains(&Fault::UnstableIds) {
        mock = mock.unstable_ids();
    }
    if let Some(at) = clock {
        // The story's history at its own times, however long the start takes.
        mock = mock.story_at(at);
    }
    for fault in faults {
        log.warn(format!(
            "playing the fault {fault}: it breaks SPEC §20.1 on purpose, for check {}",
            fault.check()
        ));
    }
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            log.error(format!("the runtime can't start: {e}"));
            return ExitCode::FAILURE;
        }
    };
    runtime.block_on(async move {
        let sdk = Sdk::new(mock, env).log(log).faults(Fault::sdk(faults));
        match clock {
            Some(at) => sdk.clock(StoryClock::starting_at(at)).run().await,
            None => sdk.run().await,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Debug, Parser)]
    struct Cli {
        #[command(subcommand)]
        command: Command,
    }

    #[test]
    fn outcomes_are_read_per_kind() {
        let cli = Cli::try_parse_from([
            "bridge",
            "mock",
            "--scenario",
            "slack",
            "--outcome",
            "message.reply=unknown:lost",
            "--outcome",
            "message.react=failed:rate_limited",
        ])
        .unwrap();
        let Command::Mock { outcome, .. } = cli.command else {
            panic!("not mock");
        };
        assert_eq!(outcome[0].0, "message.reply");
        assert_eq!(outcome[0].1.to_string(), "unknown:lost");
        assert_eq!(outcome[1].0, "message.react");
        for bad in ["message.reply", "message.reply=maybe"] {
            assert!(
                Cli::try_parse_from(["bridge", "mock", "--scenario", "slack", "--outcome", bad])
                    .is_err(),
                "{bad}"
            );
        }
    }
}
