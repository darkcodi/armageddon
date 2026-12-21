//! A run's events as transcript entries: the agent's words, split to fit; a tool row per
//! call, which gets its outcome and time when the call ends; your messages; Retry.
//!
//! Every text here is the session's or its sources' (I4): it is cut to its bound, never
//! reworded.

use armageddon_proto::local_api::bounds::{cut_text, gist};
use serde_json::Value;

use crate::mcp::catalogue::{
    BridgeRequest, EventsGet, EventsSearch, ProposeAddFolder, ProposeGitPush, ProposeUnlinkEvents,
    SpawnSubagent,
};
use crate::model::{MCP_SERVER, McpTool};
use armageddon_proto::local_api::agents::transcript::{
    MAX_COMMAND_CHARS, MAX_TOOL_NAME_CHARS, MAX_TOOL_PATH_CHARS, MAX_TOOL_TEXT_CHARS,
    MAX_WORDS_CHARS, Outcome, OutcomeStatus, ToolCall,
};

/// `text` cut to `most` characters, "…" last when cut.
pub fn cut(text: &str, most: usize) -> String {
    let mut s = text.to_owned();
    cut_text(&mut s, most);
    s
}

/// The agent's words as entries' texts: in order, each at most [`MAX_WORDS_CHARS`]
/// characters, nothing left out. Empty words make no entry.
pub fn words(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    chars
        .chunks(MAX_WORDS_CHARS)
        .map(|c| c.iter().collect())
        .collect()
}

fn text(input: &Value, key: &str, most: usize) -> String {
    cut(input.get(key).and_then(Value::as_str).unwrap_or(""), most)
}

/// A call's row, from its tool's name and input. A call whose input isn't its tool's shape
/// is shown as any other tool's.
pub fn tool_call(name: &str, input: &Value) -> ToolCall {
    let ours = name
        .strip_prefix("mcp__")
        .and_then(|n| n.strip_prefix(MCP_SERVER))
        .and_then(|n| n.strip_prefix("__"))
        .and_then(|n| McpTool::ALL.into_iter().find(|t| t.name() == n));
    let known = match (name, ours) {
        ("Bash", _) => Some(ToolCall::Bash {
            command: text(input, "command", MAX_COMMAND_CHARS),
        }),
        ("Read", _) => Some(ToolCall::Read {
            path: text(input, "file_path", MAX_TOOL_PATH_CHARS),
        }),
        ("Grep", _) => Some(ToolCall::Grep {
            pattern: text(input, "pattern", MAX_TOOL_TEXT_CHARS),
        }),
        ("Glob", _) => Some(ToolCall::Glob {
            pattern: text(input, "pattern", MAX_TOOL_TEXT_CHARS),
        }),
        ("Edit", _) => Some(ToolCall::Edit {
            path: text(input, "file_path", MAX_TOOL_PATH_CHARS),
        }),
        ("Write", _) => Some(ToolCall::Write {
            path: text(input, "file_path", MAX_TOOL_PATH_CHARS),
        }),
        (_, Some(McpTool::BridgeRequest)) => serde_json::from_value::<BridgeRequest>(input.clone())
            .ok()
            .map(|r| {
                let (params, params_cut) = gist(&Value::Object(r.params));
                ToolCall::Bridge {
                    bridge: r.bridge,
                    kind: r.kind,
                    params,
                    params_cut,
                }
            }),
        (_, Some(McpTool::EventsSearch)) => serde_json::from_value::<EventsSearch>(input.clone())
            .ok()
            .map(|s| ToolCall::EventsSearch {
                query: cut(&s.query, MAX_TOOL_TEXT_CHARS),
                bridge: s.bridge,
            }),
        (_, Some(McpTool::EventsGet)) => serde_json::from_value::<EventsGet>(input.clone())
            .ok()
            .map(|g| ToolCall::EventsGet {
                count: u32::try_from(g.events.len()).unwrap_or(u32::MAX),
            }),
        (_, Some(McpTool::WorkstreamGet)) => Some(ToolCall::WorkstreamGet),
        (_, Some(McpTool::WorkstreamNote)) => Some(ToolCall::WorkstreamNote {
            text: text(input, "text", MAX_TOOL_TEXT_CHARS),
        }),
        (_, Some(McpTool::PinSet)) => Some(ToolCall::PinSet),
        (_, Some(McpTool::ProposeAction)) => Some(ToolCall::ProposeAction { proposal: None }),
        (_, Some(McpTool::SpawnSubagent)) => serde_json::from_value::<SpawnSubagent>(input.clone())
            .ok()
            .map(|s| ToolCall::SpawnSubagent {
                label: cut(&s.label, MAX_TOOL_TEXT_CHARS),
                capability: s.capability,
                session: None,
            }),
        (_, Some(McpTool::ProposeSubagent)) => Some(ToolCall::ProposeSubagent { proposal: None }),
        (_, Some(McpTool::ProposeGuideline)) => Some(ToolCall::ProposeGuideline { proposal: None }),
        (_, Some(McpTool::ProposeAddFolder)) => {
            serde_json::from_value::<ProposeAddFolder>(input.clone())
                .ok()
                .map(|p| ToolCall::ProposeAddFolder {
                    path: cut(&p.path, MAX_TOOL_PATH_CHARS),
                    proposal: None,
                })
        }
        (_, Some(McpTool::ProposePromise)) => Some(ToolCall::ProposePromise { proposal: None }),
        (_, Some(McpTool::ProposeArchiveWorkstream)) => {
            Some(ToolCall::ProposeArchiveWorkstream { proposal: None })
        }
        (_, Some(McpTool::ProposeUnlinkEvents)) => {
            let count = serde_json::from_value::<ProposeUnlinkEvents>(input.clone())
                .ok()
                .map_or(0, |p| u32::try_from(p.events.len()).unwrap_or(u32::MAX));
            Some(ToolCall::ProposeUnlinkEvents {
                count,
                proposal: None,
            })
        }
        (_, Some(McpTool::ProposeGitPush)) => {
            serde_json::from_value::<ProposeGitPush>(input.clone())
                .ok()
                .map(|p| ToolCall::ProposeGitPush {
                    branch: cut(&p.branch, MAX_TOOL_TEXT_CHARS),
                    proposal: None,
                })
        }
        _ => None,
    };
    known.unwrap_or_else(|| {
        let (input, input_cut) = gist(input);
        ToolCall::Other {
            name: cut(name, MAX_TOOL_NAME_CHARS),
            input,
            input_cut,
        }
    })
}

/// A call the run ended before: stopped, failed, or the daemon restarted.
pub fn cut_short() -> Outcome {
    Outcome {
        status: OutcomeStatus::Cut,
        count: None,
        exit: None,
    }
}

/// How a call ended, from its result.
pub fn outcome(is_error: bool) -> Outcome {
    Outcome {
        status: if is_error {
            OutcomeStatus::Error
        } else {
            OutcomeStatus::Ok
        },
        count: None,
        exit: None,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use serde_json::json;

    use super::*;

    #[test]
    fn long_words_split_into_entries_with_nothing_lost() {
        let text: String = "é".repeat(MAX_WORDS_CHARS * 2 + 3);
        let parts = words(&text);
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0].chars().count(), MAX_WORDS_CHARS);
        assert_eq!(parts.concat(), text);
        assert!(words("").is_empty());
    }

    #[test]
    fn each_tool_gets_its_row_and_its_input_is_cut() {
        let long = "x".repeat(3_000);
        let ToolCall::Bash { command } = tool_call("Bash", &json!({"command": long})) else {
            panic!()
        };
        assert_eq!(command.chars().count(), MAX_COMMAND_CHARS);
        assert!(command.ends_with('…'));
        assert_eq!(
            tool_call("Read", &json!({"file_path": "/w/a.rs"})),
            ToolCall::Read {
                path: "/w/a.rs".into()
            }
        );
        assert_eq!(
            tool_call(
                "mcp__armageddon__events_search",
                &json!({"query": "p95", "bridge": "splunk"})
            ),
            ToolCall::EventsSearch {
                query: "p95".into(),
                bridge: Some("splunk".try_into().unwrap())
            }
        );
        assert_eq!(
            tool_call("mcp__armageddon__pin_set", &json!({})),
            ToolCall::PinSet
        );
        // Another server's tool of the same name is not ours.
        assert!(matches!(
            tool_call("mcp__other__pin_set", &json!({})),
            ToolCall::Other { .. }
        ));
        // Our tool's name with input that isn't its shape: shown as any other.
        assert!(matches!(
            tool_call("mcp__armageddon__events_search", &json!({"q": 1})),
            ToolCall::Other { .. }
        ));
    }
}
