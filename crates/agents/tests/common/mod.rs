//! Shared by the integration tests: a temp folder per test, the fake `claude`, and specs.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use armageddon_agents::{
    AgentEvent, AgentKind, Budget, HookCommand, SessionHandle, SessionId, SessionSpec,
    SubagentCapability,
};
use serde_json::Value;

pub const ID: &str = "6b7b1d2e-3c4d-4e5f-8a9b-0c1d2e3f4a5b";
/// A value the parent env holds under names that must not reach `claude`.
pub const SECRET: &str = "SECRET-VALUE-a81f";

pub fn fake_claude() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_fake-claude"))
}

/// A test's folders: `work` is the session's cwd, `log` the fake's records.
pub struct Dirs {
    pub tmp: tempfile::TempDir,
    pub work: PathBuf,
    pub log: PathBuf,
    pub script: PathBuf,
}

impl Dirs {
    pub fn new(script: &Value) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let work = tmp.path().join("work");
        let log = tmp.path().join("log");
        std::fs::create_dir_all(&work).unwrap();
        let script_path = tmp.path().join("script.json");
        std::fs::write(&script_path, serde_json::to_vec(script).unwrap()).unwrap();
        Self {
            tmp,
            work,
            log,
            script: script_path,
        }
    }

    /// The daemon's environment, as the runtime is given it: what claude needs, what it
    /// must never see, and what the fake reads.
    pub fn parent_env(&self) -> Vec<(OsString, OsString)> {
        let mut env: Vec<(OsString, OsString)> = [
            ("PATH", std::env::var("PATH").unwrap_or_default()),
            ("HOME", "/home/someone".into()),
            ("CLAUDE_CONFIG_DIR", "/home/someone/.claude-work".into()),
            ("CLAUDECODE", SECRET.into()),
            ("CLAUDE_CODE_ENTRYPOINT", SECRET.into()),
            ("ANTHROPIC_API_KEY", SECRET.into()),
            ("ARMAGEDDON_TOKEN", SECRET.into()),
            ("ARMAGEDDON_URL", SECRET.into()),
            ("SSH_AUTH_SOCK", SECRET.into()),
            ("GITHUB_TOKEN", SECRET.into()),
            ("GITLAB_TOKEN", SECRET.into()),
            ("AWS_SECRET_ACCESS_KEY", SECRET.into()),
        ]
        .into_iter()
        .map(|(k, v)| (k.into(), v.into()))
        .collect();
        env.push(("FAKE_CLAUDE_SCRIPT".into(), self.script.clone().into()));
        env.push(("FAKE_CLAUDE_LOG".into(), self.log.clone().into()));
        env
    }

    pub fn argv(&self) -> Vec<String> {
        serde_json::from_slice(&std::fs::read(self.log.join("argv.json")).unwrap()).unwrap()
    }

    pub fn env(&self) -> serde_json::Map<String, Value> {
        serde_json::from_slice(&std::fs::read(self.log.join("env.json")).unwrap()).unwrap()
    }

    /// What the driver wrote to the fake's stdin, a line each.
    pub fn stdin(&self) -> Vec<String> {
        std::fs::read_to_string(self.log.join("stdin.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }
}

/// The `--mcp-config` path a spec names: no file is read through it in these tests.
pub const MCP_CONFIG: &str = "/run/armageddon/mcp/r1/mcp.json";

pub fn hook() -> HookCommand {
    HookCommand {
        argv: vec![
            "/usr/bin/armctl".into(),
            "hook".into(),
            "--run".into(),
            "r1".into(),
        ],
    }
}

pub fn spec(kind: AgentKind, capability: SubagentCapability, cwd: &Path) -> SessionSpec {
    SessionSpec {
        disabled: vec![],
        ask_reads: false,
        kind,
        capability,
        id: SessionId::parse(ID).unwrap(),
        cwd: cwd.to_owned(),
        model: None,
        prompt: Some("PROMPT".into()),
        budget: Some(Budget::usd(0.5).unwrap()),
        mcp_config: MCP_CONFIG.into(),
        hook: Some(hook()),
        write_dirs: Vec::new(),
        deny_read: Vec::new(),
        sandbox_dir: None,
        tool_policy: Default::default(),
        active_mcps: Vec::new(),
    }
}

mod wait;
#[allow(unused_imports)]
pub use wait::{BOUND, w, within};

/// The next event, or a failure after 10 s.
pub async fn next(h: &mut SessionHandle) -> Option<AgentEvent> {
    tokio::time::timeout(Duration::from_secs(10), h.next_event())
        .await
        .expect("no event within 10 s")
}

/// Events up to and including the first that `stop` matches.
pub async fn until(h: &mut SessionHandle, stop: impl Fn(&AgentEvent) -> bool) -> Vec<AgentEvent> {
    let mut out = Vec::new();
    loop {
        let e = next(h).await.expect("the session ended first");
        let done = stop(&e);
        out.push(e);
        if done {
            return out;
        }
    }
}

/// Every event to the end.
pub async fn all(h: &mut SessionHandle) -> Vec<AgentEvent> {
    let mut out = Vec::new();
    while let Some(e) = next(h).await {
        out.push(e);
    }
    out
}

pub fn is_result(e: &AgentEvent) -> bool {
    matches!(e, AgentEvent::Result(_))
}

/// No line the driver sent has `updatedPermissions` in an answer.
pub fn assert_no_updated_permissions(lines: &[String]) {
    for l in lines {
        let v: Value = serde_json::from_str(l).unwrap();
        if let Some(d) = v.pointer("/response/response") {
            assert!(d.get("updatedPermissions").is_none(), "{l}");
        }
        assert!(!l.contains("updatedPermissions"), "{l}");
    }
}
