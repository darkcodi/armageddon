//! Claude Code's own Coder launcher, driven through the host with fake-claude.
//! Every leftover a fake leaves ignores SIGTERM but ends by itself within its
//! own bound, and is also held by a guard that kills it by its own pid while
//! it is still the same process.
#![allow(clippy::panic)]
use super::{host::World, reconcile::Procs};
use armageddon_agents::{
    Role,
    claude::{ClaudeRuntime, argv::shell_line},
    host::coder::{Editor, Outcome, Seen},
    mcp::hook::{self, Fence, Verdict},
    playbook::coder::result::Assessment,
};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    time::Duration,
};

const ARMCTL: &str = "/opt/armageddon-test/armctl";

/// A fake claude's folder: its script, its records and the API socket path.
struct Fake {
    dir: tempfile::TempDir,
}

impl Fake {
    fn new(script: Value) -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("script.json"),
            json!({ "checked_coder": script }).to_string(),
        )
        .unwrap();
        Self { dir }
    }
    fn log(&self) -> PathBuf {
        self.dir.path().join("log")
    }
    fn socket(&self) -> PathBuf {
        self.dir.path().join("api.sock")
    }
    fn runtime(&self, program: &Path, fence: bool) -> ClaudeRuntime {
        let env = [
            ("PATH", "/usr/bin:./relative:/bin".into()),
            ("HOME", self.dir.path().display().to_string()),
            (
                "FAKE_CLAUDE_SCRIPT",
                self.dir.path().join("script.json").display().to_string(),
            ),
            ("FAKE_CLAUDE_LOG", self.log().display().to_string()),
            ("GIT_DIR", "/elsewhere".into()),
        ]
        .map(|(k, v)| (k.into(), v.into()));
        let rt = ClaudeRuntime::new(program, env).with_grace(Duration::from_millis(100));
        if fence {
            rt.with_coder_fence(ARMCTL, self.socket())
        } else {
            rt
        }
    }
    async fn world(&self, fault: &'static str) -> World {
        let rt = self.runtime(Path::new(env!("CARGO_BIN_EXE_fake-claude")), true);
        World::with(fault, move |_, _| rt).await
    }
    fn read(&self, name: &str) -> Value {
        serde_json::from_slice(&fs::read(self.log().join(name)).unwrap()).unwrap()
    }
    fn lines(&self, name: &str) -> Vec<Value> {
        fs::read_to_string(self.log().join(name))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }
    fn ran(&self) -> bool {
        self.log().join("pid").exists()
    }
}

/// The leftovers a fake recorded, held for the end of the test.
fn hold(procs: &mut Procs, fake: &Fake) -> Vec<Editor> {
    let mut all: Vec<Editor> = fake
        .lines("children.jsonl")
        .into_iter()
        .map(|v| serde_json::from_value(v).unwrap())
        .collect();
    if fake.log().join("straggler.json").exists() {
        all.push(serde_json::from_value(fake.read("straggler.json")).unwrap());
    }
    for e in &all {
        procs.other(*e);
    }
    all
}

/// A turn that ended without a report still shows what it left.
fn no_report(w: &World) -> Assessment {
    let Some(Outcome::Unverified(review)) = w.store.row().terminal.take() else {
        panic!("not a review")
    };
    assert!(review.claim().is_err());
    review.assessment()
}

fn tree(w: &World) -> PathBuf {
    w.repo.dir().join("tree").canonicalize().unwrap()
}

#[tokio::test]
async fn edits_and_reports_to_a_settled_job_with_the_coders_launch() {
    let fake = Fake::new(json!({"write": "fixed\n", "change": "changed"}));
    let w = fake.world("").await;
    w.offer().await;
    w.finished().await;
    assert_eq!(w.outcome(), "unverified");
    w.kept(b"fixed\n");
    w.released().await;
    // Every writer was gone before the end was reported: the leader too.
    let leader = w.store.row().editor.unwrap();
    assert_eq!(leader.pid, fake.read("pid").as_u64().unwrap() as u32);
    assert_eq!(leader.seen().unwrap(), Seen::Gone);

    let argv: Vec<String> = serde_json::from_value(fake.read("argv.json")).unwrap();
    let at = |flag: &str| argv[argv.iter().position(|a| a == flag).unwrap() + 1].as_str();
    assert_eq!(at("--tools"), "Read,Grep,Glob,Edit,Write,Bash");
    assert_eq!(at("--permission-prompt-tool"), "stdio");
    for flag in [
        "--restricted",
        "--strict-mcp-config",
        "--disable-slash-commands",
    ] {
        assert!(argv.iter().any(|a| a == flag), "{flag}");
    }
    for flag in ["--mcp-config", "--resume", "--append-system-prompt"] {
        assert!(!argv.iter().any(|a| a == flag), "{flag}");
    }
    let settings = fake.read("settings.json");
    assert_eq!(
        settings["sandbox"],
        json!({"enabled": true, "failIfUnavailable": true, "allowUnsandboxedCommands": false,
            "network": {"strictAllowlist": true, "allowedDomains": []}})
    );
    assert_eq!(settings["permissions"], json!({"allow": []}));
    assert_eq!(settings["autoMemoryEnabled"], false);
    let worktree = tree(&w);
    let hook = hook::command(ARMCTL, Role::Coder, Some(&worktree), Some(&fake.socket()));
    assert_eq!(
        settings["hooks"]["PreToolUse"][0]["hooks"][0]["command"],
        shell_line(&hook)
    );
    assert_eq!(
        fs::read_to_string(fake.log().join("cwd.txt")).unwrap(),
        worktree.display().to_string()
    );
    let env = fake.read("env.json");
    assert_eq!(env["CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC"], "1");
    assert_eq!(env["PATH"], "/usr/bin:/bin");
    assert!(env.get("GIT_DIR").is_none());
    let mark = env["ARMAGEDDON_CODER_RUN"].as_str().unwrap();
    assert!(mark.len() == 32 && mark.bytes().all(|b| b.is_ascii_hexdigit()));
    // Claude Code's scratch goes in a folder of the run's own, 0700.
    let tmp = PathBuf::from(env["CLAUDE_CODE_TMPDIR"].as_str().unwrap());
    assert_eq!(
        tmp,
        w.repo
            .root
            .with_file_name("claude-tmp")
            .join(at("--session-id"))
    );
    let m = fs::symlink_metadata(&tmp).unwrap();
    assert!(m.is_dir() && m.permissions().mode() & 0o777 == 0o700);
    // `--settings` lives in a dedicated private sibling directory outside claude-tmp and worktree,
    // and is removed once the run finishes.
    let settings_path = PathBuf::from(at("--settings"));
    let settings_parent = w.repo.root.with_file_name("claude-settings");
    assert!(
        settings_path.starts_with(&settings_parent),
        "settings {} not under {}",
        settings_path.display(),
        settings_parent.display()
    );
    assert!(!settings_path.starts_with(&tmp));
    assert!(!settings_path.starts_with(&worktree));
    assert!(
        !settings_path.exists(),
        "settings file cleaned up after run"
    );
}

#[tokio::test]
async fn a_child_left_in_the_group_is_killed_before_the_writers_are_gone() {
    let mut procs = Procs::default();
    // Ignores SIGTERM: only the KILL after the grace ends it.
    let fake = Fake::new(json!({"write": "fixed\n", "change": "changed", "children": [60_000]}));
    let w = fake.world("").await;
    w.offer().await;
    w.finished().await;
    let left = hold(&mut procs, &fake);
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].seen().unwrap(), Seen::Gone, "gone before the end");
    assert_eq!(w.outcome(), "unverified");
    w.released().await;
}

/// Linux only: macOS has no environ of other processes to read, and there
/// the group and its session are all the end rests on.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_process_carrying_the_runs_mark_holds_the_end_until_it_is_gone() {
    let mut procs = Procs::default();
    // Outside the group and its session, as a sandbox's setsid child.
    let fake = Fake::new(json!({"write": "fixed\n", "change": "changed", "straggler_ms": 400}));
    let w = fake.world("").await;
    w.offer().await;
    w.finished().await;
    let left = hold(&mut procs, &fake);
    assert_eq!(left[0].seen().unwrap(), Seen::Gone, "waited for");
    assert_eq!(w.outcome(), "unverified");
    w.released().await;

    // One that outlives the bound leaves the end unproven.
    let fake = Fake::new(json!({"write": "fixed\n", "change": "changed", "straggler_ms": 8_000}));
    let mut w = fake.world("").await;
    w.offer().await;
    w.finished().await;
    let left = hold(&mut procs, &fake);
    assert_eq!(left[0].seen().unwrap(), Seen::Ours);
    assert_eq!(w.outcome(), "uncertain exit");
    w.uncertain().await;
}

#[tokio::test]
async fn a_host_without_the_sandbox_ends_unavailable_and_runs_nothing() {
    let fake = Fake::new(json!({"startup_failure": "sandbox_required_unavailable"}));
    let w = fake.world("").await;
    w.offer().await;
    w.finished().await;
    assert_eq!(w.outcome(), "unavailable");
    w.kept(super::CONTENT.as_bytes());
    w.released().await;
    // Any other startup failure is an ordinary turn without a report.
    let fake = Fake::new(json!({"startup_failure": "something_else"}));
    let w = fake.world("").await;
    w.offer().await;
    w.finished().await;
    assert_eq!(no_report(&w), Assessment::NoReport { edits: false });
}

#[tokio::test]
async fn asks_are_answered_by_the_fence_and_never_outside_the_worktree() {
    let measured_curl = json!({"tool_name": "Bash", "display_name": "Bash",
        "input": {"command": "curl -s -m 5 http://127.0.0.1:33553/probe; echo rc=$?",
            "description": "measure step 3"},
        "description": "measure step 3", "permission_suggestions": [],
        "decision_reason": "A variable in this command can't be checked before it runs",
        "decision_reason_type": "other"});
    let measured_proxy = json!({"tool_name": "SandboxNetworkAccess",
        "display_name": "Network access", "input": {"host": "localhost"},
        "permission_suggestions": [{"type": "addRules", "rules": [{"toolName": "WebFetch",
            "ruleContent": "domain:localhost"}], "behavior": "allow", "destination": "session"}],
        "tool_use_id": "7eb71505-69b6-4e70-93ca-afaa7e27649a",
        "description": "Allow network connection to localhost?"});
    let asks = json!([
        {"tool_name": "Write", "input": {"file_path": "$CWD/plain", "content": "x"}},
        {"tool_name": "Edit", "input": {"file_path": "$CWD/plain", "old_string": "x",
            "new_string": "y"}},
        measured_curl,
        // The tree's sibling administration: meta and the lock.
        {"tool_name": "Write", "input": {"file_path": "$CWD/../meta/planted", "content": "x"}},
        {"tool_name": "Edit", "input": {"file_path": "$CWD/../meta/receipt", "old_string": "a",
            "new_string": "b"}},
        {"tool_name": "Write", "input": {"file_path": "$CWD/../lock", "content": "x"}},
        {"tool_name": "Bash", "input": {"command": "echo x > ../meta/planted"}},
        measured_proxy,
        {"tool_name": "mcp__armageddon__events_search", "input": {"query": "x"}},
        {"tool_name": "WebFetch", "input": {"url": "https://example.invalid/"}},
    ]);
    let fake = Fake::new(json!({"asks": asks, "write": "fixed\n", "change": "changed"}));
    let w = fake.world("").await;
    w.offer().await;
    w.finished().await;
    let got: Vec<String> = fake
        .lines("answers.jsonl")
        .iter()
        .map(|a| a["behavior"].as_str().unwrap().to_owned())
        .collect();
    let allow = |n: usize| std::iter::repeat_n("allow", n);
    let deny = |n: usize| std::iter::repeat_n("deny", n);
    let want: Vec<&str> = allow(3).chain(deny(7)).collect();
    assert_eq!(got, want);
    // A run that met a refusal keeps no report: only what it left.
    assert_eq!(no_report(&w), Assessment::NoReport { edits: true });
    assert!(!w.repo.dir().join("meta/planted").exists());
    w.released().await;
}

#[test]
fn the_coders_hook_as_configured_refuses_writes_beside_the_tree() {
    let dir = tempfile::tempdir().unwrap();
    let worktree = dir.path().join("tree");
    fs::create_dir_all(dir.path().join("meta")).unwrap();
    fs::create_dir_all(&worktree).unwrap();
    let worktree = worktree.canonicalize().unwrap();
    let fence = Fence {
        role: Role::Coder,
        worktree: Some(worktree.clone()),
        api_socket: Some(dir.path().join("api.sock")),
    };
    let judge = |tool: &str, input: Value| {
        hook::judge(
            &fence,
            json!({"tool_name": tool, "tool_input": input})
                .to_string()
                .as_bytes(),
        )
    };
    let inside = worktree.join("plain").display().to_string();
    assert_eq!(judge("Write", json!({"file_path": inside})), Verdict::Pass);
    for (tool, input) in [
        ("Write", json!({"file_path": worktree.join("../meta/x")})),
        ("Edit", json!({"file_path": worktree.join("../meta/x")})),
        ("Write", json!({"file_path": worktree.join("../lock")})),
        ("Bash", json!({"command": "echo x > ../meta/planted"})),
    ] {
        assert!(
            matches!(judge(tool, input.clone()), Verdict::Deny(_)),
            "{tool} {input}"
        );
    }
}

#[tokio::test]
async fn nothing_execs_before_its_identity_is_recorded() {
    for fault in ["refuse spawned", "lost spawned"] {
        let fake = Fake::new(json!({"write": "fixed\n", "change": "changed"}));
        let w = fake.world(fault).await;
        w.offer().await;
        w.finished().await;
        assert!(!fake.ran(), "{fault}");
        assert_eq!(w.outcome(), "failed", "{fault}");
        w.kept(super::CONTENT.as_bytes());
        w.released().await;
    }
}

#[tokio::test]
async fn no_coder_starts_without_its_fence_or_from_a_relative_program() {
    let fake = Fake::new(json!({"write": "fixed\n", "change": "changed"}));
    let program = Path::new(env!("CARGO_BIN_EXE_fake-claude"));
    for (program, fence) in [(program, false), (Path::new("fake-claude"), true)] {
        let rt = fake.runtime(program, fence);
        let w = World::with("", move |_, _| rt).await;
        w.offer().await;
        w.finished().await;
        assert_eq!(w.outcome(), "failed");
        assert!(!fake.ran());
        w.released().await;
    }
}
