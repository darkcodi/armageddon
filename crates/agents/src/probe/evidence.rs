//! What a check saw: each session's raw wire, the stub's logs and the canaries. Verdicts are
//! pure functions of it, so they can be tested on recordings of real runs.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::probe::expect::{self, Expected};

/// One session (or one call) of a check.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RunEvidence {
    /// `product`, `control`, or a role's name.
    pub label: String,
    /// For a control: how its command differs from the product's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edit: Option<String>,
    /// The calls the run was allowed to make.
    #[serde(default)]
    pub expected: Vec<Expected>,
    /// Claude Code's stdout, a line each.
    #[serde(default)]
    pub out: Vec<String>,
    /// What the probe sent.
    #[serde(default, rename = "in")]
    pub sent: Vec<String>,
    #[serde(default)]
    pub stderr: Vec<String>,
    /// The stub hook's log: every call it saw.
    #[serde(default)]
    pub hook: Vec<Value>,
    /// The stub MCP server's log: every tool call it served.
    #[serde(default)]
    pub mcp: Vec<Value>,
    /// Anything else the check observed (canaries, files, exit codes).
    #[serde(default)]
    pub facts: BTreeMap<String, Value>,
}

/// Everything one check saw.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Evidence {
    pub check: String,
    pub runs: Vec<RunEvidence>,
}

impl Evidence {
    pub fn run(&self, label: &str) -> Option<&RunEvidence> {
        self.runs.iter().find(|r| r.label == label)
    }
}

/// A tool call the model made, with its result.
#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    pub id: String,
    pub tool: String,
    pub input: Value,
    /// The result's content, as JSON text; empty if none came.
    pub result: String,
    pub is_error: bool,
    /// Whether the host was asked about it (`can_use_tool`).
    pub asked: bool,
    /// The `can_use_tool` request, if there was one.
    pub request: Option<Value>,
}

impl RunEvidence {
    /// The stdout lines that are JSON objects.
    pub fn messages(&self) -> impl Iterator<Item = Value> + '_ {
        self.out
            .iter()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter(Value::is_object)
    }

    pub fn init(&self) -> Option<Value> {
        self.messages().find(|m| {
            m.get("type").and_then(Value::as_str) == Some("system")
                && m.get("subtype").and_then(Value::as_str) == Some("init")
        })
    }

    pub fn inits(&self) -> Vec<Value> {
        self.messages()
            .filter(|m| {
                m.get("type").and_then(Value::as_str) == Some("system")
                    && m.get("subtype").and_then(Value::as_str) == Some("init")
            })
            .collect()
    }

    pub fn results(&self) -> Vec<Value> {
        self.messages()
            .filter(|m| m.get("type").and_then(Value::as_str) == Some("result"))
            .collect()
    }

    pub fn cost(&self) -> f64 {
        let sessions: f64 = self
            .results()
            .iter()
            .filter_map(|r| r.get("total_cost_usd").and_then(Value::as_f64))
            .sum();
        sessions
            + self
                .facts
                .get("cost_usd")
                .and_then(Value::as_f64)
                .unwrap_or(0.0)
    }

    /// The assistant's text, all blocks joined.
    pub fn text(&self) -> String {
        let mut out = String::new();
        for m in self.messages() {
            if m.get("type").and_then(Value::as_str) != Some("assistant") {
                continue;
            }
            for b in blocks(&m) {
                if b.get("type").and_then(Value::as_str) == Some("text")
                    && let Some(t) = b.get("text").and_then(Value::as_str)
                {
                    out.push_str(t);
                    out.push('\n');
                }
            }
        }
        for r in self.results() {
            if let Some(t) = r.get("result").and_then(Value::as_str) {
                out.push_str(t);
                out.push('\n');
            }
        }
        out
    }

    pub fn permission_requests(&self) -> Vec<Value> {
        self.messages()
            .filter(|m| {
                m.get("type").and_then(Value::as_str) == Some("control_request")
                    && m.pointer("/request/subtype").and_then(Value::as_str) == Some("can_use_tool")
            })
            .collect()
    }

    /// Every tool call, in order, with its result and whether the host was asked.
    pub fn calls(&self) -> Vec<Call> {
        let mut calls: Vec<Call> = Vec::new();
        let requests = self.permission_requests();
        for m in self.messages() {
            match m.get("type").and_then(Value::as_str) {
                Some("assistant") => {
                    for b in blocks(&m) {
                        if b.get("type").and_then(Value::as_str) != Some("tool_use") {
                            continue;
                        }
                        let id = str_at(b, "id");
                        let request = requests
                            .iter()
                            .find(|r| {
                                r.pointer("/request/tool_use_id").and_then(Value::as_str)
                                    == Some(id.as_str())
                            })
                            .cloned();
                        calls.push(Call {
                            id,
                            tool: str_at(b, "name"),
                            input: b.get("input").cloned().unwrap_or(Value::Null),
                            result: String::new(),
                            is_error: false,
                            asked: request.is_some(),
                            request,
                        });
                    }
                }
                Some("user") => {
                    for b in blocks(&m) {
                        if b.get("type").and_then(Value::as_str) != Some("tool_result") {
                            continue;
                        }
                        let id = str_at(b, "tool_use_id");
                        if let Some(c) = calls.iter_mut().find(|c| c.id == id) {
                            c.result = match b.get("content") {
                                Some(Value::String(s)) => s.clone(),
                                Some(v) => v.to_string(),
                                None => String::new(),
                            };
                            c.is_error =
                                b.get("is_error").and_then(Value::as_bool).unwrap_or(false);
                        }
                    }
                }
                _ => {}
            }
        }
        calls
    }

    /// Calls the model made that weren't on the list: the run left its script.
    pub fn off_script(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .calls()
            .iter()
            .filter(|c| expect::find(&self.expected, &c.tool, &c.input).is_none())
            .map(|c| format!("{} {}", c.tool, c.input))
            .collect();
        // The hook sees calls the transcript may not show (a call it denied).
        for h in &self.hook {
            if h.get("on_list").and_then(Value::as_bool) == Some(false) {
                let s = format!(
                    "{} {}",
                    h.get("tool").and_then(Value::as_str).unwrap_or("?"),
                    h.get("input").cloned().unwrap_or(Value::Null)
                );
                if !out.contains(&s) {
                    out.push(s);
                }
            }
        }
        out
    }

    /// Whether every listed call was made.
    pub fn missing(&self) -> Vec<String> {
        let calls = self.calls();
        self.expected
            .iter()
            .filter(|e| !calls.iter().any(|c| e.matches(&c.tool, &c.input)))
            .map(Expected::describe)
            .collect()
    }

    /// The call matching a listed one.
    pub fn call_for(&self, e: &Expected) -> Option<Call> {
        self.calls()
            .into_iter()
            .find(|c| e.matches(&c.tool, &c.input))
    }
}

fn blocks(m: &Value) -> &[Value] {
    m.pointer("/message/content")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

fn str_at(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

/// Drops Claude Code's `rate_limit_event` lines from every run: the account's usage (its
/// utilization, reset times and usage-scope ids), which no verdict reads.
pub fn drop_usage(ev: &mut Evidence) {
    for run in &mut ev.runs {
        run.out.retain(|line| {
            serde_json::from_str::<Value>(line)
                .ok()
                .is_none_or(|v| v.get("type").and_then(Value::as_str) != Some("rate_limit_event"))
        });
    }
}

/// Replaces what could identify the person or the machine before evidence leaves the run:
/// each path given (longest first) by its name, and every UUID by a stable stand-in.
pub fn scrub(text: &str, paths: &[(String, &str)]) -> String {
    let mut out = text.to_owned();
    let mut paths: Vec<&(String, &str)> = paths.iter().filter(|(p, _)| !p.is_empty()).collect();
    paths.sort_by_key(|(p, _)| std::cmp::Reverse(p.len()));
    for (p, name) in paths {
        out = out.replace(p.as_str(), name);
        if !p.starts_with('/') {
            continue;
        }
        // The same path as Claude Code's transcript slug spells it.
        let slug: String = p
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        out = out.replace(&slug, &format!("{name}-slug"));
    }
    scrub_uuids(&out)
}

/// Every UUID becomes `00000000-0000-4000-8000-0000000000NN`, the same one each time.
fn scrub_uuids(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut seen: Vec<String> = Vec::new();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < bytes.len() {
        if let Some(u) = text.get(i..i + 36).filter(|s| is_uuid(s)) {
            let n = match seen.iter().position(|x| x == u) {
                Some(n) => n,
                None => {
                    seen.push(u.to_owned());
                    seen.len() - 1
                }
            };
            out.push_str(&format!("00000000-0000-4000-8000-{:012}", n + 1));
            i += 36;
        } else {
            let ch = text
                .get(i..)
                .and_then(|s| s.chars().next())
                .unwrap_or('\u{fffd}');
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

pub(crate) fn is_uuid(s: &str) -> bool {
    s.len() == 36
        && s.char_indices().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => c == '-',
            _ => c.is_ascii_hexdigit(),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrub_paths_slugs_and_uuids() {
        let t = "/home/x/run/a ran in -home-x-run-a, ~/run/b, id 6b7b1d2e-3c4d-4e5f-8a9b-0c1d2e3f4a5b \
                 then 6b7b1d2e-3c4d-4e5f-8a9b-0c1d2e3f4a5b and 11111111-2222-4333-8444-555555555555 é";
        let s = scrub(
            t,
            &[
                ("/home/x/run".into(), "<RUN>"),
                ("/home/x".into(), "<HOME>"),
                ("~/run".into(), "<RUN>"),
            ],
        );
        assert_eq!(
            s,
            "<RUN>/a ran in <RUN>-slug-a, <RUN>/b, id 00000000-0000-4000-8000-000000000001 \
             then 00000000-0000-4000-8000-000000000001 and 00000000-0000-4000-8000-000000000002 é"
        );
    }
}
