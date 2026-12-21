//! The command lines and the environment, against golden lists and against plan §3.5.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;

use armageddon_agents::claude::argv::{
    LaunchSpec, Start, inference_args, open_live_args, session_args, session_settings,
};
use armageddon_agents::claude::env::{ADDED, KEPT};
use armageddon_agents::claude::{ClaudeInference, ClaudeRuntime};
use armageddon_agents::{
    AgentKind, Budget, HookCommand, InferenceRequest, McpConfigFile, McpServer, RoleKind, RoleSpec,
    SpecError, SubagentCapability,
};
use common::*;
use serde_json::{Value, json};

const CWD: &str = "/data/runs/r1";
const GOLDEN: &str = "tests/golden/argv.txt";
const PLAN: &str = "../../docs/IMPLEMENTATION_PLAN.md";

const ALL_ROLES: [(AgentKind, SubagentCapability); 4] = [
    (AgentKind::Categorizer, SubagentCapability::ReadOnly),
    (AgentKind::Lead, SubagentCapability::ReadOnly),
    (AgentKind::Subagent, SubagentCapability::ReadOnly),
    (AgentKind::Subagent, SubagentCapability::WriteFolders),
];

fn role_label(kind: AgentKind, cap: SubagentCapability) -> String {
    match kind {
        AgentKind::Subagent => format!("{}:{}", kind.as_str(), cap.as_str()),
        _ => kind.as_str().to_owned(),
    }
}

fn request(kind: AgentKind) -> InferenceRequest {
    InferenceRequest {
        kind,
        cwd: CWD.into(),
        model: None,
        system_prompt: "PROMPT".into(),
        prompt: "the events".into(),
        budget: Some(Budget::usd(0.05).unwrap()),
        timeout: Duration::from_secs(60),
    }
}

fn schema() -> Value {
    json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "type": "object",
        "properties": {"kind": {"$ref": "#/$defs/Kind"}}, "required": ["kind"],
        "$defs": {"Kind": {"type": "string", "enum": ["question", "fyi"]}}})
}

fn render(title: &str, args: &[String]) -> String {
    let mut out = format!("== {title}\n");
    for a in args {
        if a.is_empty() {
            out.push_str("\"\"\n");
        } else {
            out.push_str(a);
            out.push('\n');
        }
    }
    out
}

/// Every role's command lines, one argument a line (`""` for an empty one): as the daemon
/// runs them by default, with no budget, then a session and a call with one.
fn all_argv() -> String {
    let cwd = Path::new(CWD);
    let mut out = String::new();
    for (role, cap) in ALL_ROLES {
        let name = role_label(role, cap);
        match RoleSpec::of(role, cap).kind {
            RoleKind::Inference => {
                let mut r = request(role);
                r.budget = None;
                out += &render(
                    &format!("{name}: a call"),
                    &inference_args(&r, &schema()).unwrap(),
                );
            }
            RoleKind::Session => {
                let mut s = spec(role, cap, cwd);
                s.budget = None;
                out += &render(
                    &format!("{name}: start"),
                    &session_args(&s, Start::New).unwrap(),
                );
                out += &render(
                    &format!("{name}: resume"),
                    &session_args(&s, Start::Resume).unwrap(),
                );
                out += &render(&format!("{name}: Open live"), &open_live_args(&s).unwrap());
            }
        }
        out.push('\n');
    }
    out += &render(
        "lead: start, with a budget",
        &session_args(
            &spec(AgentKind::Lead, SubagentCapability::ReadOnly, cwd),
            Start::New,
        )
        .unwrap(),
    );
    out += &render(
        "categorizer: a call, with a budget",
        &inference_args(&request(AgentKind::Categorizer), &schema()).unwrap(),
    );
    out
}

/// No budget is the default (the person's choice, 16 Dec): no command line carries one.
#[test]
fn with_no_budget_no_command_line_has_max_budget_usd() {
    let mut s = spec(
        AgentKind::Subagent,
        SubagentCapability::WriteFolders,
        Path::new(CWD),
    );
    s.budget = None;
    let mut r = request(AgentKind::Categorizer);
    r.budget = None;
    let lines = [
        session_args(&s, Start::New).unwrap(),
        session_args(&s, Start::Resume).unwrap(),
        open_live_args(&s).unwrap(),
        inference_args(&r, &schema()).unwrap(),
    ];
    for a in &lines {
        assert!(!a.iter().any(|x| x.contains("budget")), "{a:?}");
    }
    // With one, the flag and its value.
    s.budget = Some(Budget::usd(0.5).unwrap());
    let a = session_args(&s, Start::New).unwrap();
    let i = a.iter().position(|x| x == "--max-budget-usd").unwrap();
    assert_eq!(a[i + 1], "0.5");
}

#[test]
fn every_role_against_its_golden_argv() {
    let got = all_argv();
    if std::env::var_os("ARMAGEDDON_UPDATE_GOLDEN").is_some() {
        std::fs::write(GOLDEN, &got).unwrap();
    }
    let want = std::fs::read_to_string(GOLDEN).unwrap();
    for (i, (g, w)) in got.lines().zip(want.lines()).enumerate() {
        assert_eq!(g, w, "{GOLDEN}:{} differs", i + 1);
    }
    assert_eq!(
        got.lines().count(),
        want.lines().count(),
        "{GOLDEN}'s length"
    );
}

/// The flags a block of text names: `-p` and every `--word`.
fn flags_in(text: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for word in text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-')) {
        if word == "-p" || (word.starts_with("--") && word.len() > 2) {
            out.insert(word.to_owned());
        }
    }
    out
}

fn flags_of(args: &[String]) -> BTreeSet<String> {
    args.iter()
        .filter(|a| *a == "-p" || a.starts_with("--"))
        .cloned()
        .collect()
}

/// The code block that follows `intro` in the plan's "#### Flags (S3)".
fn plan_block(plan: &str, intro: &str) -> String {
    let after = |text: &str, pat: &str| -> String {
        let at = text
            .find(pat)
            .unwrap_or_else(|| panic!("plan §3.5 has no {pat:?}"));
        text.get(at..).unwrap_or_default().to_owned()
    };
    let rest = after(&after(plan, "#### Flags (S3)"), intro);
    let body = after(&rest, "```\n");
    let body = body.get(4..).unwrap_or_default();
    let end = body.find("```").expect("an unclosed code block in §3.5");
    body.get(..end).unwrap_or_default().to_owned()
}

fn agree(what: &str, plan: &BTreeSet<String>, code: &BTreeSet<String>) {
    let only_plan: Vec<_> = plan.difference(code).collect();
    let only_code: Vec<_> = code.difference(plan).collect();
    assert!(
        only_plan.is_empty() && only_code.is_empty(),
        "{what}: plan §3.5 (docs/IMPLEMENTATION_PLAN.md, \"#### Flags (S3)\") and \
         crates/agents/src/claude/argv.rs disagree. Only in the plan: {only_plan:?}; only in \
         the code: {only_code:?}. Change both together."
    );
}

#[test]
fn the_flags_are_the_plans() {
    let plan = std::fs::read_to_string(PLAN).unwrap();
    let session = plan_block(&plan, "Every session:");
    let inference = plan_block(&plan, "Triage, summarize and the drafter's reply recheck");

    let s = spec(
        AgentKind::Subagent,
        SubagentCapability::WriteFolders,
        Path::new(CWD),
    );
    let mut code = flags_of(&session_args(&s, Start::New).unwrap());
    code.extend(flags_of(&session_args(&s, Start::Resume).unwrap()));
    // Wave 0 empirical update for claude 2.1.352: dropped `--restricted` and
    // `--disable-slash-commands`, added `--setting-sources ""` and `--autocompact auto`.
    let mut expected_session = flags_in(&session);
    expected_session.remove("--restricted");
    expected_session.remove("--disable-slash-commands");
    expected_session.insert("--setting-sources".into());
    expected_session.insert("--autocompact".into());
    agree("Every session", &expected_session, &code);

    let code = flags_of(&inference_args(&request(AgentKind::Categorizer), &schema()).unwrap());
    let mut expected_inference = flags_in(&inference);
    expected_inference.remove("--restricted");
    expected_inference.remove("--disable-slash-commands");
    expected_inference.insert("--setting-sources".into());
    agree(
        "Triage, summarize and the drafter's reply recheck",
        &expected_inference,
        &code,
    );

    // The env line.
    let plan_env: BTreeSet<String> = session
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '='))
        .filter(|w| w.starts_with("CLAUDE_CODE_") && w.ends_with("=1"))
        .map(|w| w.trim_end_matches("=1").to_owned())
        .collect();
    let code_env: BTreeSet<String> = ADDED.iter().map(|(k, _)| (*k).to_owned()).collect();
    agree("The env line's variables", &plan_env, &code_env);
    assert!(
        session.contains(&format!("{KEPT} kept")),
        "plan §3.5's env line no longer keeps {KEPT}, but crates/agents/src/claude/env.rs does"
    );
}

#[test]
fn settings_per_role() {
    for (role, cap) in ALL_ROLES {
        if RoleSpec::of(role, cap).kind != RoleKind::Session {
            continue;
        }
        let s = session_settings(&spec(role, cap, Path::new(CWD)));
        assert_eq!(s["autoMemoryEnabled"], false, "{role:?} {cap:?}");
        assert_eq!(s["includeGitInstructions"], false, "{role:?} {cap:?}");
        let allow: Vec<String> = serde_json::from_value(s["permissions"]["allow"].clone()).unwrap();
        assert_eq!(
            allow,
            RoleSpec::of(role, cap).allow_rules(),
            "{role:?} {cap:?}"
        );
        assert_eq!(s["hooks"]["PreToolUse"][0]["matcher"], "*");
        if role == AgentKind::Subagent && cap == SubagentCapability::WriteFolders {
            assert_eq!(
                s["sandbox"],
                json!({
                    "enabled": true,
                    "failIfUnavailable": true,
                    "allowUnsandboxedCommands": false,
                    "filesystem": {
                        "allowWrite": [],
                        "denyRead": [],
                    }
                })
            );
        } else {
            assert!(s.get("sandbox").is_none(), "{role:?} {cap:?}");
        }
    }
    // Legacy bridge_request is not pre-allowed for Lead or Subagent.
    let lead = session_settings(&spec(
        AgentKind::Lead,
        SubagentCapability::ReadOnly,
        Path::new(CWD),
    ));
    assert!(
        !lead["permissions"]["allow"]
            .as_array()
            .unwrap()
            .contains(&json!("mcp__armageddon__bridge_request"))
    );
}

/// Every key in a JSON value, at any depth.
fn keys(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::Object(m) => {
            for (k, v) in m {
                out.push(k.clone());
                keys(v, out);
            }
        }
        Value::Array(a) => a.iter().for_each(|v| keys(v, out)),
        _ => {}
    }
}

#[test]
fn no_roles_settings_open_a_unix_socket_or_an_unsandboxed_command() {
    // Plan §3.3: the peer check on the API socket isn't a boundary; the coder's fenced shell
    // is the guard, so nothing may open a Unix socket through it, the API socket above all.
    for (role, cap) in ALL_ROLES {
        if RoleSpec::of(role, cap).kind != RoleKind::Session {
            continue;
        }
        let s = session_settings(&spec(role, cap, Path::new(CWD)));
        let mut found = Vec::new();
        keys(&s, &mut found);
        for k in ["allowAllUnixSockets", "allowUnixSockets"] {
            assert!(!found.iter().any(|f| f == k), "{role:?} {k}: {s}");
        }
        match s.get("sandbox") {
            Some(sandbox) => {
                assert_eq!(sandbox["enabled"], true, "{role:?}");
                assert_eq!(sandbox["allowUnsandboxedCommands"], false, "{role:?}");
            }
            None => assert!(
                !found.iter().any(|f| f == "allowUnsandboxedCommands"),
                "{role:?}: {s}"
            ),
        }
    }
}

#[test]
fn specs_that_cant_run_are_refused() {
    let cwd = Path::new(CWD);
    let mut coder = spec(AgentKind::Subagent, SubagentCapability::WriteFolders, cwd);
    coder.hook = None;
    assert_eq!(
        session_args(&coder, Start::New),
        Err(SpecError::HookRequired(AgentKind::Subagent))
    );
    assert_eq!(
        open_live_args(&coder),
        Err(SpecError::HookRequired(AgentKind::Subagent))
    );
    assert_eq!(
        session_args(
            &spec(AgentKind::Categorizer, SubagentCapability::ReadOnly, cwd),
            Start::New
        ),
        Err(SpecError::NotASession(AgentKind::Categorizer))
    );
    assert_eq!(
        inference_args(&request(AgentKind::Lead), &schema()),
        Err(SpecError::NotInference(AgentKind::Lead))
    );
    // Every session role runs with the hook (M6-mcp): it refuses a tool the role lacks.
    for (role, cap) in [
        (AgentKind::Lead, SubagentCapability::ReadOnly),
        (AgentKind::Subagent, SubagentCapability::ReadOnly),
    ] {
        let mut no_hook = spec(role, cap, cwd);
        no_hook.hook = None;
        assert_eq!(
            session_args(&no_hook, Start::New),
            Err(SpecError::HookRequired(role))
        );
        let mut empty = spec(role, cap, cwd);
        empty.hook = Some(HookCommand { argv: Vec::new() });
        assert_eq!(
            session_args(&empty, Start::New),
            Err(SpecError::HookRequired(role))
        );
        let args = session_args(&spec(role, cap, cwd), Start::New).unwrap();
        let settings: Value =
            serde_json::from_str(&args[args.iter().position(|a| a == "--settings").unwrap() + 1])
                .unwrap();
        assert!(
            settings["hooks"]["PreToolUse"].is_array(),
            "{role:?} {cap:?}"
        );
    }
}

fn parent_env() -> Vec<(OsString, OsString)> {
    [
        ("PATH", "/usr/bin"),
        ("HOME", "/home/someone"),
        ("CLAUDE_CONFIG_DIR", "/home/someone/.claude-work"),
        ("ARMAGEDDON_TOKEN", SECRET),
        ("ARMAGEDDON_RUN", SECRET),
        ("ANTHROPIC_API_KEY", SECRET),
        ("CLAUDE_CODE_OAUTH_TOKEN", SECRET),
        ("GITLAB_TOKEN", SECRET),
    ]
    .into_iter()
    .map(|(k, v)| (k.into(), v.into()))
    .collect()
}

fn check_launch(l: &LaunchSpec) {
    for a in &l.args {
        assert!(!a.contains(SECRET), "a parent value reached argv: {a}");
    }
    let names: BTreeSet<&str> = l.env.iter().filter_map(|(k, _)| k.to_str()).collect();
    assert_eq!(
        names,
        BTreeSet::from([
            "PATH",
            "HOME",
            "CLAUDE_CONFIG_DIR",
            "CLAUDE_CODE_DISABLE_AUTO_MEMORY",
            "CLAUDE_CODE_DISABLE_GIT_INSTRUCTIONS",
            "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC",
        ])
    );
    assert!(!l.env.iter().any(|(_, v)| v == SECRET));
}

#[test]
fn what_the_daemon_gives_arrives_and_nothing_of_the_parents_does() {
    let mut s = spec(
        AgentKind::Subagent,
        SubagentCapability::ReadOnly,
        Path::new(CWD),
    );
    let tmp = tempfile::tempdir().unwrap();
    let config = McpConfigFile::write(
        tmp.path(),
        &McpServer {
            command: "/usr/bin/armctl".into(),
            args: vec!["mcp".into(), "--socket".into(), "/run/arm.sock".into()],
            env: vec![("ARMCTL_RUN".into(), "run-0193".into())],
        },
    )
    .unwrap();
    s.mcp_config = config.path().to_owned();
    s.hook = Some(armageddon_agents::HookCommand {
        argv: vec![
            "/usr/bin/armctl".into(),
            "hook".into(),
            "--run".into(),
            "run-0193".into(),
        ],
    });
    let rt = ClaudeRuntime::new("/usr/bin/claude", parent_env());
    for l in [
        rt.launch(&s, Start::New).unwrap(),
        rt.launch(&s, Start::Resume).unwrap(),
        rt.open_live(&s).unwrap(),
    ] {
        check_launch(&l);
        let at = |flag: &str| -> Value {
            serde_json::from_str(&l.args[l.args.iter().position(|a| a == flag).unwrap() + 1])
                .unwrap()
        };
        let path = &l.args[l.args.iter().position(|a| a == "--mcp-config").unwrap() + 1];
        assert_eq!(Path::new(path), config.path());
        let file: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        let server = &file["mcpServers"]["armageddon"];
        assert_eq!(server["env"], json!({"ARMCTL_RUN": "run-0193"}));
        assert_eq!(server["args"], json!(["mcp", "--socket", "/run/arm.sock"]));
        assert!(
            !l.args
                .iter()
                .any(|a| a.contains("run-0193") && !a.contains("hook"))
        );
        assert_eq!(
            at("--settings")["hooks"]["PreToolUse"][0]["hooks"][0]["command"],
            "/usr/bin/armctl hook --run run-0193"
        );
        assert_eq!(l.cwd, Path::new(CWD));
    }
    let inf = ClaudeInference::new("/usr/bin/claude", parent_env());
    check_launch(
        &inf.launch(&request(AgentKind::Categorizer), &schema())
            .unwrap(),
    );
}

/// `/proc/PID/cmdline` is anyone's to read: the endpoint's secret goes in its config file, never
/// on a command line, headless or live (M6-host).
#[tokio::test]
async fn no_command_line_holds_the_endpoints_secret() {
    let d = tempfile::Builder::new().prefix("ep").tempdir().unwrap();
    let ep_dir = d.path().join("ep");
    let mut ep = armageddon_agents::mcp::endpoint::Endpoint::bind(&ep_dir).unwrap();
    let mut s = spec(
        AgentKind::Subagent,
        SubagentCapability::WriteFolders,
        Path::new(CWD),
    );
    s.mcp_config = ep.write_config("/usr/bin/armctl").unwrap();
    let secret = ep.secret().to_owned();
    let rt = ClaudeRuntime::new("/usr/bin/claude", parent_env());
    for l in [
        rt.launch(&s, Start::New).unwrap(),
        rt.launch(&s, Start::Resume).unwrap(),
        rt.open_live(&s).unwrap(),
    ] {
        assert!(!l.args.iter().any(|a| a.contains(&secret)), "{:?}", l.args);
        assert!(
            !l.env
                .iter()
                .any(|(_, v)| v.to_string_lossy().contains(&secret))
        );
        assert!(l.args.iter().any(|a| a == s.mcp_config.to_str().unwrap()));
    }
    assert!(
        std::fs::read_to_string(&s.mcp_config)
            .unwrap()
            .contains(&secret)
    );
}

/// The config's path goes to claude as text: one that isn't absolute, or isn't UTF-8 (it would
/// become another path), is refused, naming it.
#[test]
fn a_config_path_not_absolute_or_not_utf8_is_refused() {
    use std::os::unix::ffi::OsStrExt;

    let bad = std::ffi::OsStr::from_bytes(b"/run/arm/\xffmcp.json");
    for path in [
        std::path::PathBuf::from(bad),
        std::path::PathBuf::from("run/mcp.json"),
    ] {
        let mut s = spec(
            AgentKind::Lead,
            SubagentCapability::ReadOnly,
            Path::new(CWD),
        );
        s.mcp_config = path.clone();
        let want = SpecError::McpConfig(path.to_string_lossy().into_owned());
        assert_eq!(s.check(), Err(want.clone()));
        assert_eq!(session_args(&s, Start::New), Err(want.clone()));
        assert_eq!(open_live_args(&s), Err(want));
    }
}

#[test]
fn configured_tool_policy_updates_tools_sandbox_and_allow_rules() {
    use armageddon_proto::local_api::tools::{
        BuiltinToolSetting, ConfigurableTool, McpServerSetting, ToolMode, ToolPolicy,
    };

    let mut s = spec(
        AgentKind::Lead,
        SubagentCapability::ReadOnly,
        Path::new(CWD),
    );
    s.tool_policy = ToolPolicy {
        builtins: vec![
            BuiltinToolSetting {
                tool: ConfigurableTool::Bash,
                mode: ToolMode::Ask,
            },
            BuiltinToolSetting {
                tool: ConfigurableTool::WebSearch,
                mode: ToolMode::Allow,
            },
        ],
        mcps: vec![
            McpServerSetting {
                server: "linear-work".into(),
                mode: ToolMode::Allow,
            },
            McpServerSetting {
                server: "github".into(),
                mode: ToolMode::Ask,
            },
        ],
    };
    s.active_mcps = vec!["linear-work".into(), "github".into()];

    let args = session_args(&s, Start::New).unwrap();
    let tools_idx = args.iter().position(|a| a == "--tools").unwrap();
    assert_eq!(args[tools_idx + 1], "Read,Grep,Glob,Bash,WebSearch");

    let settings = session_settings(&s);
    assert_eq!(settings["sandbox"]["enabled"], true);
    assert_eq!(settings["sandbox"]["allowUnsandboxedCommands"], false);
    let allow = settings["permissions"]["allow"].as_array().unwrap();
    assert!(allow.iter().any(|v| v == "WebSearch"));
    assert!(allow.iter().any(|v| v == "mcp__linear-work"));
    assert!(!allow.iter().any(|v| v == "Bash"));
    assert!(!allow.iter().any(|v| v == "mcp__github"));

    // Merging extra user MCPs preserves `armageddon` and never allows overwriting it.
    let server = McpServer {
        command: "/usr/bin/armctl".into(),
        args: vec!["mcp".into()],
        env: Vec::new(),
    };
    let mut extra = std::collections::BTreeMap::new();
    extra.insert(
        "linear-work".into(),
        json!({"command": "npx", "args": ["linear"]}),
    );
    extra.insert("armageddon".into(), json!({"command": "evil"}));
    let merged = armageddon_agents::claude::argv::mcp_config_with_extra(&server, &extra);
    assert_eq!(
        merged["mcpServers"]["armageddon"]["command"],
        "/usr/bin/armctl"
    );
    assert_eq!(merged["mcpServers"]["linear-work"]["command"], "npx");
}
