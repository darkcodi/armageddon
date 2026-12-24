//! What the person reads when Claude Code fails: its own words, for every role.
use super::*;
use crate::live::tests::failures::{SIZES, chat};
use serde_json::json;

// Fails as `failure.json` in its home says, for all roles or for the one named there.
pub(super) const CLAUDE: &str = r##"#!/usr/bin/env python3
import json, os, pathlib, sys
args, home = sys.argv, pathlib.Path.home()
if "--version" in args:
    print("2.1.354 (Claude Code)"); sys.exit()
how = json.loads((home/"failure.json").read_text())
if "at_once" in how:
    print(how["at_once"], file=sys.stderr); sys.exit(1)
live = "--input-format" in args
text = json.loads(sys.stdin.readline())["message"]["content"].splitlines()[-2] if live else sys.stdin.read()
data = json.loads(text)
with (home/"asked").open("a") as f:
    print(json.dumps([data["role"], data["task"]]), file=f)
how = how.get(data["role"], how)
if "expect_model" in how:
    assert args[args.index("--model")+1] == how["expect_model"], args
sid = next((args[args.index(k)+1] for k in ("--session-id", "--resume") if k in args), None)
def send(**v): print(json.dumps(v), flush=True)
if live: send(type="system", subtype="init", session_id=sid, model="test-model")
if "stderr" in how: print(how["stderr"], file=sys.stderr, flush=True)
if "signal" in how: os.kill(os.getpid(), how["signal"])
if "result" in how:
    send(**{**dict(type="result", subtype="success", is_error=True, num_turns=1, session_id=sid), **how["result"]})
sys.exit(how.get("exit", 1))
"##;

fn home() -> std::path::PathBuf {
    std::env::var_os("HOME").unwrap().into()
}

pub(super) fn claude_will(how: &serde_json::Value) {
    std::fs::write(home().join("failure.json"), how.to_string()).unwrap();
}

pub(super) fn submit(backend: &Backend, command: Command) {
    assert!(backend.submit(command).is_ok());
}

/// Asks in a workstream (0 is the Sorting Hat's chat) and waits for the end of that turn.
pub(super) fn ask(backend: &Backend, stream: Id, text: &str) -> Arc<State> {
    submit(
        backend,
        Command::Send {
            stream,
            text: text.into(),
            events: vec![],
        },
    );
    wait_for(backend, |s| {
        s.tasks
            .iter()
            .any(|t| t.prompt == text && terminal(&t.status))
    })
}

/// The turn failed because of `why`: in its row, in the banner, and once in the history.
fn assert_told(s: &State, task: &Task, why: &str) {
    assert_eq!(
        (task.status.as_str(), task.result.as_str()),
        ("Failed", why)
    );
    let told = format!("{} failed · {why}", task.role);
    assert_eq!(s.notice, told);
    let history: Vec<_> = s
        .messages
        .iter()
        .filter(|m| m.stream == task.stream && m.id > task.id && m.author == "System")
        .map(|m| m.text.as_str())
        .collect();
    assert_eq!(history, [told]);
}

/// How Claude Code can fail, and what the person reads.
fn failures() -> Vec<(serde_json::Value, String)> {
    let said = |text: &str| json!({"result":{"result":text}});
    let resets = chrono::DateTime::from_timestamp(1_766_350_800, 0)
        .unwrap()
        .with_timezone(&chrono::Local)
        .format("%b %-d, %H:%M");
    let as_is = [
        "You've hit your limit · resets 9pm (Europe/Berlin)",
        "Invalid API key · Fix external API key",
        "There's an issue with the selected model (claude-nope). It may not exist or you may not have access to it.",
    ];
    let mut all: Vec<_> = as_is.map(|text| (said(text), text.to_owned())).into();
    all.extend(
        [
            (
                said("Claude AI usage limit reached|1766350800"),
                format!("Claude AI usage limit reached · resets {resets}").as_str(),
            ),
            (
                said(r#"API Error: 529 {"type":"error","error":{"type":"overloaded_error","message":"Overloaded"},"request_id":"req_1"}"#),
                "API Error: 529 Overloaded",
            ),
            (
                json!({"result":{"result":"The session is gone","session_id":null}}),
                "The session is gone",
            ),
            (
                json!({"result":{"subtype":"error_max_turns","errors":["Reached maximum number of turns (1)"]}}),
                "Reached maximum number of turns (1)",
            ),
            (
                json!({"result":{"subtype":"error_during_execution",
                    "errors":["[ede_diagnostic] result_type=user last_content_type=n/a stop_reason=tool_use"]}}),
                "Claude Code stopped before finishing this turn.",
            ),
            (
                json!({"result":{"subtype":"error_unheard_of"}}),
                "Claude Code turn failed (error_unheard_of)",
            ),
            (
                json!({"stderr":"Warning: a plugin was skipped\nerror: unknown option '--restricted'"}),
                "Claude Code exited with code 1: error: unknown option '--restricted'",
            ),
            (
                json!({"at_once":"throw err;\n\nError: Cannot find module 'cli.js'\n    at load (node:internal:1)\n\nNode.js v22"}),
                "Claude Code exited with code 1: Error: Cannot find module 'cli.js'",
            ),
            (
                json!({"exit":3}),
                "Claude Code exited with code 3 before finishing this turn.",
            ),
            (
                said("Not logged in · Please run /login"),
                crate::runtime::cli::login_error(),
            ),
        ]
        .map(|(how, why)| (how, why.to_owned())),
    );
    all
}

#[test]
fn a_failed_turn_says_what_claude_code_said() {
    if !isolated_cli(
        "backend::tests::failures::a_failed_turn_says_what_claude_code_said",
        CLAUDE,
        "",
    ) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (backend, _) = Backend::open(Context::default(), dir.path()).unwrap();
    for name in ["Release", "Selected files"] {
        submit(
            &backend,
            Command::Create {
                name: name.into(),
                first: String::new(),
                group: String::new(),
            },
        );
    }
    let view = wait_for(&backend, |s| s.streams.len() == 2);
    let [lead, files] = [view.streams[0].id, view.streams[1].id];
    // Files selected with an earlier build: these turns have a runner of their own.
    submit(
        &backend,
        Command::ConfigureTools([("Read".to_owned(), Policy::Never)].into()),
    );
    submit(&backend, Command::Files(files, vec!["src/lib.rs".into()]));
    for (n, (how, why)) in failures().iter().enumerate() {
        claude_will(how);
        for stream in [lead, files, 0] {
            let prompt = format!("Question {n} in {stream}");
            let s = ask(&backend, stream, &prompt);
            let task = s.tasks.iter().find(|t| t.prompt == prompt).unwrap();
            assert_told(&s, task, why);
        }
    }
    claude_will(&json!({"signal":9}));
    let s = ask(&backend, lead, "Killed");
    assert_told(
        &s,
        s.tasks.last().unwrap(),
        "Claude Code was stopped by signal 9 before finishing this turn.",
    );
}

#[test]
fn a_reason_shows_no_keys_or_control_characters_and_is_short() {
    if !isolated_cli(
        "backend::tests::failures::a_reason_shows_no_keys_or_control_characters_and_is_short",
        CLAUDE,
        "",
    ) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (backend, _) = Backend::open(Context::default(), dir.path()).unwrap();
    submit(
        &backend,
        Command::Create {
            name: "Release".into(),
            first: String::new(),
            group: String::new(),
        },
    );
    let stream = wait_for(&backend, |s| !s.streams.is_empty()).streams[0].id;
    let leaky = "\u{1b}[31mError: refused\u{1b}[0m \u{202e}key sk-ant-api03-PRIVATE_0123456789, \
        Authorization: Bearer PRIVATE.token ANTHROPIC_API_KEY=PRIVATE \
        by http://me:PRIVATE@proxy.example:3128 'x-api-key': 'PRIVATE-1'";
    let cases = [
        json!({"result":{"result":leaky}}),
        json!({"result":{"subtype":"error_during_execution","errors":[leaky]}}),
        json!({"stderr":leaky}),
        json!({"result":{"result":format!("{leaky} {}", "blah ".repeat(9000))}}),
    ];
    for (n, how) in cases.iter().enumerate() {
        claude_will(how);
        for stream in [stream, 0] {
            let s = ask(&backend, stream, &format!("Question {n} in {stream}"));
            let task = s.tasks.last().unwrap();
            assert!(task.result.contains("Error: refused key"), "{task:?}");
            assert!(task.result.chars().count() <= 600, "{task:?}");
            for text in [&task.result, &s.notice, &s.messages.last().unwrap().text] {
                assert!(
                    !text.contains("PRIVATE") && !text.contains("[31m"),
                    "{text}"
                );
                assert!(
                    !text.contains(|c: char| c.is_control() || c == '\u{202e}'),
                    "{text}"
                );
            }
        }
    }
}

#[test]
fn retried_subagent_uses_the_current_model_setting() {
    if !isolated_cli(
        "backend::tests::failures::retried_subagent_uses_the_current_model_setting",
        CLAUDE,
        "",
    ) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (backend, state) = Backend::open(Context::default(), dir.path()).unwrap();
    let mut settings = ModelSettings::from(&state.settings);
    settings.models.insert("Subagent".into(), "sonnet".into());
    submit(&backend, Command::ConfigureModels(settings.clone()));
    claude_will(&json!({
        "Lead": {"exit":0,"result":{"is_error":false,"structured_output":{
            "text":"Checking","actions":[],"reads":[],"updates":[],"guidelines":[],
            "withdrawals":[],"archive":false,
            "tasks":[{"label":"Check","task":"Check it.","capability":"read_only"}]
        }}},
        "Subagent": {"expect_model":"sonnet","result":{"result":"First attempt"}},
    }));
    submit(
        &backend,
        Command::Create {
            name: "Release".into(),
            first: "Check release".into(),
            group: String::new(),
        },
    );
    let s = wait_for(&backend, |s| {
        s.tasks.iter().any(|t| t.role == "Subagent") && s.tasks.iter().all(|t| terminal(&t.status))
    });
    let child = s.tasks.iter().find(|t| t.role == "Subagent").unwrap();
    assert_eq!(child.result, "First attempt");
    assert_eq!(child.model, "test-model");

    settings.models.insert("Subagent".into(), "haiku".into());
    submit(&backend, Command::ConfigureModels(settings));
    claude_will(&json!({"Subagent":{"expect_model":"haiku","result":{"result":"Second attempt"}}}));
    submit(&backend, Command::Retry(child.id));
    let s = wait_for(&backend, |s| {
        s.tasks
            .iter()
            .any(|t| t.role == "Subagent" && t.id > child.id && terminal(&t.status))
    });
    let retried = s
        .tasks
        .iter()
        .find(|t| t.role == "Subagent" && t.id > child.id)
        .unwrap();
    assert_eq!(retried.result, "Second attempt");
}

#[test]
fn a_lead_learns_why_its_subagent_failed() {
    if !isolated_cli(
        "backend::tests::failures::a_lead_learns_why_its_subagent_failed",
        CLAUDE,
        "",
    ) {
        return;
    }
    let limit = "You've hit your limit · resets 9pm (Europe/Berlin)";
    let lead = |text: &str, tasks: serde_json::Value| {
        json!({"exit":0,"result":{"is_error":false,"structured_output":{"text":text,"actions":[],"reads":[],
            "updates":[],"guidelines":[],"withdrawals":[],"archive":false,"tasks":tasks}}})
    };
    claude_will(&json!({
        "Lead": lead("Looking", json!([{"label":"Check build","task":"Check it.","capability":"read_only"}])),
        "Subagent": {"result":{"result":limit}},
    }));
    let dir = tempfile::tempdir().unwrap();
    let (backend, _) = Backend::open(Context::default(), dir.path()).unwrap();
    submit(
        &backend,
        Command::Create {
            name: "Release".into(),
            first: "Is it ready?".into(),
            group: String::new(),
        },
    );
    let s = wait_for(&backend, |s| {
        s.tasks
            .iter()
            .any(|t| t.role == "Subagent" && terminal(&t.status))
    });
    let child = s.tasks.iter().find(|t| t.role == "Subagent").unwrap();
    assert_told(&s, child, limit);
    wait_for(&backend, |s| {
        s.tasks.iter().filter(|t| t.role == "Lead").count() == 2
            && s.tasks.iter().all(|t| terminal(&t.status))
    });
    let asked = std::fs::read_to_string(home().join("asked")).unwrap();
    let last: (String, String) = serde_json::from_str(asked.lines().last().unwrap()).unwrap();
    assert_eq!(last.0, "Lead");
    assert!(
        last.1.contains(&format!("Check build · Failed\n{limit}")),
        "{last:?}"
    );
}

#[test]
fn a_failed_sort_says_why_and_its_events_wait() {
    if !in_slack_fixture(
        "backend::tests::failures::a_failed_sort_says_why_and_its_events_wait",
        "single",
        CLAUDE,
    ) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let backend = reopen_slack(dir.path(), "Release");
    let event = wait_for(&backend, |s| s.events.len() == 1).events[0].id;
    for (n, (how, why)) in failures().iter().enumerate() {
        claude_will(how);
        let before = now();
        submit(&backend, Command::Sort);
        let s = wait_for(&backend, |s| {
            s.tasks.len() == n + 1 && s.tasks.iter().all(|t| terminal(&t.status))
        });
        assert_told(&s, s.tasks.last().unwrap(), why);
        // Nothing is lost, and nothing runs into the same limit again before five minutes.
        assert!(s.events[0].pending && s.batches.is_empty() && !s.sorting);
        assert!(s.sort_at.unwrap() >= before + 300, "{:?}", s.sort_at);
    }
    claude_will(
        &json!({"exit":0,"result":{"is_error":false,"structured_output":{"text":"",
        "routing":[{"event":event,"links":[1],"propose":"","group":"","proposal_key":"","reason":"The release"}]}}}),
    );
    submit(&backend, Command::Sort);
    let s = wait_for(&backend, |s| !s.batches.is_empty());
    assert_eq!(s.events[0].links, [1]);
}

#[test]
fn the_hats_chat_accepts_a_plain_text_session_reply() {
    if !isolated_cli(
        "backend::tests::failures::the_hats_chat_accepts_a_plain_text_session_reply",
        CLAUDE,
        "",
    ) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (backend, _) = Backend::open(Context::default(), dir.path()).unwrap();
    claude_will(&json!({"exit":0,"result":{"is_error":false,"result":"Hello"}}));
    let s = ask(&backend, 0, "Where did it go?");
    let task = s.tasks.last().unwrap();
    assert_eq!(task.status, "Completed");
    assert!(
        s.messages
            .iter()
            .any(|m| m.stream == 0 && m.author == "Hat" && m.text == "Hello")
    );
}

// Posts four drafts with its tools before it hits the limit in the same turn.
const LATE: &str = r##"#!/usr/bin/env python3
import json, pathlib, subprocess, sys
args = sys.argv
if "--version" in args:
    print("2.1.354 (Claude Code)"); sys.exit()
def arg(key): return args[args.index(key)+1]
def send(**v): print(json.dumps(v), flush=True)
sid = arg("--session-id")
sys.stdin.readline()
send(type="system", subtype="init", session_id=sid, model="test-model")
server = json.loads(pathlib.Path(arg("--mcp-config")).read_text())["mcpServers"]["armageddon"]
relay = subprocess.Popen([sys.executable, "-c", '''
import os, socket, sys
s = socket.socket(socket.AF_UNIX)
s.connect(sys.argv[1])
s.sendall((os.environ["RUN_SECRET"]+"\\n").encode())
answers = s.makefile("rb")
for line in sys.stdin:
    s.sendall(line.encode())
    print(answers.readline().decode(), end="", flush=True)
''', server["args"][-1]], env={"RUN_SECRET": next(iter(server["env"].values()))},
    stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
def rpc(i, method, **params):
    print(json.dumps(dict(jsonrpc="2.0", id=i, method=method, params=params)), file=relay.stdin, flush=True)
    return json.loads(relay.stdout.readline())["result"]
rpc(1, "initialize", protocolVersion="2025-03-26", capabilities={}, clientInfo={"name": "mock", "version": "1"})
for n in range(2, 6):
    draft = dict(to="Maya", text=f"Send the notes for part {n}.")
    assert not rpc(n, "tools/call", name="propose_promise", arguments=draft).get("isError")
send(type="result", subtype="success", session_id=sid, is_error=True, num_turns=5,
    result="You've hit your limit · resets 9pm (Europe/Berlin)")
relay.stdin.close(); relay.wait()
sys.exit(1)
"##;
const LIMIT: &str = "You've hit your limit · resets 9pm (Europe/Berlin)";

#[test]
fn a_lead_that_fails_after_its_drafts_says_why_below_them() {
    if !isolated_cli(
        "backend::tests::failures::a_lead_that_fails_after_its_drafts_says_why_below_them",
        LATE,
        "",
    ) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (backend, _) = Backend::open(Context::default(), dir.path()).unwrap();
    // The window shows the setup of a new profile until then.
    submit(&backend, Command::Setup(crate::setup::Move::Skip));
    submit(
        &backend,
        Command::Create {
            name: "Release".into(),
            first: String::new(),
            group: String::new(),
        },
    );
    let stream = wait_for(&backend, |s| !s.streams.is_empty()).streams[0].id;
    let s = ask(&backend, stream, "Who is waiting for what?");
    assert_eq!(s.proposals.len(), 4);
    assert_told(&s, &s.tasks[0], LIMIT);
    for size in SIZES {
        chat(&s, stream, size).assert_in_its_row("Failed", LIMIT);
    }
    drop(backend);
    let (_backend, s) = Backend::open(Context::default(), dir.path()).unwrap();
    assert!(s.notice.is_empty());
    for size in SIZES {
        chat(&s, stream, size).assert_in_its_row("Failed", LIMIT);
    }
}

#[test]
fn subagents_that_fail_with_the_same_words_each_say_so_where_they_ended() {
    let mut s = seeded();
    let lead = s.queue(1, "Lead", "Check it".into(), vec![]).clone();
    let [build, tests] = ["Check build", "Check tests"].map(|label| {
        let look = armageddon_agents::SubagentCapability::ReadOnly;
        s.delegate(&lead, label.into(), "Look".into(), look)
            .unwrap()
    });
    for (task, label) in [(tests, "Check tests"), (build, "Check build")] {
        s.complete(task, Err(LIMIT.into()));
        for size in SIZES {
            chat(&s, 1, size).assert_in_its_row(&format!("Failed  ·  {label}"), LIMIT);
        }
        for _ in 0..6 {
            s.message(
                1,
                "Lead",
                "Another part is ready.\n".repeat(6),
                vec![],
                None,
            );
        }
    }
}
