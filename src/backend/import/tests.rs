//! A workspace as v0.3.0 wrote it, opened by this version. Its bridges are in
//! `protocol/tests/v03.rs`.
mod decisions;
mod older;
pub(crate) mod once;
mod questions;

use crate::{
    backend::{Backend, bridges, import::shown, store::Store, tests::isolated_cli},
    domain::*,
};
use eframe::egui::Context;
use serde_json::json;
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

const OLD: &str = include_str!("../../../fixtures/v0.3.0/armageddon.sql");
const BACKUP: &str = "armageddon-v0.3.db";
const PAY: &str = "PAY-42 Refund rounding";

/// The sample database, changed by `more`.
pub(crate) fn v03(path: &Path, more: &str) {
    let db = rusqlite::Connection::open(path).unwrap();
    db.execute_batch("PRAGMA journal_mode=WAL;").unwrap();
    db.execute_batch(OLD).unwrap();
    db.execute_batch(more).unwrap();
}

fn open(dir: &Path) -> (Backend, Arc<State>) {
    Backend::open(Context::default(), dir).unwrap()
}

fn wait(backend: &Backend, ready: impl Fn(&State) -> bool) -> Arc<State> {
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(s) = backend.poll().filter(|s| ready(s)) {
            return s;
        }
        assert!(Instant::now() < end, "timed out");
        thread::sleep(Duration::from_millis(5));
    }
}

fn send(backend: &Backend, command: Command) {
    assert!(backend.submit(command).is_ok());
}

fn stream<'a>(s: &'a State, name: &str) -> &'a Workspace {
    s.streams.iter().find(|w| w.name == name).unwrap()
}

fn event<'a>(s: &'a State, text: &str) -> &'a Event {
    let mut found = s.events.iter().filter(|e| e.data.key.contains(text));
    let e = found.next().unwrap_or_else(|| panic!("no {text}"));
    assert!(found.next().is_none(), "{text} came twice");
    e
}

fn proposal<'a>(s: &'a State, text: &str) -> &'a Proposal {
    let mut rows = s.proposals.iter();
    rows.find(|p| p.body.contains(text)).unwrap()
}

fn said(s: &State, stream: Id) -> Vec<(&str, &str)> {
    s.messages
        .iter()
        .filter(|m| m.stream == stream && m.proposal.is_none())
        .map(|m| (m.author.as_str(), m.text.as_str()))
        .collect()
}

/// No agent has anything to do, now or later.
fn quiet(s: &State) {
    assert!(s.tasks.is_empty() && s.batches.is_empty() && s.log_wakes.is_empty());
    assert!(s.sort_at.is_none() && !s.sorting);
    assert!(!s.events.iter().any(|e| e.pending));
    assert!(
        !s.proposals
            .iter()
            .any(|p| matches!(p.status, Status::Sending | Status::Countdown(_)))
    );
}

fn ordered(s: &State) {
    fn check<T>(rows: &[T], id: impl Fn(&T) -> Id, seen: &mut BTreeSet<Id>, next: Id) {
        assert!(rows.windows(2).all(|w| id(&w[0]) < id(&w[1])));
        for row in rows {
            assert!((1..=next).contains(&id(row)) && seen.insert(id(row)));
        }
    }
    let seen = &mut BTreeSet::new();
    check(&s.connections, |r| r.id, seen, s.next);
    check(&s.streams, |r| r.id, seen, s.next);
    check(&s.events, |r| r.id, seen, s.next);
    check(&s.messages, |r| r.id, seen, s.next);
    check(&s.proposals, |r| r.id, seen, s.next);
    check(&s.guidelines, |r| r.id, seen, s.next);
    // A bridge finds an item again by its key.
    let mut keys = BTreeSet::new();
    let mut events = s.events.iter();
    assert!(events.all(|e| keys.insert((e.connection, e.data.key.as_str()))));
}

#[test]
fn the_first_start_brings_over_what_v03_had() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().canonicalize().unwrap().join("pay api");
    let profile = dir.path().join("profile");
    fs::create_dir(&folder).unwrap();
    fs::create_dir(&profile).unwrap();
    v03(
        &profile.join("armageddon.db"),
        &format!("UPDATE workstream_folders SET path='{}';", folder.display()),
    );
    let (backend, s) = open(&profile);

    let names: Vec<_> = s
        .streams
        .iter()
        .map(|w| (w.name.as_str(), w.archived))
        .collect();
    assert_eq!(
        names,
        [
            ("Move to minor units", true),
            ("Release 2.30", true),
            (PAY, false),
            ("Checkout latency", false),
            ("Review: pay/api!118", false),
        ]
    );
    let pay = stream(&s, PAY);
    assert_eq!(pay.folders, [folder.to_str().unwrap()]);
    assert_eq!(pay.pins["status"]["blocks"][0]["markdown"], "Fix in review");
    // The one that is kept already isn't a promise anymore.
    assert_eq!(
        pay.promises,
        [json!({"to":"Dana Kim","text":"Fix PAY-42 before the release","due":"2026-12-17"})]
    );
    assert_eq!(
        said(&s, pay.id),
        [
            ("Note", "Finance wants half-even, not half-up."),
            ("Note", "The fix belongs in src/billing/rounding.rs."),
            ("You", "What is the smallest fix?"),
            (
                "Lead",
                "Round once on the total, half to even.\n\nI also drafted a reply to Dana."
            ),
            (
                "Note",
                "Goal: Round partial refunds half to even, per currency."
            ),
        ]
    );

    // Everything that was found by watching, and nothing from a lookup.
    assert_eq!(s.events.len(), 9);
    let mention = event(&s, "1733994060");
    assert_eq!(mention.links, [pay.id]);
    assert_eq!(
        (mention.source, mention.data.url.as_str()),
        (
            Source::Slack,
            "https://acme.slack.com/archives/C0123/p1733994060000100"
        )
    );
    assert_eq!(
        mention.data.body,
        "Can you take PAY-42 before Thursday's release?"
    );
    assert_eq!(event(&s, "jira:assigned").links, [pay.id]);
    assert_eq!(
        event(&s, "review_request").links,
        [stream(&s, "Review: pay/api!118").id]
    );
    assert!(event(&s, "review_request").data.target["v1"]["raw"].is_null());
    assert!(event(&s, "1733994070").links.is_empty());
    assert_eq!(event(&s, "1734249610").data.target["own"], true);
    // Its bridge is gone.
    let alert = event(&s, "checkout-p95");
    assert_eq!(alert.source, Source::Archived);
    assert!(s.connection(alert.connection).is_none());
    assert_eq!(alert.links, [stream(&s, "Checkout latency").id]);

    let rules: Vec<_> = s
        .guidelines
        .iter()
        .map(|g| (g.sorting, g.text.as_str()))
        .collect();
    assert_eq!(
        rules,
        [
            (
                Some(false),
                "Reply to questions\nWhen a teammate asks me something, draft a short reply."
            ),
            (Some(false), "Keep Slack replies under three sentences"),
            (Some(false), "Never post in #random"),
            (Some(false), "Hide review findings about formatting"),
            (Some(false), "Ask before moving OPS tickets"),
            (Some(false), "Dana is the PM for PAY."),
            (Some(true), "Lunch plans are noise."),
        ]
    );
    assert!(s.imported && s.old == Old::None);
    assert!(
        s.notice
            .starts_with("Imported from v0.3.0. Resume your bridges in Settings")
    );
    let old = shown(&profile.join(BACKUP));
    let rest = format!("stays in {old}. Left out: permissions for single places.");
    assert!(s.notice.ends_with(&rest), "{}", s.notice);
    ordered(&s);
    quiet(&s);

    // Not after the coordinator had its turns either, or a restart.
    send(&backend, Command::ClearNotice);
    let s = wait(&backend, |s| s.notice.is_empty());
    quiet(&s);
    drop(backend);
    let (backend, again) = open(&profile);
    assert_eq!(again.streams, s.streams);
    assert_eq!(again.events, s.events);
    assert_eq!(again.proposals, s.proposals);
    assert!(again.imported && again.old == Old::None && again.notice.is_empty());
    quiet(&again);
    drop(backend);
}

/// A Lead of v0.3.0 could only read there.
#[test]
fn imported_folders_ask_before_an_agent_changes_them() {
    if !isolated_cli(
        "backend::import::tests::imported_folders_ask_before_an_agent_changes_them",
        r#"#!/usr/bin/env python3
import json,pathlib,sys
args=sys.argv
def arg(key):return args[args.index(key)+1]
def send(**r):print(json.dumps(r),flush=True)
data=json.loads(json.loads(sys.stdin.readline())["message"]["content"].splitlines()[-2])
folder=pathlib.Path(data["write_folders"][0])
settings=json.loads(pathlib.Path(arg("--settings")).read_text())["permissions"]
send(type="system",subtype="init",session_id=arg("--session-id"),model="test-model")
answers=[]
for tool,input in [("Edit",dict(file_path=str(folder/"a"),old_string="1",new_string="2")),
                   ("Write",dict(file_path=str(folder/"b"),content="2")),("Bash",dict(command="rm a"))]:
    send(type="control_request",request_id=tool,request=dict(subtype="can_use_tool",tool_name=tool,tool_use_id=tool,input=input))
    answer=json.loads(sys.stdin.readline())["response"]["response"]["behavior"]
    answers.append(" ".join([tool,*[k for k in settings if tool in settings[k]],answer]))
send(type="result",subtype="success",session_id=arg("--session-id"),is_error=False,result=", ".join(answers))
"#,
        "",
    ) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().canonicalize().unwrap().join("pay");
    let profile = dir.path().join("profile");
    fs::create_dir(&folder).unwrap();
    fs::create_dir(&profile).unwrap();
    v03(
        &profile.join("armageddon.db"),
        &format!("UPDATE workstream_folders SET path='{}';", folder.display()),
    );
    let (backend, s) = open(&profile);
    let (pay, news) = (stream(&s, PAY).id, event(&s, "1733994070"));
    let link = Command::Link {
        event: news.id,
        revision: news.revision,
        remove: None,
        add: Some(pay),
    };
    send(&backend, link);
    let mut last = s.next;
    for approve in [false, true, false] {
        let s = wait(&backend, |s| {
            let asked = s.proposals.last().is_some_and(|p| p.id > last);
            asked || s.tasks.iter().any(|t| t.status == "Completed")
        });
        let p = s.proposals.last().unwrap();
        assert!(matches!(p.change, Change::Permission(_)), "{:?}", s.tasks);
        last = p.id;
        let decide = Command::Decide {
            id: p.id,
            revision: p.revision,
            approve,
        };
        send(&backend, decide);
    }
    let s = wait(&backend, |s| s.tasks[0].status == "Completed");
    assert_eq!(
        s.tasks[0].result,
        "Edit ask deny, Write ask allow, Bash ask deny"
    );
    drop(backend);
}

#[test]
fn an_import_switches_on_no_tool_that_is_off_here() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().canonicalize().unwrap().join("pay");
    let profile = dir.path().join("profile");
    fs::create_dir(&folder).unwrap();
    fs::create_dir(&profile).unwrap();
    used(&profile);
    v03(
        &profile.join(BACKUP),
        &format!("UPDATE workstream_folders SET path='{}';", folder.display()),
    );
    let (mut store, before) = Store::open(&profile).unwrap();
    let mut s = before.clone();
    // Bash is missing, as in older profiles.
    s.settings.tools = [("Edit", Policy::Never), ("Write", Policy::Always)]
        .map(|(tool, policy)| (tool.into(), policy))
        .into();
    store.commit(&before, &s).unwrap();
    drop(store);
    let (backend, _) = open(&profile);
    send(&backend, Command::Import);
    let s = wait(&backend, |s| s.imported);
    let asks: Vec<_> = s
        .streams
        .iter()
        .filter(|w| !w.overrides.is_empty())
        .collect();
    assert_eq!(asks.len(), 1);
    assert_eq!(asks[0].name, PAY);
    assert_eq!(asks[0].overrides, [("Write".into(), Policy::Ask)].into());
    drop(backend);
}

#[test]
fn bridges_come_over_paused_and_only_what_was_forbidden_stays_so() {
    let dir = tempfile::tempdir().unwrap();
    v03(&dir.path().join("armageddon.db"), "");
    let (backend, s) = open(dir.path());
    let names: Vec<_> = s.connections.iter().map(|c| c.name.as_str()).collect();
    // One was being removed, and one had only left an event.
    assert_eq!(
        names,
        [
            "GitLab", "Slack", "Jira", "Sentry", "Deploys", "Builds", "Notes"
        ]
    );
    let find = |name: &str| s.connections.iter().find(|c| c.name == name).unwrap();
    for c in &s.connections {
        let w = c.wire.as_ref().unwrap();
        assert!(!c.enabled && !w.online && c.status == "Paused");
        // A credential of its own can't collide with another profile's.
        assert!(uuid::Uuid::parse_str(&c.credential).is_ok());
        assert_eq!(w.v03.as_ref().unwrap().folder, c.folder());
        assert!(!c.policies.values().any(|p| *p != Policy::Never));
        assert!(
            bridges::entry(bridges::SERVICE, &c.credential)
                .unwrap()
                .get_password()
                .is_err()
        );
    }
    let gitlab = find("GitLab");
    assert_eq!(gitlab.builtin(), Some(Source::GitLab));
    assert_eq!((gitlab.account.as_str(), gitlab.folder()), ("7", "gitlab"));
    let never: Vec<_> = gitlab.policies.keys().map(String::as_str).collect();
    assert_eq!(never, ["change.approve", "change.diff"]);
    assert!(gitlab.actions.iter().any(|k| k == "change.approve"));
    let until = gitlab.wire.as_ref().unwrap().complete["project:pay/api"];
    assert_eq!(until.to_string(), "2026-12-15T08:00:00Z");
    // "Without asking" was allowed there, by other checks than ours.
    assert!(find("Slack").policies.is_empty());
    // It never said hello.
    assert_eq!(find("Sentry").builtin(), Some(Source::Sentry));
    assert!(find("Sentry").account.is_empty());

    let deploys = find("Deploys");
    let mode = |c: &Connection| c.wire.as_ref().unwrap().mode;
    assert_eq!(mode(deploys), BridgeMode::Command);
    assert_eq!(
        shlex::split(&deploys.address).unwrap(),
        ["/opt/deploys/bin/deploys bridge", "--env", "prod eu"]
    );
    let v03 = |c: &Connection| *c.wire.as_ref().unwrap().v03.clone().unwrap();
    assert_eq!(v03(deploys).env["REGION"].as_deref(), Some("eu west"));
    // A secret one is only named.
    assert_eq!(v03(find("Builds")).env["BUILDS_TOKEN"], None);
    assert_eq!(v03(find("Builds")).cwd.as_deref(), Some("/opt/builds"));
    assert_eq!(mode(find("Notes")), BridgeMode::Url);
    assert_eq!(find("Notes").address, "http://127.0.0.1:49000");
    drop(backend);
}

#[test]
fn decisions_are_history_and_open_drafts_cant_be_approved() {
    let dir = tempfile::tempdir().unwrap();
    v03(
        &dir.path().join("armageddon.db"),
        "UPDATE events SET event=json_set(event,'$.title','Asked for a review')
         WHERE id='gitlab:review_request:pay/api!118:1012';",
    );
    let (backend, s) = open(dir.path());
    let pay = stream(&s, PAY).id;
    let mention = event(&s, "1733994060").id;

    let sent = proposal(&s, "Yes, I'm on PAY-42 now.");
    assert_eq!(sent.status, Status::Sent);
    assert_eq!(sent.change, Change::Action("message.reply".into()));
    assert_eq!((sent.stream, sent.events.as_slice()), (pay, &[mention][..]));
    assert!(
        sent.target
            .starts_with("Slack · #team-payments\nDana Kim\nhttps://acme.slack.com/")
    );
    assert!(sent.note.starts_with("Confirmed · https://acme.slack.com/"));
    assert_eq!(timestamp(sent.at), "2026-12-10");
    let card = s.messages.iter().find(|m| m.proposal == Some(sent.id));
    assert_eq!(card.unwrap().events, [mention]);
    for (text, status, note) in [
        ("On it!", Status::Rejected, "Too short"),
        ("Withdrawn words", Status::Withdrawn, ""),
        ("approve", Status::Failed, "GitLab said no: 403"),
        ("/srv/pay/api\nThe fix belongs there", Status::Approved, ""),
        ("Search the code for half-up", Status::Rejected, "Dismissed"),
        ("Round refunds half to even", Status::Sent, ""),
    ] {
        let p = proposal(&s, text);
        assert_eq!(
            (p.status.clone(), p.note.as_str()),
            (status, note),
            "{text}"
        );
    }
    assert_eq!(proposal(&s, "Round refunds").change, Change::Push);

    // What was open can be read, but was checked against another workspace.
    let open: Vec<_> = s
        .proposals
        .iter()
        .filter(|p| p.note.starts_with("Still open in v0.3.0."))
        .collect();
    assert_eq!(open.len(), 4);
    for p in open {
        assert_eq!(p.status, Status::Superseded);
        let approve = Command::Decide {
            id: p.id,
            revision: p.revision,
            approve: true,
        };
        send(&backend, Command::ClearNotice);
        wait(&backend, |s| s.notice.is_empty());
        send(&backend, approve);
        let after = wait(&backend, |s| !s.notice.is_empty());
        assert_eq!(after.proposals, s.proposals);
    }

    // An interrupted one stays a question, that only its bridge or the person
    // can answer.
    for (text, name) in [
        ("Could we cap the attempts?", "GitLab"),
        ("Rounding is fixed.", "Slack"),
    ] {
        let p = proposal(&s, text);
        assert_eq!(p.status, Status::Unknown);
        let c = s.connections.iter().find(|c| c.name == name).unwrap();
        assert_eq!(p.payload["wire"]["bridge"], c.id);
        assert!(
            p.payload["wire"]["key"]
                .as_str()
                .unwrap()
                .starts_with("act_")
        );
        assert_eq!(p.payload["wire"]["action"], json!({}));
        assert!(p.payload["binding"].is_null());
    }
    // There is no event of that channel, so its reference says where it went. Until that is
    // settled, the same can't go there once more.
    assert!(sent.item.is_none());
    let post = proposal(&s, "Rounding is fixed.");
    let item = post.item.as_ref().unwrap();
    assert_eq!(
        (item.id.as_str(), item.title.as_str()),
        ("slack:channel:C0456", "C0456")
    );
    assert_eq!(s.carrier(post), Some(s.connections[1].id));
    let again = Proposal {
        id: s.next + 1,
        status: Status::Pending,
        payload: json!({}),
        ..post.clone()
    };
    let refused = s.check_dispatch(&again).unwrap_err();
    assert!(refused.contains("unconfirmed operation"), "{refused}");

    // To create a workstream is local, so that suggestion is as good as before.
    let news = proposal(&s, "Answer Dana");
    let question = event(&s, "1734249600").id;
    assert_eq!(
        (news.status.clone(), news.change.clone()),
        (Status::Pending, Change::Create)
    );
    assert_eq!((news.stream, news.events.as_slice()), (0, &[question][..]));
    assert_eq!(news.note, "Goal: Tell her when it ships.");
    assert!(
        s.messages
            .iter()
            .any(|m| m.stream == 0 && m.proposal == Some(news.id))
    );
    assert_eq!(
        proposal(&s, "Review: pay/api!118").target,
        "Asked for a review  ·  Cap payment retries"
    );
    let old = proposal(&s, "Checkout alert");
    assert_eq!(old.status, Status::Approved);
    assert_eq!(old.note, "Merged into “Checkout latency”.");
    assert_eq!(proposal(&s, "Watch v2.31.0").status, Status::Rejected);
    let decide = Command::Decide {
        id: news.id,
        revision: news.revision,
        approve: true,
    };
    send(&backend, decide);
    let s = wait(&backend, |s| s.streams.len() == 6);
    assert_eq!(
        s.event(question).unwrap().links,
        [stream(&s, "Answer Dana").id]
    );
    drop(backend);
}

/// A Claude Code that answers with what it was given to read.
const READER: &str = r#"#!/usr/bin/env python3
import json,sys
def send(**r):print(json.dumps(r),flush=True)
sid=sys.argv[sys.argv.index("--session-id")+1]
data=json.loads(json.loads(sys.stdin.readline())["message"]["content"].splitlines()[-2])
said=[[m["author"],m["text"]] for m in data["history"] if m["text"]]
send(type="system",subtype="init",session_id=sid,model="test-model")
send(type="result",subtype="success",session_id=sid,is_error=False,result=json.dumps([said,data["proposals"]]))
"#;

/// What the only turn so far could read by this author, and what it could change.
fn read(s: &State, by: &str) -> (Vec<String>, Vec<serde_json::Value>) {
    let given = serde_json::from_str(&s.tasks[0].result).unwrap();
    let (said, proposals): (Vec<(String, String)>, _) = given;
    let said = said.into_iter().filter(|(author, _)| author == by);
    (said.map(|(_, text)| text).collect(), proposals)
}

#[test]
fn a_lead_can_read_the_drafts_that_were_still_open() {
    if !isolated_cli(
        "backend::import::tests::a_lead_can_read_the_drafts_that_were_still_open",
        READER,
        "",
    ) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    // A lot was said after them, and one is longer than what a Lead gets to read.
    v03(
        &dir.path().join("armageddon.db"),
        "WITH RECURSIVE n(value) AS (SELECT 1 UNION ALL SELECT value+1 FROM n WHERE value<30)
         INSERT INTO notes SELECT 'later-'||value,id,'Later','{}',1797300000000000000+value
         FROM n, workstreams WHERE title LIKE 'PAY-42%';
         UPDATE revisions SET payload=json_set(payload,'$.text',
             payload->>'$.text'||replace(hex(zeroblob(20000)),'0','é'))
         WHERE payload->>'$.text' LIKE 'PAY-42 ships%';",
    );
    let (backend, before) = open(dir.path());
    let texts = before.messages.iter().map(|m| m.text.len());
    assert_eq!(texts.max(), Some(16_384));
    let ask = Command::Send {
        stream: stream(&before, PAY).id,
        text: "Prepare the open drafts again.".into(),
        events: vec![],
    };
    send(&backend, ask);
    let s = wait(&backend, |s| {
        s.tasks.last().is_some_and(|t| t.status == "Completed")
    });
    let (drafts, proposals) = read(&s, "Proposal");
    // What it is, where it was to go and what it said.
    for (draft, (what, said)) in drafts.iter().zip([
        (
            "ticket.transition\njira:issue:PAY-42\nJira · PAY-42\n",
            r#"{"comment":"Fix in pay/api!123.","ticket":"jira:issue:PAY-42","to_status":"In Review"}"#,
        ),
        (
            "message.reply\nslack:msg:C0123:1733994060.000100\nSlack · #team-payments\nDana Kim\n",
            r#""text":"The fix is in review, done by Wednesday."}"#,
        ),
        (
            "message.send\nslack:channel:C0123\nSlack · #team-payments\n",
            r#""text":"PAY-42 ships Thursday.éé"#,
        ),
        ("promise.add\n\nDana Kim\n", r#""text":"Fix PAY-42 before the release""#),
    ]) {
        let start = format!("Draft from v0.3.0, never sent\n{what}");
        assert!(draft.starts_with(&start) && draft.contains(said), "{draft}");
    }
    assert_eq!(drafts.len(), 4);
    // It's something to read, and nothing to decide.
    assert!(proposals.is_empty());
    assert_eq!(s.proposals, before.proposals);
    drop(backend);
}

#[test]
fn a_suggested_workstream_starts_with_its_goal() {
    if !isolated_cli(
        "backend::import::tests::a_suggested_workstream_starts_with_its_goal",
        READER,
        "",
    ) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    v03(&dir.path().join("armageddon.db"), "");
    let (backend, s) = open(dir.path());
    let p = proposal(&s, "Answer Dana");
    let edit = Command::Edit {
        id: p.id,
        revision: p.revision,
        body: "Answer Dana today".into(),
    };
    send(&backend, edit);
    let approve = Command::Decide {
        id: p.id,
        revision: p.revision + 1,
        approve: true,
    };
    send(&backend, approve);
    let s = wait(&backend, |s| {
        s.tasks.last().is_some_and(|t| t.status == "Completed")
    });
    let new = stream(&s, "Answer Dana today").id;
    assert_eq!(s.tasks[0].stream, new);
    assert_eq!(read(&s, "Note").0, ["Goal: Tell her when it ships."]);
    // The Sorting Hat learns from it what belongs there.
    let mut input = AgentInput::default();
    s.routing_context(&mut input);
    assert_eq!(
        input.started,
        [(new, "Tell her when it ships.".into())].into()
    );
    drop(backend);
}

fn timestamp(at: Time) -> String {
    let at = chrono::DateTime::from_timestamp(at, 0).unwrap();
    at.format("%Y-%m-%d").to_string()
}

/// A workspace of this version that already has the GitLab and Slack accounts.
pub(crate) fn used(dir: &Path) {
    let (mut store, empty) = Store::open(dir).unwrap();
    let mut s = empty.clone();
    s.command(Command::Create {
        name: "Mine".into(),
        first: String::new(),
    })
    .unwrap();
    s.command(Command::Guideline {
        id: 0,
        revision: 0,
        sorting: Some(false),
        text: Some("Dana is the PM for PAY.".into()),
    })
    .unwrap();
    for (source, account) in [(Source::GitLab, "7"), (Source::Slack, "U0ME")] {
        let id = s.id();
        s.connections.push(Connection {
            id,
            name: source.name().into(),
            source: Source::Protocol,
            address: source.name().into(),
            account: account.into(),
            credential: format!("mine-{}", source.name().to_lowercase()),
            revision: 3,
            status: "Paused".into(),
            wire: Some(Box::new(Registration {
                mode: BridgeMode::Builtin(source),
                ..Default::default()
            })),
            ..Default::default()
        });
    }
    let slack = s.connections[1].id;
    for (key, pending) in [
        ("slack:msg:C0123:1733994060.000100", true),
        ("slack:msg:C0456:1733994070.000100", true),
        ("slack:msg:C0123:1734500000.000100", false),
    ] {
        let id = s.id();
        s.events.push(Event {
            id,
            connection: slack,
            source: Source::Slack,
            data: Delivery {
                key: key.into(),
                title: "Found here".into(),
                ..Default::default()
            },
            // Sorting starts soon after, and would run the installed Claude Code.
            received: now() + 86_400,
            pending,
            revision: 1,
            ..Default::default()
        });
    }
    // The person is sorting it already.
    let suggested = s.events[0].id;
    let id = s.id();
    s.proposals.push(Proposal {
        id,
        change: Change::Create,
        body: "Look into PAY-42".into(),
        events: vec![suggested, s.events[2].id],
        revision: 1,
        ..Default::default()
    });
    let id = s.id();
    s.proposals.push(Proposal {
        id,
        at: 1_800_000_000,
        change: Change::Create,
        target: "Found here".into(),
        body: "Rejected here".into(),
        status: Status::Rejected,
        revision: 1,
        ..Default::default()
    });
    s.intake_cursor = Some(s.next);
    store.commit(&empty, &s).unwrap();
    for (folder, settings) in [
        (
            "gitlab",
            r#"{"revision":4,"values":{"base_url":"https://gitlab.example.com/"}}"#,
        ),
        (
            "mine-gitlab",
            r#"{"revision":1,"values":{"base_url":"https://gitlab.example.com"}}"#,
        ),
    ] {
        fs::create_dir_all(dir.join("bridges").join(folder)).unwrap();
        fs::write(
            dir.join("bridges").join(folder).join("settings.json"),
            settings,
        )
        .unwrap();
    }
}

#[test]
fn a_used_workspace_imports_on_request_and_keeps_what_it_has() {
    let dir = tempfile::tempdir().unwrap();
    used(dir.path());
    let old = dir.path().join(BACKUP);
    v03(&old, "");
    let bytes = fs::read(&old).unwrap();
    let (backend, before) = open(dir.path());
    assert_eq!((before.old, before.imported), (Old::Found, false));
    assert_eq!(before.streams.len(), 1);
    assert!(before.notice.is_empty());

    send(&backend, Command::Import);
    let s = wait(&backend, |s| s.imported);
    assert_eq!(s.old, Old::None);
    assert!(
        s.notice.starts_with("Imported from v0.3.0."),
        "{}",
        s.notice
    );
    ordered(&s);
    // What was here is first and the same, but for one event.
    assert_eq!(s.streams[0], before.streams[0]);
    let mut mine = s.connections[..2].to_vec();
    for (c, old) in mine.iter_mut().zip(["gitlab", "slack"]) {
        let replaced = c.wire.as_mut().unwrap().replaced.take();
        assert_eq!(replaced.unwrap().folder, old);
    }
    assert_eq!(mine, before.connections[..]);
    assert_eq!(s.settings, before.settings);
    assert_eq!(s.streams.len(), 6);
    let pay = stream(&s, PAY).id;
    let names: Vec<_> = s.connections[2..].iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["Jira", "Sentry", "Deploys", "Builds", "Notes"]);

    // The same message under the same account isn't there twice. It has the
    // link it had, so there's nothing left to suggest or to sort.
    let mention = event(&s, "1733994060");
    assert_eq!(mention.id, before.events[0].id);
    assert_eq!(mention.data, before.events[0].data);
    assert_eq!(
        (mention.links.as_slice(), mention.pending),
        (&[pay][..], false)
    );
    let kept = proposal(&s, "Look into PAY-42");
    assert_eq!(kept.events, [before.events[2].id]);
    assert_eq!(kept.status, Status::Pending);
    assert_eq!(proposal(&s, "Yes, I'm on PAY-42 now.").events, [mention.id]);
    // One that nobody had sorted there waits here as before.
    assert_eq!(event(&s, "1733994070"), &before.events[1]);
    assert!(event(&s, "1733994070").pending);
    assert_eq!(event(&s, "1734249600").connection, before.connections[1].id);
    let question = proposal(&s, "Could we cap the attempts?");
    assert_eq!(question.payload["wire"]["bridge"], before.connections[0].id);
    let post = proposal(&s, "Rounding is fixed.");
    assert_eq!(s.carrier(post), Some(before.connections[1].id));
    let same = |g: &&Guideline| g.text == "Dana is the PM for PAY.";
    assert_eq!(s.guidelines.iter().filter(same).count(), 1);
    assert_eq!(s.guidelines.len(), 7);
    let arrived = s.events.iter().filter(|e| e.id > before.next);
    assert!(arrived.clone().count() == 7 && !arrived.clone().any(|e| e.pending));
    assert!(s.tasks.is_empty());

    // Once is enough, now and after a restart.
    send(&backend, Command::Import);
    send(&backend, Command::ClearNotice);
    let again = wait(&backend, |s| s.notice.is_empty());
    assert_eq!((again.streams.len(), again.next), (6, s.next));
    drop(backend);
    let (backend, again) = open(dir.path());
    assert_eq!((again.old, again.imported), (Old::None, true));
    assert_eq!((again.streams.len(), again.next), (6, s.next));
    drop(backend);
    // The old file is still what it was, without anything beside it.
    assert_eq!(fs::read(&old).unwrap(), bytes);
    let beside = |suffix: &str| dir.path().join(format!("{BACKUP}{suffix}")).exists();
    assert!(!beside("-wal") && !beside("-shm") && !beside("-journal"));
}

#[test]
fn an_old_suggestion_only_takes_events_that_nothing_here_has() {
    for linked in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        used(dir.path());
        v03(&dir.path().join(BACKUP), "");
        let (mut store, before) = Store::open(dir.path()).unwrap();
        let mut s = before.clone();
        let (id, mine) = (s.id(), s.streams[0].id);
        let mut question = s.events[0].clone();
        question.id = id;
        question.data.key = "slack:msg:C0123:1734249600.000100".into();
        if linked {
            question.links.push(mine);
        }
        s.events.push(question.clone());
        if !linked {
            let mut rows = s.proposals.iter_mut();
            let own = rows.find(|p| p.body == "Look into PAY-42").unwrap();
            own.events.push(id);
        }
        store.commit(&before, &s).unwrap();
        drop(store);

        let (backend, _) = open(dir.path());
        send(&backend, Command::Import);
        let after = wait(&backend, |s| s.imported);
        let old = proposal(&after, "Answer Dana");
        assert_eq!(old.status, Status::Superseded);
        assert_eq!(old.note, "Its events are assigned already.");
        assert!(old.events.is_empty());
        assert_eq!(event(&after, "1734249600"), &question);
        let own = proposal(&after, "Look into PAY-42");
        assert_eq!(own.events.contains(&id), !linked);
        drop(backend);
    }
}

#[test]
fn a_late_import_leaves_open_drafts_alone() {
    let dir = tempfile::tempdir().unwrap();
    used(dir.path());
    v03(&dir.path().join(BACKUP), "");
    // Here is a newer commit of a merge request that v0.3.0 had known too.
    let (mut store, before) = Store::open(dir.path()).unwrap();
    let mut s = before.clone();
    let (event, draft, mine) = (s.id(), s.id(), s.streams[0].id);
    let mr = json!({"id":"gitlab:note:9","kind":"change.comment","subject":"gitlab:mr:pay/api!118",
        "fields":{"head_sha":"b".repeat(40)}});
    s.events.push(Event {
        id: event,
        connection: s.connections[0].id,
        source: Source::GitLab,
        data: Delivery {
            key: "gitlab:note:9".into(),
            at: 1_800_000_000,
            target: json!({"object":mr["subject"],"state":mr,"v1":mr}),
            ..Default::default()
        },
        received: 1_800_000_000,
        revision: 1,
        links: vec![mine],
        ..Default::default()
    });
    s.proposals.push(Proposal {
        id: draft,
        stream: mine,
        change: Change::Action("change.comment".into()),
        body: "Ready from my side.".into(),
        events: vec![event],
        payload: json!({"binding":{"hash":"","evidence":[]}}),
        base: s.connections[0].revision,
        revision: 1,
        ..Default::default()
    });
    store.commit(&before, &s).unwrap();
    drop(store);

    let (backend, _) = open(dir.path());
    send(&backend, Command::Import);
    let s = wait(&backend, |s| s.imported);
    let old = s.events.iter().find(|e| e.data.key.contains("118:1012"));
    assert_eq!(old.unwrap().connection, s.connections[0].id);
    assert_eq!(s.proposal(draft).unwrap().status, Status::Pending);
    // The Lead of the old workstream isn't sent back to the old commit either.
    let mut theirs = (*s).clone();
    let review = stream(&s, "Review: pay/api!118").id;
    let mut events = theirs.events.iter_mut();
    let note = events.find(|e| e.id == event).unwrap();
    note.links.push(review);
    let task = theirs.queue(review, "Lead", "Go on".into(), vec![event]);
    let task = task.clone();
    let told = theirs.input(&task).told;
    theirs.tell(task.id, told);
    let answer = Change::Action("change.comment".into());
    let call = json!({"event":event,"body":"On it"});
    let c = &s.connections[0];
    let aimed = theirs.aim(&task, c, &answer, s.next, call, vec![]);
    let row = theirs.outline(review, &aimed.unwrap(), false);
    assert_eq!(theirs.commit(&row).unwrap().1, "b".repeat(40));
    assert!(theirs.behind(&row).is_none());
    drop(backend);
    // Every start looks for newer evidence.
    let (backend, s) = open(dir.path());
    let row = s.proposal(draft).unwrap();
    assert!(row.status == Status::Pending, "{}", row.note);
    assert!(s.tasks.is_empty());
    drop(backend);
}

#[test]
fn another_account_or_server_is_another_bridge() {
    for change in [
        "UPDATE hellos SET hello=json_set(hello,'$.account.id','8') WHERE bridge_id='gitlab'",
        "",
    ] {
        let dir = tempfile::tempdir().unwrap();
        used(dir.path());
        v03(&dir.path().join(BACKUP), change);
        if change.is_empty() {
            let settings = r#"{"revision":4,"values":{"base_url":"https://other.example.com"}}"#;
            fs::write(dir.path().join("bridges/gitlab/settings.json"), settings).unwrap();
        }
        let (backend, _) = open(dir.path());
        send(&backend, Command::Import);
        let s = wait(&backend, |s| s.imported);
        let both: Vec<_> = s
            .connections
            .iter()
            .filter(|c| c.builtin() == Some(Source::GitLab))
            .collect();
        assert_eq!(both.len(), 2);
        assert_eq!(event(&s, "review_request").connection, both[1].id);
        drop(backend);
    }
}

#[test]
fn a_second_bridge_of_one_account_stays_on_its_own() {
    let dir = tempfile::tempdir().unwrap();
    used(dir.path());
    // Both had seen the same message.
    v03(
        &dir.path().join(BACKUP),
        "INSERT INTO bridges(bridge_id,name,created_at,enabled,removing,mode,builtin,
             watched_since,keyring_epoch,link_source)
         SELECT 'slack-2','Slack 2',created_at+1,enabled,removing,mode,builtin,
             watched_since,randomblob(16),randomblob(16) FROM bridges WHERE bridge_id='slack';
         INSERT INTO hellos(bridge_id,hello,received_at)
         SELECT 'slack-2',hello,received_at FROM hellos WHERE bridge_id='slack';
         INSERT INTO events(rowid,bridge_id,id,kind,scope,subject,occurred_at,observed_at,
             received_at,revised_at,seen_at,deleted,revision,late,event,change_seq,link_source)
         SELECT rowid+100,'slack-2',id,kind,scope,subject,occurred_at,observed_at,
             received_at,revised_at,seen_at,deleted,revision,late,event,change_seq+100,randomblob(16)
         FROM events WHERE id='slack:msg:C0123:1734249610.000100';",
    );
    let (backend, before) = open(dir.path());
    send(&backend, Command::Import);
    let s = wait(&backend, |s| s.imported);
    ordered(&s);
    let own = |e: &&Event| e.data.key == "slack:msg:C0123:1734249610.000100";
    let seen: Vec<_> = s.events.iter().filter(own).map(|e| e.connection).collect();
    let second = s.connections.iter().find(|c| c.name == "Slack 2").unwrap();
    assert_eq!(seen, [before.connections[1].id, second.id]);
    drop(backend);
}

/// A program of its own, because its home folder is a link.
#[test]
fn a_linked_home_doesnt_open_its_credential_folders() {
    const DISK: &str = "ARMAGEDDON_TEST_DISK";
    let test = "backend::import::tests::a_linked_home_doesnt_open_its_credential_folders";
    let dir = tempfile::tempdir().unwrap();
    let Some(disk) = std::env::var_os(DISK).map(PathBuf::from) else {
        let root = dir.path().canonicalize().unwrap();
        std::os::unix::fs::symlink("disk", root.join("home")).unwrap();
        // The other home has no such folder yet.
        for folders in [&["me/pay", "me/.ssh/keys"][..], &["you/pay"]] {
            let (home, _) = folders[0].split_once('/').unwrap();
            for folder in folders {
                fs::create_dir_all(root.join("disk").join(folder)).unwrap();
            }
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", test])
                .env(DISK, root.join("disk").join(home))
                .env("HOME", root.join("home").join(home))
                .status()
                .unwrap();
            assert!(status.success());
            // A name that no test has would pass without running anything.
            let ran = root.join("disk").join(home).join("ran");
            assert!(ran.exists(), "There is no test {test}");
        }
        return;
    };
    fs::write(disk.join("ran"), "").unwrap();
    let home = crate::runtime::cli::home().unwrap();
    let mut closed = vec![
        home.join(".ssh"),
        disk.join(".ssh/keys"),
        disk.clone(),
        disk.parent().unwrap().into(),
    ];
    closed.retain(|path| path.exists());
    let more: String = closed
        .iter()
        .chain([&home.join("pay")])
        .map(|path| {
            format!(
                "INSERT INTO workstream_folders SELECT id,'{}',0 FROM workstreams WHERE title='{PAY}';",
                path.display()
            )
        })
        .collect();
    v03(&dir.path().join("armageddon.db"), &more);
    let (backend, s) = open(dir.path());
    let pay = stream(&s, PAY);
    let open = disk.join("pay").into_os_string().into_string().unwrap();
    assert_eq!(pay.folders, [open.as_str()]);
    // One folder of the sample doesn't exist.
    let left = format!(", access to {} folders.", closed.len() + 1);
    assert!(s.notice.ends_with(&left), "{}", s.notice);

    // Nor does the person's own click.
    for path in closed {
        send(&backend, Command::ClearNotice);
        wait(&backend, |s| s.notice.is_empty());
        send(
            &backend,
            Command::Grant(pay.id, path.display().to_string(), true),
        );
        let s = wait(&backend, |s| !s.notice.is_empty());
        assert!(s.notice.contains("outside credential directories"));
        assert_eq!(stream(&s, PAY).folders, [open.as_str()]);
    }
}

/// The statements of v0.3.0's successors, up to their last schema.
const LATER: &str = r#"
    CREATE TABLE guidelines (
      id TEXT PRIMARY KEY, scope TEXT NOT NULL CHECK (scope IN ('categorizer', 'general')),
      name TEXT NOT NULL, text TEXT NOT NULL, enabled INTEGER NOT NULL,
      created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, UNIQUE (scope, name)
    ) STRICT;
    INSERT INTO guidelines SELECT 'gl_'||substr(id,4),'general',name,prompt,enabled,created_at,updated_at
      FROM playbooks;
    INSERT INTO guidelines SELECT 'gl_01J000000000000000CATEG001','categorizer','Categorization notes',
      trim(categorizer_notes),1,0,0 FROM agent_settings;
    ALTER TABLE agent_settings DROP COLUMN categorizer_notes;
    DROP TABLE rules; DROP TABLE memories;
    PRAGMA foreign_keys=OFF; DROP TABLE playbooks;
    PRAGMA user_version=6;
"#;

#[test]
fn a_build_after_v03_comes_over_too() {
    let dir = tempfile::tempdir().unwrap();
    v03(&dir.path().join("armageddon.db"), LATER);
    let (backend, s) = open(dir.path());
    let rules: Vec<_> = s
        .guidelines
        .iter()
        .map(|g| (g.sorting, g.text.as_str()))
        .collect();
    assert_eq!(
        rules,
        [
            (Some(true), "Categorization notes\nLunch plans are noise."),
            (
                Some(false),
                "Reply to questions\nWhen a teammate asks me something, draft a short reply."
            ),
        ]
    );
    assert_eq!(
        (s.streams.len(), s.events.len(), s.connections.len()),
        (5, 9, 7)
    );
    assert!(!s.notice.contains("Could not be read"), "{}", s.notice);
    drop(backend);
}

#[test]
fn permissions_for_single_places_are_named_as_left_out() {
    let level = |bridge: &str| {
        format!(
            "INSERT INTO autonomy_overrides
             VALUES('{bridge}','message.reply','channel:C0456','never',NULL,0,0);"
        )
    };
    let only = |does: &str| format!("DELETE FROM rules WHERE does->>'$.does' <> '{does}';");
    for (more, named) in [
        (level("slack") + "DELETE FROM rules;", true),
        (only("never"), true),
        (only("ask"), true),
        // Neither of these ever kept anything from being sent somewhere.
        (only("hide"), false),
        (only("guide"), false),
        (only("never") + "UPDATE rules SET enabled=0;", false),
        (only("never") + "UPDATE rules SET removed=1;", false),
        // This bridge doesn't come over.
        (level("old-jira") + "DELETE FROM rules;", false),
        (LATER.into(), false),
        (level("slack") + LATER, true),
    ] {
        let dir = tempfile::tempdir().unwrap();
        v03(&dir.path().join("armageddon.db"), &more);
        let (backend, s) = open(dir.path());
        let left = " Left out: permissions for single places, access to ";
        assert_eq!(s.notice.contains(left), named, "{more}: {}", s.notice);
        assert!(s.notice.contains("access to ") && !s.notice.contains("Could not be read"));
        drop(backend);
    }
}

#[test]
fn old_data_that_cant_be_read_doesnt_keep_the_app_from_starting() {
    // A part of it is missing. The rest comes over.
    let dir = tempfile::tempdir().unwrap();
    v03(
        &dir.path().join("armageddon.db"),
        "DROP TABLE agent_entries; UPDATE events SET event='{}' WHERE rowid=2;",
    );
    let (backend, s) = open(dir.path());
    assert_eq!((s.streams.len(), s.events.len()), (5, 8));
    assert!(
        s.notice.ends_with("Could not be read: chats, some events."),
        "{}",
        s.notice
    );
    drop(backend);

    // Nothing of it can be read, and it says where the file is.
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join(BACKUP);
    v03(&dir.path().join("armageddon.db"), "");
    let whole = fs::read(dir.path().join("armageddon.db")).unwrap();
    fs::remove_file(dir.path().join("armageddon.db")).unwrap();
    // The first page says what it is, and all others are gone.
    fs::write(&old, &whole[..4096]).unwrap();
    let failed = format!("could not be read. It stays in {}.", shown(&old));
    let (backend, s) = open(dir.path());
    assert!(s.notice.ends_with(&failed), "{}", s.notice);
    assert_eq!((s.old, s.imported, s.streams.len()), (Old::Found, false, 0));
    // The workspace works, and a copy that was put back can be imported.
    let create = |name: &str| Command::Create {
        name: name.into(),
        first: String::new(),
    };
    send(&backend, create("Mine"));
    wait(&backend, |s| s.streams.len() == 1 && s.notice.is_empty());
    send(&backend, Command::Import);
    let s = wait(&backend, |s| !s.notice.is_empty() && s.old == Old::Found);
    assert!(s.notice.ends_with(&failed), "{}", s.notice);
    assert_eq!(s.streams.len(), 1);
    fs::write(&old, whole).unwrap();
    send(&backend, Command::Import);
    let s = wait(&backend, |s| s.imported);
    assert_eq!(s.streams.len(), 6);
    drop(backend);
}

#[test]
fn only_the_newest_of_a_long_history_comes_over() {
    let dir = tempfile::tempdir().unwrap();
    v03(
        &dir.path().join("armageddon.db"),
        "WITH RECURSIVE n(value) AS (SELECT 1 UNION ALL SELECT value+1 FROM n WHERE value<10050)
         INSERT INTO events(rowid, bridge_id, id, kind, scope, subject, occurred_at, observed_at,
             received_at, revised_at, seen_at, deleted, revision, late, event, change_seq, link_source)
         SELECT 100+value, bridge_id, id||'.'||value, kind, scope, subject, occurred_at, observed_at,
             received_at+value, revised_at, seen_at, 0, 1, 0, json_set(event,'$.id',id||'.'||value),
             1000+value, link_source
         FROM events, n WHERE events.rowid=2;",
    );
    let (backend, s) = open(dir.path());
    assert_eq!(s.events.len(), 10_000);
    // Old, but the workstreams need them.
    assert_eq!(event(&s, "1733994060").links, [stream(&s, PAY).id]);
    assert!(!event(&s, "checkout-p95").links.is_empty());
    event(&s, "slack:msg:C0456:1733994070.000100.10050");
    assert!(!s.events.iter().any(|e| e.data.key.ends_with(".000100.1")));
    assert!(s.notice.contains(" Left out: "), "{}", s.notice);
    assert!(s.notice.ends_with("older events."), "{}", s.notice);
    ordered(&s);
    quiet(&s);
    drop(backend);
}
