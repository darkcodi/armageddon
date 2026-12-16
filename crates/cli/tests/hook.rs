//! `armctl hook`, the real binary, as Claude Code runs it (M6-mcp): it says nothing to let a
//! call through, prints a deny otherwise, and denies what it can't read.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

fn hook(args: &[&str], stdin: Option<&[u8]>) -> (i32, String, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_armctl"))
        .arg("hook")
        .args(args)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    // Without input, stdin is held open, sending nothing, until the hook exits.
    let held = match stdin {
        Some(b) => {
            input.write_all(b).unwrap();
            drop(input);
            None
        }
        None => Some(input),
    };
    let out = child.wait_with_output().unwrap();
    drop(held);
    (
        out.status.code().unwrap(),
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    )
}

fn call(tool: &str, input: Value) -> Vec<u8> {
    json!({"hook_event_name": "PreToolUse", "cwd": "/", "tool_name": tool, "tool_input": input})
        .to_string()
        .into_bytes()
}

fn reason(stdout: &str) -> String {
    let v: Value = serde_json::from_str(stdout.trim_end()).unwrap();
    assert_eq!(v["hookSpecificOutput"]["hookEventName"], "PreToolUse");
    assert_eq!(v["hookSpecificOutput"]["permissionDecision"], "deny");
    v["hookSpecificOutput"]["permissionDecisionReason"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn worktree() -> (tempfile::TempDir, String) {
    let d = tempfile::Builder::new()
        .prefix("hookcli")
        .tempdir()
        .unwrap();
    std::fs::create_dir(d.path().join("wt")).unwrap();
    let w = d.path().join("wt").to_str().unwrap().to_owned();
    (d, w)
}

#[test]
fn a_call_inside_the_fence_gets_no_output() {
    let (_d, w) = worktree();
    let file = Path::new(&w).join("a.rs");
    let out = hook(
        &["--role", "coder", "--worktree", &w],
        Some(&call("Write", json!({"file_path": file}))),
    );
    assert_eq!(out, (0, String::new(), String::new()));
    let out = hook(
        &["--role", "drafter"],
        Some(&call("mcp__armageddon__propose_action", json!({}))),
    );
    assert_eq!(out, (0, String::new(), String::new()));
}

#[test]
fn a_call_outside_it_is_denied_on_stdout_with_exit_zero() {
    let (d, w) = worktree();
    let outside = d.path().join("x");
    let (code, stdout, _) = hook(
        &["--role", "coder", "--worktree", &w],
        Some(&call("Write", json!({"file_path": outside}))),
    );
    assert_eq!(code, 0);
    assert!(reason(&stdout).contains("is outside it"), "{stdout}");
    let (code, stdout, _) = hook(
        &["--role", "drafter"],
        Some(&call("Bash", json!({"command": "ls"}))),
    );
    assert_eq!(code, 0);
    assert_eq!(reason(&stdout), "This role has no tool Bash.");
}

#[test]
fn the_worktree_given_is_resolved_first() {
    let (d, w) = worktree();
    let via = d.path().join("via");
    std::os::unix::fs::symlink(&w, &via).unwrap();
    // Given through a link, a path through the real folder is inside.
    let real = std::fs::canonicalize(&w).unwrap().join("a");
    let (_, stdout, _) = hook(
        &["--role", "coder", "--worktree", via.to_str().unwrap()],
        Some(&call("Write", json!({"file_path": real}))),
    );
    assert_eq!(stdout, "");
}

#[test]
fn what_it_cannot_set_up_or_read_is_denied() {
    let (d, w) = worktree();
    let missing = d.path().join("gone");
    for (args, input, why) in [
        (
            vec!["--role", "nobody"],
            call("Read", json!({})),
            "doesn't know this run's role",
        ),
        (
            vec!["--role", "coder", "--worktree", missing.to_str().unwrap()],
            call("Read", json!({})),
            "worktree can't be found",
        ),
        (
            vec!["--role", "coder", "--worktree", &w],
            b"not json".to_vec(),
            "not JSON",
        ),
        (
            vec!["--role", "coder", "--worktree", &w],
            vec![b' '; 1024 * 1024 + 1],
            "larger than 1 MiB",
        ),
        (
            vec!["--role", "coder", "--worktree", &w],
            b"{}".to_vec(),
            "no tool_name",
        ),
    ] {
        let (code, stdout, _) = hook(&args, Some(&input));
        assert_eq!(code, 0);
        assert!(reason(&stdout).contains(why), "{why}: {stdout}");
    }
}

#[test]
fn stdin_that_never_ends_is_denied_after_ten_seconds() {
    let (_d, w) = worktree();
    let started = Instant::now();
    let (code, stdout, _) = hook(&["--role", "coder", "--worktree", &w], None);
    let took = started.elapsed();
    assert_eq!(code, 0);
    assert!(reason(&stdout).contains("nothing sent in time"), "{stdout}");
    assert!(
        took >= Duration::from_secs(10) && took < Duration::from_secs(40),
        "{took:?}"
    );
}

#[test]
fn the_api_socket_it_is_given_is_denied_to_bash() {
    let (d, w) = worktree();
    let sock = d.path().join("run").join("api.sock");
    std::fs::create_dir(d.path().join("run")).unwrap();
    let line = format!("curl --unix-socket {} http://x/", sock.display());
    let args = ["--role", "coder", "--worktree", &w, "--api-socket"];
    let (code, stdout, _) = hook(
        &[&args[..], &[sock.to_str().unwrap()]].concat(),
        Some(&call("Bash", json!({"command": line}))),
    );
    assert_eq!(code, 0);
    assert_eq!(
        reason(&stdout),
        "Bash may not reach Armageddon's API socket."
    );
    // Without it, the same line is judged as a path outside.
    let (_, stdout, _) = hook(&args[..4], Some(&call("Bash", json!({"command": line}))));
    assert!(reason(&stdout).contains("is outside it"), "{stdout}");
}
