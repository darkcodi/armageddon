//! What a lookup brings back, from the bridge to the agent that asked.
use super::*;
use crate::event;

const SHA: &str = "a41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e";
const LIMIT: usize = 256 * 1024;

/// Answers every lookup the same way, or never.
struct Library(Option<Answered>);
impl Bridge for Library {
    fn describe(&self) -> Describe {
        let any = json!({"type":"object"});
        Describe::new("Library", "1.0", "echo")
            .event_kinds(["change.commented"])
            .request("thread")
            .request("object")
            .request("change.diff")
            .request("search")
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
        match &self.0 {
            Some(answered) => answered.clone(),
            None => std::future::pending().await,
        }
    }
}

/// The `n`th comment on a merge request, a minute after the one before.
fn comment(n: usize, text: &str) -> Value {
    json!({
        "id":format!("echo:note:pay!7:{n}"),"kind":"change.commented","subject":"echo:mr:pay!7",
        "subject_title":"!7 Retry budget","text":text,
        "occurred_at":format!("2026-12-{:02}T{:02}:{:02}:00Z", 15 + n / 1440, n / 60 % 24, n % 60),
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
    read: (&str, &str),
    role: Option<&str>,
) -> Task {
    let task = request(app, rx, event, read, role);
    // Nothing may start it: there is no Claude Code here.
    assert!(app.change(|s| s.command(Command::Stop(task.id))));
    task
}
fn request(
    app: &mut Engine,
    rx: &Receiver<Update>,
    event: Id,
    read: (&str, &str),
    role: Option<&str>,
) -> Task {
    let id = start(app, event, read, role);
    pump(app, rx, |s| {
        s.proposal(id).unwrap().status != Status::Sending
    });
    let p = app.state.proposal(id).unwrap();
    assert_eq!(p.status, Status::Sent, "{}", p.note);
    let task = app.state.tasks.last().unwrap().clone();
    assert_eq!(task.role, role.unwrap_or("Lead"));
    assert_eq!(task.status, "Queued");
    task
}
fn start(app: &mut Engine, event: Id, (kind, body): (&str, &str), role: Option<&str>) -> Id {
    let asked = app.change(|s| {
        let stream = s.streams[0].id;
        let requester = role.map(|role| {
            let task = s.queue(stream, role, "Look it up".into(), vec![event]);
            task.status = "Completed".into();
            task.id
        });
        let read = Action {
            kind: kind.into(),
            event,
            body: body.into(),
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
    app.state.proposals.last().unwrap().id
}
/// The answer as the session gets it.
pub(super) fn answer(s: &State, task: &Task) -> Value {
    let text = s.input(task).answers.pop().expect("no answer").text;
    assert!(text.len() <= LIMIT, "{} bytes", text.len());
    serde_json::from_str(&text).expect("cut in the middle")
}
/// A library in use for one merge request.
fn library(
    dir: &std::path::Path,
    rt: &Runtime,
    answered: impl Into<Option<Answered>>,
) -> (Engine, Receiver<Update>, armageddon_bridge::sdk::Running) {
    let (mut app, rx, env) = engine(dir);
    let server = rt
        .block_on(Sdk::new(Library(answered.into()), env).start())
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
    let body = match kind {
        "search" => "budget",
        _ if kind.starts_with("x.") => "{}",
        _ => "",
    };
    let task = ask(&mut app, &rx, event, (kind, body), role);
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
    let note = "The oldest entries are left out. A lookup can't bring more of this. Say what you have not seen.";
    assert_eq!(answer["note"], note);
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
    let note = "Long texts are cut. A lookup can't bring more of this. Say what you have not seen.";
    assert_eq!(answer["note"], note);
}

/// The other lookups send only the item: asked for a part of it, they bring the same again.
#[test]
fn only_a_lookup_that_takes_words_offers_a_smaller_part() {
    let many = || thread((0..130).map(|n| format!("comment {n}")));
    let ticket = json!({
        "ref":"echo:mr:pay!7","title":"Retry budget",
        "fields":{"log":vec!["connection timed out ".repeat(190); 100]}
    });
    for (kind, answered, missing) in [
        ("thread", many(), "The oldest entries are left out."),
        ("object", Answered::result(ticket), "Long texts are cut."),
        (
            "change.diff",
            Answered::result(diff(&[("src/schema.rs", 40_000)])),
            "Long texts are cut.",
        ),
        ("search", many(), "The oldest entries are left out."),
        (
            "x.echo.table",
            Answered::result(json!({"rows":vec!["connection timed out"; 20_000]})),
            "Long lists are cut at their end.",
        ),
    ] {
        let (s, task) = look_up(kind, answered, Some("Lead"));
        let request = &s.proposals.last().unwrap().payload["wire"]["request"];
        let same = request["params"].get("ref").is_some();
        let rest = if same {
            "A lookup can't bring more of this. Say what you have not seen."
        } else {
            "Ask for a smaller part if you need the rest, or say what you have not seen."
        };
        assert_eq!(same, !matches!(kind, "search" | "x.echo.table"));
        assert_eq!(answer(&s, &task)["note"], format!("{missing} {rest}"));
    }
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
    assert_eq!(data["bridge_results"][0]["answer"]["result"], changes);
    assert!(!data["history"].to_string().contains("budget_1 "));
}

/// To the end of the way: a stand-in for Claude Code keeps what it was started with and told.
#[test]
fn claude_code_gets_the_whole_answer_and_how_to_read_it() {
    if !crate::backend::tests::isolated_cli(
        "backend::protocol::tests::answers::claude_code_gets_the_whole_answer_and_how_to_read_it",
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
        let task = request(&mut app, &rx, event, ("change.diff", ""), Some(role));
        app.tick();
        let result = |s: &State| s.tasks.iter().find(|t| t.id == task.id).cloned().unwrap();
        pump(&mut app, &rx, |s| terminal(&result(s).status));
        let done = result(&app.state);
        assert_eq!(done.status, "Completed", "{}", done.result);
        let home = std::env::var_os("HOME").unwrap();
        let told = std::path::Path::new(&home).join(format!("{role}.json"));
        let told: Value = serde_json::from_slice(&std::fs::read(told).unwrap()).unwrap();
        let data = &told["data"];
        assert_eq!(data["bridge_results"][0]["answer"]["result"], changes);
        assert!(!data["history"].to_string().contains("budget_1 "));
        let event = &data["events"][0];
        assert_eq!(event["actor"]["display_name"], "Dana Kim");
        assert_eq!(event["fields"]["path"], "src/client.rs");
        assert!(event["reference"]["id"].is_string());
        // The system prompt says what these parts mean.
        let args = told["args"].to_string();
        for part in [
            "subject_title",
            "context",
            "omitted",
            "note says whether asking for a smaller part can help",
        ] {
            assert!(args.contains(part), "{part}");
        }
    }
    rt.block_on(server.stop(Duration::from_millis(100)));
}

/// Two lookups of the same discussion wait for a bridge. The test says what it sends, and when.
struct Waiting {
    app: Engine,
    lookups: [Id; 2],
    _server: armageddon_bridge::sdk::Running,
    _rx: Receiver<Update>,
}
/// Comments for the first or the second lookup, or found by a scan.
type Part = (Option<usize>, std::ops::Range<usize>);
type Batch<'a> = &'a [Part];
impl Waiting {
    fn new(dir: &std::path::Path, rt: &Runtime) -> Self {
        let (mut app, rx, server) = library(dir, rt, None);
        // A subagent and its Lead ask about two comments of the same merge request.
        let lookups = [(0, "Subagent"), (1, "Lead")].map(|(n, role)| {
            send(&mut app, "events", json!({"events":[found(n)]}));
            assert!(app.change(|s| {
                let stream = s.streams[0].id;
                s.events[n].links = vec![stream];
                Ok(())
            }));
            let event = app.state.events[n].id;
            start(&mut app, event, ("thread", ""), Some(role))
        });
        let new = Self {
            app,
            lookups,
            _server: server,
            _rx: rx,
        };
        assert_ne!(new.key(0), new.key(1));
        new
    }
    fn wire(&self, lookup: usize) -> &Value {
        let p = self.app.state.proposal(self.lookups[lookup]).unwrap();
        &p.payload["wire"]
    }
    fn key(&self, lookup: usize) -> Value {
        let key = &self.wire(lookup)["key"];
        assert!(key.is_string());
        key.clone()
    }
    fn events(&mut self, parts: Batch) {
        let mut events = vec![];
        for (lookup, part) in parts {
            events.extend(part.clone().map(|n| {
                let mut event = found(n);
                if let Some(lookup) = lookup {
                    event["scope"] = Value::Null;
                    event["request_id"] = self.key(*lookup);
                }
                event
            }));
        }
        send(&mut self.app, "events", json!({"events":events}));
    }
    /// The end of a lookup, with how many events the bridge says to have sent.
    fn outcome(&mut self, lookup: usize, events: usize) -> Value {
        let tasks = self.app.state.tasks.len();
        let outcome = json!({
            "type":"request","request_id":self.key(lookup),"status":"completed",
            "at":"2026-12-17T10:00:00Z","events":events
        });
        send(&mut self.app, "outcomes", json!({"outcomes":[outcome]}));
        assert_eq!(self.app.state.tasks.len(), tasks + 1);
        answer(&self.app.state, self.app.state.tasks.last().unwrap())
    }
}
fn found(n: usize) -> Value {
    let mut event = comment(n, &format!("comment {n}"));
    event["scope"] = json!("channel");
    event
}
fn send(app: &mut Engine, what: &str, body: Value) {
    assert!(app.change(|s| {
        let bytes = serde_json::to_vec(&body).unwrap();
        let push = ingest::decode(&format!("/v1/{what}"), &bytes, 1234).unwrap();
        let reply = ingest::apply(s, s.connections[0].id, push).unwrap();
        assert!(reply["rejected"].as_array().is_none_or(Vec::is_empty));
        Ok(())
    }));
}
#[track_caller]
fn whole(answer: &Value, comments: std::ops::Range<usize>, case: &str) {
    let rows = answer["events"].as_array().unwrap();
    let texts: Vec<_> = rows.iter().map(|r| r["body"].as_str().unwrap()).collect();
    let all: Vec<_> = comments.map(|n| format!("comment {n}")).collect();
    assert_eq!(texts, all, "{case}");
    for key in ["omitted", "note"] {
        assert!(answer.get(key).is_none(), "{case}: {answer}");
    }
}

/// An event knows only the last request that brought it. The next one used to take it out of the
/// answer to the one before.
#[test]
fn lookups_of_one_item_at_the_same_time_each_get_the_whole_answer() {
    let rt = runtime().unwrap();
    let all = || 0..47;
    let plays: [(&str, &[Batch], [usize; 2]); 5] = [
        (
            "in turn",
            &[&[(Some(0), all())], &[(Some(1), all())]],
            [0, 1],
        ),
        (
            "last done first",
            &[&[(Some(0), all())], &[(Some(1), all())]],
            [1, 0],
        ),
        (
            "in one batch",
            &[&[(Some(0), all()), (Some(1), all())]],
            [0, 1],
        ),
        (
            "mixed",
            &[
                &[(Some(0), 0..20)],
                &[(Some(1), all())],
                &[(Some(0), 20..47)],
            ],
            [1, 0],
        ),
        (
            "sent again",
            &[
                &[(Some(0), all())],
                &[(Some(1), all())],
                &[(Some(0), all())],
            ],
            [0, 1],
        ),
    ];
    for (case, batches, order) in plays {
        let tmp = tempfile::tempdir().unwrap();
        let mut w = Waiting::new(tmp.path(), &rt);
        for parts in batches {
            w.events(parts);
        }
        for lookup in order {
            whole(&w.outcome(lookup, 47), all(), case);
        }
    }
}

#[test]
fn a_scan_that_finds_the_same_comments_takes_none_from_an_answer() {
    let rt = runtime().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let mut w = Waiting::new(tmp.path(), &rt);
    w.events(&[(Some(0), 0..47)]);
    w.events(&[(None, 40..47)]);
    whole(&w.outcome(0, 47), 0..47, "scan");
}

/// A bridge can count entries that the app refused or already has. That is no lack of room.
#[test]
fn an_answer_with_less_than_the_bridge_counted_gives_no_wrong_reason() {
    let rt = runtime().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let mut w = Waiting::new(tmp.path(), &rt);
    w.events(&[(Some(0), 0..7)]);
    let some = w.outcome(0, 9);
    assert_eq!(some["events"].as_array().unwrap().len(), 7);
    let none = w.outcome(1, 9);
    assert_eq!(none["events"], json!([]));
    for (answer, omitted) in [(&some, 2), (&none, 9)] {
        assert_eq!(answer["omitted"], omitted);
        let note = "The bridge counted more entries than are here. A lookup can't bring more of this. Say what you have not seen.";
        assert_eq!(answer["note"], note);
    }
    assert_eq!(event::digest(&none.to_string()), "Nothing arrived");
    let empty = json!({"events":[]}).to_string();
    assert_eq!(event::digest(&empty), "Nothing found");
}

/// A bridge of one's own may send any number of events, and need not count them.
#[test]
fn what_a_lookup_remembers_has_a_limit() {
    let rt = runtime().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let mut w = Waiting::new(tmp.path(), &rt);
    // The newest come first, as many services list them. Some are sent again.
    for part in [800..1200, 400..800, 400..800, 0..400] {
        w.events(&[(Some(0), part)]);
    }
    w.events(&[(Some(1), 1100..1200)]);
    let known = |w: &Waiting, lookup| {
        let ids = w.wire(lookup)["events"]
            .as_array()?
            .iter()
            .map(Value::as_u64);
        Some(ids.collect::<std::collections::BTreeSet<_>>().len())
    };
    assert_eq!((known(&w, 0), known(&w, 1)), (Some(1000), Some(100)));
    let answer = w.outcome(0, 0);
    let rows = answer["events"].as_array().unwrap();
    assert_eq!(rows.len(), 100);
    assert_eq!(rows[0]["body"], "comment 1100");
    assert_eq!(rows[99]["body"], "comment 1199");
    assert_eq!(answer["omitted"], 1100);
    whole(&w.outcome(1, 100), 1100..1200, "the second");
    // Nothing needs it any longer.
    assert_eq!((known(&w, 0), known(&w, 1)), (None, None));
}

/// Another bridge may know a lookup's ID, but it wasn't asked.
#[test]
fn a_bridge_cannot_answer_for_another_one() {
    let rt = runtime().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let mut w = Waiting::new(tmp.path(), &rt);
    w.events(&[(Some(0), 0..7)]);
    let (mut event, key) = (found(8), w.key(0));
    event["request_id"] = key.clone();
    let outcome = json!({
        "type":"request","request_id":key,"status":"completed",
        "at":"2026-12-17T10:00:00Z","events":1
    });
    assert!(w.app.change(|s| {
        let id = s.id();
        let other = s.connections[0].clone();
        s.connections.push(Connection { id, ..other });
        for (what, sent) in [("events", &event), ("outcomes", &outcome)] {
            let bytes = serde_json::to_vec(&json!({ what: [sent] })).unwrap();
            let push = ingest::decode(&format!("/v1/{what}"), &bytes, 1234).unwrap();
            let reply = ingest::apply(s, id, push).unwrap();
            assert_eq!(reply["rejected"].as_array().unwrap().len(), 1, "{what}");
        }
        Ok(())
    }));
    whole(&w.outcome(0, 7), 0..7, "its own");
}

/// The bridge or the app can start anew between the events and the outcome.
#[test]
fn a_restart_before_the_outcome_loses_nothing() {
    let rt = runtime().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let mut w = Waiting::new(tmp.path(), &rt);
    for lookup in [0, 1] {
        w.events(&[(Some(lookup), 0..47)]);
    }
    assert!(w.app.change(|s| {
        let hello = s.connections[0].wire.as_ref().unwrap().hello.clone();
        let hello = Push::Hello(Box::new(hello.unwrap()));
        ingest::apply(s, s.connections[0].id, hello).unwrap();
        Ok(())
    }));
    whole(&w.outcome(0, 47), 0..47, "the bridge");

    // The app gives up its own lookups when it starts. The late outcome changes nothing then.
    let (key, lookup) = (w.key(1), w.lookups[1]);
    let saved = |s: &State| s.proposal(lookup).unwrap().clone();
    let before = saved(&w.app.state);
    drop(w);
    let (_, mut s) = Store::open(tmp.path()).unwrap();
    assert_eq!(saved(&s), before);
    s.recover();
    assert_eq!(saved(&s).status, Status::Failed);
    let (tasks, id) = (s.tasks.len(), s.connections[0].id);
    s.connections[0].wire.as_mut().unwrap().online = true;
    let outcome = json!({
        "type":"request","request_id":key,"status":"completed",
        "at":"2026-12-17T10:00:00Z","events":47
    });
    let bytes = serde_json::to_vec(&json!({"outcomes":[outcome]})).unwrap();
    let push = ingest::decode("/v1/outcomes", &bytes, 1234).unwrap();
    assert_eq!(ingest::apply(&mut s, id, push).unwrap()["accepted"], 1);
    assert_eq!(saved(&s).status, Status::Failed);
    assert_eq!(s.tasks.len(), tasks);
}
