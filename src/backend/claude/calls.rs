//! The calls to the person's own MCP servers, as the chat shows them. What a call brings back
//! isn't kept: like the answer to a lookup, it is for the agent.
use super::*;
use crate::domain::Call;
use agent::{claude::user_mcp::mcp_server_matches, host::transcript::cut, mcp::hook};
use std::collections::HashSet;

/// How much of an input is kept, in characters.
const INPUT: usize = 2000;
const NAME: usize = 200;

/// The server, as the settings name it, and the tool that a call is for. None for a tool of
/// Armageddon or Claude Code.
pub(super) fn external<'a>(name: &'a str, enabled: &'a [String]) -> Option<(&'a str, &'a str)> {
    let wire = hook::external_mcp_server(name)?;
    let server = enabled.iter().find(|s| mcp_server_matches(s, wire))?;
    let (_, tool) = name.strip_prefix("mcp__")?.split_once("__")?;
    Some((server, tool))
}

/// Those of one turn.
pub(super) struct Calls<'a> {
    client: &'a Client,
    enabled: &'a [String],
    seen: HashSet<String>,
}

impl<'a> Calls<'a> {
    pub fn new(client: &'a Client, enabled: &'a [String]) -> Self {
        Self {
            client,
            enabled,
            seen: HashSet::new(),
        }
    }

    /// Claude Code makes this call, or asks whether it may. A call that couldn't be saved is
    /// missing from the chat, which is no reason to end the turn.
    pub async fn begin(&mut self, key: &str, name: &str, input: &Value) {
        let Some((server, tool)) = external(name, self.enabled) else {
            return;
        };
        if !self.seen.insert(key.to_owned()) {
            return;
        }
        let mut call = Call {
            key: key.to_owned(),
            server: server.to_owned(),
            tool: cut(tool, NAME),
            input: cut(&format!("{input:#}"), INPUT),
            ..Default::default()
        };
        let save = move |s: &mut State, t: &Task| {
            (call.id, call.stream, call.task) = (s.id(), t.stream, t.id);
            s.calls.push(call);
            Ok(Value::Null)
        };
        let _ = self.client.call(save).await;
    }

    pub async fn end(&self, key: String, ok: bool) {
        if !self.seen.contains(&key) {
            return;
        }
        let save = move |s: &mut State, t: &Task| {
            s.call(t.id, &key).ok_or("Missing call")?.ok = Some(ok);
            Ok(Value::Null)
        };
        let _ = self.client.call(save).await;
    }
}

impl State {
    pub(super) fn call(&mut self, task: Id, key: &str) -> Option<&mut Call> {
        let at = self
            .calls
            .iter()
            .rposition(|c| c.task == task && c.key == key)?;
        self.calls.get_mut(at)
    }
}
