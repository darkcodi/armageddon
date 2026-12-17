//! The command lines of plan §3.5, as pure functions, so the daemon, `armctl doctor
//! --probe` and the app's Open live all run exactly the same flags.
//!
//! Sessions pass MCP and settings by separate private files. The probe can
//! edit the settings JSON before spawn. One-shot calls have no MCP config
//! and pass only their fixed auto-memory setting inline.

use std::ffi::OsString;
use std::path::PathBuf;

use serde_json::{Map, Value, json};

use crate::claude::env::clean_env;
use crate::model::MCP_SERVER;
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

/// The `--settings` JSON of a session: auto-memory and git instructions off, the role's
/// pre-allowed MCP tools, the hook, and the coder's sandbox.
pub fn session_settings(spec: &SessionSpec) -> Value {
    let role = spec.role_spec();
    let mut s = Map::new();
    s.insert("autoMemoryEnabled".into(), json!(false));
    s.insert("includeGitInstructions".into(), json!(false));
    s.insert("permissions".into(), json!({ "allow": role.allow_rules() }));
    fence_settings(&mut s, spec.hook.as_ref(), role.sandbox);
    Value::Object(s)
}

/// The hook and the sandbox, written once for every session that has them.
fn fence_settings(s: &mut Map<String, Value>, hook: Option<&HookCommand>, sandbox: bool) {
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
        // A host without the sandbox refuses to start the session
        // (startup_failure_reason "sandbox_required_unavailable"), never
        // runs it unsandboxed.
        s.insert(
            "sandbox".into(),
            json!({
                "enabled": true,
                "failIfUnavailable": true,
                "allowUnsandboxedCommands": false,
            }),
        );
    }
}

/// The `--mcp-config` JSON: our server alone.
pub fn mcp_config(server: &McpServer) -> Value {
    let env: Map<String, Value> = server
        .env
        .iter()
        .map(|(k, v)| (k.clone(), Value::String(v.clone())))
        .collect();
    json!({ "mcpServers": { MCP_SERVER: {
        "type": "stdio",
        "command": server.command,
        "args": server.args,
        "env": env,
    } } })
}

/// A JSON argument as RFC 8785 writes it (proto's JCS, the workspace's one canonical
/// form): its bytes depend on the value alone, never on serde_json's `preserve_order`,
/// which a build that includes the app turns on for every crate.
pub fn canonical(v: &Value) -> Result<String, SpecError> {
    armageddon_proto::jcs::to_string(v).map_err(|e| SpecError::NotCanonical(e.to_string()))
}

/// The flags that fence a session to its role: on every start, resume and Open live
/// alike (a resume keeps no flags: S3).
fn fence_flags(spec: &SessionSpec) -> Result<Vec<String>, SpecError> {
    let mcp_config = spec
        .mcp_config
        .to_str()
        .ok_or_else(|| SpecError::McpConfig(spec.mcp_config.to_string_lossy().into_owned()))?;
    Ok(vec![
        "--restricted".into(),
        "--disable-slash-commands".into(),
        "--tools".into(),
        spec.role_spec().tools_arg(),
        "--strict-mcp-config".into(),
        "--mcp-config".into(),
        mcp_config.to_owned(),
    ])
}

/// The role's settings, model and prompt, as fixed as the fence.
fn config_flags(spec: &SessionSpec) -> Result<Vec<String>, SpecError> {
    let mut a = vec![
        "--settings".into(),
        canonical(&session_settings(spec))?,
        "--model".into(),
        spec.model().to_owned(),
    ];
    if let Some(p) = &spec.prompt {
        a.extend(["--append-system-prompt".into(), p.clone()]);
    }
    Ok(a)
}

/// A fresh, confined file reader. The checked review batch is its only
/// output. This launch has no generic Reviewer MCP capabilities.
pub(super) fn reviewer_args(
    spec: &crate::runtime::AdmittedReviewer,
) -> Result<Vec<String>, SpecError> {
    let mut args: Vec<String> = [
        "-p",
        "--verbose",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--session-id",
        spec.ticket.session.as_str(),
        "--restricted",
        "--disable-slash-commands",
        "--tools",
        "Read,Grep,Glob",
        "--strict-mcp-config",
        "--permission-prompt-tool",
        "stdio",
        "--settings",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    args.extend([
        canonical(&json!({"autoMemoryEnabled":false,"includeGitInstructions":false,"permissions":{"allow":[]}}))?,
        "--model".into(), spec.model.as_str().into(), "--system-prompt".into(), spec.system.clone(),
    ]);
    if let Some(b) = spec.ticket.budget {
        args.extend(["--max-budget-usd".into(), b.arg()]);
    }
    Ok(args)
}

/// One admitted Coder turn: the six tools, fenced by the hook and the
/// sandbox, every ask answered by the runtime itself. No MCP server, no
/// pre-allowed rule, nothing of the person's settings (`--restricted`).
pub(super) fn coder_args(
    spec: &crate::runtime::AdmittedCoder,
    hook: &HookCommand,
) -> Result<Vec<String>, SpecError> {
    let role = crate::roles::CODER;
    let mut s = Map::new();
    s.insert("autoMemoryEnabled".into(), json!(false));
    s.insert("includeGitInstructions".into(), json!(false));
    s.insert("permissions".into(), json!({ "allow": [] }));
    fence_settings(&mut s, Some(hook), role.sandbox);
    // Unattended: its sandbox's proxy refuses every host without asking
    // (2.1.351 otherwise asks as SandboxNetworkAccess). Sessions a person
    // drives keep asking them.
    if let Some(Value::Object(sandbox)) = s.get_mut("sandbox") {
        sandbox.insert(
            "network".into(),
            json!({ "strictAllowlist": true, "allowedDomains": [] }),
        );
    }
    let mut args: Vec<String> = [
        "-p",
        "--verbose",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--session-id",
        spec.ticket.session.as_str(),
        "--restricted",
        "--disable-slash-commands",
        "--tools",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    args.extend([
        role.tools_arg(),
        "--strict-mcp-config".into(),
        "--permission-prompt-tool".into(),
        "stdio".into(),
        "--settings".into(),
        canonical(&Value::Object(s))?,
        "--model".into(),
        spec.model.as_str().into(),
        "--system-prompt".into(),
        spec.system.clone(),
    ]);
    if let Some(b) = spec.ticket.budget {
        args.extend(["--max-budget-usd".into(), b.arg()]);
    }
    Ok(args)
}

/// The persistent panel is always tool-free, including on resume. No
/// endpoint, config, pre-allowed rules or hooks are inherited from Assistant.
pub(super) fn assistant_args(
    spec: &crate::runtime::AdmittedAssistant,
) -> Result<Vec<String>, SpecError> {
    let mut args: Vec<_> = [
        "-p",
        "--verbose",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        if spec.resumed() {
            "--resume"
        } else {
            "--session-id"
        },
        spec.session().as_str(),
        "--restricted",
        "--disable-slash-commands",
        "--tools",
        "",
        "--strict-mcp-config",
        "--permission-prompt-tool",
        "stdio",
        "--include-partial-messages",
        "--settings",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    args.push(canonical(&json!({"autoMemoryEnabled":false,"includeGitInstructions":false,"permissions":{"allow":[]}}))?);
    args.extend([
        "--model".into(),
        spec.model.clone(),
        "--system-prompt".into(),
        spec.system.clone(),
    ]);
    if let Some(b) = spec.budget() {
        args.extend(["--max-budget-usd".into(), b.arg()]);
    }
    Ok(args)
}

/// A headless session's arguments, in plan §3.5's order.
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

/// Open live's arguments, for `claude` in the app's terminal: the role's flags again, and
/// `--permission-mode default`, since an interactive session otherwise starts in auto mode,
/// where a classifier approves calls. Its prompts are the person's to answer there.
pub fn open_live_args(spec: &SessionSpec) -> Result<Vec<String>, SpecError> {
    spec.check()?;
    let mut a = vec!["--resume".into(), spec.id.to_string()];
    a.extend(fence_flags(spec)?);
    a.extend(config_flags(spec)?);
    a.extend(["--permission-mode".into(), "default".into()]);
    Ok(a)
}

/// `--json-schema` turns down a schema that names its draft by `$schema` (2.1.348 knows
/// no 2020-12 meta-schema), so the key is dropped. The rest of the schema, `$defs` and
/// `$ref` included, is passed as it is, in canonical form.
pub fn schema_arg(schema: &Value) -> Result<String, SpecError> {
    let mut s = schema.clone();
    if let Value::Object(m) = &mut s {
        m.remove("$schema");
    }
    canonical(&s)
}

/// One structured call's arguments. The prompt goes on stdin.
pub fn inference_args(req: &InferenceRequest, schema: &Value) -> Result<Vec<String>, SpecError> {
    req.check()?;
    structured_args(req, schema)
}

pub(super) fn redraft_args(
    admitted: crate::playbook::reply::AdmittedRedraft,
) -> Result<(InferenceRequest, Vec<String>), SpecError> {
    let (req, schema) = admitted.into_parts();
    let args = structured_args(&req, &schema)?;
    Ok((req, args))
}

fn structured_args(req: &InferenceRequest, schema: &Value) -> Result<Vec<String>, SpecError> {
    let mut a: Vec<String> = ["-p", "--output-format", "json", "--json-schema"]
        .map(String::from)
        .into();
    a.push(schema_arg(schema)?);
    a.extend(["--system-prompt".into(), req.system_prompt.clone()]);
    a.extend(
        [
            "--tools",
            "",
            "--restricted",
            "--disable-slash-commands",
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

    #[test]
    fn only_the_unattended_coder_refuses_every_host_without_asking() {
        let (gone, _proof) = tokio::sync::oneshot::channel();
        let spec = crate::runtime::AdmittedCoder {
            ticket: crate::governor::Ticket {
                role: crate::Role::Coder,
                session: crate::SessionId::random(),
                budget: None,
                resumed: false,
            },
            model: "opus".parse().unwrap(),
            cwd: "/w".into(),
            system: "s".into(),
            gone,
            gate: None,
            tmp: "/d/claude-tmp/s".into(),
        };
        let hook = HookCommand {
            argv: vec!["/a/armctl".into(), "hook".into()],
        };
        let args = coder_args(&spec, &hook).unwrap();
        let i = args.iter().position(|a| a == "--settings").unwrap();
        let s: Value = serde_json::from_str(&args[i + 1]).unwrap();
        assert_eq!(
            s["sandbox"]["network"],
            json!({"strictAllowlist": true, "allowedDomains": []})
        );
        assert_eq!(s["sandbox"]["failIfUnavailable"], true);
    }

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

    // serde_json keeps insertion order under `preserve_order` (on in these tests, as in any
    // build with the app): the argument must be sorted all the same, nested keys included.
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
}
