//! What the person reads when Claude Code fails: its own words, for every role.
use super::*;
use serde_json::json;

// Fails as `failure.json` in its home says, for all roles or for the one named there.
const CLAUDE: &str = r##"#!/usr/bin/env python3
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

fn claude_will(how: &serde_json::Value) {
    std::fs::write(home().join("failure.json"), how.to_string()).unwrap();
}

fn submit(backend: &Backend, command: Command) {
    assert!(backend.submit(command).is_ok());
}

/// Asks in a workstream (0 is the Sorting Hat's chat) and waits for the end of that turn.
fn ask(backend: &Backend, stream: Id, text: &str) -> Arc<State> {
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
        "routing":[{"event":event,"links":[1],"propose":"","proposal_key":"","reason":"The release"}]}}}),
    );
    submit(&backend, Command::Sort);
    let s = wait_for(&backend, |s| !s.batches.is_empty());
    assert_eq!(s.events[0].links, [1]);
}

#[test]
fn a_reply_without_an_answer_is_not_called_a_sorting_decision_in_the_hats_chat() {
    if !isolated_cli(
        "backend::tests::failures::a_reply_without_an_answer_is_not_called_a_sorting_decision_in_the_hats_chat",
        CLAUDE,
        "",
    ) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (backend, _) = Backend::open(Context::default(), dir.path()).unwrap();
    claude_will(&json!({"exit":0,"result":{"is_error":false,"result":"Hello"}}));
    let s = ask(&backend, 0, "Where did it go?");
    assert_told(
        &s,
        s.tasks.last().unwrap(),
        "Claude Code did not return a valid reply.",
    );
}
