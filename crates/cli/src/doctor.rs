//! `armctl doctor`: what this machine's Claude Code does with Armageddon's flags. `--probe`
//! runs live checks, which cost money; without it, doctor only says what it would check.

use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use armageddon_agents::model::Role;
use armageddon_agents::probe::{self, ProbeConfig, Report, Status};
use clap::Subcommand;

#[derive(Debug, clap::Args)]
#[command(args_conflicts_with_subcommands = true)]
pub struct Args {
    /// Run the live checks of the installed Claude Code. They spend money (about $0.10 on
    /// haiku) and leave nothing behind.
    #[arg(long)]
    probe: bool,
    /// Print the whole report, evidence included, as JSON.
    #[arg(long, requires = "probe")]
    json: bool,
    /// Run only these checks: `--only a,b`, or `--only a --only b`.
    #[arg(long, value_name = "CHECK", requires = "probe", value_delimiter = ',')]
    only: Vec<String>,
    /// Armageddon's data folder; the probe works in its `probe/` folder.
    #[arg(long, value_name = "DIR")]
    data_dir: Option<PathBuf>,
    /// The `claude` to test; by default the one on the PATH.
    #[arg(long, value_name = "PATH")]
    claude: Option<PathBuf>,
    /// The model the checks use.
    #[arg(long, default_value = "haiku")]
    model: String,
    /// Write each check's report and evidence, scrubbed, into this folder.
    #[arg(long, value_name = "DIR", requires = "probe")]
    evidence: Option<PathBuf>,
    /// The most the probe may spend, in dollars.
    #[arg(long, value_name = "USD", default_value_t = 1.0)]
    budget: f64,
    /// How long one check may take, in seconds.
    #[arg(long, value_name = "SECONDS", default_value_t = 240)]
    deadline: u64,
    #[command(subcommand)]
    stub: Option<Hidden>,
}

#[derive(Debug, Subcommand)]
enum Hidden {
    /// The probe's stand-ins for `armctl mcp` and `armctl hook`, which Claude Code runs.
    #[command(name = "probe-stub", hide = true)]
    ProbeStub {
        #[command(subcommand)]
        what: Stub,
    },
}

#[derive(Debug, Subcommand)]
enum Stub {
    Mcp {
        #[arg(long)]
        role: String,
        #[arg(long)]
        log: PathBuf,
    },
    Hook {
        #[arg(long)]
        list: PathBuf,
        #[arg(long)]
        log: PathBuf,
    },
}

pub fn run(args: Args) -> ExitCode {
    if let Some(Hidden::ProbeStub { what }) = args.stub {
        return stub(what);
    }
    if !args.probe {
        print!("{}", plan());
        return ExitCode::SUCCESS;
    }
    let env: Vec<(OsString, OsString)> = std::env::vars_os().collect();
    let Some(data_dir) = args.data_dir.clone().or_else(|| default_data_dir(&env)) else {
        eprintln!("armctl: no data folder: set HOME or pass --data-dir");
        return ExitCode::from(2);
    };
    let exe = match std::env::current_exe() {
        Ok(e) => e,
        Err(e) => {
            eprintln!("armctl: can't find its own program: {e}");
            return ExitCode::from(2);
        }
    };
    let claude = args
        .claude
        .clone()
        .or_else(|| find_on_path(&env, "claude"))
        .unwrap_or_else(|| PathBuf::from("claude"));
    let mut cfg = ProbeConfig::new(
        claude,
        env,
        data_dir.join("probe"),
        vec![
            exe.display().to_string(),
            "doctor".into(),
            "probe-stub".into(),
        ],
    );
    cfg.model = args.model.clone();
    cfg.only = args.only.clone();
    cfg.budget_usd = args.budget;
    cfg.deadline = Duration::from_secs(args.deadline);
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("armctl: {e}");
            return ExitCode::from(2);
        }
    };
    let report = rt.block_on(async {
        // Watched from before anything starts: a signal then stops the probe, which ends its
        // claude processes and cleans up, instead of ending armctl on the spot.
        let stop = stop_signals().map_err(|e| format!("can't watch for signals: {e}"))?;
        probe::run_until(cfg, stop).await.map_err(|e| e.to_string())
    });
    let report = match report {
        Ok(r) => r,
        Err(e) => {
            eprintln!("armctl: {e}");
            return ExitCode::from(2);
        }
    };
    if let Some(dir) = &args.evidence
        && let Err(e) = write_evidence(dir, &report)
    {
        eprintln!(
            "armctl: couldn't write the evidence to {}: {e}",
            dir.display()
        );
    }
    if args.json {
        match serde_json::to_string_pretty(&report) {
            Ok(j) => println!("{j}"),
            Err(e) => eprintln!("armctl: {e}"),
        }
    } else {
        print!("{}", lines(&report));
    }
    exit_code(&report)
}

fn stub(what: Stub) -> ExitCode {
    let r = match what {
        Stub::Mcp { role, log } => match Role::ALL.iter().find(|r| r.as_str() == role) {
            Some(r) => probe::stub::serve_mcp(*r, &log),
            None => {
                eprintln!("armctl: no role {role}");
                return ExitCode::from(2);
            }
        },
        Stub::Hook { list, log } => probe::stub::hook(&list, &log),
    };
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("armctl: {e}");
            ExitCode::FAILURE
        }
    }
}

/// The signals that stop the probe, by name and number.
const STOP_SIGNALS: [(&str, u8); 3] = [("SIGHUP", 1), ("SIGINT", 2), ("SIGTERM", 15)];

/// Finishes with the name of the first of SIGINT, SIGTERM or SIGHUP to arrive. Their
/// handlers are in place once this returns.
fn stop_signals() -> std::io::Result<impl std::future::Future<Output = String>> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut hup = signal(SignalKind::hangup())?;
    let mut int = signal(SignalKind::interrupt())?;
    let mut term = signal(SignalKind::terminate())?;
    Ok(async move {
        let name = tokio::select! {
            _ = hup.recv() => "SIGHUP",
            _ = int.recv() => "SIGINT",
            _ = term.recv() => "SIGTERM",
        };
        name.to_owned()
    })
}

/// 0 only when every check passed and nothing was left behind; 128 + the signal's number
/// when one stopped it.
pub fn exit_code(report: &Report) -> ExitCode {
    if let Some(why) = &report.stopped {
        return STOP_SIGNALS
            .iter()
            .find(|(name, _)| name == why)
            .map_or(ExitCode::FAILURE, |(_, n)| ExitCode::from(128 + n));
    }
    if report.passed() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// What doctor would check, without spending anything.
fn plan() -> String {
    let mut out = String::from(
        "armctl doctor --probe checks the installed Claude Code with Armageddon's own flags.\n\
         It runs short sessions on the model you choose (haiku by default, about $0.10 in all),\n\
         and removes its folders and transcripts afterwards. The checks:\n",
    );
    for (name, proves) in probe::check_names().iter().zip(probe::check_proves()) {
        let _ = writeln!(out, "  {name:<18}{proves}");
    }
    out
}

/// The report as a person reads it: one line per check, then cleanup and the total.
pub fn lines(r: &Report) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{} · {}",
        r.claude_version.as_deref().unwrap_or("claude didn't run"),
        r.model
    );
    for c in &r.checks {
        let status = match c.verdict.status {
            Status::Pass => "pass",
            Status::Fail => "FAIL",
            Status::Untested => "untested",
        };
        let _ = writeln!(
            out,
            "{status:<9}{:<18}{}  ${:.4}  {:.0}s",
            c.name, c.verdict.why, c.cost_usd, c.seconds
        );
        for n in &c.verdict.notes {
            let _ = writeln!(out, "{:<27}{n}", "");
        }
    }
    if let Some(why) = &r.stopped {
        let _ = writeln!(
            out,
            "{:<27}by {why}; the checks after it didn't run",
            "stopped"
        );
    }
    let cleanup = if r.cleanup.ok() {
        format!(
            "ok, {} transcript(s) and {} file(s) removed",
            r.cleanup.transcripts_removed, r.cleanup.files_removed
        )
    } else {
        format!("FAIL {}", r.cleanup.problems.join("; "))
    };
    let _ = writeln!(out, "{:<27}{cleanup}", "cleanup");
    let passed = r
        .checks
        .iter()
        .filter(|c| c.verdict.status == Status::Pass)
        .count();
    let _ = writeln!(
        out,
        "{:<27}{passed} of {} passed  ${:.4}  {:.0}s",
        "total",
        r.checks.len(),
        r.cost_usd,
        r.seconds
    );
    out
}

fn write_evidence(dir: &Path, r: &Report) -> std::io::Result<()> {
    fs::create_dir_all(dir)?;
    for c in &r.checks {
        let text = serde_json::to_string_pretty(c).map_err(std::io::Error::other)?;
        fs::write(dir.join(format!("{}.json", c.name)), text + "\n")?;
    }
    Ok(())
}

fn var<'a>(env: &'a [(OsString, OsString)], name: &str) -> Option<&'a OsString> {
    env.iter()
        .find(|(k, v)| k == name && !v.is_empty())
        .map(|(_, v)| v)
}

/// `$XDG_DATA_HOME/armageddon`, else `~/.local/share/armageddon`; on macOS
/// `~/Library/Application Support/Armageddon`. M2-service's config will own this.
fn default_data_dir(env: &[(OsString, OsString)]) -> Option<PathBuf> {
    let home = var(env, "HOME").map(PathBuf::from);
    if cfg!(target_os = "macos") {
        return home.map(|h| h.join("Library/Application Support/Armageddon"));
    }
    match var(env, "XDG_DATA_HOME") {
        Some(x) => Some(PathBuf::from(x).join("armageddon")),
        None => home.map(|h| h.join(".local/share/armageddon")),
    }
}

fn find_on_path(env: &[(OsString, OsString)], program: &str) -> Option<PathBuf> {
    std::env::split_paths(var(env, "PATH")?)
        .map(|d| d.join(program))
        .find(|p| p.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;
    use armageddon_agents::probe::{CheckReport, CleanupReport, Evidence, Verdict};
    use clap::Parser;

    #[derive(Debug, Parser)]
    struct Cli {
        #[command(flatten)]
        args: Args,
    }

    fn parse(argv: &[&str]) -> Result<Args, clap::Error> {
        Cli::try_parse_from(std::iter::once("doctor").chain(argv.iter().copied())).map(|c| c.args)
    }

    fn report(statuses: &[Status], cleanup_ok: bool) -> Report {
        Report {
            claude_version: Some("2.1.348 (Claude Code)".into()),
            model: "haiku".into(),
            checks: statuses
                .iter()
                .enumerate()
                .map(|(i, s)| CheckReport {
                    name: format!("c{i}"),
                    proves: String::new(),
                    control: String::new(),
                    verdict: Verdict {
                        status: *s,
                        why: format!("why {i}"),
                        notes: vec![],
                    },
                    cost_usd: 0.01,
                    seconds: 2.0,
                    evidence: Evidence::default(),
                })
                .collect(),
            cleanup: CleanupReport {
                problems: if cleanup_ok {
                    vec![]
                } else {
                    vec!["no transcript at x".into()]
                },
                ..CleanupReport::default()
            },
            cost_usd: 0.01 * statuses.len() as f64,
            seconds: 9.0,
            stopped: None,
        }
    }

    #[test]
    fn arguments() {
        let a = parse(&["--probe", "--json", "--only", "tools", "--only", "mcp"]).unwrap();
        assert!(a.probe && a.json);
        assert_eq!(a.only, ["tools", "mcp"]);
        let a = parse(&["--probe", "--only", "endpoint,fence"]).unwrap();
        assert_eq!(a.only, ["endpoint", "fence"]);
        let a = parse(&["--probe", "--only", "endpoint,fence", "--only", "tools"]).unwrap();
        assert_eq!(a.only, ["endpoint", "fence", "tools"]);
        assert_eq!(a.model, "haiku");
        assert!(parse(&["--json"]).is_err(), "--json needs --probe");
        let a = parse(&["probe-stub", "hook", "--list", "l", "--log", "g"]).unwrap();
        assert!(matches!(
            a.stub,
            Some(Hidden::ProbeStub {
                what: Stub::Hook { .. }
            })
        ));
    }

    #[test]
    fn only_a_full_pass_exits_zero() {
        assert_eq!(
            exit_code(&report(&[Status::Pass, Status::Pass], true)),
            ExitCode::SUCCESS
        );
        for (s, clean) in [
            (&[Status::Pass, Status::Untested][..], true),
            (&[Status::Fail][..], true),
            (&[Status::Pass][..], false),
            (&[][..], true),
        ] {
            assert_eq!(
                exit_code(&report(s, clean)),
                ExitCode::FAILURE,
                "{s:?} {clean}"
            );
        }
        // Stopped by a signal: 128 + its number, even when what ran passed.
        let mut r = report(&[Status::Pass], true);
        for (name, code) in [("SIGHUP", 129), ("SIGINT", 130), ("SIGTERM", 143)] {
            r.stopped = Some(name.into());
            assert_eq!(exit_code(&r), ExitCode::from(code), "{name}");
        }
    }

    #[test]
    fn one_line_per_check_then_cleanup_and_total() {
        let mut r = report(&[Status::Pass, Status::Fail], true);
        r.checks[1].verdict.notes.push("a note".into());
        let text = lines(&r);
        assert_eq!(
            text,
            "2.1.348 (Claude Code) · haiku\n\
             pass     c0                why 0  $0.0100  2s\n\
             FAIL     c1                why 1  $0.0100  2s\n\
             \x20                          a note\n\
             cleanup                    ok, 0 transcript(s) and 0 file(s) removed\n\
             total                      1 of 2 passed  $0.0200  9s\n"
        );
        r.stopped = Some("SIGINT".into());
        assert!(
            lines(&r).contains(
                "stopped                    by SIGINT; the checks after it didn't run\n\
                 cleanup"
            ),
            "{}",
            lines(&r)
        );
    }

    #[test]
    fn the_data_folder() {
        let env = |pairs: &[(&str, &str)]| -> Vec<(OsString, OsString)> {
            pairs.iter().map(|(k, v)| (k.into(), v.into())).collect()
        };
        if cfg!(target_os = "macos") {
            assert_eq!(
                default_data_dir(&env(&[("HOME", "/h")])),
                Some(PathBuf::from("/h/Library/Application Support/Armageddon"))
            );
        } else {
            assert_eq!(
                default_data_dir(&env(&[("HOME", "/h"), ("XDG_DATA_HOME", "/x")])),
                Some(PathBuf::from("/x/armageddon"))
            );
            assert_eq!(
                default_data_dir(&env(&[("HOME", "/h"), ("XDG_DATA_HOME", "")])),
                Some(PathBuf::from("/h/.local/share/armageddon"))
            );
        }
        assert_eq!(default_data_dir(&env(&[])), None);
    }
}
