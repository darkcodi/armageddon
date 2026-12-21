//! What a card and a session bar show of a prompt, for the app to word.
//!
//! Everything here came from the session: the model wrote the input, and others may have
//! written what the model read (I4). So every field is data, and the app words around it.
//! Nothing here is ever read as an instruction.
//!
//! What runs if the person allows it (a command, a request's params, another tool's input)
//! is kept whole: a person doesn't allow what they can't read. A call longer than
//! [`SHOWN`] is denied before it is shown ([`Facts::too_long`]). What only explains the call
//! (a reason, a path, `why`) is cut to a bound, with its full length given.

use armageddon_proto::Timestamp;
use armageddon_proto::ids::BridgeId;
use armageddon_proto::local_api::ids::WorkstreamId;
use armageddon_proto::vocab::RequestKind;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use armageddon_proto::local_api::agents::asks::{AlwaysAllow, AskWhat, Call, Permission};

use super::rule::{Matcher, Rule, bridge_request};
use super::{PromptId, RunFacts};
use crate::model::{AgentKind, BuiltinTool, McpTool, PermissionRequest};

/// The longest command, request params or other tool input that is shown to the person, in
/// characters. Shown whole, up to this; a longer call is denied, never shown.
pub const SHOWN: usize = 10_000;
/// The most of `bridge_request`'s `why` that is kept (the tool takes 1,000).
pub const WHY: usize = 1_000;
/// The most of a path that is kept.
pub const PATH: usize = 500;
/// The most of a name or a short reason that is kept.
pub const SHORT: usize = 200;

/// A count as a person reads it: `10,001`.
fn grouped(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, d) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(d);
    }
    out
}

/// A value from the session, cut to a bound: `text` is its first characters, and `chars` is
/// how many it had in all.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cut {
    pub text: String,
    pub chars: usize,
}

impl Cut {
    pub fn new(s: &str, max: usize) -> Self {
        Self {
            text: s.chars().take(max).collect(),
            chars: s.chars().count(),
        }
    }

    /// Whether some of it was cut off.
    pub fn is_cut(&self) -> bool {
        self.text.chars().count() < self.chars
    }
}

/// JSON as one line, in its canonical form when it has one.
fn json_line(v: &Value) -> String {
    armageddon_proto::jcs::to_string(v).unwrap_or_else(|_| v.to_string())
}

/// The input's telling fields, by tool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "facts", rename_all = "snake_case")]
pub enum Facts {
    Bash {
        /// Whole.
        command: String,
        /// The path outside the working folders, when Claude Code names one.
        blocked_path: Option<Cut>,
        reason: Option<Cut>,
        reason_type: Option<Cut>,
    },
    /// Edit and Write: the file and the size of the change, in characters.
    File {
        path: Cut,
        /// What an Edit replaces; `None` for a Write.
        old_chars: Option<usize>,
        new_chars: usize,
    },
    Bridge {
        bridge: BridgeId,
        kind: RequestKind,
        /// The params as one line of JSON, whole.
        params: String,
        why: Cut,
    },
    /// Any other call: its whole input, as one line of JSON.
    Other { input: String },
}

impl Facts {
    pub fn of(req: &PermissionRequest) -> Self {
        let tool = req.tool_name.as_str();
        let text = |field: &str| req.input.get(field).and_then(Value::as_str);
        let chars = |field: &str| text(field).map(|s| s.chars().count());
        let opt = |s: &Option<String>, max| s.as_deref().map(|s| Cut::new(s, max));
        if tool == BuiltinTool::Bash.name()
            && let Some(command) = text("command")
        {
            return Self::Bash {
                command: command.to_owned(),
                blocked_path: opt(&req.blocked_path, PATH),
                reason: opt(&req.reason, SHORT),
                reason_type: opt(&req.reason_type, SHORT),
            };
        }
        if let Some(path) = text("file_path") {
            if tool == BuiltinTool::Edit.name() {
                return Self::File {
                    path: Cut::new(path, PATH),
                    old_chars: Some(chars("old_string").unwrap_or(0)),
                    new_chars: chars("new_string").unwrap_or(0),
                };
            }
            if tool == BuiltinTool::Write.name() {
                return Self::File {
                    path: Cut::new(path, PATH),
                    old_chars: None,
                    new_chars: chars("content").unwrap_or(0),
                };
            }
        }
        if tool == McpTool::BridgeRequest.rule()
            && let Some(b) = bridge_request(&req.input)
        {
            return Self::Bridge {
                bridge: b.bridge,
                kind: b.kind,
                params: json_line(&Value::Object(b.params)),
                why: Cut::new(&b.why, WHY),
            };
        }
        Self::Other {
            input: json_line(&req.input),
        }
    }

    /// What the model is told when what would run is longer than [`SHOWN`]: such a call is
    /// denied, never shown. `None` when it fits. Edit and Write show their path and sizes, so
    /// they have no bound here.
    pub fn too_long(&self) -> Option<String> {
        let (what, len, then) = match self {
            Self::Bash { command, .. } => (
                "This command is",
                command.chars().count(),
                " Put long content in a file with Write, then run a short command.",
            ),
            Self::Bridge { params, .. } => (
                "This request's params are",
                params.chars().count(),
                " Ask for less in each request.",
            ),
            Self::Other { input } => ("This call's input is", input.chars().count(), ""),
            Self::File { path, .. } => {
                // Shown whole, as the store keeps it.
                return path.is_cut().then(|| {
                    format!(
                        "This file's path is too long to show the person ({} characters; the \
                         most is {}).",
                        grouped(path.chars),
                        grouped(PATH)
                    )
                });
            }
        };
        (len > SHOWN).then(|| {
            format!(
                "{what} too long to show the person ({} characters; the most is {}).{then}",
                grouped(len),
                grouped(SHOWN)
            )
        })
    }
}

/// A prompt waiting for the person: what its card and its bar show.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Prompt {
    pub id: PromptId,
    pub role: AgentKind,
    /// `None` for a loose run: its card offers no "Always allow".
    pub workstream: Option<WorkstreamId>,
    /// The tool's name on the wire (`Bash`, `mcp__armageddon__bridge_request`).
    pub tool: Cut,
    /// Claude Code's name for it, when it gives one.
    pub display_name: Option<Cut>,
    pub facts: Facts,
    /// The rule "Always allow in this workstream" would make. `None`: the choice isn't
    /// offered, since no rule could cover this call.
    pub rule: Option<Rule>,
    pub asked_at: Timestamp,
}

impl Prompt {
    pub fn new(run: &RunFacts, req: &PermissionRequest, asked_at: Timestamp) -> Self {
        Self {
            id: PromptId {
                session: run.session.clone(),
                request: req.request_id.clone(),
            },
            role: run.kind,
            workstream: run.workstream.clone(),
            tool: Cut::new(&req.tool_name, SHORT),
            display_name: req.display_name.as_deref().map(|d| Cut::new(d, SHORT)),
            facts: Facts::of(req),
            rule: Rule::for_request(run, req, asked_at).ok(),
            asked_at,
        }
    }
}

fn cut(c: &Cut) -> armageddon_proto::local_api::agents::asks::Cut {
    armageddon_proto::local_api::agents::asks::Cut {
        text: c.text.clone(),
        chars: u32::try_from(c.chars).unwrap_or(u32::MAX),
    }
}

fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

impl Prompt {
    /// The prompt as the store keeps it and the app shows it. A call [`Facts::too_long`]
    /// refuses is denied before it gets here.
    pub fn ask_what(&self) -> AskWhat {
        let call = match &self.facts {
            Facts::Bash {
                command,
                blocked_path,
                reason,
                ..
            } => Call::Bash {
                command: command.clone(),
                blocked_path: blocked_path.as_ref().map(cut),
                reason: reason.as_ref().map(cut),
            },
            Facts::File {
                path,
                old_chars,
                new_chars,
            } => Call::File {
                path: path.text.clone(),
                old_chars: old_chars.map(count),
                new_chars: count(*new_chars),
            },
            Facts::Bridge {
                bridge,
                kind,
                params,
                why,
            } => Call::Bridge {
                bridge: bridge.clone(),
                kind: kind.clone(),
                params: params.clone(),
                why: cut(why),
            },
            Facts::Other { input } => Call::Other {
                input: input.clone(),
            },
        };
        AskWhat::Permission(Permission {
            tool: cut(&self.tool),
            display_name: self.display_name.as_ref().map(cut),
            call,
            always_allow: self.rule.as_ref().map(|r| match r.matcher() {
                Matcher::BashPrefix { prefix } => AlwaysAllow::Bash {
                    prefix: prefix.words().to_vec(),
                },
                Matcher::Edit {} => AlwaysAllow::Edit,
                Matcher::Write {} => AlwaysAllow::Write,
                Matcher::BridgeRequest { bridge, kind } => AlwaysAllow::BridgeRequest {
                    bridge: bridge.clone(),
                    kind: kind.clone(),
                },
                Matcher::Tool { name } => AlwaysAllow::Tool { tool: name.clone() },
            }),
        })
    }

    /// The rule "Always allow" would make, as the store keeps it.
    pub fn rule_json(&self) -> Option<String> {
        self.rule
            .as_ref()
            .and_then(|r| serde_json::to_string(r).ok())
    }
}
