//! What a lookup brings back, from the bridge to the agent that asked.
use super::*;

const SHA: &str = "a41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e";
const LIMIT: usize = 256 * 1024;

/// Answers every lookup the same way.
struct Library(Answered);
impl Bridge for Library {
    fn describe(&self) -> Describe {
        let any = json!({"type":"object"});
        Describe::new("Library", "1.0", "echo")
            .event_kinds(["change.commented"])
            .request("thread")
            .request("change.diff")
            .vendor_request("x.echo.table", "Table", any.clone(), any)
    }
    async fn configure(&self, _: &Settings, _: &Ctx) -> Configured {
        Configured::ok()
            .account(serde_json::from_value(json!({"id":"alice"})).unwrap())
            .scope(
                serde_json::from_value(json!({"id":"channel","kind":"room","label":"Channel"}))
                    .unwrap(),
            )
    }
    async fn request(&self, _: &p::RequestCall, _: &Ctx) -> Answered {
        self.0.clone()
    }
}

/// The `n`th comment on a merge request, a minute after the one before.
fn comment(n: usize, text: &str) -> Value {
    json!({
        "id":format!("echo:note:pay!7:{n}"),"kind":"change.commented","subject":"echo:mr:pay!7",
        "subject_title":"!7 Retry budget","text":text,
        "occurred_at":format!("2026-12-15T{:02}:{:02}:00Z", 8 + n / 60, n % 60),
        "actor":{"id":"19","name":"dana","display_name":"Dana Kim"},
        "fields":{"path":"src/client.rs","line":n + 1,"resolved":false}
    })
}
fn thread(texts: impl IntoIterator<Item = String>) -> Answered {
    let events = texts.into_iter().enumerate();
    Answered::events(
        events
            .map(|(n, text)| serde_json::from_value(comment(n, &text)).unwrap())
            .collect(),
    )
}
/// The changes of a merge request, with this many added lines in each file.
fn diff(files: &[(&str, usize)]) -> Value {
    let files: Vec<_> = files
        .iter()
        .map(|(path, lines)| {
            let text: String = (1..=*lines)
                .map(|n| format!("+    let budget_{n} = shared.take({n});\n"))
                .collect();
            json!({"path":path,"status":"modified","diff":format!("@@ -1 +1,{lines} @@\n{text}")})
        })
        .collect();
    json!({"head_sha":SHA,"base_sha":SHA,"files":files})
}

/// Asks the bridge about a linked event and approves it. `role` is the session that asked, or none
/// for a read that the Lead proposed in its reply. Gives the turn that is to use the answer.
pub(super) fn ask(
    app: &mut Engine,
    rx: &Receiver<Update>,
    event: Id,
    kind: &str,
    role: Option<&str>,
) -> Task {
    let task = request(app, rx, event, kind, role);
    // Nothing may start it: there is no Claude Code here.
    assert!(app.change(|s| s.command(Command::Stop(task.id))));
    task
}
fn request(
    app: &mut Engine,
    rx: &Receiver<Update>,
    event: Id,
    kind: &str,
    role: Option<&str>,
) -> Task {
    let asked = app.change(|s| {
        let stream = s.streams[0].id;
        let requester = role.map(|role| {
            let task = s.queue(stream, role, "Look it up".into(), vec![event]);
            task.status = "Completed".into();
            task.id
        });
        let body = if kind.starts_with("x.") { "{}" } else { "" }.into();
        let read = Action {
            kind: kind.into(),
            event,
            body,
            ..Default::default()
        };
        s.suggest_action(stream, read, true, false)?;
        let p = s.proposals.last_mut().ok_or("Not proposed")?;
        p.requester = requester;
        let (id, revision) = (p.id, p.revision);
        s.decide(id, revision, true)
    });
    assert!(asked, "{}", app.state.notice);
    app.tick();
    pump(app, rx, |s| {
        s.proposals.last().unwrap().status != Status::Sending
    });
    let p = app.state.proposals.last().unwrap();
    assert_eq!(p.status, Status::Sent, "{}", p.note);
    let task = app.state.tasks.last().unwrap().clone();
    assert_eq!(task.role, role.unwrap_or("Lead"));
    assert_eq!(task.status, "Queued");
    task
}
/// The answer as the session gets it.
pub(super) fn answer(s: &State, task: &Task) -> Value {
    let text = s.input(task).bridge_reply.expect("no answer");
    assert!(text.len() <= LIMIT, "{} bytes", text.len());
    serde_json::from_str(&text).expect("cut in the middle")
}
/// A library in use for one merge request.
fn library(
    dir: &std::path::Path,
    rt: &Runtime,
    answered: Answered,
) -> (Engine, Receiver<Update>, armageddon_bridge::sdk::Running) {
    let (mut app, rx, env) = engine(dir);
    let server = rt
        .block_on(Sdk::new(Library(answered), env).start())
        .unwrap();
    pump(&mut app, &rx, |s| !s.connections[0].scopes.is_empty());
    assert!(app.change(|s| {
        let mut event = comment(0, "Please review");
        event["scope"] = json!("channel");
        let bytes = serde_json::to_vec(&json!({"events":[event]})).unwrap();
        let push = ingest::decode("/v1/events", &bytes, 1234).unwrap();
        ingest::apply(s, s.connections[0].id, push).unwrap();
        let stream = s.streams[0].id;
        s.events[0].links.push(stream);
        Ok(())
    }));
    (app, rx, server)
}
fn look_up(kind: &str, answered: Answered, role: Option<&str>) -> (State, Task) {
    let tmp = tempfile::tempdir().unwrap();
    let rt = runtime().unwrap();
    let (mut app, rx, server) = library(tmp.path(), &rt, answered);
    let event = app.state.events[0].id;
    let task = ask(&mut app, &rx, event, kind, role);
    rt.block_on(server.stop(Duration::from_millis(100)));
    ((*app.state).clone(), task)
}

#[test]
fn a_long_answer_reaches_a_lead_and_a_subagent_whole() {
    let changes = diff(&[
        ("src/client.rs", 300),
        ("src/pool.rs", 300),
        ("src/auth.rs", 300),
    ]);
    for role in ["Lead", "Subagent"] {
        let (s, task) = look_up("change.diff", Answered::result(changes.clone()), Some(role));
        let answer = answer(&s, &task);
        assert_eq!(answer["result"], changes);
        for key in ["omitted", "shortened", "note"] {
            assert!(answer.get(key).is_none(), "{key}");
        }
    }
}

#[test]
fn a_discussion_arrives_with_every_comment_in_order() {
    let (s, task) = look_up(
        "thread",
        thread((0..47).map(|n| format!("comment {n}"))),
        Some("Lead"),
    );
    let answer = answer(&s, &task);
    let rows = answer["events"].as_array().unwrap();
    let texts: Vec<_> = rows.iter().map(|r| r["body"].as_str().unwrap()).collect();
    let all: Vec<_> = (0..47).map(|n| format!("comment {n}")).collect();
    assert_eq!(texts, all);
    assert!(answer.get("omitted").is_none());
}

#[test]
fn a_very_long_discussion_keeps_the_newest_comments_and_says_how_many_are_missing() {
    let (s, task) = look_up(
        "thread",
        thread((0..130).map(|n| format!("comment {n}"))),
        Some("Lead"),
    );
    let answer = answer(&s, &task);
    let rows = answer["events"].as_array().unwrap();
    assert_eq!(rows.len(), 100);
    assert_eq!(rows[0]["body"], "comment 30");
    assert_eq!(rows[99]["body"], "comment 129");
    assert_eq!(answer["omitted"], 30);
    assert!(answer["note"].as_str().unwrap().contains("smaller part"));
}

#[test]
fn long_comments_are_shortened_so_that_none_is_lost() {
    let long = "Look at this: \"budget\"\n".repeat(900);
    let texts = (0..60).map(|n| {
        if n == 41 {
            "Ship it on Friday".into()
        } else {
            format!("{n} {long}")
        }
    });
    let (s, task) = look_up("thread", thread(texts), Some("Subagent"));
    let answer = answer(&s, &task);
    let rows = answer["events"].as_array().unwrap();
    assert_eq!(rows.len(), 60);
    assert_eq!(rows[41]["body"], "Ship it on Friday");
    for (n, row) in rows.iter().enumerate().filter(|(n, _)| *n != 41) {
        let text = row["body"].as_str().unwrap();
        assert!(text.starts_with(&format!("{n} Look")) && text.len() > 1000);
        assert!(text.ends_with("… [truncated]"));
    }
    assert_eq!(answer["shortened"], true);
    assert!(answer.get("omitted").is_none());
}

#[test]
fn an_answer_over_the_limit_names_every_file_and_shortens_only_the_long_ones() {
    let changes = diff(&[
        ("src/schema.rs", 40_000),
        ("src/client.rs", 10),
        ("src/auth.rs", 20),
    ]);
    let (s, task) = look_up(
        "change.diff",
        Answered::result(changes.clone()),
        Some("Lead"),
    );
    let answer = answer(&s, &task);
    let files = answer["result"]["files"].as_array().unwrap();
    assert_eq!(files.len(), 3);
    for n in [1, 2] {
        assert_eq!(files[n], changes["files"][n]);
    }
    assert_eq!(files[0]["path"], "src/schema.rs");
    let text = files[0]["diff"].as_str().unwrap();
    let kept = text.strip_suffix("… [truncated]").unwrap();
    assert!(kept.len() > LIMIT / 2 && kept.ends_with(");\n"));
    let whole = changes["files"][0]["diff"].as_str().unwrap();
    assert!(whole.starts_with(kept));
    assert_eq!(answer["shortened"], true);
    assert!(answer["note"].as_str().unwrap().contains("smaller part"));
}

#[test]
fn a_long_table_loses_whole_rows_only_when_shorter_texts_are_not_enough() {
    let table = |text: &str, columns: usize| {
        let row = |n: usize| {
            let columns = (0..columns).map(|c| (format!("c{c}"), json!(format!("{n} {text}"))));
            columns.collect::<serde_json::Map<_, _>>()
        };
        json!({"fields":["c0"],"rows":(0..1000).map(row).collect::<Vec<_>>()})
    };
    let ask = |table: Value| {
        let (s, task) = look_up("x.echo.table", Answered::result(table), Some("Lead"));
        answer(&s, &task)
    };
    // Every log line is there, but not to its end.
    let answer = ask(table(&"timeout ".repeat(300), 1));
    let rows = answer["result"]["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 1000);
    for (n, row) in rows.iter().enumerate() {
        let text = row["c0"].as_str().unwrap();
        assert!(text.starts_with(&format!("{n} timeout ")) && text.ends_with("… [truncated]"));
    }
    assert_eq!(answer["shortened"], true);
    assert!(answer.get("omitted").is_none());

    // Short values stay as they are. The last rows are missing.
    let whole = table("connection timed out", 20);
    let answer = ask(whole.clone());
    let rows = answer["result"]["rows"].as_array().unwrap();
    assert!((200..900).contains(&rows.len()), "{}", rows.len());
    assert_eq!(rows[..], whole["rows"].as_array().unwrap()[..rows.len()]);
    assert_eq!(answer["omitted"], 1000 - rows.len());
    assert!(answer.get("shortened").is_none());
    assert!(answer["note"].as_str().unwrap().contains("smaller part"));
}

/// A Lead that works on a file selection proposes its reads in its reply. Their answers used to
/// reach it only through the recent messages, which are cut at 4 KiB each.
#[test]
fn a_read_from_a_reply_comes_back_whole_and_once() {
    let changes = diff(&[("src/client.rs", 300), ("src/auth.rs", 300)]);
    let (s, task) = look_up("change.diff", Answered::result(changes.clone()), None);
    let bytes = crate::runtime::context(&s.input(&task), None, None).unwrap();
    let data: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(data["bridge_result"]["result"], changes);
    assert!(!data["history"].to_string().contains("budget_1 "));
}

/// To the end of the way: a stand-in for Claude Code keeps what it was started with and told.
#[test]
fn claude_code_gets_the_whole_answer_and_how_to_read_it() {
    // By its real path: a name that matches no test would pass without a run.
    let (_, module) = module_path!().split_once("::").unwrap();
    if !crate::backend::tests::isolated_cli(
        &format!("{module}::claude_code_gets_the_whole_answer_and_how_to_read_it"),
        r#"#!/usr/bin/env python3
import json, os, pathlib, sys
message=json.loads(sys.stdin.readline())["message"]["content"]
data=json.loads(message.splitlines()[-2])
told=pathlib.Path(os.environ["HOME"])/(data["role"]+".json")
told.write_text(json.dumps(dict(data=data,args=sys.argv)))
sid=sys.argv[sys.argv.index("--session-id")+1]
print(json.dumps(dict(type="system",subtype="init",session_id=sid)))
print(json.dumps(dict(type="result",subtype="success",is_error=False,session_id=sid,result="Done")))
"#,
        "",
    ) {
        return;
    }
    let changes = diff(&[("src/client.rs", 600), ("src/auth.rs", 300)]);
    let tmp = tempfile::tempdir().unwrap();
    let rt = runtime().unwrap();
    let (mut app, rx, server) = library(tmp.path(), &rt, Answered::result(changes.clone()));
    for role in ["Lead", "Subagent"] {
        if role == "Subagent" {
            // The same question about the same event is asked only once.
            assert!(app.change(|s| {
                s.proposals.clear();
                Ok(())
            }));
        }
        let event = app.state.events[0].id;
        let task = request(&mut app, &rx, event, "change.diff", Some(role));
        app.tick();
        let result = |s: &State| s.tasks.iter().find(|t| t.id == task.id).cloned().unwrap();
        pump(&mut app, &rx, |s| terminal(&result(s).status));
        let done = result(&app.state);
        assert_eq!(done.status, "Completed", "{}", done.result);
        let home = std::env::var_os("HOME").unwrap();
        let told = std::path::Path::new(&home).join(format!("{role}.json"));
        let told: Value = serde_json::from_slice(&std::fs::read(told).unwrap()).unwrap();
        let data = &told["data"];
        assert_eq!(data["bridge_result"]["result"], changes);
        assert!(!data["history"].to_string().contains("budget_1 "));
        let event = &data["events"][0];
        assert_eq!(event["actor"]["display_name"], "Dana Kim");
        assert_eq!(event["fields"]["path"], "src/client.rs");
        assert!(event["reference"]["id"].is_string());
        // The system prompt says what these parts mean.
        let args = told["args"].to_string();
        for part in ["subject_title", "context", "omitted", "smaller part"] {
            assert!(args.contains(part), "{part}");
        }
    }
    rt.block_on(server.stop(Duration::from_millis(100)));
}
