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
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use armageddon_bridge::client::BridgeClient;
use armageddon_core::store::{CommandSpec, Mode};
use armageddon_proto::LoopbackUrl;
use serde_json::Value;

pub use checks::TEST_SECRET;

/// The checks, by number, with a name for the report.
pub const CHECKS: [(u8, &str); 15] = [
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
    (15, "check"),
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
    /// With `--url`: the state folder the person's bridge runs on, which it still does.
    pub still_running: Option<PathBuf>,
}

impl Report {
    pub fn passed(&self) -> usize {
        self.count(|v| matches!(v, Verdict::Pass(_)))
    }

    pub fn not_run(&self) -> usize {
        self.count(|v| matches!(v, Verdict::NotRun(_)))
    }

    /// Of the fourteen checks, how many have `verdict`; what concerns the whole run isn't one.
    fn count(&self, verdict: impl Fn(&Verdict) -> bool) -> usize {
        self.checks
            .iter()
            .filter(|c| c.number != 0 && verdict(&c.verdict))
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
        let failed = self.count(|v| matches!(v, Verdict::Fail(_)));
        let counts: Vec<String> = [
            (self.passed(), "passed"),
            (failed, "failed"),
            (self.not_run(), "not run"),
        ]
        .iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, what)| format!("{n} {what}"))
        .collect();
        let _ = writeln!(out, "{}", counts.join(", "));
        if let Some(kept) = &self.kept {
            let _ = writeln!(
                out,
                "the bridge's state and log are kept in {}",
                kept.display()
            );
        }
        if let Some(state) = &self.still_running {
            let _ = writeln!(
                out,
                "the bridge you started is still running, on its state in {}: end it when \
                 you're done",
                state.display()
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

/// Where the checker listens, and the environment a bridge is started with (SPEC §7.2's five
/// `ARMAGEDDON_*`): with `--url`, the person starts the bridge with them.
#[derive(Debug)]
pub struct Listening {
    pub url: String,
    pub env: Vec<(&'static str, String)>,
}

/// Runs the checks. `announce` gets where the checker listens first.
pub async fn run(
    options: Options,
    announce: impl FnOnce(&Listening),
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
    // 0700, its files 0600, as the daemon's (the bridge's state may hold what it fetched).
    let folder = tempfile::Builder::new()
        .prefix("armctl-check-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()
        .map_err(|e| Unrunnable(format!("no folder for the bridge: {e}")))?;
    let state = folder.path().join("state");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&state)
        .map_err(|e| Unrunnable(format!("{}: {e}", state.display())))?;
    let log = folder.path().join("bridge.log");
    let listening = Listening {
        url: served.url.clone(),
        env: vec![
            ("ARMAGEDDON_URL", served.url.clone()),
            ("ARMAGEDDON_TOKEN", token.clone()),
            ("ARMAGEDDON_PROTOCOL", "1".to_owned()),
            ("ARMAGEDDON_BRIDGE_ID", "check".to_owned()),
            ("ARMAGEDDON_STATE_DIR", state.display().to_string()),
        ],
    };
    announce(&listening);

    let started_at = Instant::now();
    let mut bridge = match &options.target {
        Target::Command(command) => Some(
            process::Started::start(command, &listening.env, &state, &log)
                .map_err(|e| Unrunnable(format!("{} can't start: {e}", command.join(" "))))?,
        ),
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
    let mut report = Report {
        checks,
        kept: None,
        still_running: None,
    };
    match options.target {
        // The person's bridge runs on on its state: the folder stays, whatever came.
        Target::Url(_) => report.still_running = Some(folder.keep().join("state")),
        Target::Command(_) if report.failed() => report.kept = Some(folder.keep()),
        Target::Command(_) => {}
    }
    Ok(report)
}

/// The section of SPEC whose rule each check tests, named once at the end of its FAIL line.
fn section(number: u8) -> Option<&'static str> {
    Some(match number {
        1 => "§8.1",
        2 => "§4",
        3 => "§9.1",
        4 => "§9.2–9.3",
        5 => "§13",
        6 | 7 => "§12.2",
        8 => "§12.3",
        9 => "§12.4",
        10 => "§9.5",
        11 => "§3",
        12 => "§11.1",
        13 => "§6.2",
        14 => "§17.1",
        15 => "§9.7",
        _ => return None,
    })
}

fn check(number: u8, verdict: Verdict) -> Check {
    let name = CHECKS
        .iter()
        .find(|(n, _)| *n == number)
        .map_or("run", |(_, name)| name);
    let verdict = match (verdict, section(number)) {
        // A quoted line may already end with the section (the SDK names it): once is enough.
        (Verdict::Fail(why), Some(section)) if !why.ends_with(&format!("(SPEC {section})")) => {
            Verdict::Fail(format!("{why} (SPEC {section})"))
        }
        (verdict, _) => verdict,
    };
    Check {
        number,
        name,
        verdict,
    }
}

/// When the bridge the checker started ends; never, with `--url`.
async fn ended(bridge: &mut Option<process::Started>) -> std::process::ExitStatus {
    match bridge {
        Some(bridge) => bridge.exited().await,
        None => std::future::pending().await,
    }
}

/// How often the bridge's log is looked at while the checker waits for its hello.
const LOOK_EVERY: Duration = Duration::from_millis(100);

/// When the bridge's log says it refuses its own hello (the SDK's words), that line; never,
/// without a log.
async fn refused_hello(log: Option<&Path>) -> String {
    let Some(log) = log else {
        return std::future::pending().await;
    };
    let mut watch = process::LogWatch::new(log);
    loop {
        if let Some(line) = watch.refused_hello() {
            return line;
        }
        tokio::time::sleep(LOOK_EVERY).await;
    }
}

/// Check 1's words when no hello came: the bridge ended first, or the wait ran out; then how
/// the bridge's log ends, if the checker has it.
fn no_hello(ended: Option<std::process::ExitStatus>, wait: Duration, log: Option<&Path>) -> String {
    let (what, whose) = match ended {
        Some(status) => (
            format!(
                "the bridge ended before its hello: {}",
                process::said(status)
            ),
            "its",
        ),
        None => (
            format!("no hello within {} s", wait.as_secs()),
            "the bridge's",
        ),
    };
    match log {
        None => what,
        Some(log) => match process::log_tail(log) {
            Some(line) => format!("{what}; {whose} log ends: {line}"),
            None => format!("{what}; {whose} log is empty"),
        },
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
    // The first of a hello, the bridge's end, the bridge refusing its own hello, or the
    // wait's end: the deadline only for a bridge that never speaks.
    let log = bridge.as_ref().map(|b| b.log().to_owned());
    let (ended, refused) = tokio::select! {
        _ = state.wait_for(wait, |s| !s.hellos.is_empty()) => (None, None),
        status = ended(bridge) => (Some(status), None),
        line = refused_hello(log.as_deref()) => (None, Some(line)),
    };
    if state.seen().hellos.is_empty() {
        let why = match refused {
            Some(line) => format!("the bridge refused its own hello: {line}"),
            None => no_hello(ended, wait, log.as_deref()),
        };
        done.push(check(1, Verdict::Fail(why)));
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
    done.push(check(15, run.check_preconditions().await));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn failed(why: &str) -> String {
        match check(1, Verdict::Fail(why.to_owned())).verdict {
            Verdict::Fail(said) => said,
            other => panic!("{other:?}"),
        }
    }

    /// QA 32b4e40/01: a failure quoting the bridge's line, which already names the check's
    /// section, names it once; one without it gains it, and one naming another gains its own.
    #[test]
    fn a_failure_names_its_section_once() {
        let quoted = "the bridge ended before its hello: exit status 78; its log ends: event_kinds: \
                      101 declared; a bridge declares at most 100 (SPEC §8.1)";
        assert_eq!(failed(quoted), quoted);
        assert_eq!(failed("no hello"), "no hello (SPEC §8.1)");
        assert_eq!(failed("labels (SPEC §4)"), "labels (SPEC §4) (SPEC §8.1)");
    }
}
