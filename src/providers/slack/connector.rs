//! The bundled Claude Code command only runs the signed-in Slack connector.
use super::*;
use std::{
    env, fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::Command,
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(120);
const INVALID_REPORT: &str = "Invalid Slack connector response. Check your Claude Code version.";
const CHANGED: &str = "Slack account changed. Reconnect to confirm it.";
const MOD_FILES: [(&str, &str); 3] = [
    (
        ".claude-plugin/plugin.json",
        include_str!("mod/.claude-plugin/plugin.json"),
    ),
    ("hooks/hooks.json", include_str!("mod/hooks/hooks.json")),
    ("hooks/register.js", include_str!("mod/hooks/register.js")),
];

#[derive(serde::Serialize)]
pub(super) struct Call {
    pub tool: &'static str,
    pub input: Value,
}

pub(in crate::providers) struct Connector<'a> {
    cancel: &'a AtomicBool,
    deadline: Instant,
    program: &'a Path,
    pub user: String,
}

impl<'a> Connector<'a> {
    pub fn connect(c: &Connection, cancel: &'a AtomicBool) -> Result<Self, String> {
        Self::with_program(c, cancel, Path::new("claude"))
    }

    pub(super) fn with_program(
        c: &Connection,
        cancel: &'a AtomicBool,
        program: &'a Path,
    ) -> Result<Self, String> {
        if c.address != SLACK_MCP || !c.credential.is_empty() {
            return Err(RECONNECT.into());
        }
        let mut connector = Self {
            cancel,
            deadline: Instant::now() + TIMEOUT,
            program,
            user: c.account.clone(),
        };
        if connector.user.is_empty() {
            let report = connector.run(&[])?;
            connector.user = s(&report, "user").into();
        }
        if !is_user_id(&connector.user) {
            return Err(CHANGED.into());
        }
        Ok(connector)
    }

    pub(super) fn expired(&self) -> bool {
        Instant::now() >= self.deadline || self.cancel.load(std::sync::atomic::Ordering::Acquire)
    }

    fn run(&self, calls: &[Call]) -> Result<Value, String> {
        if self.expired() {
            return Err(http::DEADLINE.into());
        }
        let work = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .map_err(|_| "Cannot create the Slack working directory.")?;
        let plugin = work.path().join("plugin");
        install(&plugin).map_err(|_| "Cannot prepare the Slack connector.")?;
        let cwd = work.path().join("work");
        fs::create_dir(&cwd).map_err(|_| "Cannot create the Slack working directory.")?;
        // Block an unhandled slash command before Claude Code can send it to a model.
        let settings = json!({
            "allowedMcpServers":[{"serverUrl":format!("{SLACK_MCP}/*")}],
            "autoMemoryEnabled":false, "includeGitInstructions":false,
            "hooks":{"UserPromptSubmit":[{"hooks":[{"type":"command","command":"exit 2","onFailure":"block"}]}]}
        });
        // Desktop launchers often supply a shorter PATH than the login shell.
        let mut paths: Vec<_> = env::split_paths(&env::var_os("PATH").unwrap_or_default())
            .filter(|p| p.is_absolute())
            .collect();
        if let Some(home) = env::var_os("HOME").filter(|home| Path::new(home).is_absolute()) {
            paths.push(Path::new(&home).join(".local/bin"));
        }
        paths.extend(["/opt/homebrew/bin".into(), "/usr/local/bin".into()]);
        let mut cmd = Command::new(self.program);
        cmd.current_dir(cwd)
            .env_clear()
            .env("PATH", env::join_paths(paths).map_err(|_| "Invalid PATH.")?)
            .env("TMPDIR", work.path())
            .env("MCP_CONNECTION_NONBLOCKING", "false")
            .env("CLAUDE_CODE_MCP_CONNECTOR_PREWAIT_MS", "20000")
            .env("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1")
            .env("CLAUDE_CODE_DISABLE_GIT_INSTRUCTIONS", "1")
            .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
            .args([
                "-p",
                "--output-format",
                "json",
                "--no-session-persistence",
                "--setting-sources",
                "project",
                "--settings",
                &settings.to_string(),
                "--plugin-dir",
            ])
            .arg(plugin)
            .args([
                "--tools",
                "",
                "--model",
                "claude-haiku-5-5",
                "--max-turns",
                "1",
                "--max-budget-usd",
                "0.01",
            ]);
        for name in [
            "HOME",
            "CLAUDE_CONFIG_DIR",
            "XDG_RUNTIME_DIR",
            "DBUS_SESSION_BUS_ADDRESS",
            "LANG",
        ] {
            if let Some(value) = env::var_os(name) {
                cmd.env(name, value);
            }
        }
        let input = format!(
            "/armageddon-slack {}",
            json!({"account":self.user,"calls":calls})
        );
        let mut output = Vec::new();
        let result = crate::runtime::pump(
            &mut cmd,
            input.as_bytes(),
            self.cancel,
            self.deadline.saturating_duration_since(Instant::now()),
            16 * 1024 * 1024,
            |bytes| {
                output.extend_from_slice(bytes);
                Ok(())
            },
        );
        // The hook exits non-zero for definite refusals. Keep their diagnostics
        // distinct from a lost write acknowledgment, without echoing raw CLI output.
        let write = calls
            .iter()
            .any(|c| matches!(c.tool, "slack_send_message" | "slack_add_reaction"));
        let uncertain = |why: &str| {
            if write {
                format!("Unknown: {why}")
            } else {
                why.to_owned()
            }
        };
        let report: Value = serde_json::from_slice(&output)
            .map_err(|_| uncertain(result.as_ref().err().map_or(INVALID_REPORT, String::as_str)))?;
        let answer = s(&report, "result");
        if report["is_error"] == true
            && (answer.contains("/login") || answer.to_lowercase().contains("not logged in"))
        {
            return Err("Sign in to Claude Code and connect Slack.".into());
        }
        if report["num_turns"] != 0
            || !report["modelUsage"]
                .as_object()
                .is_some_and(|m| m.is_empty())
        {
            return Err(uncertain("Expected a Slack command without a model turn."));
        }
        let body: Value = answer
            .strip_prefix("armageddon-slack: ")
            .and_then(|v| serde_json::from_str(v).ok())
            .ok_or_else(|| uncertain(INVALID_REPORT))?;
        if body["connected"] == false || body["noProfile"] == true {
            return Err("Connect Slack in Claude.ai Settings → Connectors and retry.".into());
        }
        if body["changed"] == true {
            return Err(CHANGED.into());
        }
        if body["refused"].is_string() {
            return Err("Slack connector refused the command.".into());
        }
        result.map_err(|why| uncertain(&why))?;
        if !body["results"]
            .as_array()
            .is_some_and(|r| r.len() == calls.len())
            || (!self.user.is_empty() && body["user"] != self.user)
        {
            return Err(uncertain(INVALID_REPORT));
        }
        Ok(body)
    }

    pub(super) fn batch(&self, calls: &[Call]) -> Result<Vec<Result<String, String>>, String> {
        let body = self.run(calls)?;
        Ok(calls
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let entry = &body["results"][i];
                let result = &entry["result"];
                if entry["refused"].is_string() || result["isError"] == true {
                    return Err(format!("Slack refused {}. Check your access.", c.tool));
                }
                let text = match &result["content"] {
                    Value::String(text) => text.clone(),
                    Value::Array(blocks) => blocks
                        .iter()
                        .filter(|b| b["type"] == "text")
                        .filter_map(|b| b["text"].as_str())
                        .collect(),
                    _ => String::new(),
                };
                if text.is_empty() {
                    return Err(
                        if matches!(c.tool, "slack_send_message" | "slack_add_reaction") {
                            "Unknown: Slack did not confirm the action.".into()
                        } else {
                            INVALID_REPORT.into()
                        },
                    );
                }
                Ok(text)
            })
            .collect())
    }

    pub(super) fn one(&self, call: Call) -> Result<String, String> {
        self.batch(&[call])?.pop().ok_or(INVALID_REPORT)?
    }
}

fn install(dir: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dir.join(".claude-plugin"))?;
    fs::create_dir(dir.join("hooks"))?;
    for (file, text) in MOD_FILES {
        fs::write(dir.join(file), text)?;
    }
    Ok(())
}
