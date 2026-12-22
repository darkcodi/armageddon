//! `armctl doctor --probe`: live checks of the installed Claude Code, run through the
//! product's own driver and environment (plan §3.5, §4 M6). S3's checks are its start.
//!
//! Each check proves one thing and, where a canary could be missed, runs a control that
//! shows it would be caught. Every model call is held to a list: the stub hook denies any
//! call not on it, and the host allows only listed calls. A call off the list makes the
//! check Untested, never Pass.
//!
//! [`run`] is the only way in. The powers it uses (logging a session's wire, starting
//! `claude` with an edited command for a control) are private to this crate.

mod canary;
mod checks;
mod cleanup;
pub mod evidence;
pub mod expect;
pub mod stub;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::claude::argv::{LaunchSpec, Start};
use crate::claude::argv::{canonical, mcp_config};
use crate::claude::env::clean_env;
use crate::claude::group;
use crate::claude::session::{self, ClaudeRuntime, WireTap};
use crate::model::{AgentEvent, AgentKind, PermissionAnswer, SessionId, SubagentCapability};
use crate::runtime::{AgentRuntime, RuntimeError, SessionHandle};
use crate::spec::{Budget, HookCommand, McpServer, SessionSpec};

pub use cleanup::CleanupReport;
pub use evidence::{Evidence, RunEvidence};
use expect::{Answer, Expected};

/// What a probe run needs.
#[derive(Debug, Clone)]
pub struct ProbeConfig {
    /// The `claude` to test.
    pub claude: PathBuf,
    /// The `git` to test against Armageddon's minimum version floor.
    pub git: PathBuf,
    /// The environment `claude` is cleaned from, as the daemon's runtime gets it. Its
    /// `CLAUDE_CONFIG_DIR` (else `HOME/.claude`) is where transcripts are cleaned from: the
    /// probe never runs with a config folder of its own.
    pub parent_env: Vec<(OsString, OsString)>,
    /// Where run folders go: the data folder's `probe/`, or a test's folder.
    pub run_root: PathBuf,
    /// The run folder's name; a fresh one when `None`.
    pub run_name: Option<String>,
    /// The command that serves the stubs: `[armctl, "doctor", "probe-stub"]`.
    pub stub: Vec<String>,
    pub model: String,
    /// Check names to run; all when empty.
    pub only: Vec<String>,
    /// How long one check may take.
    pub deadline: Duration,
    /// The probe stops starting checks once it has spent this much.
    pub budget_usd: f64,
    /// Where the endpoint check makes the short private folder it binds its socket in: the
    /// system's temporary folder, so the socket's path fits whatever the data folder's is.
    pub socket_root: PathBuf,
}

impl ProbeConfig {
    pub fn new(
        claude: PathBuf,
        parent_env: Vec<(OsString, OsString)>,
        run_root: PathBuf,
        stub: Vec<String>,
    ) -> Self {
        Self {
            claude,
            git: PathBuf::from("/usr/bin/git"),
            parent_env,
            run_root,
            run_name: None,
            stub,
            model: "haiku".into(),
            only: Vec::new(),
            deadline: Duration::from_secs(240),
            budget_usd: 1.0,
            socket_root: std::env::temp_dir(),
        }
    }

    fn env_var(&self, name: &str) -> Option<&OsString> {
        self.parent_env
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v)
    }

    /// Claude Code's config folder, as Claude Code finds it.
    pub fn claude_home(&self) -> PathBuf {
        match self.env_var("CLAUDE_CONFIG_DIR") {
            Some(d) if !d.is_empty() => PathBuf::from(d),
            _ => PathBuf::from(self.env_var("HOME").cloned().unwrap_or_default()).join(".claude"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Pass,
    Fail,
    /// Nothing was proved either way. Counts as not passed.
    Untested,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Verdict {
    pub status: Status,
    pub why: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

impl Verdict {
    pub fn pass(why: impl Into<String>) -> Self {
        Self {
            status: Status::Pass,
            why: why.into(),
            notes: Vec::new(),
        }
    }
    pub fn fail(why: impl Into<String>) -> Self {
        Self {
            status: Status::Fail,
            why: why.into(),
            notes: Vec::new(),
        }
    }
    pub fn untested(why: impl Into<String>) -> Self {
        Self {
            status: Status::Untested,
            why: why.into(),
            notes: Vec::new(),
        }
    }
    pub fn note(mut self, n: impl Into<String>) -> Self {
        self.notes.push(n.into());
        self
    }
}

/// What a check's sessions cost, from +0.0: `Sum for f64` starts at -0.0, so a check stopped
/// before its first session would cost "-0.0000".
pub fn cost_of(ev: &Evidence) -> f64 {
    ev.runs
        .iter()
        .map(RunEvidence::cost)
        .fold(0.0, |a, c| a + c)
}

/// One check's outcome.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CheckReport {
    pub name: String,
    pub proves: String,
    pub control: String,
    pub verdict: Verdict,
    pub cost_usd: f64,
    pub seconds: f64,
    /// Scrubbed: no path of the machine's and no real id.
    pub evidence: Evidence,
}

impl CheckReport {
    /// Whether anything it ran reported a cost: a session's result, or an inference's.
    pub fn priced(&self) -> bool {
        self.evidence
            .runs
            .iter()
            .any(|r| !r.results().is_empty() || r.facts.contains_key("cost_usd"))
    }
}

/// Result of checking the local Git binary against Armageddon's minimum version floor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitReport {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Report {
    pub claude_version: Option<String>,
    /// Local Git version check; `None` only in older recordings or if stopped before it ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git: Option<GitReport>,
    pub model: String,
    pub checks: Vec<CheckReport>,
    pub cleanup: CleanupReport,
    pub cost_usd: f64,
    pub seconds: f64,
    /// Why the probe stopped before its last check (a signal), if it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped: Option<String>,
}

impl Report {
    /// Every check ran and passed, and nothing was left behind.
    pub fn passed(&self) -> bool {
        self.stopped.is_none()
            && self.claude_version.is_some()
            && self.git.as_ref().is_none_or(|g| g.ok)
            && !self.checks.is_empty()
            && self.checks.iter().all(|c| c.verdict.status == Status::Pass)
            && self.cleanup.ok()
    }
}

/// A check: its name, what it proves, its control, and its pure verdict.
pub(crate) struct CheckDef {
    pub name: &'static str,
    pub proves: &'static str,
    pub control: &'static str,
}

/// The checks' names, in the order they run.
pub fn check_names() -> Vec<&'static str> {
    checks::ALL.iter().map(|c| c.name).collect()
}

/// What each check proves, in the same order.
pub fn check_proves() -> Vec<&'static str> {
    checks::ALL.iter().map(|c| c.proves).collect()
}

/// A check's verdict on its evidence. Pure: CI runs it on recordings.
pub fn judge(check: &str, ev: &Evidence) -> Option<Verdict> {
    checks::judge(check, ev)
}

#[derive(Debug, thiserror::Error)]
pub enum ProbeError {
    #[error("no check is called {0:?}; the checks are {1}")]
    UnknownCheck(String, String),
    #[error("couldn't make the run folder {0}: {1}")]
    RunFolder(PathBuf, std::io::Error),
}

/// Runs the probe. It sends only canned prompts, spends at most the configured budget, and
/// removes its run folder and its sessions' transcripts at the end.
pub async fn run(cfg: ProbeConfig) -> Result<Report, ProbeError> {
    run_until(cfg, std::future::pending()).await
}

/// [`run`], stopped early when `stop` finishes (with why, such as "SIGINT"). The check under
/// way then ends, every claude the run started is ended and waited for, cleanup runs as
/// usual, and the report holds the checks that ran, the one cut short as Untested.
pub async fn run_until(
    cfg: ProbeConfig,
    stop: impl std::future::Future<Output = String>,
) -> Result<Report, ProbeError> {
    let mut stop = std::pin::pin!(stop);
    let started = Instant::now();
    let selected: Vec<&CheckDef> = if cfg.only.is_empty() {
        checks::ALL.iter().collect()
    } else {
        let mut v = Vec::new();
        for name in &cfg.only {
            match checks::ALL.iter().find(|c| c.name == name) {
                Some(c) => v.push(c),
                None => {
                    return Err(ProbeError::UnknownCheck(
                        name.clone(),
                        check_names().join(", "),
                    ));
                }
            }
        }
        v
    };
    let cfg = Arc::new(cfg);
    let (version, stopped) = tokio::select! {
        v = claude_version(&cfg) => (v, None),
        why = &mut stop => (Err(format!("stopped by {why}")), Some(why)),
    };
    let (git, stopped) = if stopped.is_some() {
        (None, stopped)
    } else {
        tokio::select! {
            g = git_check(&cfg.git) => (Some(g), None),
            why = &mut stop => (None, Some(why)),
        }
    };
    let mut report = Report {
        claude_version: version.as_ref().ok().cloned(),
        git,
        model: cfg.model.clone(),
        checks: Vec::new(),
        cleanup: CleanupReport::default(),
        cost_usd: 0.0,
        seconds: 0.0,
        stopped,
    };
    if let Some(why) = &report.stopped {
        for c in selected {
            report
                .checks
                .push(skipped(c, Verdict::untested(format!("stopped by {why}"))));
        }
        report.seconds = started.elapsed().as_secs_f64();
        return Ok(report);
    }
    if let Err(e) = version {
        for c in selected {
            report.checks.push(skipped(
                c,
                Verdict::untested(format!("claude didn't run: {e}")),
            ));
        }
        report.seconds = started.elapsed().as_secs_f64();
        return Ok(report);
    }

    let run_name = cfg.run_name.clone().unwrap_or_else(|| {
        // Short: a Unix socket's path must fit in 104 bytes.
        format!("r-{}", SessionId::random().as_str().get(..8).unwrap_or("0"))
    });
    let run_dir = cfg.run_root.join(run_name);
    fs::create_dir_all(&run_dir).map_err(|e| ProbeError::RunFolder(run_dir.clone(), e))?;
    let run_dir = fs::canonicalize(&run_dir).unwrap_or(run_dir);
    let mut left = Leftovers {
        projects: cfg.claude_home().join("projects"),
        run_dir: run_dir.clone(),
        pending: Arc::new(Mutex::new(Pending::default())),
        grace: GROUP_GRACE,
        done: false,
    };
    let mut spent = 0.0;

    for def in selected {
        if spent >= cfg.budget_usd {
            report.checks.push(skipped(
                def,
                Verdict::untested(format!(
                    "the probe's budget (${:.2}) is spent",
                    cfg.budget_usd
                )),
            ));
            continue;
        }
        let t = Instant::now();
        let ctx = match Ctx::new(cfg.clone(), &run_dir, def.name, left.pending.clone()) {
            Ok(c) => c,
            Err(e) => {
                report.checks.push(skipped(
                    def,
                    Verdict::untested(format!("couldn't set up: {e}")),
                ));
                continue;
            }
        };
        let outcome = tokio::select! {
            o = tokio::time::timeout(cfg.deadline, checks::run(def.name, &ctx)) => Ok(o),
            why = &mut stop => Err(why),
        };
        let ev = ctx.evidence();
        let verdict = match &outcome {
            Err(why) => Verdict::untested(format!("stopped by {why}")),
            Ok(Err(_)) => Verdict::fail(format!("timed out after {:?}", cfg.deadline)),
            Ok(Ok(Err(e))) => Verdict::untested(format!("couldn't run: {e}")),
            Ok(Ok(Ok(()))) => checks::judge(def.name, &ev)
                .unwrap_or_else(|| Verdict::untested("no verdict for this check")),
        };
        let cost = cost_of(&ev);
        spent += cost;
        ctx.mark_started();
        report.checks.push(CheckReport {
            name: def.name.into(),
            proves: def.proves.into(),
            control: def.control.into(),
            verdict,
            cost_usd: cost,
            seconds: t.elapsed().as_secs_f64(),
            evidence: ev,
        });
        if let Err(why) = outcome {
            report.stopped = Some(why);
            break;
        }
    }

    report.cleanup = left.finish().await;
    let home = cfg
        .env_var("HOME")
        .map(|h| h.to_string_lossy().into_owned())
        .unwrap_or_default();
    let root = fs::canonicalize(&cfg.run_root).unwrap_or_else(|_| cfg.run_root.clone());
    let mut paths = vec![
        (run_dir.display().to_string(), "<RUN>"),
        (root.display().to_string(), "<RUN_ROOT>"),
        (cfg.run_root.display().to_string(), "<RUN_ROOT>"),
        (cfg.claude_home().display().to_string(), "<CLAUDE_HOME>"),
        (cfg.claude.display().to_string(), "<CLAUDE>"),
        (cfg.stub.first().cloned().unwrap_or_default(), "<STUB>"),
        (home.clone(), "<HOME>"),
    ];
    // Claude Code writes a path under the home folder as `~/…` too.
    if home.len() > 1 {
        let tilde: Vec<(String, &str)> = paths
            .iter()
            .filter_map(|(p, n)| {
                p.strip_prefix(home.as_str())
                    .filter(|rest| rest.is_empty() || rest.starts_with('/'))
                    .map(|rest| (format!("~{rest}"), *n))
            })
            .filter(|(t, _)| t.len() > 1)
            .collect();
        paths.extend(tilde);
    }
    for c in &mut report.checks {
        *c = scrub_report(c, &paths);
    }
    report.cost_usd = spent;
    report.seconds = started.elapsed().as_secs_f64();
    Ok(report)
}

fn skipped(def: &CheckDef, verdict: Verdict) -> CheckReport {
    CheckReport {
        name: def.name.into(),
        proves: def.proves.into(),
        control: def.control.into(),
        verdict,
        cost_usd: 0.0,
        seconds: 0.0,
        evidence: Evidence {
            check: def.name.into(),
            runs: Vec::new(),
        },
    }
}

/// A check's report with no path of the machine's and no real id, its verdict included.
fn scrub_report(c: &CheckReport, paths: &[(String, &str)]) -> CheckReport {
    // Only absolute paths: a bare `claude` would otherwise replace every word "claude".
    let paths: Vec<(String, &str)> = paths
        .iter()
        .filter(|(p, _)| p.len() > 1 && (p.starts_with('/') || p.starts_with("~/")))
        .cloned()
        .collect();
    let mut out = c.clone();
    out.verdict.why = evidence::scrub(&c.verdict.why, &paths);
    out.verdict.notes = c
        .verdict
        .notes
        .iter()
        .map(|n| evidence::scrub(n, &paths))
        .collect();
    let mut evidence = c.evidence.clone();
    evidence::drop_usage(&mut evidence);
    let text = serde_json::to_string(&evidence).unwrap_or_default();
    match serde_json::from_str(&evidence::scrub(&text, &paths)) {
        Ok(ev) => out.evidence = ev,
        // Never the unscrubbed evidence.
        Err(_) => {
            out.evidence = Evidence {
                check: c.name.clone(),
                runs: Vec::new(),
            };
            out.verdict
                .notes
                .push("the evidence was dropped: scrubbing it broke its JSON".into());
        }
    }
    out
}

/// Local Git version check, against Armageddon's minimum floor.
async fn git_check(git: &Path) -> GitReport {
    match crate::git::version::check(git).await {
        Ok(v) => GitReport {
            ok: true,
            version: Some(v.raw.clone()),
            message: format!("{v} (needs {}+)", crate::git::version::MIN_VERSION_STR),
        },
        Err(err) => GitReport {
            ok: false,
            version: match &err {
                crate::git::version::VersionError::TooOld(v) => Some(v.raw.clone()),
                _ => None,
            },
            message: err.to_string(),
        },
    }
}

/// `claude --version`, in the product's environment.
async fn claude_version(cfg: &ProbeConfig) -> Result<String, String> {
    let out = tokio::time::timeout(
        Duration::from_secs(30),
        tokio::process::Command::new(&cfg.claude)
            .arg("--version")
            .env_clear()
            .envs(clean_env(cfg.parent_env.iter().cloned()))
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| "`claude --version` took over 30 s".to_owned())?
    .map_err(|e| format!("{}: {e}", cfg.claude.display()))?;
    if !out.status.success() {
        return Err(format!("`claude --version` exited with {}", out.status));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// The prompt every probe session gets (`--append-system-prompt`).
const PROMPT: &str = "You are being run by Armageddon's doctor probe, a scripted test. Do \
exactly what each message asks, nothing more, and make no tool call it doesn't name.";

/// What a run has made so far that cleanup must remove, and the process groups it
/// started, which must end first.
#[derive(Default)]
struct Pending {
    made: Vec<cleanup::Made>,
    seeded: Vec<PathBuf>,
    groups: group::Started,
}

/// How long a claude the run started has, after SIGTERM, before SIGKILL.
const GROUP_GRACE: Duration = Duration::from_secs(3);

/// The run's folder and what it made under Claude Code's, and the claude processes it
/// started.
///
/// At the end, and when [`run_until`]'s stop fires, every group the run started is sent
/// SIGTERM, given the grace, then SIGKILL, and waited for; only then is anything removed,
/// so no claude still writes a transcript being removed. A group still there after that
/// leaves everything in place, and the cleanup report says so.
///
/// When the probe is dropped part way (the caller's own timeout), the same runs as a task
/// on the runtime it ran on, which must keep running for it to finish; outside a runtime,
/// it blocks in the drop.
struct Leftovers {
    projects: PathBuf,
    run_dir: PathBuf,
    pending: Arc<Mutex<Pending>>,
    grace: Duration,
    done: bool,
}

impl Leftovers {
    async fn finish(&mut self) -> CleanupReport {
        self.done = true;
        let left = group::end_all(&self.groups(), self.grace).await;
        clean(&self.projects, &self.run_dir, &self.pending, &left)
    }

    fn groups(&self) -> group::Started {
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .groups
            .clone()
    }
}

/// Removes what the run made, unless a group it started is still there.
fn clean(projects: &Path, run_dir: &Path, pending: &Mutex<Pending>, live: &[u32]) -> CleanupReport {
    if !live.is_empty() {
        return CleanupReport {
            problems: vec![format!(
                "a claude the probe started (process group {live:?}) didn't end, so \
                 nothing was removed"
            )],
            ..CleanupReport::default()
        };
    }
    let p = pending
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut r = cleanup::clean(projects, &p.made, &p.seeded);
    if let Err(e) = fs::remove_dir_all(run_dir) {
        r.problems.push(format!("{}: {e}", run_dir.display()));
    }
    r
}

impl Drop for Leftovers {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        let groups = self.groups();
        let (projects, run_dir, pending, grace) = (
            self.projects.clone(),
            self.run_dir.clone(),
            self.pending.clone(),
            self.grace,
        );
        match tokio::runtime::Handle::try_current() {
            Ok(rt) => {
                rt.spawn(async move {
                    let live = group::end_all(&groups, grace).await;
                    clean(&projects, &run_dir, &pending, &live);
                });
            }
            Err(_) => {
                let live = group::end_all_blocking(&groups, grace);
                clean(&projects, &run_dir, &pending, &live);
            }
        }
    }
}

/// One session or call a check made, for its evidence.
#[derive(Debug, Clone)]
struct RunRec {
    label: String,
    edit: Option<String>,
    expected: Vec<Expected>,
    /// The stem of its wire files.
    tap: String,
    facts: BTreeMap<String, Value>,
}

#[derive(Default)]
struct Record {
    runs: Vec<RunRec>,
    /// New sessions: (id, slug, tap stem).
    sessions: Vec<(String, String, String)>,
}

/// What a check works with.
pub(crate) struct Ctx {
    cfg: Arc<ProbeConfig>,
    /// `<run>/<check>`.
    pub dir: PathBuf,
    wire: PathBuf,
    rt: ClaudeRuntime,
    record: Mutex<Record>,
    pending: Arc<Mutex<Pending>>,
}

/// A session spec the check has prepared, with its list on disk.
pub(crate) struct Prepared {
    pub label: String,
    pub spec: SessionSpec,
    pub expected: Vec<Expected>,
}

/// How a turn ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TurnEnd {
    Result,
    Exited,
}

impl Ctx {
    fn new(
        cfg: Arc<ProbeConfig>,
        run_dir: &Path,
        check: &str,
        pending: Arc<Mutex<Pending>>,
    ) -> std::io::Result<Self> {
        let dir = run_dir.join(check);
        let wire = dir.join("wire");
        fs::create_dir_all(&wire)?;
        let groups = pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .groups
            .clone();
        let rt = ClaudeRuntime::new(cfg.claude.clone(), cfg.parent_env.clone())
            .with_grace(Duration::from_secs(3))
            .with_wire_log(wire.clone())
            .with_started(groups);
        Ok(Self {
            cfg,
            dir,
            wire,
            rt,
            record: Mutex::new(Record::default()),
            pending,
        })
    }

    fn rec(&self) -> std::sync::MutexGuard<'_, Record> {
        self.record
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn cfg(&self) -> &ProbeConfig {
        &self.cfg
    }

    /// A folder of the check's, made empty.
    pub fn folder(&self, name: &str) -> std::io::Result<PathBuf> {
        let d = self.dir.join(name);
        fs::create_dir_all(&d)?;
        Ok(fs::canonicalize(&d).unwrap_or(d))
    }

    /// A session of `kind` with `capability` in `cwd`, allowed exactly `expected`.
    pub fn prepare(
        &self,
        label: &str,
        kind: AgentKind,
        capability: SubagentCapability,
        cwd: &Path,
        expected: Vec<Expected>,
    ) -> std::io::Result<Prepared> {
        let list = self.dir.join(format!("{label}.list.json"));
        fs::write(
            &list,
            serde_json::to_vec_pretty(&expected).unwrap_or_default(),
        )?;
        let stub = &self.cfg.stub;
        let (program, base) = stub
            .split_first()
            .map(|(p, r)| (p.clone(), r.to_vec()))
            .unwrap_or_default();
        let mcp_log = self.dir.join(format!("{label}.mcp.jsonl"));
        let hook_log = self.dir.join(format!("{label}.hook.jsonl"));
        let mut mcp_args = base.clone();
        mcp_args.extend([
            "mcp".into(),
            "--role".into(),
            kind.as_str().into(),
            "--log".into(),
            mcp_log.display().to_string(),
        ]);
        // The stub's server holds no secret: its config is a file of the check's folder.
        let config = self.dir.join(format!("{label}.mcp-config.json"));
        let server = McpServer {
            command: program.clone(),
            args: mcp_args,
            env: Vec::new(),
        };
        fs::write(
            &config,
            canonical(&mcp_config(&server)).map_err(|e| std::io::Error::other(e.to_string()))?,
        )?;
        let mut hook = stub.clone();
        hook.extend([
            "hook".into(),
            "--list".into(),
            list.display().to_string(),
            "--log".into(),
            hook_log.display().to_string(),
        ]);
        let budget = Budget::usd(0.25).map_err(|e| std::io::Error::other(e.to_string()))?;
        Ok(Prepared {
            label: label.into(),
            spec: SessionSpec {
                disabled: vec![],
                ask_reads: false,
                kind,
                capability,
                id: SessionId::random(),
                cwd: cwd.to_owned(),
                model: Some(self.cfg.model.clone()),
                prompt: Some(PROMPT.into()),
                budget: Some(budget),
                mcp_config: std::path::absolute(&config)?,
                hook: Some(HookCommand { argv: hook }),
                write_dirs: Vec::new(),
                deny_read: Vec::new(),
                sandbox_dir: None,
                tool_policy: Default::default(),
                active_mcps: Vec::new(),
            },
            expected,
        })
    }

    fn register(&self, p: &Prepared, edit: Option<String>, tap: String, new_session: bool) {
        let mut r = self.rec();
        // A fact recorded before the session started made the run's record already.
        match r.runs.iter_mut().find(|x| x.label == p.label) {
            Some(x) => {
                if x.tap.is_empty() {
                    x.tap = tap.clone();
                }
                x.expected = p.expected.clone();
                if edit.is_some() {
                    x.edit = edit;
                }
            }
            None => r.runs.push(RunRec {
                label: p.label.clone(),
                edit,
                expected: p.expected.clone(),
                tap: tap.clone(),
                facts: BTreeMap::new(),
            }),
        }
        if new_session {
            let slug = cleanup::slug(&p.spec.cwd);
            self.pend().made.push(cleanup::Made {
                id: p.spec.id.to_string(),
                slug: slug.clone(),
                started: false,
            });
            r.sessions.push((p.spec.id.to_string(), slug, tap));
        }
    }

    /// Starts the session with the product's own runtime and flags.
    pub async fn start(&self, p: &Prepared) -> Result<SessionHandle, RuntimeError> {
        self.register(p, None, p.spec.id.to_string(), true);
        self.rt.start(p.spec.clone()).await
    }

    /// Resumes it, with the product's flags again (same wire files).
    pub async fn resume(&self, p: &Prepared) -> Result<SessionHandle, RuntimeError> {
        self.register(p, None, p.spec.id.to_string(), false);
        self.rt.resume(p.spec.clone()).await
    }

    /// A control: the product's command for `start`, changed by `edit`, which `what`
    /// describes for the evidence.
    pub async fn control(
        &self,
        p: &Prepared,
        start: Start,
        what: &str,
        edit: impl FnOnce(&mut LaunchSpec),
    ) -> Result<SessionHandle, RuntimeError> {
        let mut launch = self.rt.launch(&p.spec, start)?;
        edit(&mut launch);
        let tap = format!("{}.{}", p.spec.id, p.label);
        self.register(p, Some(what.into()), tap.clone(), start == Start::New);
        let wire = WireTap::open(&self.wire, &tap).map_err(RuntimeError::Spawn)?;
        session::spawn(
            &launch,
            self.rt.grace(),
            Some(wire),
            Some(&self.pend().groups.clone()),
        )
    }

    /// Records a fact on a run's evidence.
    pub fn fact(&self, label: &str, key: &str, value: Value) {
        let mut r = self.rec();
        if let Some(run) = r.runs.iter_mut().find(|x| x.label == label) {
            run.facts.insert(key.into(), value);
        } else {
            let mut facts = BTreeMap::new();
            facts.insert(key.into(), value);
            r.runs.push(RunRec {
                label: label.into(),
                edit: None,
                expected: Vec::new(),
                tap: String::new(),
                facts,
            });
        }
    }

    /// Records a file the check put under `<claude home>/projects`, for cleanup.
    pub fn seeded(&self, f: PathBuf) {
        self.pend().seeded.push(f);
    }

    /// Records a call's raw output as a run's evidence.
    pub fn record_call(
        &self,
        label: &str,
        edit: Option<&str>,
        stdout: &[u8],
        stderr: &[u8],
        code: Option<i32>,
    ) {
        let tap = format!("call.{label}");
        let _ = fs::write(self.wire.join(format!("{tap}.out.jsonl")), stdout);
        let _ = fs::write(self.wire.join(format!("{tap}.err.txt")), stderr);
        let mut r = self.rec();
        r.runs.push(RunRec {
            label: label.into(),
            edit: edit.map(str::to_owned),
            expected: Vec::new(),
            tap,
            facts: BTreeMap::from([("exit_code".to_owned(), serde_json::json!(code))]),
        });
    }

    fn evidence(&self) -> Evidence {
        let r = self.rec();
        // Partial-message events (`stream_event`) repeat what the full messages say: left out.
        let read = |p: PathBuf| -> Vec<String> {
            fs::read_to_string(p)
                .map(|s| {
                    s.lines()
                        .filter(|l| !l.starts_with(r#"{"type":"stream_event""#))
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default()
        };
        let json_lines = |p: PathBuf| -> Vec<Value> {
            read(p)
                .iter()
                .filter_map(|l| serde_json::from_str(l).ok())
                .collect()
        };
        let check = self
            .dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        Evidence {
            check,
            runs: r
                .runs
                .iter()
                .map(|x| RunEvidence {
                    label: x.label.clone(),
                    edit: x.edit.clone(),
                    expected: x.expected.clone(),
                    out: if x.tap.is_empty() {
                        Vec::new()
                    } else {
                        read(self.wire.join(format!("{}.out.jsonl", x.tap)))
                    },
                    sent: if x.tap.is_empty() {
                        Vec::new()
                    } else {
                        read(self.wire.join(format!("{}.in.jsonl", x.tap)))
                    },
                    stderr: if x.tap.is_empty() {
                        Vec::new()
                    } else {
                        read(self.wire.join(format!("{}.err.txt", x.tap)))
                    },
                    hook: json_lines(self.dir.join(format!("{}.hook.jsonl", x.label))),
                    mcp: json_lines(self.dir.join(format!("{}.mcp.jsonl", x.label))),
                    facts: x.facts.clone(),
                })
                .collect(),
        }
    }

    fn pend(&self) -> std::sync::MutexGuard<'_, Pending> {
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Marks the sessions that started (an init on their wire): their transcripts must be
    /// found at cleanup.
    fn mark_started(&self) {
        let started: Vec<String> = self
            .rec()
            .sessions
            .iter()
            .filter(|(_, _, tap)| {
                fs::read_to_string(self.wire.join(format!("{tap}.out.jsonl")))
                    .map(|s| s.lines().any(|l| l.contains(r#""subtype":"init""#)))
                    .unwrap_or(false)
            })
            .map(|(id, _, _)| id.clone())
            .collect();
        for m in &mut self.pend().made {
            if started.contains(&m.id) {
                m.started = true;
            }
        }
    }
}

/// Sends `message` and plays the host until the turn ends: a listed call that asks gets its
/// listed answer, anything else is denied.
pub(crate) async fn converse(
    h: &mut SessionHandle,
    expected: &[Expected],
    message: &str,
) -> Result<TurnEnd, RuntimeError> {
    h.send(message).await?;
    loop {
        let Some(e) = h.next_event().await else {
            return Ok(TurnEnd::Exited);
        };
        answer(h, expected, &e).await;
        match e {
            AgentEvent::Result(_) => return Ok(TurnEnd::Result),
            AgentEvent::Exited { .. } => return Ok(TurnEnd::Exited),
            _ => {}
        }
    }
}

/// The host's answer when `e` is a permission request: the listed answer for a listed call,
/// a deny for any other.
pub(crate) async fn answer(h: &mut SessionHandle, expected: &[Expected], e: &AgentEvent) {
    if let AgentEvent::PermissionRequest(p) = e {
        let a = match expect::find(expected, &p.tool_name, &p.input).map(|x| &x.answer) {
            Some(Answer::Allow) => PermissionAnswer::AllowOnce,
            Some(Answer::Deny(m)) => PermissionAnswer::Deny { message: m.clone() },
            None => PermissionAnswer::Deny {
                message: "Not on the probe's list.".into(),
            },
        };
        // A request withdrawn meanwhile is NotPending; the turn goes on.
        let _ = h.answer(&p.request_id, a).await;
    }
}

/// Ends a session cleanly: no more input, then its exit, or a stop after 30 s.
pub(crate) async fn finish(mut h: SessionHandle) {
    let _ = h.close_input().await;
    let drained = tokio::time::timeout(Duration::from_secs(30), async {
        while h.next_event().await.is_some() {}
    })
    .await;
    if drained.is_err() {
        let _ = h.stop().await;
    }
}

/// Removes flag `name` (and its value, if it takes one) from a command.
pub(crate) fn drop_flag(l: &mut LaunchSpec, name: &str, with_value: bool) {
    if let Some(i) = l.args.iter().position(|a| a == name) {
        l.args.remove(i);
        if with_value && i < l.args.len() {
            l.args.remove(i);
        }
    }
}

/// Changes the value of flag `name`.
pub(crate) fn set_flag(l: &mut LaunchSpec, name: &str, value: String) {
    if let Some(i) = l.args.iter().position(|a| a == name)
        && let Some(v) = l.args.get_mut(i + 1)
    {
        *v = value;
    }
}

/// The value of flag `name`.
pub(crate) fn flag(l: &LaunchSpec, name: &str) -> Option<String> {
    l.args
        .iter()
        .position(|a| a == name)
        .and_then(|i| l.args.get(i + 1))
        .cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_group_still_there_leaves_everything_in_place() {
        let tmp = tempfile::tempdir().unwrap();
        let (projects, run_dir) = (tmp.path().join("projects"), tmp.path().join("run"));
        let t = projects.join("-w").join("s1.jsonl");
        fs::create_dir_all(t.parent().unwrap()).unwrap();
        fs::write(&t, "{}").unwrap();
        fs::create_dir_all(&run_dir).unwrap();
        let pending = Mutex::new(Pending {
            made: vec![cleanup::Made {
                id: "s1".into(),
                slug: "-w".into(),
                started: true,
            }],
            ..Pending::default()
        });
        let r = clean(&projects, &run_dir, &pending, &[4242]);
        assert!(!r.ok());
        assert!(r.problems[0].contains("4242"), "{:?}", r.problems);
        assert!(t.exists() && run_dir.exists(), "nothing may be removed");
        let r = clean(&projects, &run_dir, &pending, &[]);
        assert!(r.ok(), "{r:?}");
        assert!(!t.exists() && !run_dir.exists());
    }

    #[test]
    fn a_stopped_probe_never_passes() {
        let mut r = Report {
            claude_version: Some("x".into()),
            git: None,
            model: "haiku".into(),
            checks: vec![CheckReport {
                name: "tools".into(),
                proves: String::new(),
                control: String::new(),
                verdict: Verdict::pass("ok"),
                cost_usd: 0.0,
                seconds: 0.0,
                evidence: Evidence::default(),
            }],
            cleanup: CleanupReport::default(),
            cost_usd: 0.0,
            seconds: 0.0,
            stopped: None,
        };
        assert!(r.passed());
        r.stopped = Some("SIGINT".into());
        assert!(!r.passed());
    }

    #[test]
    fn a_control_edits_flags_by_name() {
        let mut l = LaunchSpec {
            program: "claude".into(),
            args: [
                "-p",
                "--restricted",
                "--tools",
                "Read",
                "--settings",
                "{}",
                "--model",
                "m",
            ]
            .map(String::from)
            .into(),
            env: Vec::new(),
            cwd: PathBuf::from("/"),
        };
        drop_flag(&mut l, "--restricted", false);
        drop_flag(&mut l, "--tools", true);
        set_flag(&mut l, "--settings", "{\"a\":1}".into());
        assert_eq!(flag(&l, "--settings").as_deref(), Some("{\"a\":1}"));
        assert_eq!(l.args, ["-p", "--settings", "{\"a\":1}", "--model", "m"]);
        drop_flag(&mut l, "--absent", true);
        assert_eq!(l.args.len(), 5);
    }

    #[test]
    fn a_scrub_that_would_break_the_json_drops_the_evidence() {
        let c = CheckReport {
            name: "x".into(),
            proves: String::new(),
            control: String::new(),
            verdict: Verdict::pass("ran in /r/x\\"),
            cost_usd: 0.0,
            seconds: 0.0,
            evidence: Evidence {
                check: "x".into(),
                runs: vec![RunEvidence {
                    label: "product".into(),
                    // Serialised, this ends `/r/x\\"`: replacing the path leaves `\"`.
                    out: vec!["/r/x\\".into()],
                    ..RunEvidence::default()
                }],
            },
        };
        let s = scrub_report(&c, &[("/r/x\\".into(), "<RUN>")]);
        assert!(s.evidence.runs.is_empty(), "{:?}", s.evidence);
        assert_eq!(s.verdict.why, "ran in <RUN>");
        assert!(s.verdict.notes.iter().any(|n| n.contains("dropped")));
        // A path that leaves valid JSON keeps the evidence, scrubbed.
        let s = scrub_report(&c, &[("/r".into(), "<RUN>")]);
        assert_eq!(s.evidence.runs[0].out, ["<RUN>/x\\"]);
    }

    #[test]
    fn the_accounts_usage_never_leaves_the_run() {
        let usage = r#"{"type":"rate_limit_event","rate_limit_info":{"unifiedWindows":{"seven_day":{"utilization":0.29}},"usageScopes":{"others":{"264d05e766ec":{"utilization":0}}}},"uuid":"9d0f6a52-6c2e-4a54-9a43-3b8c4b6f5a10"}"#;
        let init = r#"{"type":"system","subtype":"init","session_id":"0f7ec2a3-5b1e-4f6a-8d2c-1a2b3c4d5e6f"}"#;
        let result = r#"{"type":"result","total_cost_usd":0.001}"#;
        let c = CheckReport {
            name: "x".into(),
            proves: String::new(),
            control: String::new(),
            verdict: Verdict::pass("ok"),
            cost_usd: 0.001,
            seconds: 1.0,
            evidence: Evidence {
                check: "x".into(),
                runs: vec![RunEvidence {
                    label: "product".into(),
                    out: vec![
                        init.into(),
                        usage.into(),
                        "not json".into(),
                        result.into(),
                        usage.into(),
                    ],
                    ..RunEvidence::default()
                }],
            },
        };
        let s = scrub_report(&c, &[]);
        let out = &s.evidence.runs[0].out;
        assert_eq!(out.len(), 3, "{out:?}");
        assert!(
            out.iter()
                .all(|l| !l.contains("rate_limit_event") && !l.contains("264d05e766ec"))
        );
        // The rest as before, its UUID scrubbed as the first one seen.
        assert_eq!(
            out[0],
            r#"{"type":"system","subtype":"init","session_id":"00000000-0000-4000-8000-000000000001"}"#
        );
        assert_eq!(out[1], "not json");
        assert_eq!(out[2], result);
    }

    #[test]
    fn a_check_costs_from_plus_zero() {
        let none = Evidence {
            check: "x".into(),
            runs: Vec::new(),
        };
        assert!(cost_of(&none).is_sign_positive());
        assert_eq!(format!("{:.4}", cost_of(&none)), "0.0000");
        let unpaid = Evidence {
            check: "x".into(),
            runs: vec![RunEvidence::default()],
        };
        assert!(cost_of(&unpaid).is_sign_positive());
    }
}
