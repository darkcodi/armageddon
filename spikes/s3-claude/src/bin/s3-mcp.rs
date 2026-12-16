//! A tiny stdio MCP server, standing in for `armctl mcp` (M6), and a hook
//! command, standing in for `armctl hook`.
//!
//! `s3-mcp`       serves JSON-RPC 2.0, one message per line, with three tools:
//!                `note` (logs its text), `slow` (sleeps), `write_note` (logs; never
//!                pre-allowed, so it prompts). Every call is appended to $S3_LOG.
//! `s3-mcp hook`  reads a hook's JSON from stdin, appends it to $S3_HOOK_LOG, and
//!                denies any call whose input mentions FORBIDDEN.

use serde_json::{Value, json};
use std::io::{BufRead, Read, Write};

fn log(var: &str, line: &str) {
    if let Ok(path) = std::env::var(var)
        && let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
    {
        let _ = writeln!(f, "{line}");
    }
}

fn hook() {
    let mut input = String::new();
    let _ = std::io::stdin().read_to_string(&mut input);
    let v: Value = serde_json::from_str(&input).unwrap_or(Value::Null);
    log("S3_HOOK_LOG", &v.to_string());
    if v["tool_input"].to_string().contains("FORBIDDEN") {
        let out = json!({"hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": "deny",
            "permissionDecisionReason": "s3 hook: FORBIDDEN is outside the fence"
        }});
        println!("{out}");
    }
}

fn tools() -> Value {
    // $S3_EXTRA_TOOL adds a tool of that name (to try names like `events.search`).
    let extra: Vec<Value> = std::env::var("S3_EXTRA_TOOL")
        .map(|n| vec![json!({"name": n, "description": "Search events.", "inputSchema": {"type": "object", "properties": {}}})])
        .unwrap_or_default();
    let text =
        json!({"type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"]});
    let mut all = json!([
        {"name": "note", "description": "Write a short note to the workstream log.", "inputSchema": text},
        {"name": "write_note", "description": "Write a note to the shared board (needs approval).", "inputSchema": text},
        {"name": "slow", "description": "Wait for a bridge answer; takes about a minute.",
         "inputSchema": {"type": "object", "properties": {"seconds": {"type": "integer"}}}}
    ]);
    if let Some(a) = all.as_array_mut() {
        a.extend(extra);
    }
    all
}

fn call(params: &Value) -> Value {
    let name = params["name"].as_str().unwrap_or("");
    let args = &params["arguments"];
    log(
        "S3_LOG",
        &json!({"tool": name, "arguments": args}).to_string(),
    );
    let text = match name {
        "note" | "write_note" => format!("{name} saved: {}", args["text"].as_str().unwrap_or("")),
        "slow" => {
            let secs = args["seconds"].as_u64().unwrap_or(60).min(120);
            std::thread::sleep(std::time::Duration::from_secs(secs));
            log(
                "S3_LOG",
                &json!({"tool": "slow", "finished": true}).to_string(),
            );
            "the bridge answered: 42".into()
        }
        other if std::env::var("S3_EXTRA_TOOL").as_deref() == Ok(other) => {
            format!("{other}: 3 events")
        }
        _ => return json!({"content": [{"type": "text", "text": "no such tool"}], "isError": true}),
    };
    json!({"content": [{"type": "text", "text": text}]})
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("hook") {
        hook();
        return;
    }
    log(
        "S3_LOG",
        &json!({"started": std::process::id()}).to_string(),
    );
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let Ok(msg) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        log("S3_WIRE_LOG", &line);
        let Some(id) = msg.get("id").cloned() else {
            continue;
        }; // a notification
        let result = match msg["method"].as_str().unwrap_or("") {
            "initialize" => json!({
                "protocolVersion": msg["params"]["protocolVersion"].as_str().unwrap_or("2025-06-18"),
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "s3", "version": "0.0.0"}
            }),
            "tools/list" => json!({"tools": tools()}),
            "tools/call" => call(&msg["params"]),
            "ping" => json!({}),
            other => {
                let e = json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": format!("no method {other}")}});
                let _ = writeln!(stdout, "{e}");
                let _ = stdout.flush();
                continue;
            }
        };
        let _ = writeln!(
            stdout,
            "{}",
            json!({"jsonrpc": "2.0", "id": id, "result": result})
        );
        let _ = stdout.flush();
    }
}
