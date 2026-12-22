//! Claude Code's stream-json, both ways (plan §3.5, "The wire").
//!
//! In: each line is read as JSON first and only the fields used are looked at, so types
//! and fields Claude Code adds are ignored. Out: every message is a typed struct, so the
//! driver can't send a field it doesn't mean to. In particular, no answer can carry
//! `updatedPermissions`, which would write the worktree's settings.

use serde::Serialize;
use serde_json::Value;

use crate::model::{
    AgentEvent, McpServerStatus, PermissionAnswer, PermissionRequest, RequestId, RunResult, Usage,
};

/// What one stdout line means to the driver.
#[derive(Debug, Clone, PartialEq)]
pub enum Inbound {
    Event(AgentEvent),
    /// A tool call waiting for an answer.
    Permission(PermissionRequest),
    /// Claude Code has withdrawn a request.
    Cancelled(RequestId),
    /// A control request we don't serve; it must be answered with an error, or Claude
    /// Code would wait for it.
    Unsupported {
        request_id: String,
        subtype: String,
    },
}

fn str_of(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn string_or_json(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        other => Some(other.to_string()),
    }
}

fn usage_of(v: Option<&Value>) -> Usage {
    v.and_then(|u| serde_json::from_value(u.clone()).ok())
        .unwrap_or_default()
}

/// Reads one line of Claude Code's stdout. A line that isn't JSON becomes a diagnostic;
/// a type the driver doesn't use gives nothing.
pub fn parse_line(line: &str) -> Vec<Inbound> {
    let line = line.trim_end_matches(['\r', '\n']);
    if line.trim().is_empty() {
        return Vec::new();
    }
    let v: Value = match serde_json::from_str(line) {
        Ok(v @ Value::Object(_)) => v,
        _ => {
            return vec![Inbound::Event(AgentEvent::Diagnostic {
                line: line.to_owned(),
            })];
        }
    };
    parse_value(v)
}

fn parse_value(v: Value) -> Vec<Inbound> {
    match v.get("type").and_then(Value::as_str).unwrap_or("") {
        "system" => match v.get("subtype").and_then(Value::as_str) {
            Some("init") => vec![Inbound::Event(init(&v))],
            Some("compact_boundary") => vec![Inbound::Event(compact_boundary(&v))],
            // `status` (`compacting`, then `status: null, compact_result: "success"`) and
            // other system subtypes are acknowledged cleanly without error.
            _ => Vec::new(),
        },
        "assistant" => assistant(&v),
        "user" => user(&v),
        "stream_event" => stream_event(&v).into_iter().collect(),
        "result" => vec![Inbound::Event(AgentEvent::Result(result(&v)))],
        "control_request" => control_request(&v).into_iter().collect(),
        "control_cancel_request" => str_of(&v, "request_id")
            .map(|id| Inbound::Cancelled(RequestId(id)))
            .into_iter()
            .collect(),
        _ => Vec::new(),
    }
}

fn compact_boundary(v: &Value) -> AgentEvent {
    let meta = v.get("compact_metadata").unwrap_or(&Value::Null);
    AgentEvent::Compacted {
        trigger: str_of(meta, "trigger").unwrap_or_else(|| "manual".into()),
        pre_tokens: meta.get("pre_tokens").and_then(Value::as_u64),
        post_tokens: meta.get("post_tokens").and_then(Value::as_u64),
        duration_ms: meta.get("duration_ms").and_then(Value::as_u64),
    }
}

fn init(v: &Value) -> AgentEvent {
    let tools = v
        .get("tools")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let mcp_servers = v
        .get("mcp_servers")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|s| McpServerStatus {
                    name: str_of(s, "name").unwrap_or_default(),
                    status: str_of(s, "status").unwrap_or_default(),
                })
                .collect()
        })
        .unwrap_or_default();
    AgentEvent::Init {
        session_id: str_of(v, "session_id").unwrap_or_default(),
        model: str_of(v, "model").unwrap_or_default(),
        tools,
        mcp_servers,
        version: str_of(v, "claude_code_version").unwrap_or_default(),
    }
}

fn blocks(v: &Value) -> &[Value] {
    v.get("message")
        .and_then(|m| m.get("content"))
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

fn assistant(v: &Value) -> Vec<Inbound> {
    let mut out = Vec::new();
    for b in blocks(v) {
        match b.get("type").and_then(Value::as_str) {
            Some("text") => {
                if let Some(text) = str_of(b, "text") {
                    out.push(Inbound::Event(AgentEvent::Text { text }));
                }
            }
            Some("tool_use") => out.push(Inbound::Event(AgentEvent::ToolCall {
                id: str_of(b, "id").unwrap_or_default(),
                name: str_of(b, "name").unwrap_or_default(),
                input: b.get("input").cloned().unwrap_or(Value::Null),
            })),
            _ => {}
        }
    }
    if let Some(u) = v.get("message").and_then(|m| m.get("usage")) {
        out.push(Inbound::Event(AgentEvent::Usage(usage_of(Some(u)))));
    }
    out
}

fn user(v: &Value) -> Vec<Inbound> {
    blocks(v)
        .iter()
        .filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_result"))
        .map(|b| {
            Inbound::Event(AgentEvent::ToolResult {
                tool_use_id: str_of(b, "tool_use_id").unwrap_or_default(),
                content: b.get("content").cloned().unwrap_or(Value::Null),
                is_error: b.get("is_error").and_then(Value::as_bool).unwrap_or(false),
            })
        })
        .collect()
}

fn stream_event(v: &Value) -> Option<Inbound> {
    let e = v.get("event")?;
    if e.get("type").and_then(Value::as_str)? != "content_block_delta" {
        return None;
    }
    let d = e.get("delta")?;
    if d.get("type").and_then(Value::as_str)? != "text_delta" {
        return None;
    }
    Some(Inbound::Event(AgentEvent::TextDelta {
        text: str_of(d, "text")?,
    }))
}

fn result(v: &Value) -> RunResult {
    let errors = v
        .get("errors")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|e| e.as_str().map_or_else(|| e.to_string(), str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    RunResult {
        subtype: str_of(v, "subtype").unwrap_or_default(),
        is_error: v.get("is_error").and_then(Value::as_bool).unwrap_or(false),
        errors,
        cost_usd: v.get("total_cost_usd").and_then(Value::as_f64),
        usage: usage_of(v.get("usage")),
        num_turns: v.get("num_turns").and_then(Value::as_u64),
        session_id: str_of(v, "session_id"),
        structured_output: v.get("structured_output").filter(|s| !s.is_null()).cloned(),
        result: str_of(v, "result"),
        permission_denials: v
            .get("permission_denials")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default(),
        startup_failure_reason: str_of(v, "startup_failure_reason"),
        models: v
            .get("modelUsage")
            .and_then(Value::as_object)
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default(),
        api_error_status: v.get("api_error_status").and_then(Value::as_u64),
    }
}

fn control_request(v: &Value) -> Option<Inbound> {
    let request_id = str_of(v, "request_id")?;
    let r = v.get("request")?;
    let subtype = str_of(r, "subtype").unwrap_or_default();
    if subtype != "can_use_tool" {
        return Some(Inbound::Unsupported {
            request_id,
            subtype,
        });
    }
    Some(Inbound::Permission(PermissionRequest {
        request_id: RequestId(request_id),
        tool_use_id: str_of(r, "tool_use_id"),
        tool_name: str_of(r, "tool_name").unwrap_or_default(),
        display_name: str_of(r, "display_name"),
        input: r.get("input").cloned().unwrap_or(Value::Null),
        blocked_path: string_or_json(r.get("blocked_path")),
        reason: string_or_json(r.get("decision_reason")),
        reason_type: str_of(r, "decision_reason_type"),
    }))
}

// ---- Out ----

#[derive(Serialize)]
struct UserMessage<'a> {
    r#type: &'static str,
    message: UserBody<'a>,
}

#[derive(Serialize)]
struct UserBody<'a> {
    role: &'static str,
    content: &'a str,
}

#[derive(Serialize)]
struct ControlRequest<'a> {
    r#type: &'static str,
    request_id: &'a str,
    request: Subtype,
}

#[derive(Serialize)]
struct Subtype {
    subtype: &'static str,
}

#[derive(Serialize)]
struct ControlResponse<'a> {
    r#type: &'static str,
    response: ResponseEnvelope<'a>,
}

#[derive(Serialize)]
#[serde(tag = "subtype", rename_all = "snake_case")]
enum ResponseEnvelope<'a> {
    Success {
        request_id: &'a str,
        response: Decision<'a>,
    },
    Error {
        request_id: &'a str,
        error: &'a str,
    },
}

/// The only two answers there are. Neither has room for `updatedPermissions`.
#[derive(Serialize)]
#[serde(tag = "behavior", rename_all = "snake_case")]
enum Decision<'a> {
    Allow {
        #[serde(rename = "updatedInput")]
        updated_input: &'a Value,
    },
    Deny {
        message: &'a str,
    },
}

fn line<T: Serialize>(msg: &T) -> Vec<u8> {
    // These types hold strings and JSON values only, which always serialise.
    let mut out = serde_json::to_vec(msg).unwrap_or_default();
    out.push(b'\n');
    out
}

/// A turn of the person's or the daemon's.
pub fn user_line(text: &str) -> Vec<u8> {
    line(&UserMessage {
        r#type: "user",
        message: UserBody {
            role: "user",
            content: text,
        },
    })
}

/// Interrupts the turn; `request_id` is ours.
pub fn interrupt_line(request_id: &str) -> Vec<u8> {
    line(&ControlRequest {
        r#type: "control_request",
        request_id,
        request: Subtype {
            subtype: "interrupt",
        },
    })
}

/// The answer to a `can_use_tool`. Allowing sends back the input the call asked for,
/// unchanged.
pub fn answer_line(request_id: &RequestId, input: &Value, answer: &PermissionAnswer) -> Vec<u8> {
    let response = match answer {
        PermissionAnswer::AllowOnce => Decision::Allow {
            updated_input: input,
        },
        PermissionAnswer::Deny { message } => Decision::Deny { message },
    };
    line(&ControlResponse {
        r#type: "control_response",
        response: ResponseEnvelope::Success {
            request_id: &request_id.0,
            response,
        },
    })
}

/// Turns down a control request we don't serve.
pub fn unsupported_line(request_id: &str, subtype: &str) -> Vec<u8> {
    let error = format!("armageddon doesn't serve {subtype:?}");
    line(&ControlResponse {
        r#type: "control_response",
        response: ResponseEnvelope::Error {
            request_id,
            error: &error,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use serde_json::json;

    fn parse(v: Value) -> Vec<Inbound> {
        parse_line(&v.to_string())
    }

    #[test]
    fn answers_have_exactly_the_shapes_s3_recorded() {
        let id = RequestId("r1".into());
        let input = json!({"text": "hi"});
        let allow: Value =
            serde_json::from_slice(&answer_line(&id, &input, &PermissionAnswer::AllowOnce))
                .unwrap();
        assert_eq!(
            allow,
            json!({"type": "control_response", "response": {"subtype": "success",
                "request_id": "r1", "response": {"behavior": "allow",
                "updatedInput": {"text": "hi"}}}})
        );
        let deny: Value = serde_json::from_slice(&answer_line(
            &id,
            &input,
            &PermissionAnswer::Deny {
                message: "No.".into(),
            },
        ))
        .unwrap();
        assert_eq!(
            deny,
            json!({"type": "control_response", "response": {"subtype": "success",
                "request_id": "r1", "response": {"behavior": "deny", "message": "No."}}})
        );
    }

    #[test]
    fn interrupt_and_user_lines() {
        assert_eq!(
            interrupt_line("armageddon-1"),
            b"{\"type\":\"control_request\",\"request_id\":\"armageddon-1\",\"request\":{\"subtype\":\"interrupt\"}}\n"
        );
        assert_eq!(
            user_line("hi"),
            b"{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"hi\"}}\n"
        );
    }

    #[test]
    fn unknown_types_and_subtypes_give_nothing() {
        for v in [
            json!({"type": "rate_limit_event", "x": 1}),
            json!({"type": "system", "subtype": "thinking_tokens"}),
            json!({"type": "stream_event", "event": {"type": "message_start"}}),
            json!({"type": "control_response", "response": {}}),
            json!({"no_type": true}),
        ] {
            assert_eq!(parse(v.clone()), vec![], "{v}");
        }
    }

    #[test]
    fn not_json_is_a_diagnostic() {
        assert_eq!(
            parse_line("Sandbox disabled\n"),
            vec![Inbound::Event(AgentEvent::Diagnostic {
                line: "Sandbox disabled".into()
            })]
        );
        assert_eq!(parse_line("[1,2]").len(), 1);
    }

    #[test]
    fn can_use_tool_with_its_bash_fields() {
        let got = parse(json!({"type": "control_request", "request_id": "q",
            "request": {"subtype": "can_use_tool", "tool_name": "Bash",
            "input": {"command": "cat /etc/x"}, "tool_use_id": "t",
            "blocked_path": "/etc/x", "decision_reason": {"type": "x"},
            "decision_reason_type": "subcommandResults",
            "permission_suggestions": [{"type": "addRules"}]}}));
        assert_eq!(
            got,
            vec![Inbound::Permission(PermissionRequest {
                request_id: RequestId("q".into()),
                tool_use_id: Some("t".into()),
                tool_name: "Bash".into(),
                display_name: None,
                input: json!({"command": "cat /etc/x"}),
                blocked_path: Some("/etc/x".into()),
                reason: Some(r#"{"type":"x"}"#.into()),
                reason_type: Some("subcommandResults".into()),
            })]
        );
    }

    #[test]
    fn other_control_requests_are_unsupported() {
        assert_eq!(
            parse(json!({"type": "control_request", "request_id": "q",
                "request": {"subtype": "hook_callback"}})),
            vec![Inbound::Unsupported {
                request_id: "q".into(),
                subtype: "hook_callback".into()
            }]
        );
        let v: Value = serde_json::from_slice(&unsupported_line("q", "hook_callback")).unwrap();
        assert_eq!(v["response"]["subtype"], "error");
        assert_eq!(v["response"]["request_id"], "q");
    }

    #[test]
    fn result_fields() {
        let got = parse(
            json!({"type": "result", "subtype": "error_during_execution",
            "is_error": true, "errors": ["The tool failed"],
            "total_cost_usd": 0.00026, "usage": {"input_tokens": 3, "output_tokens": 4},
            "num_turns": 1, "session_id": "s", "structured_output": {"a": 1},
            "modelUsage": {}}),
        );
        let Inbound::Event(AgentEvent::Result(r)) = &got[0] else {
            panic!("{got:?}")
        };
        assert!(r.is_error);
        assert_eq!(r.errors, ["The tool failed"]);
        assert_eq!(r.cost_usd, Some(0.00026));
        assert_eq!(r.usage.output_tokens, 4);
        assert_eq!(r.structured_output, Some(json!({"a": 1})));
    }

    #[test]
    fn compact_lifecycle_and_reemitted_init() {
        // system/status compacting + completed
        assert_eq!(
            parse(json!({"type": "system", "subtype": "status", "status": "compacting"})),
            vec![]
        );
        assert_eq!(
            parse(
                json!({"type": "system", "subtype": "status", "status": null, "compact_result": "success"})
            ),
            vec![]
        );
        // Re-emitted system/init mid-session
        let init_ev = parse(json!({
            "type": "system",
            "subtype": "init",
            "session_id": "s1",
            "model": "claude-opus-4-6",
            "tools": ["Read", "Grep", "Glob"],
            "mcp_servers": [{"name": "armageddon", "status": "connected"}],
            "claude_code_version": "2.1.352"
        }));
        assert_eq!(init_ev.len(), 1);
        assert!(matches!(
            &init_ev[0],
            Inbound::Event(AgentEvent::Init { session_id, .. }) if session_id == "s1"
        ));
        // compact_boundary
        let boundary = parse(json!({
            "type": "system",
            "subtype": "compact_boundary",
            "compact_metadata": {
                "trigger": "manual",
                "pre_tokens": 42000,
                "post_tokens": 8500,
                "duration_ms": 1234
            }
        }));
        assert_eq!(
            boundary,
            vec![Inbound::Event(AgentEvent::Compacted {
                trigger: "manual".into(),
                pre_tokens: Some(42000),
                post_tokens: Some(8500),
                duration_ms: Some(1234),
            })]
        );
        // Replay user line from /compact is ignored cleanly
        assert_eq!(
            parse(json!({
                "type": "user",
                "message": {
                    "role": "user",
                    "content": "<local-command-stdout>Compacted </local-command-stdout>"
                }
            })),
            vec![]
        );
        // Cumulative result with zero usage and modelUsage
        let res = parse(json!({
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "total_cost_usd": 0.42,
            "usage": {"input_tokens": 0, "output_tokens": 0},
            "modelUsage": {"claude-opus-4-6": {"inputTokens": 42000, "outputTokens": 1200}}
        }));
        let Inbound::Event(AgentEvent::Result(r)) = &res[0] else {
            panic!("{res:?}");
        };
        assert_eq!(r.cost_usd, Some(0.42));
        assert_eq!(r.usage.input_tokens, 0);
        assert_eq!(r.models, vec!["claude-opus-4-6"]);
    }

    fn json_value() -> impl Strategy<Value = Value> {
        let leaf = prop_oneof![
            Just(Value::Null),
            any::<bool>().prop_map(Value::Bool),
            any::<i64>().prop_map(|n| json!(n)),
            "[a-zA-Z ]{0,8}".prop_map(Value::String),
            Just(json!("updatedPermissions")),
        ];
        leaf.prop_recursive(3, 24, 4, |inner| {
            prop_oneof![
                prop::collection::vec(inner.clone(), 0..4).prop_map(Value::Array),
                prop::collection::btree_map(
                    prop_oneof!["[a-z]{1,6}", Just("updatedPermissions".to_owned())],
                    inner,
                    0..4
                )
                .prop_map(|m| Value::Object(m.into_iter().collect())),
            ]
        })
    }

    fn answer() -> impl Strategy<Value = PermissionAnswer> {
        prop_oneof![
            Just(PermissionAnswer::AllowOnce),
            ".{0,20}".prop_map(|message| PermissionAnswer::Deny { message }),
        ]
    }

    proptest! {
        // Whatever the tool's input holds (the model writes it), the answer's own keys are
        // exactly `behavior` and `updatedInput` or `message`: never `updatedPermissions`.
        #[test]
        fn no_answer_carries_updated_permissions(
            id in "[a-z0-9-]{1,12}", input in json_value(), answer in answer()
        ) {
            let bytes = answer_line(&RequestId(id.clone()), &input, &answer);
            let v: Value = serde_json::from_slice(&bytes).unwrap();
            let mut top: Vec<&String> = v.as_object().unwrap().keys().collect();
            top.sort();
            prop_assert_eq!(top, vec!["response", "type"]);
            let env = v["response"].as_object().unwrap();
            let mut keys: Vec<&String> = env.keys().collect();
            keys.sort();
            prop_assert_eq!(keys, vec!["request_id", "response", "subtype"]);
            let decision = env["response"].as_object().unwrap();
            let mut keys: Vec<&str> = decision.keys().map(String::as_str).collect();
            keys.sort_unstable();
            match answer {
                PermissionAnswer::AllowOnce => {
                    prop_assert_eq!(keys, vec!["behavior", "updatedInput"]);
                    prop_assert_eq!(&decision["updatedInput"], &input);
                }
                PermissionAnswer::Deny { message } => {
                    prop_assert_eq!(keys, vec!["behavior", "message"]);
                    prop_assert_eq!(&decision["message"], &json!(message));
                }
            }
        }
    }
}
