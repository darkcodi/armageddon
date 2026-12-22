//! Tool grants are for a single request. The subprocess only ever receives
//! the arguments that were reviewed. Model output cannot grant permission.
use super::*;
use serde_json::{Value, json};

impl State {
    pub(super) fn file_consent(&mut self, id: Id) -> Result<(), String> {
        let t = self
            .tasks
            .iter_mut()
            .find(|t| t.id == id)
            .ok_or("Task missing")?;
        let key = crate::runtime::file_grant(&t.role, t.capability)
            .ok_or("No file tools for this role")?;
        let access = match (t.role.as_str(), key) {
            ("Lead", _) => "Lead inspection",
            (_, "Edit") => "subagent edits to temporary copies",
            _ => "read-only subagent inspection",
        };
        t.status = "Awaiting approval".into();
        let (stream, events, prompt) = (t.stream, t.events.clone(), t.prompt.clone());
        let w = self.stream(stream).ok_or("No repository selected")?;
        self.propose(Proposal {
            stream,
            events,
            change: Change::Tool(key.into()),
            base: id,
            target: format!(
                "Share selected Git files with Claude Code for {access} on this turn\n{}",
                w.folder
            ),
            body: format!(
                "{prompt}\n\nRead the committed versions of these files for this turn\n{}",
                w.files.join("\n")
            ),
            payload: json!([w.folder, w.files]),
            ..Default::default()
        });
        Ok(())
    }
    pub(super) fn needs_consent(&self, t: &Task) -> bool {
        let Some(key) = crate::runtime::file_grant(&t.role, t.capability) else {
            return false;
        };
        self.settings.tools.get(key) == Some(&Policy::Ask)
            && self.stream(t.stream).is_some_and(|w| {
                !w.files.is_empty()
                    && !self.proposals.iter().any(|p| {
                        p.change == Change::Tool(key.into())
                            && p.status == Status::Approved
                            && p.base == t.id
                            && p.payload == json!([w.folder, w.files])
                    })
            })
    }
    pub(super) fn suggest_tool(&mut self, stream: Id, a: Action) -> Result<(), String> {
        if self.settings.tools.get(&a.kind) != Some(&Policy::Ask) {
            return Err("The requested tool is disabled".into());
        }
        let w = self.stream(stream).ok_or("Workstream missing")?;
        let (target, payload) = match a.kind.as_str() {
            "Bash" => {
                native::validate_bash(&a.body)?;
                (
                    format!(
                        "Run in Claude Code’s Bash sandbox on read-only copies. No network. Output goes to Claude Code.\nRepository: {}\nSelected committed files: {}",
                        w.folder,
                        w.files.join(", ")
                    ),
                    json!([w.folder, w.files]),
                )
            }
            "WebFetch" | "WebSearch" => {
                web::validate(&a.kind, &a.body)?;
                let description = if a.kind == "WebSearch" {
                    "Search the web with Claude Code"
                } else {
                    "Fetch and summarize this public URL with Claude Code"
                };
                (
                    format!("{description}. This may use your Claude account’s model allowance."),
                    json!(web::PROVIDER),
                )
            }
            _ => return Err("Unsupported tool".into()),
        };
        self.propose(Proposal {
            stream,
            target,
            payload,
            change: Change::Tool(a.kind),
            body: a.body,
            ..Default::default()
        });
        Ok(())
    }
    pub(super) fn suggest_mcp(&mut self, stream: Id, action: Action) {
        let Some(name) = action.kind.strip_prefix("mcp:") else {
            return;
        };
        if self.settings.tools.get(&action.kind) != Some(&Policy::Ask) {
            return;
        }
        let Ok(params) = serde_json::from_str::<Value>(&action.body) else {
            return;
        };
        let Some(tool) = params["tool"].as_str() else {
            return;
        };
        if !params["arguments"].is_object() || params.as_object().is_none_or(|o| o.len() != 2) {
            return;
        }
        let (description, fingerprint) = match mcp::inspect(name) {
            Ok(config) => config,
            Err(e) => {
                self.message(stream, "System", e, vec![], None);
                return;
            }
        };
        let verb = if tool.is_empty() { "List tools" } else { tool };
        self.propose(Proposal{
            stream,change:Change::Tool(action.kind.clone()),
            target:format!("Run {name} · {verb}\n{description}\nThis program runs with your local user permissions. Its result goes to Claude Code."),
            body:format!("{params:#}"),
            payload:json!({"fingerprint":fingerprint,"params":params}),
            ..Default::default()
        });
    }
}
pub(super) fn execute(
    s: &State,
    key: &str,
    p: &Proposal,
    cancel: &AtomicBool,
) -> Result<String, String> {
    if matches!(key, "Bash" | "WebSearch" | "WebFetch") {
        let w = s.stream(p.stream).ok_or("Missing workstream")?;
        if key == "Bash" && p.payload != json!([w.folder, w.files]) {
            return Err("File selection has changed".into());
        }
        return native::run(key, w, &p.body, s.settings.budget_usd, cancel);
    }
    let name = key.strip_prefix("mcp:").ok_or("Unsupported tool")?;
    let params = &p.payload["params"];
    mcp::call(
        name,
        p.payload["fingerprint"]
            .as_str()
            .ok_or("Missing fingerprint")?,
        params["tool"].as_str().ok_or("Missing tool")?,
        &params["arguments"],
        cancel,
    )
}
