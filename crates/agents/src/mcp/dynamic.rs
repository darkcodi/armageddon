//! Dynamic MCP bridge tools synthesized from connected bridges' `Hello` declarations
//! (Proposal §10).
//!
//! Each bridge's declared `request_kinds` (excluding `test.ping` and `scan`) become read tools
//! (`bridge_read__<bridge>__<kind>`), and each declared `action_kinds` (excluding `test.echo`)
//! become proposal tools (`bridge_propose__<bridge>__<kind>`). Proposal tools ALWAYS create a
//! proposal. The person reviews and approves it, unless they allow that kind without review.

use std::collections::BTreeSet;

use armageddon_proto::hello::Hello;
use armageddon_proto::ids::BridgeId;
use armageddon_proto::requests::{RefParams, SearchParams};
use armageddon_proto::vocab::{ActionKind, RequestKind, StandardActionKind, StandardRequestKind};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::model::MCP_SERVER;
use crate::prompt::{mask_tokens, without_escaped};
use crate::runtime::schema_for;

/// Prefix for dynamic read tools in MCP `tools/list` and `tools/call`.
pub const BRIDGE_READ_PREFIX: &str = "bridge_read__";
/// Prefix for dynamic proposal tools in MCP `tools/list` and `tools/call`.
pub const BRIDGE_PROPOSE_PREFIX: &str = "bridge_propose__";
/// Maximum length of a synthesized MCP tool name (Claude/MCP tool name cap).
pub const MAX_TOOL_NAME_LEN: usize = 64;

/// Whether a dynamic tool reads from a bridge or proposes a write action on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DynamicToolKind {
    Read(RequestKind),
    Write(ActionKind),
}

/// One synthesized MCP tool backed by a connected bridge's `Hello`.
#[derive(Debug, Clone, PartialEq)]
pub struct DynamicToolSpec {
    pub mcp_name: String,
    pub bridge: BridgeId,
    pub kind: DynamicToolKind,
    pub description: String,
    pub input_schema: Value,
    pub sensitive: bool,
}

impl DynamicToolSpec {
    /// The full Claude Code permission rule name (`mcp__armageddon__<mcp_name>`).
    pub fn rule(&self) -> String {
        format!("mcp__{MCP_SERVER}__{}", self.mcp_name)
    }

    /// As an MCP `tools/list` entry.
    pub fn to_mcp_tool(&self) -> Value {
        json!({
            "name": self.mcp_name,
            "description": self.description,
            "inputSchema": self.input_schema,
        })
    }
}

/// Whether `name` (bare MCP tool name, without `mcp__armageddon__`) is a syntactically valid
/// dynamic bridge read tool name.
pub fn is_dynamic_read(name: &str) -> bool {
    is_dynamic_with_prefix(name, BRIDGE_READ_PREFIX)
}

/// Whether `name` (bare MCP tool name, without `mcp__armageddon__`) is a syntactically valid
/// dynamic bridge propose tool name.
pub fn is_dynamic_propose(name: &str) -> bool {
    is_dynamic_with_prefix(name, BRIDGE_PROPOSE_PREFIX)
}

fn is_dynamic_with_prefix(name: &str, prefix: &str) -> bool {
    let Some(rest) = name.strip_prefix(prefix) else {
        return false;
    };
    !rest.is_empty()
        && name.len() <= MAX_TOOL_NAME_LEN
        && rest
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// Synthesizes dynamic read and proposal MCP tools from connected bridges' `Hello` payloads.
pub fn tools_from_hellos(hellos: &[(BridgeId, Hello)]) -> Vec<DynamicToolSpec> {
    let mut used = BTreeSet::new();
    let mut out = Vec::new();
    let cross_bridge_preconditions: Vec<(BridgeId, String, String)> = hellos
        .iter()
        .flat_map(|(bridge, hello)| {
            hello
                .preconditions
                .iter()
                .filter(|p| p.for_actions.is_empty())
                .map(|p| {
                    (
                        bridge.clone(),
                        p.name.as_str().to_owned(),
                        clean_text(&p.about, 120),
                    )
                })
        })
        .collect();
    for (bridge, hello) in hellos {
        let display = clean_text(
            hello
                .bridge
                .display_name
                .as_deref()
                .unwrap_or(&hello.bridge.name),
            64,
        );
        let bridge_label = if display.is_empty() {
            bridge.as_str().to_owned()
        } else {
            display
        };

        for r in hello.request_kinds.iter() {
            if matches!(
                r.kind.standard(),
                Some(
                    StandardRequestKind::TestPing
                        | StandardRequestKind::Scan
                        | StandardRequestKind::History
                )
            ) {
                continue;
            }
            let mcp_name = make_tool_name(
                BRIDGE_READ_PREFIX,
                bridge.as_str(),
                r.kind.as_str(),
                &mut used,
            );
            let base_desc = r
                .description
                .as_deref()
                .or(r.label.as_deref())
                .map(|s| clean_text(s, 300))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("Read {} from {} ({}).", r.kind, bridge_label, bridge));
            let description = if r.sensitive {
                format!(
                    "{base_desc} May read sensitive or high-volume data; Armageddon asks the person first."
                )
            } else {
                base_desc
            };
            let params_schema = r
                .params_schema
                .clone()
                .unwrap_or_else(|| standard_request_params_schema(&r.kind));
            let input_schema = json!({
                "type": "object",
                "properties": {
                    "params": params_schema,
                    "why": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": 1000,
                        "description": "Why you need this read, in plain words for the person."
                    }
                },
                "required": ["params", "why"],
                "additionalProperties": false
            });
            out.push(DynamicToolSpec {
                mcp_name,
                bridge: bridge.clone(),
                kind: DynamicToolKind::Read(r.kind.clone()),
                description,
                input_schema,
                sensitive: r.sensitive,
            });
        }

        for a in hello.action_kinds.iter() {
            if a.kind == StandardActionKind::TestEcho {
                continue;
            }
            let mcp_name = make_tool_name(
                BRIDGE_PROPOSE_PREFIX,
                bridge.as_str(),
                a.kind.as_str(),
                &mut used,
            );
            let base_desc = a
                .description
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(&a.label);
            let base_desc = clean_text(base_desc, 300);
            let lead = if base_desc.is_empty() {
                format!("Propose {} on {} ({}).", a.kind, bridge_label, bridge)
            } else if base_desc.ends_with('.') {
                base_desc
            } else {
                format!("{base_desc}.")
            };
            let mut description =
                format!("{lead} Creates a proposal, which is sent only as the person allows.");
            let default_preconditions: Vec<String> = hello
                .preconditions
                .iter()
                .filter(|p| p.default && p.for_actions.iter().any(|k| k == &a.kind))
                .map(|p| {
                    format_precondition_note(None, p.name.as_str(), &clean_text(&p.about, 120))
                })
                .collect();
            if !default_preconditions.is_empty() {
                description.push_str(" Default preconditions checked automatically: ");
                description.push_str(&default_preconditions.join("; "));
                description.push('.');
            }
            let optional_preconditions: Vec<String> = hello
                .preconditions
                .iter()
                .filter(|p| !p.default && p.for_actions.iter().any(|k| k == &a.kind))
                .map(|p| {
                    format_precondition_note(None, p.name.as_str(), &clean_text(&p.about, 120))
                })
                .collect();
            if !optional_preconditions.is_empty() {
                description.push_str(" Optional preconditions: ");
                description.push_str(&optional_preconditions.join("; "));
                description.push('.');
            }
            if !cross_bridge_preconditions.is_empty() {
                let cross: Vec<String> = cross_bridge_preconditions
                    .iter()
                    .map(|(b, name, about)| format_precondition_note(Some(b), name, about))
                    .collect();
                description.push_str(" Available cross-bridge preconditions: ");
                description.push_str(&cross.join("; "));
                description.push('.');
            }
            let payload_schema = a
                .payload_schema
                .clone()
                .unwrap_or_else(|| json!({"type": "object"}));
            let input_schema = json!({
                "type": "object",
                "properties": {
                    "payload": payload_schema,
                    "why_now": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": 1000,
                        "description": "Why this action should be proposed now."
                    },
                    "summary": {
                        "type": "string",
                        "maxLength": 1000,
                        "description": "Short summary of the proposed action."
                    },
                    "target": {
                        "type": "string",
                        "maxLength": 500,
                        "description": "Optional target ref or label."
                    },
                    "sources": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "bridge": { "type": "string" },
                                "id": { "type": "string" }
                            },
                            "required": ["bridge", "id"],
                            "additionalProperties": false
                        },
                        "maxItems": 20
                    },
                    "preconditions": {
                        "type": "array",
                        "description": "Optional preconditions that bridges verify before executing the action. Set `bridge` for cross-bridge preconditions.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "bridge": { "type": "string" },
                                "name": { "type": "string" },
                                "value": {}
                            },
                            "required": ["name", "value"],
                            "additionalProperties": false
                        },
                        "maxItems": 16
                    },
                    "depends_on": {
                        "type": "array",
                        "description": "Optional event or subject refs that mark this proposal stale if updated.",
                        "items": { "type": "string" },
                        "maxItems": 20
                    }
                },
                "required": ["payload", "why_now"],
                "additionalProperties": false
            });
            out.push(DynamicToolSpec {
                mcp_name,
                bridge: bridge.clone(),
                kind: DynamicToolKind::Write(a.kind.clone()),
                description,
                input_schema,
                sensitive: false,
            });
        }
    }
    out
}

fn format_precondition_note(bridge: Option<&BridgeId>, name: &str, about: &str) -> String {
    let label = match bridge {
        Some(b) => format!("{b}/{name}"),
        None => name.to_owned(),
    };
    if about.is_empty() {
        label
    } else {
        format!("{label} ({about})")
    }
}

/// A bridge's own words, safe to show to a model.
pub fn clean_text(text: &str, max: usize) -> String {
    let masked = mask_tokens(text);
    without_escaped(&masked).trim().chars().take(max).collect()
}

fn sanitize_part(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_underscore = false;
    for b in raw.bytes() {
        let lower = b.to_ascii_lowercase();
        if lower.is_ascii_lowercase() || lower.is_ascii_digit() {
            out.push(lower as char);
            prev_underscore = false;
        } else if !prev_underscore && !out.is_empty() {
            out.push('_');
            prev_underscore = true;
        }
    }
    while out.ends_with('_') {
        out.pop();
    }
    if out.is_empty() { "x".into() } else { out }
}

/// A name that [`is_dynamic_read`] or [`is_dynamic_propose`] knows, different from those `used`.
pub fn make_tool_name(
    prefix: &str,
    bridge: &str,
    kind: &str,
    used: &mut BTreeSet<String>,
) -> String {
    let candidate = format!("{prefix}{}__{}", sanitize_part(bridge), sanitize_part(kind));
    if candidate.len() <= MAX_TOOL_NAME_LEN && used.insert(candidate.clone()) {
        return candidate;
    }
    let mut h = Sha256::new();
    for part in [prefix.as_bytes(), bridge.as_bytes(), kind.as_bytes()] {
        h.update((part.len() as u64).to_be_bytes());
        h.update(part);
    }
    let digest = h.finalize();
    let suffix = format!(
        "_{:02x}{:02x}{:02x}{:02x}",
        digest[0], digest[1], digest[2], digest[3]
    );
    let max_stem = MAX_TOOL_NAME_LEN - suffix.len();
    let stem: String = candidate.chars().take(max_stem).collect();
    let mut name = format!("{}{suffix}", stem.trim_end_matches('_'));
    let mut n = 1u32;
    while !used.insert(name.clone()) {
        let extra = format!("_{n}");
        let keep = MAX_TOOL_NAME_LEN.saturating_sub(extra.len());
        let trimmed: String = name.chars().take(keep).collect();
        name = format!("{}{extra}", trimmed.trim_end_matches('_'));
        n += 1;
    }
    name
}

fn standard_request_params_schema(kind: &RequestKind) -> Value {
    match kind.standard() {
        Some(StandardRequestKind::Search) => schema_for::<SearchParams>(),
        Some(
            StandardRequestKind::Thread
            | StandardRequestKind::Object
            | StandardRequestKind::ChangeDiff,
        ) => schema_for::<RefParams>(),
        _ => json!({"type": "object"}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use armageddon_proto::error::from_value;

    fn sample_hello(system: &str) -> Hello {
        from_value(json!({
            "protocol": "1.0",
            "bridge": {"name": "Chat", "display_name": "Team Chat", "version": "1.0.0"},
            "base_url": "http://127.0.0.1:47900",
            "system": system,
            "state": "ok",
            "scopes": [],
            "event_kinds": ["message.dm"],
            "action_kinds": [
                {"kind": "test.echo", "label": "Echo"},
                {
                    "kind": "message.reply",
                    "label": "Reply",
                    "description": "Reply in an existing thread",
                    "payload_schema": {"type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"]}
                }
            ],
            "request_kinds": [
                {"kind": "test.ping"},
                {"kind": "scan"},
                {"kind": "history"},
                {"kind": "search", "label": "Search messages", "description": "Search recent chat history"},
                {"kind": "x.custom.export", "description": "Export full archive", "sensitive": true, "params_schema": {"type": "object", "properties": {"since": {"type": "string"}}}}
            ]
        }))
        .expect("valid hello")
    }

    #[test]
    fn synthesizes_read_and_write_tools_skipping_ping_scan_history_echo() {
        let bridge: BridgeId = "chat-primary".parse().expect("bridge id");
        let tools = tools_from_hellos(&[(bridge.clone(), sample_hello("chat"))]);
        let names: Vec<&str> = tools.iter().map(|t| t.mcp_name.as_str()).collect();
        assert_eq!(
            names,
            [
                "bridge_read__chat_primary__search",
                "bridge_read__chat_primary__x_custom_export",
                "bridge_propose__chat_primary__message_reply",
            ]
        );
        assert!(is_dynamic_read(names[0]));
        assert!(is_dynamic_read(names[1]));
        assert!(is_dynamic_propose(names[2]));
        assert!(!is_dynamic_read(names[2]));
        assert!(!is_dynamic_propose(names[0]));

        // Standard search uses SearchParams schema when params_schema is omitted.
        assert!(
            tools[0].input_schema["properties"]["params"]["properties"]
                .get("query")
                .is_some()
        );
        assert!(!tools[0].sensitive);

        // Sensitive request carries sensitive=true and custom params_schema.
        assert!(tools[1].sensitive);
        assert!(
            tools[1].input_schema["properties"]["params"]["properties"]
                .get("since")
                .is_some()
        );

        // Write tool wraps payload_schema and says that it only proposes.
        assert!(!tools[2].sensitive);
        assert!(tools[2].description.contains("proposal"));
        assert!(
            tools[2]
                .description
                .contains("sent only as the person allows")
        );
        assert!(
            tools[2].input_schema["properties"]["payload"]["properties"]
                .get("text")
                .is_some()
        );
    }

    #[test]
    fn long_and_colliding_tool_names_stay_unique_sanitized_and_within_64_chars() {
        let b1: BridgeId = "very-long-bridge-name-for-ops-cluster-a"
            .parse()
            .expect("b1");
        let b2: BridgeId = "very-long-bridge-name-for-ops-cluster-b"
            .parse()
            .expect("b2");
        let h1: Hello = from_value(json!({
            "protocol": "1.0",
            "bridge": {"name": "A", "version": "1.0.0"},
            "base_url": "http://127.0.0.1:47901",
            "system": "ops",
            "state": "ok",
            "scopes": [],
            "event_kinds": ["alert.fired"],
            "action_kinds": [{"kind": "test.echo", "label": "Echo"}],
            "request_kinds": [
                {"kind": "test.ping"},
                {"kind": "x.ops.very-long-diagnostic-request-kind-name-v2"},
                {"kind": "x.ops.very_long_diagnostic_request_kind_name_v2"}
            ]
        }))
        .expect("h1");
        let tools = tools_from_hellos(&[(b1, h1.clone()), (b2, h1)]);
        assert_eq!(tools.len(), 4);
        let unique: BTreeSet<&str> = tools.iter().map(|t| t.mcp_name.as_str()).collect();
        assert_eq!(unique.len(), 4);
        for t in &tools {
            assert!(t.mcp_name.len() <= MAX_TOOL_NAME_LEN, "{}", t.mcp_name);
            assert!(is_dynamic_read(&t.mcp_name), "{}", t.mcp_name);
        }
    }

    #[test]
    fn hello_preconditions_and_cross_bridge_preconditions_surface_in_propose_descriptions() {
        let code_bridge: BridgeId = "vcs-main".parse().expect("vcs bridge");
        let chat_bridge: BridgeId = "chat-main".parse().expect("chat bridge");
        let code_hello: Hello = from_value(json!({
            "protocol": "1.0",
            "bridge": {"name": "Code", "version": "1.0.0"},
            "base_url": "http://127.0.0.1:47902",
            "system": "vcs",
            "state": "ok",
            "scopes": [],
            "event_kinds": ["change.review_requested"],
            "action_kinds": [
                {"kind": "test.echo", "label": "Echo"},
                {"kind": "change.approve", "label": "Approve change", "description": "Approve a change request"}
            ],
            "request_kinds": [{"kind": "test.ping"}],
            "preconditions": [
                {
                    "name": "vcs.head_sha",
                    "for": ["change.approve"],
                    "about": "The change head commit has not moved.",
                    "default": true
                },
                {
                    "name": "vcs.pipeline_green",
                    "for": ["change.approve"],
                    "about": "The latest pipeline passed.",
                    "default": false
                }
            ]
        }))
        .expect("code hello");
        let chat_hello: Hello = from_value(json!({
            "protocol": "1.0",
            "bridge": {"name": "Chat", "version": "1.0.0"},
            "base_url": "http://127.0.0.1:47903",
            "system": "chat",
            "state": "ok",
            "scopes": [],
            "event_kinds": ["message.dm"],
            "action_kinds": [{"kind": "test.echo", "label": "Echo"}],
            "request_kinds": [{"kind": "test.ping"}],
            "preconditions": [
                {
                    "name": "chat.thread_quiet_since",
                    "for": [],
                    "about": "No new replies in this thread since drafting.",
                    "default": false
                }
            ]
        }))
        .expect("chat hello");

        let tools = tools_from_hellos(&[(code_bridge, code_hello), (chat_bridge, chat_hello)]);
        let approve = tools
            .iter()
            .find(|t| t.mcp_name == "bridge_propose__vcs_main__change_approve")
            .expect("approve tool");
        assert!(
            approve
                .description
                .contains("Default preconditions checked automatically: vcs.head_sha"),
            "{}",
            approve.description
        );
        assert!(
            approve
                .description
                .contains("Optional preconditions: vcs.pipeline_green"),
            "{}",
            approve.description
        );
        assert!(
            approve.description.contains(
                "Available cross-bridge preconditions: chat-main/chat.thread_quiet_since"
            ),
            "{}",
            approve.description
        );
        assert!(
            approve.input_schema["properties"]
                .get("preconditions")
                .is_some()
        );
        assert!(
            approve.input_schema["properties"]
                .get("depends_on")
                .is_some()
        );
    }
}
