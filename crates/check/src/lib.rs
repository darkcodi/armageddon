//! `armctl bridge check`, the checker of SPEC §20.2: it plays the daemon, serving §8 on a port
//! of its own, and drives a bridge through the protocol, one check at a time. Each passes,
//! fails with what it saw, or isn't run, with why.
//!
//! "Valid" is what the daemon accepts: a hello goes through the daemon's own check
//! (`armageddond::ingest::hello::check`), so its schemas' patterns and bounds are the
//! daemon's. Every wait has a deadline, what the checker keeps is bounded, and the bridge it
//! started is ended when it is done.

mod checks;
mod daemon;
mod process;

use std::fmt::Write as _;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use armageddon_bridge::client::BridgeClient;
use armageddon_core::store::{CommandSpec, Mode};
use armageddon_proto::LoopbackUrl;
use serde_json::Value;

pub use checks::TEST_SECRET;

/// The checks, by number, with a name for the report.
pub const CHECKS: [(u8, &str); 14] = [
    (1, "hello"),
    (2, "token"),
    (3, "health"),
    (4, "settings"),
    (5, "test.ping"),
    (6, "test.echo"),
    (7, "same key"),
    (8, "deadline"),
    (9, "precondition"),
    (10, "unknown key"),
    (11, "unknown fields"),
    (12, "scan"),
    (13, "stable ids"),
    (14, "retries"),
];

/// The bridge to check.
#[derive(Clone, Debug)]
pub enum Target {
    /// Started by the checker: the program and its arguments.
    Command(Vec<String>),
    /// Started by the person, with `ARMAGEDDON_URL` at the checker's address; its hello must
    /// announce this address.
    Url(LoopbackUrl),
}

#[derive(Clone, Debug)]
pub struct Options {
    pub target: Target,
    /// `{"values": {…}, "secrets": {…}}`: what check 4's successful `PUT` sets.
    pub settings: Option<Value>,
    /// The token the bridge is started with; a new one when `None`.
    pub token: Option<String>,
    /// The checker's own port; one the system picks when 0.
    pub port: u16,
    /// How long the first hello may take: 30 s with `--command`, 5 min with `--url`.
    pub wait: Option<Duration>,
}

/// How one check went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    Pass(String),
    /// What it saw.
    Fail(String),
    /// Why it wasn't run.
    NotRun(String),
}

#[derive(Clone, Debug)]
pub struct Check {
    pub number: u8,
    pub name: &'static str,
    pub verdict: Verdict,
}

#[derive(Debug)]
pub struct Report {
    pub checks: Vec<Check>,
    /// The checker's folder, kept when a check failed: the bridge's state and its log.
    pub kept: Option<PathBuf>,
}

impl Report {
    pub fn passed(&self) -> usize {
        self.checks
            .iter()
            .filter(|c| matches!(c.verdict, Verdict::Pass(_)))
            .count()
    }

    pub fn failed(&self) -> bool {
        self.checks
            .iter()
            .any(|c| matches!(c.verdict, Verdict::Fail(_)))
    }

    /// One line a check, then the total.
    pub fn lines(&self) -> String {
        let mut out = String::new();
        for c in &self.checks {
            let (status, why) = match &c.verdict {
                Verdict::Pass(why) => ("pass", why),
                Verdict::Fail(why) => ("FAIL", why),
                Verdict::NotRun(why) => ("not run", why),
            };
            let _ = writeln!(out, "{status:<9}{:>2}  {:<16}{why}", c.number, c.name);
        }
        let _ = writeln!(out, "{} of {} passed", self.passed(), CHECKS.len());
        if let Some(kept) = &self.kept {
            let _ = writeln!(
                out,
                "the bridge's state and log are kept in {}",
                kept.display()
            );
        }
        out
    }
}

/// Why the checker couldn't run at all.
#[derive(Debug)]
pub struct Unrunnable(pub String);

impl std::fmt::Display for Unrunnable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Unrunnable {}

/// The run's own deadline, past the first hello's wait.
const AFTER_HELLO: Duration = Duration::from_secs(4 * 60);

/// Runs the checks. `announce` gets the checker's address and the token first: with `--url`,
/// the person starts the bridge with them.
pub async fn run(
    options: Options,
    announce: impl FnOnce(&str, &str),
) -> Result<Report, Unrunnable> {
    let token = match &options.token {
        Some(token) => token.clone(),
        None => armageddon_core::token::Token::generate()
            .map_err(|e| Unrunnable(format!("no token: {e}")))?
            .expose()
            .to_owned(),
    };
    let mode = match &options.target {
        Target::Url(url) => Mode::Url(url.clone()),
        Target::Command(command) => Mode::Command(CommandSpec {
            program: command.first().cloned().unwrap_or_default(),
            path: command.first().cloned().unwrap_or_default(),
            args: command.iter().skip(1).cloned().collect(),
            cwd: None,
            env: Vec::new(),
        }),
    };
    let served = daemon::Served::start(options.port, token.clone(), mode)
        .await
        .map_err(|e| Unrunnable(format!("can't serve on 127.0.0.1:{}: {e}", options.port)))?;
    announce(&served.url, &token);

    let folder = tempfile::Builder::new()
        .prefix("armctl-check-")
        .tempdir()
        .map_err(|e| Unrunnable(format!("no folder for the bridge: {e}")))?;
    let started_at = Instant::now();
    let mut bridge = match &options.target {
        Target::Command(command) => {
            let state = folder.path().join("state");
            std::fs::create_dir_all(&state)
                .map_err(|e| Unrunnable(format!("{}: {e}", state.display())))?;
            Some(
                process::Started::start(
                    command,
                    &served.url,
                    &token,
                    &state,
                    &folder.path().join("bridge.log"),
                )
                .map_err(|e| Unrunnable(format!("{} can't start: {e}", command.join(" "))))?,
            )
        }
        Target::Url(_) => None,
    };
    let wait = options.wait.unwrap_or(match options.target {
        Target::Command(_) => Duration::from_secs(30),
        Target::Url(_) => Duration::from_secs(5 * 60),
    });
    let mut checks = Vec::new();
    let deadline = wait + AFTER_HELLO;
    let finished = tokio::time::timeout(
        deadline,
        all(
            &served,
            &token,
            options.settings,
            wait,
            started_at,
            &mut bridge,
            &mut checks,
        ),
    )
    .await
    .is_ok();
    if !finished {
        for (number, _) in CHECKS {
            if !checks.iter().any(|c| c.number == number) {
                checks.push(check(
                    number,
                    Verdict::NotRun("the run went past its deadline".to_owned()),
                ));
            }
        }
        checks.push(check(
            0,
            Verdict::Fail(format!(
                "the run went past its deadline of {} s",
                deadline.as_secs()
            )),
        ));
    }
    if served.state.seen().over {
        checks.push(check(
            0,
            Verdict::Fail(format!(
                "the bridge pushed more than the checker keeps ({} items or pushes, {} \
                 hellos): it refused the rest",
                daemon::MAX_ITEMS,
                daemon::MAX_HELLOS
            )),
        ));
    }
    // In number order, what concerns the whole run last.
    checks.sort_by_key(|c| if c.number == 0 { u8::MAX } else { c.number });
    if let Some(bridge) = bridge {
        bridge.stop().await;
    }
    let mut report = Report { checks, kept: None };
    if report.failed() && matches!(options.target, Target::Command(_)) {
        report.kept = Some(folder.keep());
    }
    Ok(report)
}

fn check(number: u8, verdict: Verdict) -> Check {
    let name = CHECKS
        .iter()
        .find(|(n, _)| *n == number)
        .map_or("run", |(_, name)| name);
    Check {
        number,
        name,
        verdict,
    }
}

async fn all(
    served: &daemon::Served,
    token: &str,
    settings: Option<Value>,
    wait: Duration,
    started_at: Instant,
    bridge: &mut Option<process::Started>,
    done: &mut Vec<Check>,
) {
    let state = served.state.clone();
    let not_run = |why: &str, from: usize| -> Vec<Check> {
        CHECKS[from..]
            .iter()
            .map(|(n, _)| check(*n, Verdict::NotRun(why.to_owned())))
            .collect()
    };
    let came = state.wait_for(wait, |s| !s.hellos.is_empty()).await;
    if !came {
        let ended = bridge
            .as_mut()
            .and_then(process::Started::ended)
            .map(|status| format!(" (the bridge ended: {status})"))
            .unwrap_or_default();
        done.push(check(
            1,
            Verdict::Fail(format!("no hello within {} s{ended}", wait.as_secs())),
        ));
        done.extend(not_run("no hello", 1));
        return;
    }
    let first = state.seen().hellos[0].clone();
    let elapsed = first.at.duration_since(started_at).as_secs_f64();
    let hello = match first.outcome {
        Err(problems) => {
            done.push(check(
                1,
                Verdict::Fail(format!("the hello is invalid: {}", problems.join("; "))),
            ));
            done.extend(not_run("no valid hello", 1));
            return;
        }
        Ok(hello) => hello,
    };
    let client = match BridgeClient::new(hello.base_url.clone(), token) {
        Ok(client) => client,
        Err(e) => {
            done.push(check(1, Verdict::Fail(format!("its base_url: {e}"))));
            done.extend(not_run("no client for its base_url", 1));
            return;
        }
    };
    let one = match client.health().await.result {
        Ok(_) => Verdict::Pass(format!(
            "in {elapsed:.1} s, valid; {} answers",
            hello.base_url.as_str()
        )),
        Err(e) => Verdict::Fail(format!(
            "valid, but {} doesn't answer: {e}",
            hello.base_url.as_str()
        )),
    };
    let raw = match checks::Raw::new(hello.base_url.as_str(), token) {
        Ok(raw) => raw,
        Err(e) => {
            done.push(check(1, Verdict::Fail(e)));
            done.extend(not_run("no client", 1));
            return;
        }
    };
    let run = checks::Run {
        state,
        raw,
        client,
        hello,
        settings,
    };
    done.push(check(1, one));
    done.push(check(2, run.token().await));
    done.push(check(3, run.health().await));
    done.push(check(11, run.unknown_fields().await));
    done.push(check(4, run.settings().await));
    done.push(check(5, run.ping().await));
    let (six, seven) = run.echo_and_conflict().await;
    done.push(check(6, six));
    done.push(check(7, seven));
    done.push(check(8, run.expired().await));
    done.push(check(9, run.precondition().await));
    done.push(check(10, run.never_sent().await));
    done.push(check(12, run.scan_request().await));
    done.push(check(13, run.stable_ids().await));
    done.push(check(14, run.retries().await));
}
