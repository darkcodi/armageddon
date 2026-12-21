//! Integration tests for the v0.3.0 `PreToolUse` hook judge:
//! - hard credential `deny_read` enforced on EVERY tool class (including `Read`/`Grep`/`Glob`);
//! - reads outside `write_dirs` are allowed when not in `deny_read`;
//! - writes allowed inside any of N `write_dirs` and blocked outside (including `cwd`);
//! - `.git/hooks` and `.git/config` protected, `api_socket` and `$XDG_RUNTIME_DIR` blocked;
//! - malformed/oversized input denied, never returns allow.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use armageddon_agents::mcp::hook::{self, Class, Fence, MAX_INPUT, Verdict, class, judge};
use armageddon_agents::model::{AgentKind, BuiltinTool, SubagentCapability};
use armageddon_agents::roles::RoleSpec;
use serde_json::{Value, json};

struct Tree {
    _dir: tempfile::TempDir,
    cwd: PathBuf,
    dir_a: PathBuf,
    dir_b: PathBuf,
    outside: PathBuf,
    secret: PathBuf,
    api_socket: PathBuf,
}

fn tree() -> Tree {
    let dir = tempfile::Builder::new()
        .prefix("hook-it")
        .tempdir()
        .unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let cwd = root.join("empty-cwd");
    let dir_a = root.join("repo-a");
    let dir_b = root.join("repo-b");
    let outside = root.join("elsewhere");
    let secret = root.join("secret-home/.ssh");
    let api_socket = root.join("run/armageddon/api.sock");
    for d in [&cwd, &dir_a, &dir_b, &outside, &secret] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::create_dir_all(dir_a.join(".git/hooks")).unwrap();
    std::fs::create_dir_all(api_socket.parent().unwrap()).unwrap();
    std::fs::write(outside.join("readme.md"), "public").unwrap();
    std::fs::write(secret.join("id_ed25519"), "SECRET").unwrap();
    Tree {
        _dir: dir,
        cwd,
        dir_a,
        dir_b,
        outside,
        secret,
        api_socket,
    }
}

fn writer(t: &Tree) -> Fence {
    Fence {
        kind: AgentKind::Subagent,
        capability: SubagentCapability::WriteFolders,
        write_dirs: vec![t.dir_a.clone(), t.dir_b.clone()],
        deny_read: vec![t.secret.clone()],
        api_socket: Some(t.api_socket.clone()),
        extra_tools: Vec::new(),
        allowed_mcps: Vec::new(),
    }
}

fn reader(t: &Tree) -> Fence {
    Fence {
        kind: AgentKind::Subagent,
        capability: SubagentCapability::ReadOnly,
        write_dirs: Vec::new(),
        deny_read: vec![t.secret.clone()],
        api_socket: Some(t.api_socket.clone()),
        extra_tools: Vec::new(),
        allowed_mcps: Vec::new(),
    }
}

fn lead(t: &Tree) -> Fence {
    Fence {
        kind: AgentKind::Lead,
        capability: SubagentCapability::ReadOnly,
        write_dirs: Vec::new(),
        deny_read: vec![t.secret.clone()],
        api_socket: Some(t.api_socket.clone()),
        extra_tools: Vec::new(),
        allowed_mcps: Vec::new(),
    }
}

fn call(cwd: &Path, tool: &str, input: Value) -> Vec<u8> {
    json!({
        "session_id": "s",
        "hook_event_name": "PreToolUse",
        "cwd": cwd,
        "tool_name": tool,
        "tool_input": input,
    })
    .to_string()
    .into_bytes()
}

fn call_tool(t: &Tree, f: &Fence, tool: &str, input: Value) -> Verdict {
    judge(f, &call(&t.cwd, tool, input))
}

fn denied(v: &Verdict) -> &str {
    match v {
        Verdict::Deny(r) => r,
        Verdict::Pass => panic!("expected Deny, got Pass"),
    }
}

#[test]
fn unreadable_or_oversized_input_is_denied() {
    let t = tree();
    let f = writer(&t);
    let big = vec![b' '; MAX_INPUT + 1];
    for (input, why) in [
        (big.as_slice(), "larger than 1 MiB"),
        (b"{not json".as_slice(), "not JSON"),
        (b"".as_slice(), "not JSON"),
        (br#"{"tool_input": {}}"#.as_slice(), "no tool_name"),
        (br#"{"tool_name": 7}"#.as_slice(), "no tool_name"),
    ] {
        let v = judge(&f, input);
        let r = denied(&v);
        assert!(
            r.starts_with("Armageddon's hook couldn't read this call"),
            "{r}"
        );
        assert!(r.contains(why), "{r}");
    }
}

#[test]
fn deny_uses_pre_tool_use_shape_and_pass_prints_nothing() {
    let v = Verdict::Deny("No.".into());
    assert_eq!(
        v.output().unwrap(),
        json!({"hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": "deny",
            "permissionDecisionReason": "No.",
        }})
    );
    assert_eq!(Verdict::Pass.output(), None);
}

#[test]
fn role_tools_are_enforced_for_all_primitives() {
    let t = tree();
    for (kind, cap, f) in [
        (AgentKind::Lead, SubagentCapability::ReadOnly, lead(&t)),
        (
            AgentKind::Subagent,
            SubagentCapability::ReadOnly,
            reader(&t),
        ),
        (
            AgentKind::Subagent,
            SubagentCapability::WriteFolders,
            writer(&t),
        ),
    ] {
        let spec = RoleSpec::of(kind, cap);
        for b in BuiltinTool::ALL {
            let v = call_tool(
                &t,
                &f,
                b.name(),
                match b {
                    BuiltinTool::Read => json!({"file_path": t.outside.join("readme.md")}),
                    BuiltinTool::Grep => json!({"path": t.outside, "pattern": "x"}),
                    BuiltinTool::Glob => json!({"path": t.outside, "pattern": "*"}),
                    BuiltinTool::Write => {
                        json!({"file_path": t.dir_a.join("a.txt"), "content": "x"})
                    }
                    BuiltinTool::Edit => json!({
                        "file_path": t.dir_a.join("a.txt"),
                        "old_string": "a",
                        "new_string": "b"
                    }),
                    BuiltinTool::Bash => json!({"command": "echo ok"}),
                    BuiltinTool::WebSearch => json!({"query": "rust"}),
                    BuiltinTool::WebFetch => json!({"url": "https://example.com"}),
                },
            );
            if spec.tools.contains(&b) {
                assert_eq!(v, Verdict::Pass, "{kind:?} {cap:?} {:?}", b);
            } else {
                assert!(matches!(v, Verdict::Deny(_)), "{kind:?} {cap:?} {:?}", b);
            }
        }
    }
    assert_eq!(
        class("mcp__armageddon__bridge_read__slack__thread"),
        Class::DynamicRead
    );
    assert_eq!(
        class("mcp__armageddon__bridge_propose__slack__message_reply"),
        Class::DynamicPropose
    );
}

#[test]
fn reads_outside_write_dirs_pass_while_deny_read_blocks_every_class() {
    let t = tree();
    symlink(t.secret.join("id_ed25519"), t.dir_a.join("sneaky")).unwrap();
    for f in [lead(&t), reader(&t), writer(&t)] {
        // Non-denied reads outside write_dirs pass.
        assert_eq!(
            call_tool(
                &t,
                &f,
                "Read",
                json!({"file_path": t.outside.join("readme.md")})
            ),
            Verdict::Pass
        );
        assert_eq!(
            call_tool(&t, &f, "Grep", json!({"path": t.outside, "pattern": "pub"})),
            Verdict::Pass
        );
        assert_eq!(
            call_tool(
                &t,
                &f,
                "Glob",
                json!({"path": t.outside, "pattern": "*.md"})
            ),
            Verdict::Pass
        );
        // Direct and symlinked deny_read paths blocked on Read, Grep, Glob.
        for bad in [t.secret.join("id_ed25519"), t.dir_a.join("sneaky")] {
            assert!(matches!(
                call_tool(&t, &f, "Read", json!({"file_path": bad})),
                Verdict::Deny(_)
            ));
            assert!(matches!(
                call_tool(&t, &f, "Grep", json!({"path": bad, "pattern": "."})),
                Verdict::Deny(_)
            ));
            assert!(matches!(
                call_tool(&t, &f, "Glob", json!({"path": bad, "pattern": "*"})),
                Verdict::Deny(_)
            ));
        }
    }
    // Also blocked on Write and Bash for WriteFolders subagent.
    let w = writer(&t);
    assert!(matches!(
        call_tool(
            &t,
            &w,
            "Write",
            json!({"file_path": t.secret.join("x"), "content": "x"})
        ),
        Verdict::Deny(_)
    ));
    assert!(matches!(
        call_tool(
            &t,
            &w,
            "Bash",
            json!({"command": format!("cat {}/id_ed25519", t.secret.display())})
        ),
        Verdict::Deny(_)
    ));
}

#[test]
fn writes_allowed_in_any_write_dir_and_blocked_outside_including_cwd() {
    let t = tree();
    let f = writer(&t);
    symlink(&t.outside, t.dir_a.join("escape")).unwrap();
    // Inside dir_a or dir_b passes.
    for p in [
        t.dir_a.join("src/main.rs"),
        t.dir_b.join("README.md"),
        t.dir_a.join("new/nested/file.txt"),
    ] {
        assert_eq!(
            call_tool(&t, &f, "Write", json!({"file_path": p, "content": "ok"})),
            Verdict::Pass,
            "{}",
            p.display()
        );
    }
    // Outside (including cwd, escape symlink, .git/hooks, .git/config) blocked.
    for p in [
        t.cwd.join("in-cwd.txt"),
        t.outside.join("pwn.txt"),
        t.dir_a.join("escape/pwn.txt"),
        t.dir_a.join(".git/hooks/pre-commit"),
        t.dir_a.join(".git/config"),
    ] {
        assert!(
            matches!(
                call_tool(&t, &f, "Write", json!({"file_path": p, "content": "no"})),
                Verdict::Deny(_)
            ),
            "{}",
            p.display()
        );
    }
}

#[test]
fn symlink_loop_exceeding_limit_is_denied() {
    let t = tree();
    let f = writer(&t);
    let a = t.dir_a.join("loop-a");
    let b = t.dir_a.join("loop-b");
    symlink(&b, &a).unwrap();
    symlink(&a, &b).unwrap();
    assert!(matches!(
        call_tool(&t, &f, "Write", json!({"file_path": a, "content": "x"})),
        Verdict::Deny(_)
    ));
}

#[test]
fn bash_allows_external_reads_and_blocks_external_writes_and_api_socket() {
    let t = tree();
    let f = writer(&t);
    for ok in [
        format!("cat {}/readme.md", t.outside.display()),
        format!("git -C {} log -n 3", t.outside.display()),
        format!("echo hi > {}/out.txt", t.dir_a.display()),
        format!("echo hi >> {}/out.txt", t.dir_b.display()),
        "cargo test 2>/dev/null".to_owned(),
    ] {
        assert_eq!(
            call_tool(&t, &f, "Bash", json!({"command": ok})),
            Verdict::Pass,
            "{ok}"
        );
    }
    for bad in [
        format!("echo x > {}/pwn.txt", t.outside.display()),
        format!("echo x > {}/in-cwd.txt", t.cwd.display()),
        format!("echo x | tee {}/pwn.txt", t.outside.display()),
        format!("rm {}/readme.md", t.outside.display()),
        format!("mv {}/a {}/b", t.dir_a.display(), t.outside.display()),
        format!("cp {}/a {}/b", t.dir_a.display(), t.outside.display()),
        format!("ln -s x {}/l", t.outside.display()),
        format!("curl --unix-socket {} http://x/", t.api_socket.display()),
        "ls $XDG_RUNTIME_DIR/armageddon".to_owned(),
        "cat $'\\x2fetc/passwd'".to_owned(),
    ] {
        assert!(
            matches!(
                call_tool(&t, &f, "Bash", json!({"command": bad})),
                Verdict::Deny(_)
            ),
            "{bad}"
        );
    }
}

#[test]
fn command_encodes_kind_capability_write_dirs_deny_read_and_socket() {
    let cmd = hook::command(
        "/bin/armctl",
        AgentKind::Subagent,
        SubagentCapability::WriteFolders,
        &[PathBuf::from("/w/one"), PathBuf::from("/w/two")],
        &[PathBuf::from("/h/.ssh"), PathBuf::from("/h/.aws")],
        Some(Path::new("/run/arm/api.sock")),
    );
    assert_eq!(
        cmd.argv,
        [
            "/bin/armctl",
            "hook",
            "--kind",
            "subagent",
            "--capability",
            "write_folders",
            "--write-dir",
            "/w/one",
            "--write-dir",
            "/w/two",
            "--deny-read",
            "/h/.ssh",
            "--deny-read",
            "/h/.aws",
            "--api-socket",
            "/run/arm/api.sock",
        ]
    );
}
