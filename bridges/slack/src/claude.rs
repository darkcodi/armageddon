//! The `claude -p` runner: one process for each batch of Slack tool calls.
//!
//! The bridge's own mod (in `mod/`) makes the calls through Claude Code's connection
//! to Slack, and Claude Code prints their raw results. No model turn runs.

use std::ffi::OsStr;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

use crate::slack::SERVER_URL;

const TIMEOUT: Duration = Duration::from_secs(120);
const MAX_OUTPUT: u64 = 16 * 1024 * 1024;
const MAX_STDERR: usize = 4096;
const MAX_ERROR_TEXT: usize = 200;

/// Maximum Slack tool calls batched into one `claude -p` invocation.
pub(crate) const MAX_CALLS: usize = 25;

/// The mod's name, which is also its command.
pub const MOD: &str = "armageddon-slack";
const MOD_FILES: [(&str, &str); 3] = [
    (
        ".claude-plugin/plugin.json",
        include_str!("../mod/.claude-plugin/plugin.json"),
    ),
    ("hooks/hooks.json", include_str!("../mod/hooks/hooks.json")),
    (
        "hooks/register.js",
        include_str!("../mod/hooks/register.js"),
    ),
];

const ENV: [(&str, &str); 5] = [
    // Without these two, the run can start before the connector is ready.
    ("MCP_CONNECTION_NONBLOCKING", "false"),
    ("CLAUDE_CODE_MCP_CONNECTOR_PREWAIT_MS", "20000"),
    ("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1"),
    ("CLAUDE_CODE_DISABLE_GIT_INSTRUCTIONS", "1"),
    ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1"),
];
/// Kept although it starts with CLAUDE: it says where the sign-in lives.
const KEPT_ENV: &str = "CLAUDE_CONFIG_DIR";

/// Writes the mod into `dir`, the folder a run loads it from.
pub fn install_mod(dir: &Path) -> io::Result<()> {
    for (path, text) in MOD_FILES {
        let file = dir.join(path);
        if let Some(parent) = file.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(file, text)?;
    }
    Ok(())
}

/// One Slack tool call.
#[derive(Clone, Debug, PartialEq)]
pub struct Call {
    pub tool: &'static str,
    pub input: Value,
}

impl Call {
    pub fn new(tool: &'static str, input: Value) -> Self {
        Self { tool, input }
    }
}

/// The connector's answer to one call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reply {
    Ok(String),
    /// The connector refused the call, e.g. thread_not_found.
    Failed(String),
}

/// Why a call has no answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Missing {
    pub why: String,
    /// The call may have reached Slack before it failed.
    pub maybe_sent: bool,
}

impl fmt::Display for Missing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.why)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Ran {
    /// One for each call, in order.
    pub replies: Vec<Result<Reply, Missing>>,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum Error {
    #[error("no program at the Claude Code path")]
    NotFound,
    #[error("can't start Claude Code: {0}")]
    Spawn(String),
    #[error("Claude Code is not logged in")]
    NotLoggedIn,
    #[error("Claude Code can't reach the claude.ai Slack connector: {0}")]
    NoSlack(String),
    #[error("Claude Code did not run the bridge's mod: {0}")]
    NoMod(String),
    #[error("the mod refused the calls: {0}")]
    Refused(String),
    #[error("Claude Code ran the model, which the bridge never asks for")]
    RanModel,
    #[error("Claude Code took more than {0} seconds")]
    Timeout(u64),
    #[error("Claude Code wrote more than {MAX_OUTPUT} bytes")]
    TooLong,
    #[error("Claude Code wrote something that is not its JSON report")]
    Garbled,
    #[error("Claude Code stopped: {0}")]
    Exited(String),
}

impl Error {
    /// The bridge must configure again: the error is in the setup, not in one run.
    pub fn needs_setup(&self) -> bool {
        matches!(
            self,
            Error::NotFound | Error::NotLoggedIn | Error::NoSlack(_) | Error::NoMod(_)
        )
    }

    /// The calls may have reached Slack although the run failed.
    pub fn maybe_sent(&self) -> bool {
        matches!(
            self,
            Error::RanModel
                | Error::Timeout(_)
                | Error::TooLong
                | Error::Garbled
                | Error::Exited(_)
        )
    }
}

/// How to run Claude Code for the bridge.
#[derive(Clone, Debug)]
pub struct Claude {
    program: PathBuf,
    workdir: PathBuf,
    mod_dir: PathBuf,
    timeout: Duration,
}

impl Claude {
    /// `mod_dir` holds the mod, as `install_mod` writes it.
    pub fn new(program: PathBuf, workdir: PathBuf, mod_dir: PathBuf) -> Self {
        Self {
            program,
            workdir,
            mod_dir,
            timeout: TIMEOUT,
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn program(&self) -> &Path {
        &self.program
    }

    /// The command line: only the Slack connector, and the bridge's mod.
    pub fn args(&self) -> Vec<String> {
        // A prompt the mod does not answer goes nowhere: not to the model.
        let block = json!({"type": "command", "command": "exit 2", "onFailure": "block"});
        let settings = json!({
            "allowedMcpServers": [{"serverUrl": SERVER_URL}],
            "autoMemoryEnabled": false,
            "includeGitInstructions": false,
            "hooks": {"UserPromptSubmit": [{"hooks": [block]}]},
        });
        [
            "-p",
            "--output-format",
            "json",
            "--no-session-persistence",
            // The bridge's own empty folder: none of the person's settings or hooks.
            "--setting-sources",
            "project",
            "--settings",
            &settings.to_string(),
            "--plugin-dir",
            &self.mod_dir.to_string_lossy(),
            "--tools",
            "",
            "--model",
            "claude-haiku-5-5",
            "--max-turns",
            "1",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect()
    }

    /// Runs the calls, and returns what the connector answered to each.
    pub async fn run(&self, calls: &[Call]) -> Result<Ran, Error> {
        if calls.is_empty() {
            return Ok(Ran {
                replies: Vec::new(),
            });
        }
        match tokio::time::timeout(self.timeout, self.run_once(calls)).await {
            Ok(ran) => ran,
            Err(_) => Err(Error::Timeout(self.timeout.as_secs())),
        }
    }

    async fn run_once(&self, calls: &[Call]) -> Result<Ran, Error> {
        let mut command = Command::new(&self.program);
        command
            .args(self.args())
            .current_dir(&self.workdir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        for (name, _) in std::env::vars_os() {
            if is_stripped(&name) {
                command.env_remove(name);
            }
        }
        command.envs(ENV);
        let mut child = command.spawn().map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => Error::NotFound,
            _ => Error::Spawn(e.to_string()),
        })?;
        let (Some(mut stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            return Err(Error::Spawn("no pipes to the process".to_owned()));
        };
        // A process that quits before it reads the prompt says why on stderr.
        let _ = stdin.write_all(prompt(calls).as_bytes()).await;
        drop(stdin);
        let stderr = tokio::spawn(tail(stderr));
        let mut output = Vec::new();
        stdout
            .take(MAX_OUTPUT + 1)
            .read_to_end(&mut output)
            .await
            .map_err(|e| Error::Exited(e.to_string()))?;
        if output.len() as u64 > MAX_OUTPUT {
            return Err(Error::TooLong);
        }
        let status = child
            .wait()
            .await
            .map_err(|e| Error::Exited(e.to_string()))?;
        let stderr = stderr.await.unwrap_or_default();
        read_report(&output, calls.len(), &status.to_string(), &stderr)
    }
}

/// The prompt: the mod's command, with the calls as JSON.
pub fn prompt(calls: &[Call]) -> String {
    let calls: Vec<Value> = calls
        .iter()
        .map(|c| json!({"tool": c.tool, "input": c.input}))
        .collect();
    format!("/{MOD} {}", json!({ "calls": calls }))
}

fn is_stripped(name: &OsStr) -> bool {
    let Some(name) = name.to_str() else {
        return false;
    };
    // A parent Claude Code session must not leak its own state into the run.
    name != KEPT_ENV && name.starts_with("CLAUDE")
}

/// The last bytes of stderr, for the error text.
async fn tail(mut stderr: impl AsyncRead + Unpin) -> String {
    let mut kept: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    while let Ok(n) = stderr.read(&mut chunk).await {
        let Some(bytes) = chunk.get(..n).filter(|b| !b.is_empty()) else {
            break;
        };
        kept.extend_from_slice(bytes);
        if kept.len() > MAX_STDERR {
            kept.drain(..kept.len() - MAX_STDERR);
        }
    }
    String::from_utf8_lossy(&kept).into_owned()
}

/// Reads Claude Code's JSON report of a run of `count` calls.
fn read_report(output: &[u8], count: usize, status: &str, stderr: &str) -> Result<Ran, Error> {
    if output.iter().all(u8::is_ascii_whitespace) {
        let why = last_line(stderr).unwrap_or_else(|| format!("{status}, with no report"));
        return Err(Error::Exited(why));
    }
    let report: Value = serde_json::from_slice(output).map_err(|_| Error::Garbled)?;
    let failed = report["is_error"] == true;
    let text = said(&report).unwrap_or_default();
    let lower = text.to_ascii_lowercase();
    if failed && (lower.contains("/login") || lower.contains("not logged in")) {
        return Err(Error::NotLoggedIn);
    }
    let used_model = report["modelUsage"]
        .as_object()
        .is_none_or(|m| !m.is_empty());
    if report["num_turns"] != 0 || used_model {
        return Err(if failed && !text.is_empty() && !text.starts_with(MOD) {
            Error::Exited(one_line(text))
        } else {
            Error::RanModel
        });
    }
    let Some(answer) = text.strip_prefix(MOD).and_then(|t| t.strip_prefix(": ")) else {
        return Err(Error::NoMod(one_line(text)));
    };
    let answer: Value = serde_json::from_str(answer).map_err(|_| Error::Garbled)?;
    if answer["connected"] == false {
        let message = answer["message"].as_str().unwrap_or("not connected");
        return Err(Error::NoSlack(one_line(message)));
    }
    if let Some(why) = answer["broken"].as_str() {
        return Err(Error::Exited(format!("the mod failed: {}", one_line(why))));
    }
    if let Some(why) = answer["refused"].as_str() {
        return Err(Error::Refused(one_line(why)));
    }
    let results = answer["results"].as_array().ok_or(Error::Garbled)?;
    if results.len() != count {
        return Err(Error::Garbled);
    }
    Ok(Ran {
        replies: results.iter().map(reply).collect(),
    })
}

/// The text of a report: its result, or else the first error that is not a note for Claude
/// Code's developers.
fn said(report: &Value) -> Option<&str> {
    std::iter::once(&report["result"])
        .chain(report["errors"].as_array().into_iter().flatten())
        .filter_map(Value::as_str)
        .find(|t| !t.trim().is_empty() && !t.starts_with("[ede_diagnostic]"))
}

fn reply(result: &Value) -> Result<Reply, Missing> {
    if let Some(found) = result.get("result") {
        let text = text_of(&found["content"]);
        return Ok(if found["isError"] == true {
            Reply::Failed(text)
        } else {
            Reply::Ok(text)
        });
    }
    if let Some(why) = result["refused"].as_str() {
        return Err(Missing {
            why: format!("the mod refused the call: {}", one_line(why)),
            maybe_sent: false,
        });
    }
    let why = result["lost"].as_str().unwrap_or("no answer");
    Err(Missing {
        why: format!("the call failed: {}", one_line(why)),
        maybe_sent: true,
    })
}

/// The text of a tool result: its text blocks, joined.
fn text_of(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|b| b["type"] == "text")
            .filter_map(|b| b["text"].as_str())
            .collect(),
        _ => String::new(),
    }
}

/// The last stderr line that says something. Claude Code warns about every blocked
/// MCP server, and those warnings are expected.
fn last_line(stderr: &str) -> Option<String> {
    stderr
        .lines()
        .map(str::trim)
        .rfind(|l| !l.is_empty() && !l.starts_with("Warning:"))
        .map(one_line)
}

/// Text for a log line or a status: one line, no control characters, short.
pub fn one_line(text: &str) -> String {
    let flat: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(MAX_ERROR_TEXT)
        .collect();
    flat.trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slack;

    fn calls() -> Vec<Call> {
        vec![
            Call::new(slack::READ_USER_PROFILE, slack::my_profile()),
            Call::new(
                slack::READ_CHANNEL,
                json!({"channel_id": "C06NKSERR6V", "limit": 1}),
            ),
        ]
    }

    fn report(answer: &Value) -> String {
        json!({"type": "result", "subtype": "success", "is_error": false, "num_turns": 0,
               "modelUsage": {}, "total_cost_usd": 0, "result": format!("{MOD}: {answer}")})
        .to_string()
    }

    fn read(output: &str, count: usize) -> Result<Ran, Error> {
        read_report(output.as_bytes(), count, "exit status: 0", "")
    }

    fn result(text: &str, is_error: bool) -> Value {
        json!({"result": {"content": [{"type": "text", "text": text}], "isError": is_error}})
    }

    #[test]
    fn each_call_gets_its_own_answer() {
        let answer = json!({"results": [
            {"result": {"content": [{"type": "text", "text": "{\"result\":"},
                                    {"type": "text", "text": "\"User ID: U1\"}"}],
                        "isError": false}},
            result("execution_failed: thread_not_found", true),
            {"refused": "not a tool of the bridge"},
            {"lost": "Error: socket hang up"},
        ]});
        let ran = read(&report(&answer), 4).unwrap();
        assert_eq!(
            ran.replies,
            [
                Ok(Reply::Ok("{\"result\":\"User ID: U1\"}".into())),
                Ok(Reply::Failed("execution_failed: thread_not_found".into())),
                Err(Missing {
                    why: "the mod refused the call: not a tool of the bridge".into(),
                    maybe_sent: false
                }),
                Err(Missing {
                    why: "the call failed: Error: socket hang up".into(),
                    maybe_sent: true
                }),
            ]
        );
    }

    #[test]
    fn a_run_without_the_mod_is_an_error() {
        let blocked = json!({"type": "result", "subtype": "success", "is_error": false,
            "num_turns": 0, "modelUsage": {},
            "result": "UserPromptSubmit operation blocked by hook: [exit 2]: No stderr output"});
        assert_eq!(
            read(&blocked.to_string(), 1),
            Err(Error::NoMod(
                "UserPromptSubmit operation blocked by hook: [exit 2]: No stderr output".into()
            ))
        );
    }

    #[test]
    fn a_model_turn_is_an_error_whatever_it_says() {
        let answer = json!({"results": [result("ok", false)]});
        let mut ran: Value = serde_json::from_str(&report(&answer)).unwrap();
        ran["num_turns"] = json!(1);
        assert_eq!(read(&ran.to_string(), 1), Err(Error::RanModel));
        ran["num_turns"] = json!(0);
        ran["modelUsage"] = json!({"claude-haiku-5-5": {"inputTokens": 10}});
        assert_eq!(read(&ran.to_string(), 1), Err(Error::RanModel));
    }

    #[test]
    fn slack_that_is_not_connected_is_no_slack() {
        let answer = json!({"connected": false, "reason": "auth",
                            "message": "claude.ai Slack needs you to sign in again."});
        assert_eq!(
            read(&report(&answer), 2),
            Err(Error::NoSlack(
                "claude.ai Slack needs you to sign in again.".into()
            ))
        );
    }

    #[test]
    fn a_login_error_is_not_logged_in() {
        let out = json!({"type": "result", "is_error": true, "num_turns": 0,
                         "result": "Not logged in · Please run /login"});
        assert_eq!(read(&out.to_string(), 1), Err(Error::NotLoggedIn));
    }

    #[test]
    fn a_failed_run_says_what_claude_code_said() {
        let limit = "You've hit your limit · resets 9pm (Europe/Berlin)";
        let mut out = json!({"type": "result", "subtype": "success", "is_error": true,
            "num_turns": 1, "modelUsage": {}, "result": limit});
        let error = read(&out.to_string(), 1).unwrap_err();
        assert_eq!(error, Error::Exited(limit.into()));
        // It got as far as the model, so a write may have gone out.
        assert!(error.maybe_sent() && !error.needs_setup());
        // Some failures are told only in `errors`, after a note for its developers.
        out["subtype"] = json!("error_during_execution");
        out["result"] = Value::Null;
        out["errors"] = json!(["[ede_diagnostic] result_type=user", "Connection error."]);
        assert_eq!(
            read(&out.to_string(), 1),
            Err(Error::Exited("Connection error.".into()))
        );
        out["num_turns"] = json!(0);
        assert_eq!(
            read(&out.to_string(), 1),
            Err(Error::NoMod("Connection error.".into()))
        );
        out["errors"] = json!(["Not logged in · Please run /login"]);
        assert_eq!(read(&out.to_string(), 1), Err(Error::NotLoggedIn));
        // Without a reason, what is known.
        out["num_turns"] = json!(1);
        out["errors"] = json!([]);
        assert_eq!(read(&out.to_string(), 1), Err(Error::RanModel));
    }

    #[test]
    fn a_broken_or_refusing_mod_is_an_error() {
        let broken = json!({"broken": "timeout: no message"});
        assert_eq!(
            read(&report(&broken), 1),
            Err(Error::Exited("the mod failed: timeout: no message".into()))
        );
        let refused = json!({"refused": "the arguments are not a list of calls"});
        assert_eq!(
            read(&report(&refused), 1),
            Err(Error::Refused(
                "the arguments are not a list of calls".into()
            ))
        );
    }

    #[test]
    fn a_wrong_number_of_answers_is_garbled() {
        let answer = json!({"results": [result("ok", false)]});
        assert_eq!(read(&report(&answer), 2), Err(Error::Garbled));
        assert_eq!(read("hello", 1), Err(Error::Garbled));
    }

    #[test]
    fn no_report_is_an_error_with_the_last_stderr_line() {
        let stderr = "Error: boom\nWarning: claude.ai MCP servers blocked by policy\n";
        assert_eq!(
            read_report(b"\n", 1, "exit status: 1", stderr),
            Err(Error::Exited("Error: boom".into()))
        );
        assert_eq!(
            read_report(b"", 1, "exit status: 1", ""),
            Err(Error::Exited("exit status: 1, with no report".into()))
        );
    }

    #[test]
    fn the_prompt_is_the_command_with_the_calls() {
        let text = prompt(&calls());
        let body = text
            .strip_prefix("/armageddon-slack ")
            .expect("command prefix");
        let parsed: Value = serde_json::from_str(body).expect("JSON payload");
        assert_eq!(
            parsed,
            json!({
                "calls": [
                    {"tool": "slack_read_user_profile", "input": {"response_format": "detailed"}},
                    {"tool": "slack_read_channel", "input": {"channel_id": "C06NKSERR6V", "limit": 1}},
                ]
            })
        );
    }

    #[test]
    fn the_command_line_loads_only_slack_and_the_mod() {
        let claude = Claude::new(
            PathBuf::from("/bin/claude"),
            PathBuf::from("/tmp/work"),
            PathBuf::from("/tmp/mod"),
        );
        let args = claude.args();
        let after = |flag: &str| {
            let at = args.iter().position(|a| a == flag).unwrap();
            args[at + 1].clone()
        };
        assert_eq!(after("--plugin-dir"), "/tmp/mod");
        assert_eq!(after("--tools"), "");
        assert_eq!(after("--setting-sources"), "project");
        assert_eq!(after("--max-turns"), "1");
        assert!(!args.iter().any(|arg| arg == "--max-budget-usd"));
        let settings: Value = serde_json::from_str(&after("--settings")).unwrap();
        assert_eq!(
            settings["allowedMcpServers"],
            json!([{"serverUrl": "https://mcp.slack.com/*"}])
        );
        assert_eq!(
            settings["hooks"]["UserPromptSubmit"][0]["hooks"][0]["onFailure"],
            "block"
        );
        assert!(!args.iter().any(|a| a == "--disable-slash-commands"));
    }

    #[test]
    fn the_mod_allows_exactly_the_bridges_tools() {
        let module = include_str!("../mod/hooks/register.js");
        let (_, after) = module.split_once("const TOOLS = [").unwrap();
        let (list, _) = after.split_once("];").unwrap();
        let listed: Vec<&str> = list.split('"').skip(1).step_by(2).collect();
        assert_eq!(listed, slack::TOOLS);
        assert!(module.contains(&format!("const COMMAND = \"{MOD}\";")));
    }

    #[test]
    fn the_mod_is_written_where_asked() {
        let dir = tempfile::tempdir().unwrap();
        install_mod(dir.path()).unwrap();
        install_mod(dir.path()).unwrap();
        let manifest = std::fs::read_to_string(dir.path().join(".claude-plugin/plugin.json"));
        let manifest: Value = serde_json::from_str(&manifest.unwrap()).unwrap();
        assert_eq!(manifest["name"], MOD);
        assert!(dir.path().join("hooks/register.js").is_file());
    }

    #[test]
    fn only_claude_variables_are_stripped() {
        assert!(is_stripped(OsStr::new("CLAUDECODE")));
        assert!(is_stripped(OsStr::new("CLAUDE_CODE_ENTRYPOINT")));
        assert!(!is_stripped(OsStr::new("CLAUDE_CONFIG_DIR")));
        assert!(!is_stripped(OsStr::new("HOME")));
    }

    #[test]
    fn env_disables_nonessential_traffic() {
        assert!(ENV.contains(&("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")));
    }

    #[test]
    fn the_mod_bounds_concurrency_preserves_order_and_polls_at_100ms() {
        let mod_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("mod/hooks/register.js");
        let harness = r#"
import { pathToFileURL } from "node:url";
const { register } = await import(pathToFileURL(process.argv[1]).href);

let runHandler = null;
register((event, filterOrFn, maybeFn) => {
  if (event === "command.run") {
    runHandler = typeof filterOrFn === "function" ? filterOrFn : maybeFn;
  }
  return { catch() {} };
});
if (!runHandler) throw new Error("command.run handler was not registered");

const sleeps = [];
let connectAttempts = 0;
let inFlight = 0;
let maxInFlight = 0;
const $ = {
  clock: {
    async sleep(ms) {
      sleeps.push(ms);
    },
  },
  mcp: {
    async connect() {
      connectAttempts++;
      if (connectAttempts < 3) return { isConnected: false };
      return { isConnected: true, server: "slack" };
    },
    async call(_server, _tool, input) {
      inFlight++;
      if (inFlight > maxInFlight) maxInFlight = inFlight;
      // Reverse completion latencies so out-of-order completion exercises index preservation.
      const delayMs = 20 - (input.idx % 10) * 2;
      await new Promise((resolve) => setTimeout(resolve, delayMs));
      try {
        if (input.fail) throw new Error(`boom-${input.idx}`);
        return { content: [{ type: "text", text: `ok-${input.idx}` }], isError: false };
      } finally {
        inFlight--;
      }
    },
  },
};

const calls = Array.from({ length: 20 }, (_, idx) => {
  if (idx === 5) return { tool: "evil_tool", input: { idx } };
  return { tool: "slack_read_thread", input: { idx, fail: idx === 12 } };
});
const reply = await runHandler($, { args: JSON.stringify({ calls }) });
console.log(JSON.stringify({ sleeps, maxInFlight, exitCode: reply.exitCode, body: JSON.parse(reply.text) }));
"#;
        let output = match std::process::Command::new("node")
            .args(["--input-type=module", "-e", harness])
            .arg(&mod_path)
            .output()
        {
            Ok(output) => output,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return,
            Err(e) => panic!("failed to spawn node: {e}"),
        };
        assert!(
            output.status.success(),
            "node failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let summary: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(summary["exitCode"], 0);
        assert_eq!(summary["sleeps"], json!([100, 100]));
        assert_eq!(summary["maxInFlight"], 6);
        let results = summary["body"]["results"].as_array().unwrap();
        assert_eq!(results.len(), 20);
        for (i, item) in results.iter().enumerate() {
            match i {
                5 => assert_eq!(item["refused"], "not a tool of the bridge"),
                12 => assert_eq!(item["lost"], "Error: boom-12"),
                _ => {
                    assert_eq!(item["result"]["isError"], false, "index {i}: {item}");
                    assert_eq!(
                        item["result"]["content"][0]["text"],
                        format!("ok-{i}"),
                        "index {i}: {item}"
                    );
                }
            }
        }
    }
}
