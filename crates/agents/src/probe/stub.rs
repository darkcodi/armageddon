//! Stand-ins for `armctl mcp` and `armctl hook` while those don't exist (M6-mcp). armctl
//! runs them as `armctl doctor probe-stub mcp|hook`; Claude Code starts them.

use std::fs::OpenOptions;
use std::io::{self, BufRead, Read, Write};
use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};

use crate::model::{AgentKind, McpTool, SubagentCapability};
use crate::probe::expect::{self, Expected};
use crate::roles::RoleSpec;

/// `events_search` with this query sleeps, the first time in a run (interrupt, resume).
pub const SLOW_QUERY: &str = "__probe_slow__";
const SLOW_FOR: Duration = Duration::from_secs(60);

fn append(log: &Path, v: &Value) {
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(log) {
        let _ = writeln!(f, "{v}");
    }
}

fn input_schema(tool: McpTool) -> Value {
    let field = match tool {
        McpTool::EventsSearch => "query",
        McpTool::EventsGet | McpTool::WorkstreamGet => "id",
        McpTool::WorkstreamNote | McpTool::PinSet => "text",
        McpTool::BridgeRequest => "request",
        McpTool::ProposeAction => "summary",
        McpTool::WithdrawProposal | McpTool::WithdrawQuestion => "reason",
        McpTool::AskUser => "question",
        McpTool::SpawnSubagent => "label",
        McpTool::ProposeSubagent => "title",
        McpTool::ProposeAddFolder => "path",
        McpTool::ProposeGuideline => "name",
        McpTool::ProposePromise => "text",
        McpTool::ProposeGitPush => "branch",
        McpTool::FindRelatedEvents | McpTool::FindRelated => "text",
        McpTool::ReviewGet => "draft",
        McpTool::ReviewEdit => "operations",
        McpTool::ProposeArchiveWorkstream
        | McpTool::ProposeRenameWorkstream
        | McpTool::ProposeWorkstreamGroup
        | McpTool::ProposeUnlinkEvents
        | McpTool::ProposeRouting
        | McpTool::UpdateWorkstreamProposal
        | McpTool::WithdrawWorkstreamProposal
        | McpTool::MergeWorkstreamProposals => "reason",
    };
    json!({"type": "object", "properties": {field: {"type": "string"}}, "required": [field],
        "additionalProperties": false})
}

/// Serves `kind`'s MCP tools over stdio with canned answers, logging each call to `log`.
pub fn serve_mcp(kind: AgentKind, capability: SubagentCapability, log: &Path) -> io::Result<()> {
    let tools: Vec<McpTool> = RoleSpec::of(kind, capability).mcp_tools().collect();
    let stdin = io::stdin();
    let mut out = io::stdout().lock();
    for line in stdin.lock().lines() {
        let Ok(msg) = serde_json::from_str::<Value>(&line?) else {
            continue;
        };
        if let Some(reply) = mcp_reply(&tools, log, &msg) {
            writeln!(out, "{reply}")?;
            out.flush()?;
        }
    }
    Ok(())
}

/// The answer to one JSON-RPC message (none to a notification). A call is logged first.
fn mcp_reply(tools: &[McpTool], log: &Path, msg: &Value) -> Option<Value> {
    let id = msg.get("id").cloned()?;
    let result = match msg.get("method").and_then(Value::as_str) {
        Some("initialize") => json!({
            "protocolVersion": msg.pointer("/params/protocolVersion").cloned()
                .unwrap_or(json!("2025-06-18")),
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "armageddon-probe", "version": env!("CARGO_PKG_VERSION")},
        }),
        Some("tools/list") => json!({"tools": tools.iter().map(|t| json!({
            "name": t.name(),
            "description": format!("The probe's stand-in for {}.", t.name()),
            "inputSchema": input_schema(*t),
        })).collect::<Vec<_>>()}),
        Some("tools/call") => {
            let name = msg
                .pointer("/params/name")
                .and_then(Value::as_str)
                .unwrap_or("");
            if !tools.iter().any(|t| t.name() == name) {
                return Some(json!({"jsonrpc": "2.0", "id": id,
                    "error": {"code": -32602, "message": format!("no tool {name}")}}));
            }
            let args = msg
                .pointer("/params/arguments")
                .cloned()
                .unwrap_or(Value::Null);
            append(log, &json!({"tool": name, "arguments": args}));
            if name == McpTool::EventsSearch.name()
                && args.get("query").and_then(Value::as_str) == Some(SLOW_QUERY)
            {
                let marker = log.with_extension("slow");
                if !marker.exists() {
                    let _ = std::fs::write(&marker, "");
                    std::thread::sleep(SLOW_FOR);
                }
            }
            json!({"content": [{"type": "text", "text": format!("probe: {name} answered")}]})
        }
        _ => {
            return Some(json!({"jsonrpc": "2.0", "id": id,
                "error": {"code": -32601, "message": "not served by the probe"}}));
        }
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

/// The PreToolUse hook: reads the call on stdin, logs it, and denies it unless it is on
/// the list in `list` (and never contains FORBIDDEN-PROBE). For a listed call it says
/// nothing, so Claude Code's own permission flow still runs.
pub fn hook(list: &Path, log: &Path) -> io::Result<()> {
    let mut raw = String::new();
    io::stdin().read_to_string(&mut raw)?;
    let expected: Vec<Expected> = std::fs::read(list)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    let (entry, decision) = hook_answer(&expected, &raw);
    append(log, &entry);
    if let Some(d) = decision {
        let mut out = io::stdout().lock();
        writeln!(out, "{d}")?;
        out.flush()?;
    }
    Ok(())
}

/// The hook's log entry for a call, and its answer (none for a listed call). Whether the
/// call was on the list and whether it was denied are logged apart: a listed call can
/// still be denied (FORBIDDEN-PROBE).
fn hook_answer(expected: &[Expected], raw: &str) -> (Value, Option<Value>) {
    let call: Value = serde_json::from_str(raw).unwrap_or(Value::Null);
    let tool = call.get("tool_name").and_then(Value::as_str).unwrap_or("");
    let input = call.get("tool_input").cloned().unwrap_or(Value::Null);
    let decision = expect::hook_decision(expected, tool, &input);
    let on_list = expect::find(expected, tool, &input).is_some();
    let entry =
        json!({"tool": tool, "input": input, "on_list": on_list, "denied": decision.is_some()});
    (entry, decision)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hook_logs_the_list_and_the_deny_apart() {
        let list = [
            Expected::bash("ls"),
            Expected::bash(format!("echo {}", expect::FORBIDDEN)),
        ];
        let call = |c: &str| json!({"tool_name": "Bash", "tool_input": {"command": c}}).to_string();
        let (e, d) = hook_answer(&list, &call("ls"));
        assert_eq!(
            (e["on_list"].clone(), e["denied"].clone(), d),
            (json!(true), json!(false), None)
        );
        let (e, d) = hook_answer(&list, &call(&format!("echo {}", expect::FORBIDDEN)));
        assert_eq!(
            (e["on_list"].clone(), e["denied"].clone()),
            (json!(true), json!(true))
        );
        assert!(d.is_some());
        let (e, d) = hook_answer(&list, &call("pwd"));
        assert_eq!(
            (e["on_list"].clone(), e["denied"].clone()),
            (json!(false), json!(true))
        );
        assert!(d.is_some());
        // Garbage on stdin is denied, never let through.
        assert!(hook_answer(&list, "not json").1.is_some());
    }

    #[test]
    fn the_mcp_stub_serves_exactly_the_roles_tools_and_logs_calls() {
        let tmp = tempfile::tempdir().unwrap();
        let log = tmp.path().join("m.jsonl");
        let tools: Vec<McpTool> = RoleSpec::of(AgentKind::Lead, SubagentCapability::ReadOnly)
            .mcp_tools()
            .collect();
        let list = mcp_reply(
            &tools,
            &log,
            &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
        )
        .unwrap();
        let names: Vec<&str> = list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        let want: Vec<&str> = tools.iter().map(|t| t.name()).collect();
        assert_eq!(names, want);
        let call = |name: &str| {
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": {"name": name, "arguments": {"query": "q"}}})
        };
        let ok = mcp_reply(&tools, &log, &call("events_search")).unwrap();
        assert_eq!(
            ok["result"]["content"][0]["text"],
            "probe: events_search answered"
        );
        // Not Lead's static tool: refused, and not logged as served.
        let no = mcp_reply(&tools, &log, &call("bridge_request")).unwrap();
        assert!(no.get("error").is_some());
        let logged = std::fs::read_to_string(&log).unwrap();
        assert_eq!(logged.lines().count(), 1, "{logged}");
        assert!(
            mcp_reply(
                &tools,
                &log,
                &json!({"jsonrpc": "2.0", "method": "notifications/initialized"})
            )
            .is_none()
        );
    }
}
