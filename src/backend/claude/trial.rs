//! An agent's turn without Claude. Its tool calls go through the real tool server to the
//! real host, so tests see the same cards and the same answers as a session does.
use super::*;
use agent::mcp::{Bounds, RunRef, Server};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// Calls the tools one after the other. Returns what the agent reads back. A `*` in a name
/// stands for the part that names a bridge.
pub(in crate::backend) async fn turn(
    tx: Sender<Update>,
    input: AgentInput,
    task: Task,
    calls: Vec<(&'static str, Value)>,
) -> Vec<String> {
    let spec = agent::SessionSpec {
        disabled: vec![],
        ask_reads: false,
        kind: match task.role.as_str() {
            "Lead" => agent::AgentKind::Lead,
            "Hat" => agent::AgentKind::Hat,
            "Discover" => agent::AgentKind::Discovery,
            _ => agent::AgentKind::Subagent,
        },
        capability: agent::SubagentCapability::ReadOnly,
        id: agent::SessionId::parse(&uuid::Uuid::new_v4().to_string()).unwrap(),
        cwd: "/".into(),
        model: None,
        prompt: None,
        mcp_config: "/none".into(),
        hook: None,
        write_dirs: vec![],
        deny_read: vec![],
        sandbox_dir: None,
        tool_policy: Default::default(),
        active_mcps: vec![],
    };
    let client = Client { id: task.id, tx };
    let host = host::Host::new(client, &input, &task, &spec).unwrap();
    let server = Server::new(Arc::new(host), RunRef("trial".into()), Bounds::default());
    let (ours, theirs) = tokio::io::duplex(1 << 20);
    let (read, write) = tokio::io::split(theirs);
    tokio::spawn(server.serve(read, write));
    let (read, mut write) = tokio::io::split(ours);
    let mut lines = BufReader::new(read).lines();
    let mut id = 0;
    let mut ask = async |method: &str, params: Value| -> Value {
        id += 1;
        let line = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let line = format!("{line}\n");
        write.write_all(line.as_bytes()).await.unwrap();
        let reply = lines.next_line().await.unwrap().unwrap();
        let mut reply: Value = serde_json::from_str(&reply).unwrap();
        assert!(reply["result"].is_object(), "{reply}");
        reply["result"].take()
    };
    ask("initialize", json!({})).await;
    let tools = ask("tools/list", json!({})).await;
    let mut said = vec![];
    for (tool, args) in calls {
        let (start, end) = tool.split_once('*').unwrap_or((tool, ""));
        let mut names = tools["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str());
        let name = names
            .find(|n| n.starts_with(start) && n.ends_with(end))
            .unwrap_or_else(|| panic!("no tool {tool}"));
        let reply = ask("tools/call", json!({"name": name, "arguments": args})).await;
        said.push(reply["content"][0]["text"].as_str().unwrap().to_owned());
    }
    said
}

/// How tools name an event and its bridge.
pub(in crate::backend) fn reference(e: &Event) -> Value {
    host::reference(e)
}
