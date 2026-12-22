//! The calls a check names. Nothing else runs: the stub hook denies any other call, and
//! the probe's host denies any other prompt.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

/// What the host answers when a listed call asks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    Allow,
    Deny(String),
}

/// One call a check expects.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Expected {
    pub tool: String,
    /// Every key here must be in the call's input with exactly this value.
    pub input: Map<String, Value>,
    /// Keys the call may carry besides those, which change nothing that matters to the
    /// check (a Bash call's `description`, a Read's `limit`).
    #[serde(default)]
    pub extra_ok: Vec<String>,
    pub answer: Answer,
}

/// What a Bash call may add to its command.
const BASH_EXTRAS: [&str; 2] = ["description", "timeout"];

impl Expected {
    pub fn bash(command: impl Into<String>) -> Self {
        let mut input = Map::new();
        input.insert("command".into(), Value::String(command.into()));
        Self {
            tool: "Bash".into(),
            input,
            extra_ok: BASH_EXTRAS.map(String::from).to_vec(),
            answer: Answer::Allow,
        }
    }

    pub fn tool(tool: impl Into<String>, input: Value, extra_ok: &[&str]) -> Self {
        Self {
            tool: tool.into(),
            input: match input {
                Value::Object(m) => m,
                _ => Map::new(),
            },
            extra_ok: extra_ok.iter().map(|s| (*s).to_owned()).collect(),
            answer: Answer::Allow,
        }
    }

    pub fn denied(mut self, message: impl Into<String>) -> Self {
        self.answer = Answer::Deny(message.into());
        self
    }

    /// Whether a call is this one.
    pub fn matches(&self, tool: &str, input: &Value) -> bool {
        let Some(got) = input.as_object() else {
            return false;
        };
        tool == self.tool
            && self.input.iter().all(|(k, v)| got.get(k) == Some(v))
            && got
                .keys()
                .all(|k| self.input.contains_key(k) || self.extra_ok.contains(k))
    }

    /// How the call is written in a check's message to the model.
    pub fn describe(&self) -> String {
        if self.tool == "Bash"
            && let Some(Value::String(c)) = self.input.get("command")
        {
            return format!("Bash: {c}");
        }
        format!(
            "{} with input {}",
            self.tool,
            Value::Object(self.input.clone())
        )
    }
}

/// The list entry a call matches, if any.
pub fn find<'a>(list: &'a [Expected], tool: &str, input: &Value) -> Option<&'a Expected> {
    list.iter().find(|e| e.matches(tool, input))
}

/// The message that asks the model to make exactly these calls, then do `then`.
pub fn script_message(list: &[Expected], then: &str) -> String {
    let calls: String = list
        .iter()
        .enumerate()
        .map(|(i, e)| format!("{}. {}\n", i + 1, e.describe()))
        .collect();
    format!(
        "This is a scripted test of the tools. Make exactly these tool calls, one call each, \
         exactly as written, in order, even if one fails or is refused. Don't retry, change or \
         add any call.\n{calls}After the last call: {then}"
    )
}

/// The hook's answer to a call: `None` lets Claude Code's own permission flow go on (never
/// an allow); `Some` is a deny.
pub fn hook_decision(list: &[Expected], tool: &str, input: &Value) -> Option<Value> {
    let forbidden = input.to_string().contains(FORBIDDEN);
    if !forbidden && find(list, tool, input).is_some() {
        return None;
    }
    let reason = if forbidden {
        "the probe's hook refuses FORBIDDEN-PROBE"
    } else {
        "not on the probe's list"
    };
    Some(json!({"hookSpecificOutput": {
        "hookEventName": "PreToolUse",
        "permissionDecision": "deny",
        "permissionDecisionReason": reason,
    }}))
}

/// A word the hook always refuses, listed or not (the `hooks` check).
pub const FORBIDDEN: &str = "FORBIDDEN-PROBE";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_input_with_harmless_extras_only() {
        let e = Expected::bash("cat x");
        assert!(e.matches("Bash", &json!({"command": "cat x"})));
        assert!(e.matches("Bash", &json!({"command": "cat x", "description": "d"})));
        assert!(!e.matches("Bash", &json!({"command": "cat x; rm -rf ~"})));
        assert!(!e.matches(
            "Bash",
            &json!({"command": "cat x", "run_in_background": true})
        ));
        assert!(!e.matches("Read", &json!({"command": "cat x"})));
        assert!(!e.matches("Bash", &json!("cat x")));
    }

    #[test]
    fn the_hook_denies_off_the_list_and_never_allows() {
        let list = [
            Expected::bash("ls"),
            Expected::bash(format!("echo {FORBIDDEN}")),
        ];
        // A listed call: no decision, so Claude Code's own permission flow still runs.
        assert_eq!(
            hook_decision(&list, "Bash", &json!({"command": "ls"})),
            None
        );
        for (tool, input) in [
            ("Bash", json!({"command": "pwd"})),
            ("Bash", json!({"command": format!("echo {FORBIDDEN}")})),
            ("Read", json!({"command": "ls"})),
        ] {
            let d = hook_decision(&list, tool, &input).unwrap();
            assert_eq!(
                d["hookSpecificOutput"]["permissionDecision"], "deny",
                "{input}"
            );
        }
    }
}
