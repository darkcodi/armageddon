//! `armctl hook`, the real binary, as Claude Code runs it (v0.3.0): it says nothing to let a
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

fn sandbox_dirs() -> (tempfile::TempDir, String, String, String, String) {
    let d = tempfile::Builder::new()
        .prefix("hookcli")
        .tempdir()
        .unwrap();
    let w1 = d.path().join("repo-a");
    let w2 = d.path().join("repo-b");
    let secret = d.path().join("secrets");
    let other = d.path().join("other");
    for p in [&w1, &w2, &secret, &other] {
        std::fs::create_dir(p).unwrap();
    }
    (
        d,
        w1.to_str().unwrap().to_owned(),
        w2.to_str().unwrap().to_owned(),
        secret.to_str().unwrap().to_owned(),
        other.to_str().unwrap().to_owned(),
    )
}

#[test]
fn lead_and_read_only_subagent_allow_reads_and_mcp_but_deny_writes_and_bash() {
    let (_d, w1, _w2, secret, other) = sandbox_dirs();
    let readable = Path::new(&other).join("readme.md");
    let writable = Path::new(&w1).join("a.rs");

    for kind in ["lead", "subagent"] {
        // Reading outside write_dirs is allowed.
        let out = hook(
            &[
                "--kind",
                kind,
                "--capability",
                "read_only",
                "--deny-read",
                &secret,
            ],
            Some(&call("Read", json!({"file_path": readable}))),
        );
        assert_eq!(out, (0, String::new(), String::new()), "{kind}");

        // Static MCP tool allowed for both lead and subagent.
        let out = hook(
            &["--kind", kind, "--capability", "read_only"],
            Some(&call("mcp__armageddon__propose_action", json!({}))),
        );
        assert_eq!(out, (0, String::new(), String::new()), "{kind}");

        // Write and Bash denied even if --write-dir is passed.
        let (code, stdout, _) = hook(
            &[
                "--kind",
                kind,
                "--capability",
                "read_only",
                "--write-dir",
                &w1,
            ],
            Some(&call("Write", json!({"file_path": writable}))),
        );
        assert_eq!(code, 0);
        assert_eq!(reason(&stdout), "This agent has no tool Write.", "{kind}");

        let (code, stdout, _) = hook(
            &[
                "--kind",
                kind,
                "--capability",
                "read_only",
                "--write-dir",
                &w1,
            ],
            Some(&call("Bash", json!({"command": "ls"}))),
        );
        assert_eq!(code, 0);
        assert_eq!(reason(&stdout), "This agent has no tool Bash.", "{kind}");
    }

    // Lead keeps read-only tools even if write_folders is passed.
    let (code, stdout, _) = hook(
        &[
            "--kind",
            "lead",
            "--capability",
            "write_folders",
            "--write-dir",
            &w1,
        ],
        Some(&call("Bash", json!({"command": "ls"}))),
    );
    assert_eq!(code, 0);
    assert_eq!(reason(&stdout), "This agent has no tool Bash.");

    // Lead has spawn_subagent; subagent does not.
    let out = hook(
        &["--kind", "lead"],
        Some(&call("mcp__armageddon__spawn_subagent", json!({}))),
    );
    assert_eq!(out, (0, String::new(), String::new()));

    let (code, stdout, _) = hook(
        &["--kind", "subagent"],
        Some(&call("mcp__armageddon__spawn_subagent", json!({}))),
    );
    assert_eq!(code, 0);
    assert_eq!(
        reason(&stdout),
        "This agent has no tool mcp__armageddon__spawn_subagent."
    );
}

#[test]
fn write_folders_subagent_allows_multiple_write_dirs_and_blocks_cwd_outside_them() {
    let (d, w1, w2, _secret, other) = sandbox_dirs();
    let f1 = Path::new(&w1).join("a.rs");
    let f2 = Path::new(&w2).join("b.rs");
    let outside = Path::new(&other).join("x.rs");
    let cwd = d.path().join("daemon-empty-cwd");
    std::fs::create_dir(&cwd).unwrap();
    let cwd_file = cwd.join("sneak.txt");

    let args = [
        "--kind",
        "subagent",
        "--capability",
        "write_folders",
        "--write-dir",
        &w1,
        "--write-dir",
        &w2,
    ];

    for file in [&f1, &f2] {
        let out = hook(&args, Some(&call("Write", json!({"file_path": file}))));
        assert_eq!(out, (0, String::new(), String::new()), "{file:?}");
    }

    // Reading outside write_dirs is allowed.
    let out = hook(
        &args,
        Some(&call(
            "Read",
            json!({"file_path": Path::new(&other).join("ref.txt")}),
        )),
    );
    assert_eq!(out, (0, String::new(), String::new()));

    // Writing outside granted write_dirs is denied.
    let (code, stdout, _) = hook(&args, Some(&call("Write", json!({"file_path": outside}))));
    assert_eq!(code, 0);
    assert!(reason(&stdout).contains("is outside them"), "{stdout}");

    // Writing into cwd when cwd is not in --write-dir is denied.
    let payload = json!({
        "hook_event_name": "PreToolUse",
        "cwd": cwd,
        "tool_name": "Write",
        "tool_input": {"file_path": cwd_file}
    })
    .to_string()
    .into_bytes();
    let (code, stdout, _) = hook(&args, Some(&payload));
    assert_eq!(code, 0);
    assert!(reason(&stdout).contains("is outside them"), "{stdout}");
}

#[test]
fn deny_read_blocks_read_grep_glob_write_and_bash() {
    let (_d, w1, _w2, secret, _other) = sandbox_dirs();
    let secret_file = Path::new(&secret).join("id_rsa");
    let args = [
        "--kind",
        "subagent",
        "--capability",
        "write_folders",
        "--write-dir",
        &w1,
        "--write-dir",
        &secret,
        "--deny-read",
        &secret,
    ];

    for (tool, input) in [
        ("Read", json!({"file_path": secret_file})),
        ("Grep", json!({"pattern": "BEGIN", "path": secret})),
        ("Glob", json!({"pattern": format!("{secret}/**/*")})),
        ("Write", json!({"file_path": secret_file})),
        (
            "Bash",
            json!({"command": format!("cat {}", secret_file.display())}),
        ),
    ] {
        let (code, stdout, _) = hook(&args, Some(&call(tool, input)));
        assert_eq!(code, 0, "{tool}");
        let r = reason(&stdout);
        assert!(
            r.contains("protected path") || r.contains("deny_read"),
            "{tool}: {r}"
        );
    }
}

#[test]
fn write_dir_symlinks_are_canonicalized_and_missing_dirs_do_not_widen() {
    let (d, w1, _w2, _secret, _other) = sandbox_dirs();
    let via = d.path().join("via");
    std::os::unix::fs::symlink(&w1, &via).unwrap();
    // Given through a link, a path through the real folder is inside.
    let real = std::fs::canonicalize(&w1).unwrap().join("a.rs");
    let (_, stdout, _) = hook(
        &[
            "--kind",
            "subagent",
            "--capability",
            "write_folders",
            "--write-dir",
            via.to_str().unwrap(),
        ],
        Some(&call("Write", json!({"file_path": real}))),
    );
    assert_eq!(stdout, "");

    // Nonexistent write_dir does not fail open: all writes remain denied.
    let missing = d.path().join("gone");
    let (code, stdout, _) = hook(
        &[
            "--kind",
            "subagent",
            "--capability",
            "write_folders",
            "--write-dir",
            missing.to_str().unwrap(),
        ],
        Some(&call("Write", json!({"file_path": missing.join("x")}))),
    );
    assert_eq!(code, 0);
    assert!(
        reason(&stdout).contains("no granted write folders"),
        "{stdout}"
    );

    // Relative write_dir does not widen permissions relative to cwd.
    let (code, stdout, _) = hook(
        &[
            "--kind",
            "subagent",
            "--capability",
            "write_folders",
            "--write-dir",
            ".",
        ],
        Some(&call("Write", json!({"file_path": real}))),
    );
    assert_eq!(code, 0);
    assert!(
        reason(&stdout).contains("no granted write folders"),
        "{stdout}"
    );
}

#[test]
fn what_it_cannot_set_up_or_read_is_denied() {
    let (_d, w1, _w2, _secret, _other) = sandbox_dirs();
    for (args, input, why) in [
        (
            vec!["--kind", "nobody"],
            call("Read", json!({})),
            "doesn't know this agent's kind",
        ),
        (
            vec!["--kind", "categorizer"],
            call("Read", json!({})),
            "doesn't know this agent's kind",
        ),
        (
            vec!["--kind", "subagent", "--capability", "admin"],
            call("Read", json!({})),
            "doesn't know this subagent capability",
        ),
        (
            vec![
                "--kind",
                "subagent",
                "--capability",
                "write_folders",
                "--write-dir",
                &w1,
            ],
            b"not json".to_vec(),
            "not JSON",
        ),
        (
            vec![
                "--kind",
                "subagent",
                "--capability",
                "write_folders",
                "--write-dir",
                &w1,
            ],
            vec![b' '; 1024 * 1024 + 1],
            "larger than 1 MiB",
        ),
        (
            vec![
                "--kind",
                "subagent",
                "--capability",
                "write_folders",
                "--write-dir",
                &w1,
            ],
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
    let (_d, w1, _w2, _secret, _other) = sandbox_dirs();
    let started = Instant::now();
    let (code, stdout, _) = hook(
        &[
            "--kind",
            "subagent",
            "--capability",
            "write_folders",
            "--write-dir",
            &w1,
        ],
        None,
    );
    let took = started.elapsed();
    assert_eq!(code, 0);
    assert!(reason(&stdout).contains("nothing sent in time"), "{stdout}");
    assert!(
        took >= Duration::from_secs(10) && took < Duration::from_secs(40),
        "{took:?}"
    );
}

#[test]
fn the_api_socket_it_is_given_is_denied_to_bash_and_read() {
    let (d, w1, _w2, _secret, _other) = sandbox_dirs();
    let sock = d.path().join("run").join("api.sock");
    std::fs::create_dir(d.path().join("run")).unwrap();
    let line = format!("curl --unix-socket {} http://x/", sock.display());
    let args = [
        "--kind",
        "subagent",
        "--capability",
        "write_folders",
        "--write-dir",
        &w1,
        "--api-socket",
        sock.to_str().unwrap(),
    ];
    let (code, stdout, _) = hook(&args, Some(&call("Bash", json!({"command": line}))));
    assert_eq!(code, 0);
    assert_eq!(
        reason(&stdout),
        "Bash may not reach Armageddon's API socket."
    );
    let (code, stdout, _) = hook(&args, Some(&call("Read", json!({"file_path": sock}))));
    assert_eq!(code, 0);
    assert!(reason(&stdout).contains("API socket folder"), "{stdout}");
    // Without --api-socket, Bash reading that path is allowed (no write op),
    // while --api-socket still blocks it.
    let (_, stdout, _) = hook(&args[..6], Some(&call("Bash", json!({"command": line}))));
    assert_eq!(stdout, "");
}

#[test]
fn allow_tool_and_allow_mcp_flags_enable_extra_tools_inside_fence() {
    let (_d, w1, _w2, _secret, other) = sandbox_dirs();
    let f1 = Path::new(&w1).join("notes.md");
    let outside = Path::new(&other).join("outside.md");

    let args = [
        "--kind",
        "lead",
        "--capability",
        "read_only",
        "--write-dir",
        &w1,
        "--allow-tool",
        "Bash",
        "--allow-tool",
        "Edit",
        "--allow-tool",
        "WebFetch",
        "--allow-mcp",
        "linear-work",
    ];

    // Lead with --allow-tool Edit can edit inside --write-dir, still blocked outside.
    assert_eq!(
        hook(&args, Some(&call("Edit", json!({"file_path": f1})))),
        (0, String::new(), String::new())
    );
    let (code, stdout, _) = hook(&args, Some(&call("Edit", json!({"file_path": outside}))));
    assert_eq!(code, 0);
    assert!(reason(&stdout).contains("is outside them"), "{stdout}");

    // Lead with --allow-tool WebFetch allows https, blocks loopback SSRF.
    assert_eq!(
        hook(
            &args,
            Some(&call("WebFetch", json!({"url": "https://example.com"})))
        ),
        (0, String::new(), String::new())
    );
    let (code, stdout, _) = hook(
        &args,
        Some(&call("WebFetch", json!({"url": "http://127.0.0.1:8080/"}))),
    );
    assert_eq!(code, 0);
    assert!(reason(&stdout).contains("loopback"), "{stdout}");

    // Allowed external MCP passes (preserving hyphens); unconfigured MCP is denied.
    assert_eq!(
        hook(
            &args,
            Some(&call("mcp__linear-work__list_issues", json!({})))
        ),
        (0, String::new(), String::new())
    );
    let (code, stdout, _) = hook(&args, Some(&call("mcp__other__call", json!({}))));
    assert_eq!(code, 0);
    assert!(reason(&stdout).contains("has no tool"), "{stdout}");
}
