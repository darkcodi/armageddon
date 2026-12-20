//! `armctl bridge check` against the mock: the clean mock passes all fourteen checks, and each
//! of its faults fails exactly the check it breaks, with what the checker saw.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// A run takes seconds; this bounds one that hangs.
const RUN_WITHIN: Duration = Duration::from_secs(300);

struct Ran {
    code: Option<i32>,
    stdout: String,
    /// Each check's line: its verdict, its number and the line.
    lines: Vec<(String, u8, String)>,
}

impl Ran {
    fn failed(&self) -> Vec<u8> {
        self.of("FAIL")
    }

    fn of(&self, verdict: &str) -> Vec<u8> {
        self.lines
            .iter()
            .filter(|(v, _, _)| v == verdict)
            .map(|(_, n, _)| *n)
            .collect()
    }

    fn line(&self, number: u8) -> &str {
        &self.lines.iter().find(|(_, n, _)| *n == number).unwrap().2
    }
}

/// Runs `armctl bridge check` on the mock with `mock_args`, its kept folders in `dir`.
fn check(dir: &Path, mock_args: &str, extra: &[&str]) -> Ran {
    let armctl = env!("CARGO_BIN_EXE_armctl");
    check_command(
        dir,
        &format!("{armctl} bridge mock {mock_args}"),
        extra,
        &[],
    )
}

/// Runs `armctl bridge check --command COMMAND`, with `vars` set in the checker's environment.
fn check_command(dir: &Path, command: &str, extra: &[&str], vars: &[(&str, &str)]) -> Ran {
    let armctl = env!("CARGO_BIN_EXE_armctl");
    let mut child = Command::new(armctl)
        .args(["bridge", "check", "--command", command])
        .args(extra)
        .envs(vars.iter().copied())
        .env("TMPDIR", dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let started = Instant::now();
    while child.try_wait().unwrap().is_none() {
        if started.elapsed() > RUN_WITHIN {
            let _ = child.kill();
            panic!("the checker ran past {RUN_WITHIN:?}");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let output = child.wait_with_output().unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    let lines = stdout
        .lines()
        .filter_map(|line| {
            let (verdict, rest) = ["pass", "FAIL", "not run"]
                .iter()
                .find_map(|v| line.strip_prefix(v).map(|rest| (*v, rest)))?;
            let number = rest.split_whitespace().next()?.parse().ok()?;
            Some((verdict.to_owned(), number, line.to_owned()))
        })
        .collect();
    Ran {
        code: output.status.code(),
        stdout,
        lines,
    }
}

/// The five built-in scenarios, and what each needs to scan.
const SCENARIOS: [&str; 5] = ["slack", "jira", "gitlab", "splunk", "confluence"];

/// The faults, each with the check it fails.
const FAULTS: [(&str, u8); 6] = [
    ("leak-secret", 4),
    ("double-execute", 6),
    ("ignore-precondition", 9),
    ("report-before-events", 12),
    ("unstable-ids", 13),
    ("no-retry", 14),
];

/// Confluence needs a base URL and a token before it scans: a settings file in `dir` that
/// gives them.
fn confluence_settings(dir: &Path) -> String {
    let settings = dir.join("settings.json");
    std::fs::write(
        &settings,
        r#"{"values": {"base_url": "https://acme.atlassian.net/wiki"},
            "secrets": {"api_token": "test-secret-value"}}"#,
    )
    .unwrap();
    settings.display().to_string()
}

/// Runs the checker on a built-in scenario, with `fault` if one, and Confluence's settings.
fn scenario(dir: &Path, name: &str, fault: Option<&str>) -> Ran {
    let settings = confluence_settings(dir);
    let extra: &[&str] = if name == "confluence" {
        &["--settings", &settings]
    } else {
        &[]
    };
    let mock = match fault {
        Some(fault) => format!("--scenario {name} --fault {fault}"),
        None => format!("--scenario {name}"),
    };
    check(dir, &mock, extra)
}

/// Each of `runs` on a thread of its own; their results in order.
fn at_once<T: Send>(runs: Vec<Box<dyn FnOnce() -> T + Send + '_>>) -> Vec<T> {
    std::thread::scope(|s| {
        let handles: Vec<_> = runs.into_iter().map(|run| s.spawn(run)).collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    })
}

/// QA b567722/02: checks 12 and 13 passed on GitLab, Jira, Splunk and Confluence with nothing
/// to check. Every built-in scenario now has events where its scans overlap, so each runs all
/// fourteen, and a pass means something was checked.
#[test]
fn every_clean_scenario_runs_and_passes_all_fourteen() {
    let dirs: Vec<_> = SCENARIOS
        .iter()
        .map(|_| tempfile::tempdir().unwrap())
        .collect();
    let ran = at_once(
        SCENARIOS
            .iter()
            .zip(&dirs)
            .map(|(name, dir)| {
                Box::new(move || scenario(dir.path(), name, None))
                    as Box<dyn FnOnce() -> Ran + Send + '_>
            })
            .collect(),
    );
    for ((name, ran), dir) in SCENARIOS.iter().zip(&ran).zip(&dirs) {
        assert_eq!(ran.of("pass").len(), 15, "{name}: {}", ran.stdout);
        assert!(
            ran.stdout.ends_with("15 passed\n"),
            "{name}: {}",
            ran.stdout
        );
        assert_eq!(ran.code, Some(0), "{name}");
        // Check 12 saw events, and 13 compared some.
        for number in [12, 13] {
            let line = ran.line(number);
            let counted: Vec<usize> = line
                .split_whitespace()
                .filter_map(|w| w.parse().ok())
                .collect();
            assert!(counted.iter().all(|n| *n > 0), "{name}: {line}");
        }
        // A run that passes keeps nothing but the settings file.
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1, "{name}");
    }
    // QA's note: what check 4's PUT set, values and secret both.
    assert!(
        ran[4]
            .line(4)
            .contains("the PUT set 1 value and the secret api_token"),
        "{}",
        ran[4].stdout
    );
    assert!(
        ran[0]
            .line(4)
            .contains("the PUT set 3 values and the secret api_token"),
        "{}",
        ran[0].stdout
    );
}

/// `fault` on `name` fails its check alone, and the line says what the checker saw. What the
/// run kept says where, holds the bridge's log, and is the daemon's modes: 0700, files 0600.
fn fault(dir: &Path, name: &str, fault: &str, number: u8) -> Ran {
    use std::os::unix::fs::PermissionsExt as _;
    let ran = scenario(dir, name, Some(fault));
    assert_eq!(ran.failed(), [number], "{name} {fault}: {}", ran.stdout);
    assert_eq!(ran.of("pass").len(), 14, "{name} {fault}: {}", ran.stdout);
    assert!(
        ran.stdout.contains("\n14 passed, 1 failed\n"),
        "{name} {fault}: {}",
        ran.stdout
    );
    assert_eq!(ran.code, Some(1));
    let kept = ran
        .stdout
        .lines()
        .find_map(|l| l.strip_prefix("the bridge's state and log are kept in "))
        .unwrap();
    let kept = Path::new(kept);
    assert!(kept.starts_with(dir), "{}", kept.display());
    let log = std::fs::read_to_string(kept.join("bridge.log")).unwrap();
    assert!(log.contains(&format!("playing the fault {fault}")), "{log}");
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(kept), 0o700);
    assert_eq!(mode(&kept.join("state")), 0o700);
    assert_eq!(mode(&kept.join("bridge.log")), 0o600);
    ran
}

/// Each fault on Slack and on Jira, at once: the two FAIL lines, without their check's
/// number and name.
fn fault_on_slack_and_jira(name: &str, number: u8) -> [String; 2] {
    let dirs = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    let ran = at_once(vec![
        Box::new(|| fault(dirs[0].path(), "slack", name, number)),
        Box::new(|| fault(dirs[1].path(), "jira", name, number)),
    ]);
    // "FAIL      6  test.echo       ": the verdict, the number and the name, in columns.
    let said = |ran: &Ran| ran.line(number).chars().skip(29).collect::<String>();
    [said(&ran[0]), said(&ran[1])]
}

#[test]
fn leak_secret_fails_check_4() {
    let line = "GET /v1/settings showed the secret api_token among its values, before and after \
                the PUT: a secret shows only in secrets_set (SPEC §9.2–9.3)";
    assert_eq!(fault_on_slack_and_jira("leak-secret", 4), [line, line]);
}

#[test]
fn double_execute_fails_check_6() {
    let line = "the same key ran 3 times (echo-1, echo-2, echo-3): it must run once; the second \
                POST, with the same key, got 202 accepted, not 200 pending or final; the third \
                POST, after the outcome, got 202 accepted, not 200 final with the outcome (SPEC \
                §12.2)";
    assert_eq!(fault_on_slack_and_jira("double-execute", 6), [line, line]);
}

#[test]
fn ignore_precondition_fails_check_9() {
    let line = "an action with a precondition the bridge doesn't declare got 202 accepted, not \
                422 unsupported_precondition (SPEC §12.4)";
    assert_eq!(
        fault_on_slack_and_jira("ignore-precondition", 9),
        [line, line]
    );
}

#[test]
fn report_before_events_fails_check_12() {
    let [slack, jira] = fault_on_slack_and_jira("report-before-events", 12);
    // A scan's id differs from run to run.
    for (line, scope) in [(slack, "channel:C0789"), (jira, "project:PAY")] {
        assert!(line.starts_with("the report of scan s-"), "{line}");
        assert!(
            line.ends_with(&format!(
                " ({scope}) came before 1 of its events: a report must come after all of them \
                 (SPEC §11.1)"
            )),
            "{line}"
        );
    }
}

/// QA b567722/01: 560 characters naming one event six times, its times mixed.
#[test]
fn unstable_ids_fails_check_13() {
    let [slack, jira] = fault_on_slack_and_jira("unstable-ids", 13);
    for (line, event, scope) in [
        (slack, "slack:msg:C0789:1797333600.000300", "channel:C0789"),
        (jira, "jira:comment:PAY-57:10301", "project:PAY"),
    ] {
        // The one event, once: "X became X:sN (scope; scans A and B)".
        let said = line
            .strip_prefix("the same event came with another id in a later scan: ")
            .unwrap_or_else(|| panic!("{line}"));
        assert!(said.starts_with(event), "{line}");
        assert_eq!(said.matches(event).count(), 2, "{line}");
        assert!(said.contains(&format!(" ({scope}; scans ")), "{line}");
        assert!(
            said.ends_with(". An event's id must not change (SPEC §6.2)"),
            "{line}"
        );
        assert!(!said.contains("2026-"), "no times: {line}");
    }
}

/// QA b567722/01: "1 scans answered 503 never came again, …, and 1 more".
#[test]
fn no_retry_fails_check_14() {
    let [slack, jira] = fault_on_slack_and_jira("no-retry", 14);
    assert_eq!(
        slack,
        "4 pushes refused with 503 or 429 were never sent again (scans ×2, events, outcomes): a \
         bridge must retry after its backoff (SPEC §17.1)"
    );
    // How many of a scan's reports go in one push is the SDK's to choose: every kind is named.
    for kind in ["scans", "events", "outcomes"] {
        assert!(jira.contains(kind), "{jira}");
    }
    assert!(jira.contains(" pushes refused with 503"), "{jira}");
    assert!(
        jira.ends_with(": a bridge must retry after its backoff (SPEC §17.1)"),
        "{jira}"
    );
}

/// Every fault fails its check on every built-in scenario: 30 runs, five at a time, one
/// scenario a thread. About a minute and a half; CI runs Slack's and Jira's above.
#[test]
#[ignore = "30 runs: run before a change to the mock or the checker"]
fn every_fault_fails_its_check_on_every_scenario() {
    let dirs: Vec<_> = SCENARIOS
        .iter()
        .map(|_| tempfile::tempdir().unwrap())
        .collect();
    let started = Instant::now();
    at_once(
        SCENARIOS
            .iter()
            .zip(&dirs)
            .map(|(name, dir)| {
                Box::new(move || {
                    for (f, number) in FAULTS {
                        fault(dir.path(), name, f, number);
                    }
                }) as Box<dyn FnOnce() + Send + '_>
            })
            .collect(),
    );
    eprintln!("5 scenarios × 6 faults in {:.0?}", started.elapsed());
}

/// slack.toml, with `from` made `to`: a scenario the SDK refuses at its start.
fn slack_with(dir: &Path, from: &str, to: &str) -> String {
    let slack = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/scenarios/slack.toml");
    let text = std::fs::read_to_string(slack).unwrap();
    assert_eq!(text.matches(from).count(), 1, "{from}");
    let path = dir.join("bad.toml");
    std::fs::write(&path, text.replace(from, to)).unwrap();
    path.display().to_string()
}

/// QA a9b4cf5/01: a bridge that refuses its own description exits 78 at once, yet check 1
/// waited its 30 s and named nothing.
#[test]
fn a_bridge_that_ends_before_its_hello_fails_check_1_at_once_with_its_logs_last_line() {
    let dir = tempfile::tempdir().unwrap();
    let bad = slack_with(
        dir.path(),
        r#"label = "Read a thread""#,
        &format!(r#"label = "{}""#, "L".repeat(101)),
    );
    // The wait is far off: ending well before it is ending at once, under any load.
    let started = Instant::now();
    let ran = check(dir.path(), &format!("--scenario {bad}"), &["--wait", "120"]);
    assert!(
        started.elapsed() < Duration::from_secs(60),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(
        ran.line(1),
        "FAIL      1  hello           the bridge ended before its hello: exit status 78; its log \
         ends: the bridge describes itself wrongly: request_kinds[0].label: 101 characters; at \
         most 100 (SPEC §8.1)"
    );
    assert_eq!(ran.of("not run").len(), 14, "{}", ran.stdout);
    assert!(
        ran.stdout.contains("\n1 failed, 14 not run\n"),
        "{}",
        ran.stdout
    );
}

/// QA 32b4e40: a channel named with U+202E kept the bridge from ever saying hello. The SDK
/// cleans the label it takes from the remote, so check 1 passes.
#[test]
fn a_scope_label_with_u202e_is_cleaned_and_passes_check_1() {
    let dir = tempfile::tempdir().unwrap();
    let named = slack_with(
        dir.path(),
        "id = \"channel:C0123\"\nlabel = \"#team-payments\"",
        "id = \"channel:C0123\"\nlabel = \"#team-\u{202e}gnp.exe\"",
    );
    let ran = check(
        dir.path(),
        &format!("--scenario {named}"),
        &["--wait", "120"],
    );
    assert!(
        ran.line(1).starts_with("pass      1  hello"),
        "{}",
        ran.stdout
    );
}

/// QA a9b4cf5/01: a bridge that refuses its own hello keeps running and says nothing more.
/// What configure adds (a scope declared twice) still can be refused: check 1 ends on the SDK's
/// line saying so, and names it, whatever the machine's load: the wait is only the bound.
#[test]
fn a_bridge_that_refuses_its_own_hello_fails_check_1_naming_its_path() {
    let dir = tempfile::tempdir().unwrap();
    let bad = slack_with(
        dir.path(),
        "[[scope]]\nid = \"dms\"",
        "[[scope]]\nid = \"channel:C0123\"\nlabel = \"#again\"\nkind = \"channel\"\n\n\
         [[scope]]\nid = \"dms\"",
    );
    let started = Instant::now();
    let ran = check(dir.path(), &format!("--scenario {bad}"), &["--wait", "120"]);
    assert_eq!(
        ran.line(1),
        "FAIL      1  hello           the bridge refused its own hello: hello is invalid: \
         scopes[3].id: channel:C0123 is declared twice (SPEC §8.1)"
    );
    assert!(
        started.elapsed() < Duration::from_secs(60),
        "{:?}",
        started.elapsed()
    );
}

/// The author's own texts aren't the remote's, and aren't cleaned: an action kind's label with
/// U+202E ends the bridge at once (exit 78), and check 1 says so with the SDK's words.
#[test]
fn a_kinds_label_with_u202e_ends_the_bridge_and_fails_check_1_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let bad = slack_with(dir.path(), r#"label = "Echo""#, "label = \"Ec\u{202e}ho\"");
    let started = Instant::now();
    let ran = check(dir.path(), &format!("--scenario {bad}"), &["--wait", "120"]);
    assert!(
        started.elapsed() < Duration::from_secs(60),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(
        ran.line(1),
        "FAIL      1  hello           the bridge ended before its hello: exit status 78; its log \
         ends: the bridge describes itself wrongly: action_kinds[3].label: holds U+202E, which \
         hides or reorders what is shown (SPEC §8.1)"
    );
}

/// QA b567722/02: a check that saw nothing to test passed. Slack with its last event moved
/// back out of the live scans' windows: check 12 sees no event and 13 none twice, so neither is
/// run, each saying why, and the summary counts them apart.
#[test]
fn a_check_with_nothing_to_test_is_not_run() {
    let dir = tempfile::tempdir().unwrap();
    let quiet = slack_with(dir.path(), r#"at = "11:20""#, r#"at = "09:50""#);
    let ran = check(dir.path(), &format!("--scenario {quiet}"), &[]);
    assert_eq!(ran.of("not run"), [12, 13], "{}", ran.stdout);
    assert_eq!(
        ran.line(12),
        "not run  12  scan            5 scopes reported, with no event to check against its \
         report; scan a scope that has events"
    );
    assert_eq!(
        ran.line(13),
        "not run  13  stable ids      no event came in two reports of a scope whose windows \
         overlap; scan a scope that has events twice"
    );
    assert!(
        ran.stdout.ends_with("\n13 passed, 2 not run\n"),
        "{}",
        ran.stdout
    );
    assert_eq!(ran.code, Some(0));
}

/// QA b567722/04: the bridge ran in the checker's own folder. The daemon starts it in its
/// state folder (supervisor/run.rs), and so does the checker.
#[test]
fn the_bridge_runs_in_its_state_folder() {
    let dir = tempfile::tempdir().unwrap();
    let bridge = dir.path().join("bridge");
    let pwd = dir.path().join("pwd.txt");
    script(&bridge, &format!("pwd -P > '{}'", pwd.display()));
    let ran = check_command(dir.path(), bridge.to_str().unwrap(), &["--wait", "60"], &[]);
    assert!(ran.line(1).starts_with("pass"), "{}", ran.stdout);
    let ran_in = std::fs::read_to_string(&pwd).unwrap();
    let ran_in = Path::new(ran_in.trim_end());
    let tmp = dir.path().canonicalize().unwrap();
    assert!(ran_in.starts_with(&tmp), "{}", ran_in.display());
    assert!(
        ran_in
            .strip_prefix(&tmp)
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("armctl-check-"),
        "{}",
        ran_in.display()
    );
    assert!(ran_in.ends_with("state"), "{}", ran_in.display());
}

/// QA b567722/03: in URL mode the checker named two of the five variables the bridge needs.
/// The mock, started with exactly the variables its line names and nothing else, passes; the
/// last line says the bridge is still running, on the state the line named.
#[test]
fn a_bridge_started_by_the_url_modes_line_alone_passes() {
    use std::io::BufRead as _;
    let dir = tempfile::tempdir().unwrap();
    let armctl = env!("CARGO_BIN_EXE_armctl");
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let mut checker = Command::new(armctl)
        .args([
            "bridge",
            "check",
            "--url",
            &format!("http://127.0.0.1:{port}"),
        ])
        .args(["--wait", "60"])
        .env("TMPDIR", dir.path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let mut out = std::io::BufReader::new(checker.stdout.take().unwrap());
    let mut first = String::new();
    out.read_line(&mut first).unwrap();
    let (_, vars) = first
        .trim_end()
        .split_once(": start the bridge with ")
        .unwrap_or_else(|| panic!("{first}"));
    let vars: Vec<(String, String)> = shlex::split(vars)
        .unwrap()
        .into_iter()
        .map(|v| {
            let (name, value) = v.split_once('=').unwrap();
            (name.to_owned(), value.to_owned())
        })
        .collect();
    let names: Vec<&str> = vars.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        names,
        [
            "ARMAGEDDON_URL",
            "ARMAGEDDON_TOKEN",
            "ARMAGEDDON_PROTOCOL",
            "ARMAGEDDON_BRIDGE_ID",
            "ARMAGEDDON_STATE_DIR"
        ]
    );
    let state = vars[4].1.clone();
    assert!(Path::new(&state).starts_with(dir.path()), "{state}");
    let mut mock = Command::new(armctl)
        .args([
            "bridge",
            "mock",
            "--scenario",
            "slack",
            "--port",
            &port.to_string(),
        ])
        .env_clear()
        .envs(vars)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let started = Instant::now();
    while checker.try_wait().unwrap().is_none() {
        if started.elapsed() > RUN_WITHIN {
            let _ = checker.kill();
            let _ = mock.kill();
            panic!("the checker ran past {RUN_WITHIN:?}");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let mut rest = String::new();
    std::io::Read::read_to_string(&mut out, &mut rest).unwrap();
    // Ended by its pid: a bridge started by hand is the person's to end.
    let still = mock.try_wait().unwrap().is_none();
    let _ = mock.kill();
    let _ = mock.wait();
    assert!(still, "the mock ended with the checker");
    assert!(rest.contains("\n15 passed\n"), "{rest}");
    assert_eq!(
        rest.lines().last().unwrap(),
        format!(
            "the bridge you started is still running, on its state in {state}: end it when \
             you're done"
        )
    );
    assert_eq!(checker.wait().unwrap().code(), Some(0));
}

#[test]
fn a_bridge_that_needs_settings_is_scanned_only_when_given_them() {
    let dir = tempfile::tempdir().unwrap();
    let ran = check(dir.path(), "--scenario confluence", &[]);
    assert_eq!(ran.of("not run"), [12, 13], "{}", ran.stdout);
    assert!(
        ran.line(12).contains("give it --settings"),
        "{}",
        ran.stdout
    );
    assert_eq!(ran.of("pass").len(), 13, "{}", ran.stdout);
    assert_eq!(ran.code, Some(0));

    let settings = dir.path().join("settings.json");
    std::fs::write(
        &settings,
        r#"{"values": {"base_url": "https://acme.atlassian.net/wiki"},
            "secrets": {"api_token": "test-secret-value"}}"#,
    )
    .unwrap();
    let ran = check(
        dir.path(),
        "--scenario confluence",
        &["--settings", settings.to_str().unwrap()],
    );
    assert_eq!(ran.of("pass").len(), 15, "{}", ran.stdout);
    assert_eq!(ran.code, Some(0));
}

#[test]
fn a_settings_file_that_isnt_one_is_refused_before_anything_runs() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings.json");
    std::fs::write(&settings, r#"{"values": ["not", "an", "object"]}"#).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_armctl"))
        .args(["bridge", "check", "--command", "true", "--settings"])
        .arg(&settings)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(78));
    assert_eq!(
        String::from_utf8(output.stderr).unwrap(),
        format!(
            "armctl: --settings {}: values must be an object\n",
            settings.display()
        )
    );
    assert!(output.stdout.is_empty());
}

/// A shell script at `path` that runs `body`, then becomes the slack mock.
fn script(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let armctl = env!("CARGO_BIN_EXE_armctl");
    std::fs::write(
        path,
        format!("#!/bin/sh\n{body}\nexec '{armctl}' bridge mock --scenario slack\n"),
    )
    .unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn a_bridge_in_a_folder_with_a_space_is_checked_when_quoted() {
    let dir = tempfile::tempdir().unwrap();
    let bridge = dir.path().join("Application Support/My Bridge/bridge");
    script(&bridge, "");
    for command in [
        format!("'{}'", bridge.display()),
        bridge.display().to_string().replace(' ', "\\ "),
    ] {
        let ran = check_command(dir.path(), &command, &["--wait", "60"], &[]);
        assert!(ran.line(1).starts_with("pass"), "{command}: {}", ran.stdout);
        assert_eq!(ran.code, Some(0), "{command}: {}", ran.stdout);
    }
}

#[test]
fn the_bridge_gets_the_daemons_environment_not_the_checkers() {
    let dir = tempfile::tempdir().unwrap();
    let path = std::env::var("PATH").unwrap();
    let bridge = dir.path().join("bridge");
    // It says no hello unless its environment is as the daemon would give it.
    script(
        &bridge,
        &format!(
            "[ -n \"$ARMAGEDDON_CHECK_NOT_PASSED\" ] && exit 3\n\
             [ \"$PATH\" = '{path}' ] || exit 4\n\
             [ \"$ARMAGEDDON_BRIDGE_ID\" = check ] || exit 5"
        ),
    );
    let ran = check_command(
        dir.path(),
        bridge.to_str().unwrap(),
        &["--wait", "60"],
        &[("ARMAGEDDON_CHECK_NOT_PASSED", "seen"), ("PATH", &path)],
    );
    assert!(ran.line(1).starts_with("pass"), "{}", ran.stdout);
    assert_eq!(ran.code, Some(0), "{}", ran.stdout);
}

#[test]
fn an_unclosed_quote_in_the_command_is_refused() {
    let output = Command::new(env!("CARGO_BIN_EXE_armctl"))
        .args(["bridge", "check", "--command", "'/My Bridge/bridge --flag"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(78));
    assert_eq!(
        String::from_utf8(output.stderr).unwrap(),
        "armctl: --command '/My Bridge/bridge --flag: a quote isn't closed, or it ends in a \
         backslash\n"
    );
    assert!(output.stdout.is_empty());
}
