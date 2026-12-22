//! The command lines for Claude Code sessions and inference calls, as pure functions, so the
//! daemon, `armctl doctor --probe` and the app's Open live all run exactly the same flags.
//!
//! Wave 0 empirical findings on `claude 2.1.352`:
//! - `--setting-sources ""` + `--strict-mcp-config` WITHOUT `--restricted` ignores user config
//!   (`CLAUDE.md`, `.claude/rules/`, `.claude/commands/`) AND lets `Read`/`Grep`/`Glob` read
//!   outside `cwd` (while `armctl hook` enforces `--deny-read` and `--write-dir`).
//! - Dropping `--disable-slash-commands` enables `/compact` over `-p --input-format stream-json`.
//! - `--permission-mode manual` is used for interactive Open live sessions.
//! - `--autocompact auto` is always passed for sessions.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;

use serde_json::{Map, Value, json};

use crate::claude::env::clean_env;
use crate::model::MCP_SERVER;
use crate::sandbox::canonical_existing;
use crate::spec::{HookCommand, InferenceRequest, McpServer, SessionSpec, SpecError};

/// A process to start: what the probe, the daemon and the app's terminal run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchSpec {
    pub program: PathBuf,
    pub args: Vec<String>,
    /// The whole environment; the child gets nothing else.
    pub env: Vec<(OsString, OsString)>,
    pub cwd: PathBuf,
}

/// Whether a session starts fresh or picks up its transcript.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Start {
    New,
    Resume,
}

/// The `--settings` JSON of a session: auto-memory and git instructions off, the agent's
/// pre-allowed tools/MCPs, the hook, and (whenever `Bash` is enabled) the OS sandbox with
/// `filesystem.allowWrite` and `filesystem.denyRead`.
pub fn session_settings(spec: &SessionSpec) -> Value {
    let effective = spec.effective_tools();
    let mut s = Map::new();
    s.insert("autoMemoryEnabled".into(), json!(false));
    s.insert("includeGitInstructions".into(), json!(false));
    s.insert(
        "permissions".into(),
        json!({ "allow": effective.allow_rules() }),
    );
    // Sandboxed Bash and read-only tools can otherwise skip can_use_tool.
    // Explicit Ask is a per-call decision, even inside an allowed folder.
    let mut ask: Vec<_> = effective
        .builtins
        .iter()
        .filter(|b| {
            b.as_configurable().map_or(spec.ask_reads, |tool| {
                spec.tool_policy.builtin_mode(tool)
                    == armageddon_proto::local_api::tools::ToolMode::Ask
            })
        })
        .map(|b| b.name().to_owned())
        .collect();
    for (name, mode) in &effective.external_mcps {
        if *mode == armageddon_proto::local_api::tools::ToolMode::Ask {
            ask.push(format!("mcp__{}", super::user_mcp::mcp_wire_prefix(name)));
        }
    }
    if !ask.is_empty() {
        s["permissions"]["ask"] = json!(ask);
    }
    let allow_write = canonical_existing(&spec.write_dirs);
    fence_settings(
        &mut s,
        spec.hook.as_ref(),
        effective.needs_sandbox(),
        &allow_write,
        &spec.deny_read,
    );
    if ask.iter().any(|name| name == "Bash") {
        s["sandbox"]["autoAllowBashIfSandboxed"] = json!(false);
    }
    Value::Object(s)
}

/// The hook and the sandbox, written once for every session that has them.
fn fence_settings(
    s: &mut Map<String, Value>,
    hook: Option<&HookCommand>,
    sandbox: bool,
    allow_write: &[PathBuf],
    deny_read: &[PathBuf],
) {
    if let Some(hook) = hook {
        s.insert(
            "hooks".into(),
            json!({ "PreToolUse": [{
                "matcher": "*",
                "hooks": [{ "type": "command", "command": shell_line(hook) }],
            }] }),
        );
    }
    if sandbox {
        let allow_write: Vec<String> = allow_write
            .iter()
            .map(|p| p.display().to_string())
            .collect();
        let deny_read: Vec<String> = deny_read.iter().map(|p| p.display().to_string()).collect();
        // A host without the sandbox refuses to start the session
        // (startup_failure_reason "sandbox_required_unavailable"), never
        // runs it unsandboxed.
        s.insert(
            "sandbox".into(),
            json!({
                "enabled": true,
                "failIfUnavailable": true,
                "allowUnsandboxedCommands": false,
                "filesystem": {
                    "allowWrite": allow_write,
                    "denyRead": deny_read,
                },
            }),
        );
    }
}

/// The `--mcp-config` JSON: our server alone.
pub fn mcp_config(server: &McpServer) -> Value {
    mcp_config_with_extra(server, &BTreeMap::new())
}

/// The `--mcp-config` JSON: our server plus any enabled user-level MCP servers.
/// `"armageddon"` is always owned by Armageddon and can never be overwritten.
pub fn mcp_config_with_extra(server: &McpServer, extra: &BTreeMap<String, Value>) -> Value {
    let env: Map<String, Value> = server
        .env
        .iter()
        .map(|(k, v)| (k.clone(), Value::String(v.clone())))
        .collect();
    let mut servers = Map::new();
    for (name, cfg) in extra {
        if !name.eq_ignore_ascii_case(MCP_SERVER) && cfg.is_object() {
            servers.insert(name.clone(), cfg.clone());
        }
    }
    servers.insert(
        MCP_SERVER.to_owned(),
        json!({
            "type": "stdio",
            "command": server.command,
            "args": server.args,
            "env": env,
        }),
    );
    json!({ "mcpServers": Value::Object(servers) })
}

/// A JSON argument as RFC 8785 writes it (proto's JCS, the workspace's one canonical form).
pub fn canonical(v: &Value) -> Result<String, SpecError> {
    armageddon_proto::jcs::to_string(v).map_err(|e| SpecError::NotCanonical(e.to_string()))
}

/// The flags that configure a session's isolation and MCP tools: on start, resume and Open
/// live alike.
fn fence_flags(spec: &SessionSpec) -> Result<Vec<String>, SpecError> {
    let mcp_config = spec
        .mcp_config
        .to_str()
        .ok_or_else(|| SpecError::McpConfig(spec.mcp_config.to_string_lossy().into_owned()))?;
    Ok(vec![
        "--setting-sources".into(),
        String::new(),
        "--tools".into(),
        spec.effective_tools().tools_arg(),
        "--strict-mcp-config".into(),
        "--mcp-config".into(),
        mcp_config.to_owned(),
    ])
}

/// The session's settings, model, compaction mode, and static system prompt.
fn config_flags(spec: &SessionSpec) -> Result<Vec<String>, SpecError> {
    let mut a = vec![
        "--settings".into(),
        canonical(&session_settings(spec))?,
        "--model".into(),
        spec.model().to_owned(),
        "--autocompact".into(),
        "auto".into(),
    ];
    if let Some(p) = &spec.prompt {
        a.extend(["--append-system-prompt".into(), p.clone()]);
    }
    Ok(a)
}

/// A headless session's arguments.
pub fn session_args(spec: &SessionSpec, start: Start) -> Result<Vec<String>, SpecError> {
    spec.check()?;
    let mut a: Vec<String> = [
        "-p",
        "--verbose",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
    ]
    .map(String::from)
    .into();
    a.push(
        match start {
            Start::New => "--session-id",
            Start::Resume => "--resume",
        }
        .into(),
    );
    a.push(spec.id.to_string());
    a.extend(fence_flags(spec)?);
    a.extend(["--permission-prompt-tool".into(), "stdio".into()]);
    a.extend(config_flags(spec)?);
    if let Some(b) = spec.budget {
        a.extend(["--max-budget-usd".into(), b.arg()]);
    }
    a.push("--include-partial-messages".into());
    Ok(a)
}

/// Open live's arguments, for `claude` in the app's terminal: the session's flags again, and
/// `--permission-mode manual`, since an interactive session otherwise starts in auto mode.
pub fn open_live_args(spec: &SessionSpec) -> Result<Vec<String>, SpecError> {
    spec.check()?;
    let mut a = vec!["--resume".into(), spec.id.to_string()];
    a.extend(fence_flags(spec)?);
    a.extend(config_flags(spec)?);
    a.extend(["--permission-mode".into(), "manual".into()]);
    Ok(a)
}

/// `--json-schema` turns down a schema that names its draft by `$schema`, so the key is
/// dropped. The rest is passed in canonical form.
pub fn schema_arg(schema: &Value) -> Result<String, SpecError> {
    let mut s = schema.clone();
    if let Value::Object(m) = &mut s {
        m.remove("$schema");
    }
    canonical(&s)
}

/// One structured call's arguments (Categorizer). The prompt goes on stdin.
pub fn inference_args(req: &InferenceRequest, schema: &Value) -> Result<Vec<String>, SpecError> {
    req.check()?;
    let mut a: Vec<String> = ["-p", "--output-format", "json", "--json-schema"]
        .map(String::from)
        .into();
    a.push(schema_arg(schema)?);
    a.extend(["--system-prompt".into(), req.system_prompt.clone()]);
    a.extend(
        [
            "--setting-sources",
            "",
            "--tools",
            "",
            "--strict-mcp-config",
            "--no-session-persistence",
            "--settings",
        ]
        .map(String::from),
    );
    a.push(canonical(&json!({ "autoMemoryEnabled": false }))?);
    a.extend(["--model".into(), req.model().to_owned()]);
    if let Some(b) = req.budget {
        a.extend(["--max-budget-usd".into(), b.arg()]);
    }
    Ok(a)
}

/// Open live as a whole command, for the app to run in its terminal.
pub fn open_live_launch<I>(
    program: PathBuf,
    parent_env: I,
    spec: &SessionSpec,
) -> Result<LaunchSpec, SpecError>
where
    I: IntoIterator<Item = (OsString, OsString)>,
{
    Ok(LaunchSpec {
        program,
        args: open_live_args(spec)?,
        env: clean_env(parent_env),
        cwd: spec.cwd.clone(),
    })
}

/// The hook's command line, each word quoted for `sh`.
pub fn shell_line(hook: &HookCommand) -> String {
    hook.argv
        .iter()
        .map(|w| shell_quote(w))
        .collect::<Vec<_>>()
        .join(" ")
}

fn shell_quote(word: &str) -> String {
    let plain = !word.is_empty()
        && word
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-./=:,@+%".contains(&b));
    if plain {
        word.to_owned()
    } else {
        format!("'{}'", word.replace('\'', r"'\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{AgentKind, SessionId, SubagentCapability};

    #[test]
    fn quotes_what_the_shell_would_split_or_expand() {
        let hook = HookCommand {
            argv: vec![
                "/opt/arm ctl".into(),
                "hook".into(),
                "--run=r1".into(),
                "it's".into(),
                "$HOME".into(),
                String::new(),
            ],
        };
        assert_eq!(
            shell_line(&hook),
            r#"'/opt/arm ctl' hook --run=r1 'it'\''s' '$HOME' ''"#
        );
    }

    #[test]
    fn schema_loses_only_its_draft() {
        let s = json!({"$schema": "x", "type": "object", "$defs": {"K": {}}});
        assert_eq!(
            schema_arg(&s).unwrap(),
            r#"{"$defs":{"K":{}},"type":"object"}"#
        );
    }

    #[test]
    fn json_arguments_are_canonical_whatever_the_insertion_order() {
        let mut inner = Map::new();
        inner.insert("z".into(), json!(1));
        inner.insert("a".into(), json!(2));
        let mut outer = Map::new();
        outer.insert("type".into(), json!("object"));
        outer.insert("properties".into(), Value::Object(inner));
        let s = Value::Object(outer);
        assert_eq!(
            schema_arg(&s).unwrap(),
            r#"{"properties":{"a":2,"z":1},"type":"object"}"#
        );
    }

    #[test]
    fn a_schema_with_no_canonical_form_is_refused() {
        let s = json!({"type": "integer", "maximum": u64::MAX});
        assert!(matches!(schema_arg(&s), Err(SpecError::NotCanonical(_))));
    }

    #[test]
    fn session_flags_and_sandbox_settings_follow_wave_0() {
        let tmp = tempfile::tempdir().unwrap();
        let w1 = tmp.path().join("repo-a");
        std::fs::create_dir(&w1).unwrap();
        let missing = tmp.path().join("missing-dir");
        let deny = PathBuf::from("/home/alice/.ssh");

        let spec = SessionSpec {
            disabled: vec![],
            ask_reads: false,
            kind: AgentKind::Subagent,
            capability: SubagentCapability::WriteFolders,
            id: SessionId::parse("11111111-1111-4111-8111-111111111111").unwrap(),
            cwd: tmp.path().join("empty"),
            model: Some("opus".into()),
            prompt: Some("Constitution.".into()),
            budget: None,
            mcp_config: PathBuf::from("/tmp/mcp.json"),
            hook: Some(HookCommand {
                argv: vec!["armctl".into(), "hook".into()],
            }),
            write_dirs: vec![w1.clone(), missing],
            deny_read: vec![deny.clone()],
            sandbox_dir: None,
            tool_policy: Default::default(),
            active_mcps: Vec::new(),
        };

        let args = session_args(&spec, Start::New).unwrap();
        assert!(!args.contains(&"--restricted".to_string()));
        assert!(!args.contains(&"--disable-slash-commands".to_string()));
        assert!(args.windows(2).any(|w| w == ["--setting-sources", ""]));
        assert!(args.windows(2).any(|w| w == ["--autocompact", "auto"]));
        assert!(args.contains(&"--strict-mcp-config".to_string()));

        let settings = session_settings(&spec);
        assert_eq!(settings["sandbox"]["enabled"], true);
        assert_eq!(settings["sandbox"]["failIfUnavailable"], true);
        assert_eq!(settings["sandbox"]["allowUnsandboxedCommands"], false);
        assert_eq!(
            settings["sandbox"]["filesystem"]["allowWrite"],
            json!([std::fs::canonicalize(&w1).unwrap().display().to_string()])
        );
        assert_eq!(
            settings["sandbox"]["filesystem"]["denyRead"],
            json!([deny.display().to_string()])
        );

        use armageddon_proto::local_api::tools::{ConfigurableTool, ToolMode};
        let mut spec = spec;
        spec.tool_policy
            .set_builtin(ConfigurableTool::Bash, ToolMode::Ask);
        spec.ask_reads = true;
        let settings = session_settings(&spec);
        assert_eq!(settings["sandbox"]["autoAllowBashIfSandboxed"], false);
        let ask = settings["permissions"]["ask"].as_array().unwrap();
        for name in ["Bash", "Read", "Grep", "Glob"] {
            assert!(ask.contains(&json!(name)));
        }

        let live = open_live_args(&spec).unwrap();
        assert!(
            live.windows(2)
                .any(|w| w == ["--permission-mode", "manual"])
        );
        assert!(!live.contains(&"default".to_string()));
    }
}
