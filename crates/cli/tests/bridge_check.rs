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

#[test]
fn the_clean_mock_passes_all_fourteen_and_check_13_compares_events() {
    let dir = tempfile::tempdir().unwrap();
    let ran = check(dir.path(), "--scenario slack", &[]);
    assert_eq!(ran.of("pass").len(), 14, "{}", ran.stdout);
    assert!(ran.stdout.ends_with("14 of 14 passed\n"), "{}", ran.stdout);
    assert_eq!(ran.code, Some(0));
    // The overlap of the history and the first scans holds events to compare.
    let thirteen = ran.line(13);
    let compared: usize = thirteen
        .split_whitespace()
        .find_map(|w| w.parse().ok())
        .unwrap_or(0);
    assert!(compared > 0, "{thirteen}");
    // A run that passes keeps nothing.
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

/// The fault fails its check alone, and the line says what the checker saw.
fn fault(name: &str, number: u8, saw: &str) {
    let dir = tempfile::tempdir().unwrap();
    let ran = check(dir.path(), &format!("--scenario slack --fault {name}"), &[]);
    assert_eq!(ran.failed(), [number], "{}", ran.stdout);
    assert_eq!(ran.of("pass").len(), 13, "{}", ran.stdout);
    assert!(ran.line(number).contains(saw), "{}", ran.stdout);
    assert_eq!(ran.code, Some(1));
    // What the run kept says where, and holds the bridge's log.
    let kept = ran
        .stdout
        .lines()
        .find_map(|l| l.strip_prefix("the bridge's state and log are kept in "))
        .unwrap();
    assert!(Path::new(kept).starts_with(dir.path()), "{kept}");
    let log = std::fs::read_to_string(Path::new(kept).join("bridge.log")).unwrap();
    assert!(log.contains(&format!("playing the fault {name}")), "{log}");
}

#[test]
fn leak_secret_fails_check_4() {
    fault(
        "leak-secret",
        4,
        "GET shows the secret api_token among the values",
    );
}

#[test]
fn double_execute_fails_check_6() {
    fault("double-execute", 6, "executions: ");
}

#[test]
fn ignore_precondition_fails_check_9() {
    fault(
        "ignore-precondition",
        9,
        "202 accepted, not 422 unsupported_precondition",
    );
}

#[test]
fn report_before_events_fails_check_12() {
    fault("report-before-events", 12, "came before 1 of its events");
}

#[test]
fn unstable_ids_fails_check_13() {
    fault("unstable-ids", 13, "sent slack:msg:");
}

#[test]
fn no_retry_fails_check_14() {
    fault("no-retry", 14, "never came again");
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
    assert_eq!(ran.of("pass").len(), 12, "{}", ran.stdout);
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
    assert_eq!(ran.of("pass").len(), 14, "{}", ran.stdout);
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
        let ran = check_command(dir.path(), &command, &["--wait", "20"], &[]);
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
        &["--wait", "20"],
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
