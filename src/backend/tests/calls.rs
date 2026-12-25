//! What is kept of the calls to the person's own MCP servers.
use super::*;
use crate::domain::{Call, Outcome};

#[test]
fn a_turn_keeps_its_calls_to_the_enabled_servers_and_how_they_went() {
    const TEST: &str =
        "backend::tests::calls::a_turn_keeps_its_calls_to_the_enabled_servers_and_how_they_went";
    if !isolated_cli(
        TEST,
        r#"#!/usr/bin/env python3
import json,sys
sid=sys.argv[sys.argv.index("--session-id")+1]
def send(**r):print(json.dumps(r),flush=True)
def use(key,name,**input):
 send(type="assistant",message=dict(content=[dict(type="tool_use",id=key,name=name,input=input)]))
def ask(key,name,**input):
 send(type="control_request",request_id=key,request=dict(subtype="can_use_tool",tool_name=name,tool_use_id=key,input=input))
 return json.loads(sys.stdin.readline())["response"]["response"]["behavior"]
def end(key,error=False):
 send(type="user",message=dict(content=[dict(type="tool_result",tool_use_id=key,content="SECRET ANSWER",is_error=error)]))
sys.stdin.readline()
send(type="system",subtype="init",session_id=sid,model="test-model")
for name in ["Read","mcp__armageddon__events_search","mcp__off__list","mcp__unknown__list"]:
 use(name,name,query="system")
 end(name)
use("a","mcp__linear__list_issues",team="PAY")
use("b","mcp__linear__get_issue",id="x"*5000)
end("b",True)
end("a")
use("c","mcp__my_notes__add",text="one")
assert ask("c","mcp__my_notes__add",text="one")=="allow"
end("c")
assert ask("d","mcp__my_notes__add",text="two")=="deny"
use("d","mcp__my_notes__add",text="two")
end("d",True)
use("e","mcp__linear__list_issues")
send(type="result",subtype="success",session_id=sid,is_error=False,result="Finished")
"#,
        "",
    ) {
        return;
    }
    let servers = r#"{"mcpServers":{"linear":{"command":"never"},"my.notes":{"command":"never"},"off":{"command":"never"}}}"#;
    std::fs::write(crate::runtime::cli::config_file().unwrap(), servers).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let (backend, _) = Backend::open(Context::default(), &data).unwrap();
    let tools = [
        ("mcp:linear".into(), Policy::Always),
        ("mcp:my.notes".into(), Policy::Ask),
        ("mcp:off".into(), Policy::Never),
    ];
    for command in [
        Command::Create {
            name: "Live".into(),
            first: String::new(),
            group: String::new(),
        },
        Command::ConfigureTools(tools.into()),
        Command::Send {
            stream: 1,
            text: "Look".into(),
            events: vec![],
        },
    ] {
        assert!(backend.submit(command).is_ok());
    }
    for approve in [true, false] {
        let s = wait_for(&backend, |s| {
            let waits = s.proposals.iter().any(|p| p.status == Status::Pending);
            waits || s.tasks.iter().any(|t| terminal(&t.status))
        });
        let p = s.proposals.last().unwrap_or_else(|| panic!("{}", s.notice));
        let call = s.calls.last().unwrap();
        assert_eq!(call.permission, Some(p.id));
        assert!(s.held(call) && call.ok.is_none());
        assert!(
            backend
                .submit(Command::Decide {
                    id: p.id,
                    revision: p.revision,
                    approve,
                })
                .is_ok()
        );
    }
    let done = wait_for(&backend, |s| terminal(&s.tasks[0].status));
    assert_eq!(done.tasks[0].result, "Finished");
    let shown = |c: &Call| (c.server.clone(), c.tool.clone(), done.outcome(c));
    let calls: Vec<_> = done.calls.iter().map(shown).collect();
    let row = |server: &str, tool: &str, how| (server.to_owned(), tool.to_owned(), how);
    assert_eq!(
        calls,
        [
            row("linear", "list_issues", Outcome::Completed),
            row("linear", "get_issue", Outcome::Failed),
            row("my.notes", "add", Outcome::Completed),
            row("my.notes", "add", Outcome::Rejected),
            row("linear", "list_issues", Outcome::Stopped),
        ]
    );
    let task = done.tasks[0].id;
    assert!(done.calls.iter().all(|c| (c.stream, c.task) == (1, task)));
    assert!(done.calls.iter().all(|c| !done.held(c)));
    assert_eq!(done.calls[0].input, "{\n  \"team\": \"PAY\"\n}");
    let long = &done.calls[1].input;
    assert!(long.chars().count() == 2000 && long.ends_with('…'));

    // They are there after a restart, without what they brought.
    drop(backend);
    let (store, saved) = Store::open(&data).unwrap();
    assert_eq!(saved.calls, done.calls);
    drop(store);
    let saved = serde_json::to_string(&*saved.calls).unwrap();
    assert!(!saved.contains("SECRET ANSWER"));
}
