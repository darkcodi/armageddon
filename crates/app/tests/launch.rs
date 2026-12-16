//! The binary refuses a fixture it can't draw as it refuses a bad argument: its words once on
//! stderr, exit 2, and no wait. Run with no display: the check comes before GPUI starts.

#![allow(clippy::unwrap_used, clippy::panic)]

use std::io::Read as _;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Runs the app with `args`, no display and a 5 s limit: its exit code and its stderr.
fn run(args: &[&str]) -> (Option<i32>, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_armageddon"))
        .args(args)
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("DISPLAY")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("still running after 5 s: {args:?}");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    (status.code(), stderr)
}

fn fixture(dir: &Path, name: &str, text: &str) -> String {
    let path = dir.join(name);
    std::fs::write(&path, text).unwrap();
    path.display().to_string()
}

#[test]
fn a_fixture_it_cant_use_ends_it_at_once_with_exit_2() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("nope.json").display().to_string();
    let bad = fixture(dir.path(), "bad.json", "{not json\n");
    let bad_state = fixture(
        dir.path(),
        "bad-state.json",
        r#"{"workstreams":{"workstreams":[{"id":"ws_01JFW000000000000000CHK231","title":"A","state":"sleeping"}]}}"#,
    );
    let cases = [
        (
            &missing,
            format!("armageddon: {missing}: No such file or directory (os error 2)\n"),
        ),
        (
            &bad,
            format!("armageddon: {bad}: key must be a string at line 1 column 2\n"),
        ),
        (
            &bad_state,
            format!(
                "armageddon: {bad_state}: at workstreams.workstreams[0].state: unknown variant \
                 `sleeping`, expected one of `next`, `doing`, `waiting`, `done`, `archived` at \
                 line 1 column 99\n"
            ),
        ),
    ];
    for (path, words) in cases {
        let (code, stderr) = run(&["--fixture", path]);
        assert_eq!(code, Some(2), "{path}: {stderr}");
        assert_eq!(stderr, words);
    }
}
