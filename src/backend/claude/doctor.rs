//! `armageddon doctor`: what this machine's Claude Code does with Armageddon's flags. `--probe`
//! runs live checks, which cost money; without it, doctor only says what it would check.

use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use armageddon_agents::model::{AgentKind, SubagentCapability};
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
    /// The `git` to test against Armageddon's minimum version; by default `/usr/bin/git`.
    #[arg(long, value_name = "PATH")]
    git: Option<PathBuf>,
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
    /// The probe's stand-ins for `armageddon mcp` and `armageddon hook`, which Claude Code runs.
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
    let env: Vec<(OsString, OsString)> = std::env::vars_os().collect();
    let width = terminal_width(&env);
    if !args.probe {
        print!("{}", plan(width));
        return ExitCode::SUCCESS;
    }
    let Some(data_dir) = args.data_dir.clone().or_else(|| default_data_dir(&env)) else {
        eprintln!("armageddon: no data folder: set HOME or pass --data-dir");
        return ExitCode::from(2);
    };
    let exe = match std::env::current_exe() {
        Ok(e) => e,
        Err(e) => {
            eprintln!("armageddon: can't find its own program: {e}");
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
    if let Some(git) = &args.git {
        cfg.git = git.clone();
    }
    cfg.model = args.model.clone();
    cfg.only = only(&args.only);
    cfg.budget_usd = args.budget;
    cfg.deadline = Duration::from_secs(args.deadline);
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("armageddon: {e}");
            return ExitCode::from(2);
        }
    };
    let report = rt.block_on(async {
        // Watched from before anything starts: a signal then stops the probe, which ends its
        // claude processes and cleans up, instead of ending armageddon on the spot.
        let stop = stop_signals().map_err(|e| format!("can't watch for signals: {e}"))?;
        probe::run_until(cfg, stop).await.map_err(|e| e.to_string())
    });
    let report = match report {
        Ok(r) => r,
        Err(e) => {
            eprintln!("armageddon: {e}");
            return ExitCode::from(2);
        }
    };
    if let Some(dir) = &args.evidence
        && let Err(e) = write_evidence(dir, &report)
    {
        eprintln!(
            "armageddon: couldn't write the evidence to {}: {e}",
            dir.display()
        );
    }
    if args.json {
        match serde_json::to_string_pretty(&report) {
            Ok(j) => println!("{j}"),
            Err(e) => eprintln!("armageddon: {e}"),
        }
    } else {
        print!("{}", lines(&report, width));
    }
    exit_code(&report)
}

fn stub(what: Stub) -> ExitCode {
    let r = match what {
        Stub::Mcp { role, log } => match AgentKind::ALL.iter().find(|r| r.as_str() == role) {
            Some(r) => probe::stub::serve_mcp(*r, SubagentCapability::ReadOnly, &log),
            None => {
                eprintln!("armageddon: no role {role}");
                return ExitCode::from(2);
            }
        },
        Stub::Hook { list, log } => probe::stub::hook(&list, &log),
    };
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("armageddon: {e}");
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

/// The checks `--only` names, each trimmed, the empty ones dropped: `--only "tools, mcp"`
/// and `--only tools,,mcp` name two. An `--only` that names none keeps one empty name, which
/// the probe refuses as no check, rather than running them all.
fn only(given: &[String]) -> Vec<String> {
    let names: Vec<String> = given
        .iter()
        .map(|n| n.trim())
        .filter(|n| !n.is_empty())
        .map(str::to_owned)
        .collect();
    if names.is_empty() && !given.is_empty() {
        return vec![String::new()];
    }
    names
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

/// Where the report's text starts: the status (9) and the check's name (18).
const TEXT_AT: usize = 27;
/// Where the plan's text starts: two spaces and the check's name (18).
const PLAN_AT: usize = 20;
/// The narrowest text column: a narrower terminal gets lines a little wider than itself.
const MIN_TEXT: usize = 20;

/// The width to wrap the report at: `None` when stdout isn't a terminal (a pipe or a file
/// keeps whole lines, for grep).
fn terminal_width(env: &[(OsString, OsString)]) -> Option<usize> {
    use std::io::IsTerminal as _;
    if !std::io::stdout().is_terminal() {
        return None;
    }
    let columns = var(env, "COLUMNS").and_then(|c| c.to_str());
    Some(width_from(terminal_columns(), columns))
}

/// The terminal's columns, then `COLUMNS`, then 80. A failed ioctl and a 0 (some terminals
/// answer 0×0) both mean the terminal didn't say.
fn width_from(ioctl: Option<u16>, columns: Option<&str>) -> usize {
    ioctl
        .filter(|&c| c > 0)
        .map(usize::from)
        .or_else(|| {
            columns
                .and_then(|c| c.trim().parse::<usize>().ok())
                .filter(|&c| c > 0)
        })
        .unwrap_or(80)
}

/// The columns stdout's terminal says it has, if it answers.
#[allow(unsafe_code)]
fn terminal_columns() -> Option<u16> {
    let mut size = libc::winsize {
        ws_row: 0,
        ws_col: 0,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: TIOCGWINSZ writes one `winsize` into `size`, which is ours and lives across the
    // call; fd 1 is only queried.
    let r = unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &raw mut size) };
    (r == 0).then_some(size.ws_col)
}

/// `text` as lines: each line break of its own (`\n`, `\r\n` or `\r`) starts one, and
/// empty ones are dropped. With a width, each is also wrapped at spaces, the first line to
/// `first` and the rest to `rest`, and a word longer than its line is cut. Widths are counted
/// in chars, as `one_line` counts them, not terminal cells.
fn wrap(text: &str, widths: Option<(usize, usize)>) -> Vec<String> {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let paragraphs = text.split('\n').filter(|p| !p.trim().is_empty());
    let Some((first, rest)) = widths else {
        return paragraphs.map(str::to_owned).collect();
    };
    let mut out: Vec<String> = Vec::new();
    for p in paragraphs {
        let mut line = String::new();
        for word in p.split(' ').filter(|w| !w.is_empty()) {
            let room = |out: &Vec<String>| if out.is_empty() { first } else { rest }.max(1);
            let (len, word_len) = (line.chars().count(), word.chars().count());
            if len > 0 && len + 1 + word_len <= room(&out) {
                line.push(' ');
                line.push_str(word);
                continue;
            }
            if len > 0 || (out.is_empty() && word_len > first && word_len <= rest) {
                out.push(std::mem::take(&mut line));
            }
            // A word longer than its line is cut at the line.
            let mut chars: Vec<char> = word.chars().collect();
            while chars.len() > room(&out) {
                let tail = chars.split_off(room(&out));
                out.push(chars.into_iter().collect());
                chars = tail;
            }
            line = chars.into_iter().collect();
        }
        if !line.is_empty() {
            out.push(line);
        }
    }
    out
}

/// Writes `text` from column `at`: its first line after `lead` (padded to `at`) and `tail`,
/// the rest under it. With a width, every line fits it, `tail` included, when the text column
/// is at least [`MIN_TEXT`].
fn column(out: &mut String, lead: &str, at: usize, text: &str, tail: &str, width: Option<usize>) {
    let lead = format!("{lead:<at$}");
    let at = lead.chars().count();
    let widths = width.map(|w| {
        let rest = w.saturating_sub(at).max(MIN_TEXT);
        (rest.saturating_sub(tail.chars().count()), rest)
    });
    let mut lines = wrap(text, widths).into_iter();
    let first = lines.next().unwrap_or_default();
    let _ = writeln!(out, "{lead}{first}{tail}");
    for l in lines {
        let _ = writeln!(out, "{:at$}{l}", "");
    }
}

/// What doctor would check, without spending anything.
fn plan(width: Option<usize>) -> String {
    const INTRO: &str = "armageddon doctor --probe checks the installed Claude Code with Armageddon's own flags.\n\
         It runs short sessions on the model you choose (haiku by default, about $0.10 in all),\n\
         and removes its folders and transcripts afterwards. The checks:";
    let mut out = String::new();
    match width {
        None => {
            let _ = writeln!(out, "{INTRO}");
        }
        Some(_) => column(&mut out, "", 0, &INTRO.replace('\n', " "), "", width),
    }
    column(
        &mut out,
        "  git",
        PLAN_AT,
        &format!(
            "/usr/bin/git is {} or newer (for local git.push)",
            armageddon_agents::git::version::MIN_VERSION_STR
        ),
        "",
        width,
    );
    for (name, proves) in probe::check_names().iter().zip(probe::check_proves()) {
        column(&mut out, &format!("  {name}"), PLAN_AT, proves, "", width);
    }
    out
}

/// The report as a person reads it: a check, its notes under it, then cleanup and the total.
/// In a terminal (`width`), each text wraps in its column, a check's cost and time on its
/// first line; in a pipe, each check is one line. A line break in a text starts a line at the
/// text column either way.
pub fn lines(r: &Report, width: Option<usize>) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{} · {}",
        r.claude_version.as_deref().unwrap_or("claude didn't run"),
        r.model
    );
    if let Some(git) = &r.git {
        let status = if git.ok { "pass" } else { "FAIL" };
        let lead = format!("{status:<9}git");
        column(&mut out, &lead, TEXT_AT, &git.message, "", width);
    }
    for c in &r.checks {
        let status = match c.verdict.status {
            Status::Pass => "pass",
            Status::Fail => "FAIL",
            Status::Untested => "untested",
        };
        // A check stopped or skipped before anything it ran was priced shows no cost.
        let tail = if c.verdict.status == Status::Untested && !c.priced() {
            format!("  {:.0}s", c.seconds)
        } else {
            format!("  ${:.4}  {:.0}s", c.cost_usd, c.seconds)
        };
        let lead = format!("{status:<9}{}", c.name);
        column(&mut out, &lead, TEXT_AT, &c.verdict.why, &tail, width);
        for n in &c.verdict.notes {
            column(&mut out, "", TEXT_AT, n, "", width);
        }
    }
    if let Some(why) = &r.stopped {
        let text = format!("by {why}; the checks after it didn't run");
        column(&mut out, "stopped", TEXT_AT, &text, "", width);
    }
    let cleanup = if r.cleanup.ok() {
        format!(
            "ok, {} transcript(s) and {} file(s) removed",
            r.cleanup.transcripts_removed, r.cleanup.files_removed
        )
    } else {
        format!("FAIL {}", r.cleanup.problems.join("; "))
    };
    column(&mut out, "cleanup", TEXT_AT, &cleanup, "", width);
    let passed = r
        .checks
        .iter()
        .filter(|c| c.verdict.status == Status::Pass)
        .count();
    let total = format!("{passed} of {} passed", r.checks.len());
    let tail = format!("  ${:.4}  {:.0}s", r.cost_usd, r.seconds);
    column(&mut out, "total", TEXT_AT, &total, &tail, width);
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
            git: None,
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
        for given in ["tools, mcp", "tools,,mcp", " tools ,mcp,", ",tools,  ,mcp"] {
            let a = parse(&["--probe", "--only", given]).unwrap();
            assert_eq!(only(&a.only), ["tools", "mcp"], "{given:?}");
        }
        let a = parse(&["--probe", "--only", "tools", "--only", " "]).unwrap();
        assert_eq!(only(&a.only), ["tools"]);
        // Naming none runs none: the probe refuses the empty name.
        let a = parse(&["--probe", "--only", " , "]).unwrap();
        assert_eq!(only(&a.only), [""]);
        assert!(only(&[]).is_empty());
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
        let text = lines(&r, None);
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
            lines(&r, None).contains(
                "stopped                    by SIGINT; the checks after it didn't run\n\
                 cleanup"
            ),
            "{}",
            lines(&r, None)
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

    /// The recorded probe checks present in `fixtures/probe`, in check order.
    fn recorded() -> Report {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("crates/agents/tests/fixtures/probe");
        let checks: Vec<CheckReport> = probe::check_names()
            .iter()
            .filter_map(|n| {
                let path = dir.join(format!("{n}.json"));
                let text = fs::read_to_string(&path).ok()?;
                Some(serde_json::from_str(&text).unwrap())
            })
            .collect();
        Report {
            claude_version: Some("2.1.348 (Claude Code)".into()),
            git: None,
            model: "haiku".into(),
            cost_usd: checks.iter().map(|c| c.cost_usd).fold(0.0, |a, c| a + c),
            checks,
            cleanup: CleanupReport::default(),
            seconds: 178.0,
            stopped: None,
        }
    }

    fn words(text: &str) -> Vec<&str> {
        text.split_whitespace().collect()
    }

    /// The text after column 27 of each line from `from` (a check's first line) to the line
    /// before the next that doesn't start with 27 spaces, the first line's tail cut off.
    fn texts_from<'a>(lines: &[&'a str], from: usize, tail: &str) -> Vec<&'a str> {
        let mut out = vec![
            lines[from]
                .get(TEXT_AT..)
                .unwrap()
                .strip_suffix(tail)
                .unwrap(),
        ];
        for l in &lines[from + 1..] {
            match l.strip_prefix(&" ".repeat(TEXT_AT)) {
                Some(t) => out.push(t),
                None => break,
            }
        }
        out
    }

    #[test]
    fn in_a_terminal_each_text_wraps_in_its_column_with_cost_and_time_on_the_first_line() {
        let r = recorded();
        for width in [80, 200] {
            let text = lines(&r, Some(width));
            let lines: Vec<&str> = text.lines().collect();
            for l in &lines {
                assert!(l.chars().count() <= width, "{width}: {l:?}");
            }
            for c in &r.checks {
                let tail = format!("  ${:.4}  {:.0}s", c.cost_usd, c.seconds);
                let at = lines
                    .iter()
                    .position(|l| l.starts_with(&format!("pass     {:<18}", c.name)))
                    .unwrap_or_else(|| panic!("{width}: no line for {}", c.name));
                assert!(lines[at].ends_with(&tail), "{width}: {:?}", lines[at]);
                // The why and then each note, word for word: nothing cut or lost.
                let got = texts_from(&lines, at, &tail).join(" ");
                let mut want = c.verdict.why.clone();
                for n in &c.verdict.notes {
                    want.push(' ');
                    want.push_str(n);
                }
                assert_eq!(words(&got), words(&want), "{width}: {}", c.name);
            }
        }
        // At 80, QA's long lines wrap: no line starts a word back at column 0.
        let at_80 = lines(&r, Some(80));
        assert!(at_80.lines().count() > 33);
        for l in at_80.lines().skip(1) {
            let first = l.split(' ').next().unwrap();
            assert!(["pass", "cleanup", "total", ""].contains(&first), "{l:?}");
        }
    }

    #[test]
    fn in_a_pipe_each_check_is_one_line_as_before() {
        let r = recorded();
        let text = lines(&r, None);
        for c in &r.checks {
            let line = format!(
                "pass     {:<18}{}  ${:.4}  {:.0}s\n",
                c.name, c.verdict.why, c.cost_usd, c.seconds
            );
            assert!(text.contains(&line), "{line:?}");
        }
        for l in text.lines().skip(1) {
            let first = l.split(' ').next().unwrap();
            assert!(["pass", "cleanup", "total", ""].contains(&first), "{l:?}");
        }
    }

    #[test]
    fn a_line_break_in_a_note_starts_at_the_text_column_in_a_pipe_and_a_terminal() {
        let r = recorded();
        let ln = "ln: failed to create hard link";
        for width in [None, Some(80)] {
            let text = lines(&r, width);
            let line = text.lines().find(|l| l.contains(ln)).unwrap();
            assert!(
                line.starts_with(&format!("{:27}{ln}", "")),
                "{width:?}: {line:?}"
            );
        }
        // An agent's notes are the model's own text: a reply with line breaks of either kind.
        let mut r = report(&[Status::Pass], true);
        r.checks[0]
            .verdict
            .notes
            .push("reply: Hi Dana,\nI'll look at PAY-42 today.\r\nThanks!\rZed".into());
        for width in [None, Some(80)] {
            let text = lines(&r, width);
            for part in [
                "reply: Hi Dana,",
                "I'll look at PAY-42 today.",
                "Thanks!",
                "Zed",
            ] {
                let want = format!("\n{:27}{part}\n", "");
                assert!(text.contains(&want), "{width:?}: {part:?} in {text}");
            }
            assert!(!text.contains('\r'), "{width:?}");
        }
    }

    #[test]
    fn a_word_longer_than_the_column_is_cut_at_it_and_no_other_is() {
        let long = "x".repeat(45);
        let lines = wrap(&format!("ab {long} cd"), Some((10, 20)));
        assert_eq!(
            lines,
            [
                "ab",
                &"x".repeat(20),
                &"x".repeat(20),
                &format!("{} cd", "x".repeat(5))
            ]
            .map(str::to_owned)
        );
        // A first word too long for the first line but not for the column moves down whole.
        assert_eq!(
            wrap("abcdefghijkl mn", Some((10, 20))),
            ["", "abcdefghijkl mn"].map(str::to_owned)
        );
        assert_eq!(wrap("", Some((10, 20))), Vec::<String>::new());
    }

    #[test]
    fn the_terminals_width_then_columns_then_80() {
        assert_eq!(width_from(Some(132), Some("90")), 132);
        // Failed, or a terminal that says 0×0.
        assert_eq!(width_from(None, Some("90")), 90);
        assert_eq!(width_from(Some(0), Some(" 90 ")), 90);
        assert_eq!(width_from(Some(0), None), 80);
        assert_eq!(width_from(None, Some("wide")), 80);
        assert_eq!(width_from(None, Some("0")), 80);
        assert_eq!(width_from(None, None), 80);
    }

    #[test]
    fn a_narrow_terminal_keeps_a_text_column_of_twenty() {
        let r = recorded();
        // At 30 columns the text column is still twenty: used to the full, not cut to three.
        let widest = |text: &str| text.lines().skip(1).map(|l| l.chars().count()).max();
        let report = lines(&r, Some(30));
        assert_eq!(widest(&report), Some(TEXT_AT + MIN_TEXT), "{report}");
        let plan = plan(Some(30));
        assert_eq!(widest(&plan), Some(PLAN_AT + MIN_TEXT), "{plan}");
    }

    #[test]
    fn an_untested_check_that_was_never_priced_shows_no_cost() {
        let mut r = report(&[Status::Pass, Status::Untested], true);
        r.checks[1].verdict.why = "stopped by SIGINT".into();
        r.checks[1].cost_usd = 0.0;
        r.checks[1].seconds = 1.0;
        let text = lines(&r, None);
        assert!(
            text.contains("\nuntested c1                stopped by SIGINT  1s\n"),
            "{text}"
        );
        // One that got a result keeps its cost, whatever it is.
        r.checks[1]
            .evidence
            .runs
            .push(armageddon_agents::probe::RunEvidence {
                label: "product".into(),
                out: vec![r#"{"type":"result","total_cost_usd":0}"#.into()],
                ..Default::default()
            });
        assert!(
            lines(&r, None).contains("stopped by SIGINT  $0.0000  1s\n"),
            "{}",
            lines(&r, None)
        );
        // So does one priced by an inference's fact.
        r.checks[1].evidence.runs[0].out.clear();
        r.checks[1].evidence.runs[0]
            .facts
            .insert("cost_usd".into(), serde_json::json!(0.0));
        assert!(
            lines(&r, None).contains("stopped by SIGINT  $0.0000  1s\n"),
            "{}",
            lines(&r, None)
        );
        // A pass with no evidence keeps it too.
        assert!(lines(&r, None).contains("pass     c0                why 0  $0.0100  2s\n"));
    }

    #[test]
    fn the_plan_wraps_in_a_terminal_and_is_one_line_a_check_in_a_pipe() {
        let piped = plan(None);
        assert!(
            piped.contains(
                "  git               /usr/bin/git is 2.32.0 or newer (for local git.push)\n"
            ),
            "{piped}"
        );
        for (name, proves) in probe::check_names().iter().zip(probe::check_proves()) {
            assert!(piped.contains(&format!("  {name:<18}{proves}\n")), "{name}");
        }
        let at_80 = plan(Some(80));
        for l in at_80.lines() {
            assert!(l.chars().count() <= 80, "{l:?}");
        }
        assert!(at_80.lines().count() > piped.lines().count());
    }

    #[test]
    fn git_floor_report_formats_and_gates_exit_code() {
        let a = parse(&["--probe", "--git", "/opt/bin/git"]).unwrap();
        assert_eq!(a.git, Some(PathBuf::from("/opt/bin/git")));

        let mut r = report(&[Status::Pass], true);
        r.git = Some(probe::GitReport {
            ok: true,
            version: Some("2.39.5 (Apple Git-154)".into()),
            message: "2.39.5 (Apple Git-154) (needs 2.32.0+)".into(),
        });
        assert_eq!(exit_code(&r), ExitCode::SUCCESS);
        let piped = lines(&r, None);
        assert!(
            piped.contains("pass     git               2.39.5 (Apple Git-154) (needs 2.32.0+)\n"),
            "{piped}"
        );

        r.git = Some(probe::GitReport {
            ok: false,
            version: Some("2.30.2".into()),
            message: "Git 2.30.2 is too old for local git.push (needs 2.32.0 or newer).".into(),
        });
        assert_eq!(exit_code(&r), ExitCode::FAILURE);
        let piped = lines(&r, None);
        assert!(
            piped.contains(
                "FAIL     git               Git 2.30.2 is too old for local git.push (needs 2.32.0 or newer).\n"
            ),
            "{piped}"
        );
        let wrapped = lines(&r, Some(80));
        for l in wrapped.lines() {
            assert!(l.chars().count() <= 80, "{l:?}");
        }
    }
}
