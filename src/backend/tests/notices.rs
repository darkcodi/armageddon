//! What an agent leaves for the person: a send that didn't go through, and a question.
use super::*;
use crate::live::tests::notices::{card, open, press, proposals};

mod groups;
mod questions;

const REFUSED: &str = "Bridge failed or refused this action";
const MISSED: &str = "Didn’t go through";
const COMMENT: &str = "Comment on a merge request";

fn approve(s: &mut State, id: Id) {
    let revision = s.proposal(id).unwrap().revision;
    s.decide(id, revision, true).unwrap();
}

/// A comment that was approved and that the service refused.
fn refused(s: &mut State) -> Id {
    let id = action(s);
    approve(s, id);
    s.dispatched(id, Err(REFUSED.into()));
    id
}

fn quiet(s: &State) {
    let look = proposals(s);
    assert_eq!(look.count(), 0);
    assert!(!look.dot("Checkout") && !look.dot("Support"));
    assert!(look.page().contains(&"All caught up"));
}

#[test]
fn a_refused_send_stays_in_view_until_it_is_put_aside() {
    let mut s = seeded();
    let id = refused(&mut s);
    let look = proposals(&s);
    assert_eq!(look.count(), 1);
    assert!(look.dot("Checkout") && !look.dot("Support"));
    assert!(look.group(MISSED).contains(&COMMENT));
    assert!(!look.page().contains(&"All caught up"));
    assert!(card(&s, id).page().contains(&REFUSED));

    // It is still there after a restart.
    let dir = tempfile::tempdir().unwrap();
    let (mut db, empty) = Store::open(dir.path()).unwrap();
    db.commit(&empty, &s).unwrap();
    drop(db);
    let (_, mut s) = Store::open(dir.path()).unwrap();
    s.recover();
    assert_eq!(proposals(&s).count(), 1);

    s.command(press(&s, id, "Put aside")).unwrap();
    quiet(&s);
    let look = proposals(&s);
    assert!(look.group(MISSED).is_empty());
    assert!(look.group("Reviewed").contains(&"Failed"));
    let card = card(&s, id);
    assert!(card.page().contains(&"Failed") && !card.page().contains(&"Put aside"));
}

#[test]
fn trying_again_approves_the_same_text_once() {
    let mut s = seeded();
    let id = refused(&mut s);
    let before = s.proposal(id).unwrap().clone();
    let (first, second) = (press(&s, id, "Try again"), press(&s, id, "Try again"));
    s.command(first).unwrap();
    let p = s.proposal(id).unwrap();
    assert_eq!(p.status, Status::Sending);
    assert_eq!((&p.body, &p.target), (&before.body, &before.target));
    quiet(&s);
    // The second press of a double click must not send it once more.
    assert!(s.command(second).is_err());
    s.dispatched(id, Ok("Confirmed".into()));
    quiet(&s);
    assert!(
        s.command(Command::Decide {
            id,
            revision: s.proposal(id).unwrap().revision,
            approve: true
        })
        .is_err()
    );
    assert_eq!(s.proposal(id).unwrap().status, Status::Sent);
}

#[test]
fn a_refused_text_can_be_changed_and_waits_for_approval_again() {
    let mut s = seeded();
    let id = refused(&mut s);
    let revision = s.proposal(id).unwrap().revision;
    s.command(Command::Edit {
        id,
        revision,
        body: "Shorter".into(),
    })
    .unwrap();
    let p = s.proposal(id).unwrap();
    assert_eq!((p.body.as_str(), &p.status), ("Shorter", &Status::Pending));
    assert!(p.note.is_empty());
    let look = proposals(&s);
    assert_eq!(look.count(), 1);
    assert!(look.group(MISSED).is_empty());
    approve(&mut s, id);
    assert_eq!(s.proposal(id).unwrap().status, Status::Sending);
}

#[test]
fn failures_from_before_the_update_stay_quiet() {
    let mut s = seeded();
    let id = refused(&mut s);
    // The record as the version before wrote it.
    let mut old = serde_json::to_value(s.proposal(id).unwrap()).unwrap();
    old.as_object_mut().unwrap().remove("undelivered");
    s.proposals[0] = serde_json::from_value(old).unwrap();
    quiet(&s);
    assert!(proposals(&s).group("Reviewed").contains(&COMMENT));
}

#[test]
fn only_sends_that_failed_count() {
    // Lookups and tool runs go back to the agent.
    for change in [
        Change::Read("search".into()),
        Change::Tool("Bash".into()),
        Change::Tool("mcp:notes".into()),
    ] {
        let mut s = seeded();
        let id = s.propose(Proposal {
            stream: 1,
            change,
            status: Status::Sending,
            ..Default::default()
        });
        s.dispatched(id, Err("No answer".into()));
        assert_eq!(s.proposal(id).unwrap().status, Status::Failed);
        quiet(&s);
    }
    // An outdated draft comes back as a new one.
    let mut s = seeded();
    let id = action(&mut s);
    approve(&mut s, id);
    s.dispatched(id, Err(providers::outdated("The ticket was closed")));
    assert_eq!(s.proposal(id).unwrap().status, Status::Superseded);
    quiet(&s);
}

#[test]
fn a_push_that_failed_counts_and_can_only_be_sent_as_reviewed() {
    let mut s = seeded();
    s.streams[0].folders = vec!["/work/app".into()];
    let payload = |new: &str| serde_json::json!({"commit_request":{"folder":"/work/app","remote":"https://example.com/a.git","branch":"fix","new":new,"why_now":"Ready"}});
    let id = s.propose(Proposal {
        stream: 1,
        change: Change::Push,
        payload: payload("c0ffee"),
        body: "Push one commit".into(),
        ..Default::default()
    });
    approve(&mut s, id);
    s.dispatched(id, Err("Git rejected the push".into()));
    let look = proposals(&s);
    assert_eq!(look.count(), 1);
    assert!(look.dot("Checkout") && look.group(MISSED).contains(&"Push to origin"));
    assert!(!card(&s, id).page().contains(&"Edit"));
    let edit = Command::Edit {
        id,
        revision: s.proposal(id).unwrap().revision,
        body: "Other".into(),
    };
    assert!(s.command(edit).is_err());
    s.command(press(&s, id, "Try again")).unwrap();
    let p = s.proposal(id).unwrap();
    assert_eq!(
        (&p.status, &p.payload),
        (&Status::Sending, &payload("c0ffee"))
    );

    // A newer push to the same branch takes its place.
    s.dispatched(id, Err("Git rejected the push".into()));
    assert_eq!(proposals(&s).count(), 1);
    let next = s.propose(Proposal {
        stream: 1,
        change: Change::Push,
        payload: payload("decade"),
        ..Default::default()
    });
    assert_eq!(proposals(&s).count(), 1);
    s.command(press(&s, next, "Reject")).unwrap();
    quiet(&s);
}

/// Nobody knows whether the first push arrived. Only its own branch has to wait for that.
#[test]
fn an_unconfirmed_push_holds_back_only_its_branch() {
    let lead = |branch: &str| serde_json::json!({"commit_request":{"folder":"/work/app","remote":"https://example.com/a.git","branch":branch,"new":"decade","why_now":"Ready"}});
    let reviewed = |branch: &str| serde_json::json!({"origin":"https://example.com/a.git","branch":branch,"additions":[]});
    let push = |s: &mut State, payload| {
        s.propose(Proposal {
            stream: 1,
            change: Change::Push,
            payload,
            ..Default::default()
        })
    };
    for first in [lead("fix"), reviewed("fix")] {
        let mut s = seeded();
        s.streams[0].folders = vec!["/work/app".into()];
        s.settings.tools.insert("Edit".into(), Policy::Ask);
        let id = push(&mut s, first);
        approve(&mut s, id);
        s.dispatched(id, Err("Unknown: timeout".into()));
        assert_eq!(s.proposal(id).unwrap().status, Status::Unknown);
        for (payload, free) in [
            (lead("fix"), false),
            (reviewed("fix"), false),
            (lead("docs"), true),
            (reviewed("docs"), true),
        ] {
            let id = push(&mut s, payload.clone());
            let revision = s.proposal(id).unwrap().revision;
            assert_eq!(
                s.clone().decide(id, revision, true).is_ok(),
                free,
                "{payload}"
            );
        }
    }
}

#[test]
fn a_push_from_another_workstream_does_not_settle_a_failed_one() {
    let mut s = seeded();
    for w in &mut s.streams {
        w.folders = vec!["/work/app".into()];
    }
    let push = |stream, new: &str| Proposal {
        stream,
        change: Change::Push,
        payload: serde_json::json!({"commit_request":{"folder":"/work/app","remote":"https://example.com/a.git","branch":"main","new":new,"why_now":"Ready"}}),
        ..Default::default()
    };
    let id = s.propose(push(1, "c0ffee"));
    approve(&mut s, id);
    s.dispatched(id, Err("Git rejected the push".into()));
    let other = s.propose(push(2, "decade"));
    let look = proposals(&s);
    assert_eq!(look.count(), 2);
    assert!(look.dot("Checkout") && look.dot("Support"));
    s.command(press(&s, other, "Reject")).unwrap();
    let look = proposals(&s);
    assert_eq!(look.count(), 1);
    assert!(look.dot("Checkout") && !look.dot("Support"));

    // Nor does it take the choice to try again. Git refuses the one that comes too late.
    let other = s.propose(push(2, "facade"));
    approve(&mut s, other);
    s.dispatched(other, Ok("Confirmed facade on refs/heads/main".into()));
    s.command(press(&s, id, "Try again")).unwrap();
    assert_eq!(s.proposal(id).unwrap().status, Status::Sending);
}

#[test]
fn the_same_text_proposed_again_replaces_the_failed_card() {
    let mut s = seeded();
    let old = refused(&mut s);
    let again = Action {
        event: 4,
        kind: "change.comment".into(),
        body: "Draft".into(),
        ..Default::default()
    };
    // Another text doesn't, nor does another workstream.
    for (stream, body) in [(1, "Shorter"), (2, "Draft")] {
        let (mut s, body) = (s.clone(), body.into());
        let other = Action {
            body,
            ..again.clone()
        };
        s.suggest_action(stream, other, false, false).unwrap();
        assert_ne!(s.proposals.last().unwrap().id, old);
        assert!(proposals(&s).group(MISSED).contains(&COMMENT));
    }
    s.suggest_action(1, again, false, false).unwrap();
    let new = s.proposals.last().unwrap().id;
    let look = proposals(&s);
    assert_eq!(look.count(), 1);
    assert!(look.group(MISSED).is_empty());
    // Both could reach the service otherwise.
    approve(&mut s, new);
    let retry = Command::Decide {
        id: old,
        revision: s.proposal(old).unwrap().revision,
        approve: true,
    };
    assert!(s.clone().command(retry).is_err());
    assert_eq!(s.proposal(old).unwrap().status, Status::Failed);
    s.dispatched(new, Ok("Confirmed".into()));
    quiet(&s);
}

#[test]
fn archiving_settles_a_failure_but_not_one_that_follows() {
    let mut s = seeded();
    refused(&mut s);
    s.command(Command::Archive(1)).unwrap();
    quiet(&s);

    // Approved, and archived before the service had answered.
    let mut s = seeded();
    let id = action(&mut s);
    approve(&mut s, id);
    s.command(Command::Archive(1)).unwrap();
    s.dispatched(id, Err("Workstream archived".into()));
    assert_eq!(proposals(&s).count(), 1);
    let card = card(&s, id);
    assert!(card.page().contains(&"Put aside") && !card.page().contains(&"Try again"));
    s.command(press(&s, id, "Put aside")).unwrap();
    quiet(&s);
}

#[test]
fn an_unconfirmed_send_can_be_sent_again_only_once_it_is_known_to_be_missing() {
    let mut s = seeded();
    let id = action(&mut s);
    approve(&mut s, id);
    s.dispatched(id, Err("Unknown: timeout".into()));
    assert_eq!(proposals(&s).count(), 1);
    assert!(!card(&s, id).page().contains(&"Try again"));
    s.command(press(&s, id, "Verified not sent")).unwrap();
    // You have just looked at it, so it no longer waits for you.
    quiet(&s);
    let mut confirmed = s.clone();
    s.command(press(&s, id, "Try again")).unwrap();
    assert_eq!(s.proposal(id).unwrap().status, Status::Sending);

    // The version before kept a late confirmation without showing it.
    confirmed.proposals[0].payload["wire"]["outcome"]["status"] = "succeeded".into();
    for button in ["Try again", "Edit"] {
        let command = if button == "Edit" {
            Command::Edit {
                id,
                revision: confirmed.proposal(id).unwrap().revision,
                body: "Other".into(),
            }
        } else {
            press(&confirmed, id, button)
        };
        assert_eq!(
            confirmed.clone().command(command).unwrap_err(),
            "The bridge confirmed that this was sent."
        );
    }
}

// ---- Questions ----

fn session() -> Option<LeadSession> {
    Some(LeadSession {
        id: uuid::Uuid::new_v4(),
        through: 1,
    })
}

fn lead_asks(s: &mut State, stream: Id, question: &str) -> Id {
    let t = s
        .queue(stream, "Lead", "Look into it".into(), vec![])
        .clone();
    s.ask(&t, question.into(), vec![], None).unwrap()
}

/// A subagent that asked and ended its turn.
fn subagent_asks(s: &mut State, stream: Id, question: &str) -> Id {
    let t = s.queue(stream, "Subagent", "Review it".into(), vec![]);
    t.label = "Reviewer".into();
    t.session = session();
    let t = t.clone();
    s.ask(&t, question.into(), vec![], None).unwrap();
    let row = s.tasks.last_mut().unwrap();
    row.status = "Completed".into();
    row.id
}

fn say(s: &mut State, stream: Id, text: &str) {
    s.command(Command::Send {
        stream,
        text: text.into(),
        events: vec![],
    })
    .unwrap();
}

#[test]
fn a_question_waits_through_messages_until_it_is_closed() {
    let mut s = seeded();
    s.streams[0].lead_session = session();
    let first = lead_asks(&mut s, 1, "Reply now or wait?\n• Reply now \n• Wait ");
    let look = proposals(&s);
    assert_eq!(look.count(), 1);
    assert!(look.dot("Checkout") && !look.dot("Support"));
    assert!(!look.page().contains(&"All caught up"));
    let rows = look.group("Questions");
    assert_eq!(rows[0], "Reply now or wait?");
    assert!(rows[2].contains("Checkout"), "{rows:?}");
    assert!(
        open(&s, "Reply now or wait?")
            .page()
            .contains(&"Answer Lead…")
    );

    // No message answers it, whoever it is from, nor does another question.
    say(&mut s, 2, "Start with the release");
    s.message(1, "Lead", "I'll wait for you.".into(), vec![], None);
    say(&mut s, 1, "By the way, Priya is on holiday");
    say(&mut s, 1, "/compact");
    let second = lead_asks(&mut s, 1, "Which branch?");
    let look = proposals(&s);
    assert_eq!(look.count(), 2);
    let rows = look.group("Questions");
    assert!(rows.contains(&"Reply now or wait?") && rows.contains(&"Which branch?"));

    s.close_question(1, first, Asked::Answered).unwrap();
    let look = proposals(&s);
    assert_eq!(look.count(), 1);
    assert_eq!(look.group("Questions")[0], "Which branch?");
    let why = Asked::Withdrawn("The release is out".into());
    s.close_question(1, second, why).unwrap();
    quiet(&s);
}

#[test]
fn a_subagents_question_opens_its_follow_up() {
    let mut s = seeded();
    s.message(1, "You", "Let's go".into(), vec![], None);
    let id = subagent_asks(&mut s, 1, "Which branch?");
    // Later work pushes it far down the list of agents.
    for _ in 0..40 {
        s.queue(1, "Lead", "Later".into(), vec![]).status = "Completed".into();
    }
    let look = proposals(&s);
    assert_eq!(look.count(), 1);
    assert!(look.dot("Checkout"));
    let rows = look.group("Questions");
    assert_eq!(rows[0], "Which branch?");
    assert!(rows[2].contains("Reviewer"), "{rows:?}");
    let agents = open(&s, "Which branch?");
    assert!(agents.visible("Follow up with this subagent"));

    s.command(Command::Continue(id, "The release branch".into()))
        .unwrap();
    quiet(&s);
}

#[test]
fn a_question_is_shown_once_it_can_be_answered() {
    let mut s = seeded();
    let id = subagent_asks(&mut s, 1, "Which branch?");
    let row = s.tasks.last_mut().unwrap();
    row.status = "Running".into();
    quiet(&s);
    let row = s.tasks.last_mut().unwrap();
    row.status = "Completed".into();
    assert_eq!(proposals(&s).count(), 1);
    // The same session went on, for example with a bridge's answer.
    let next = s.tasks.last().unwrap().session.clone();
    s.queue(1, "Subagent", "Go on".into(), vec![]).session = next;
    quiet(&s);
    assert!(s.tasks.iter().any(|t| t.id == id && t.question.is_some()));
}

#[test]
fn an_answer_to_a_subagent_closes_only_its_own_question() {
    let mut s = seeded();
    s.streams[0].lead_session = session();
    let one = subagent_asks(&mut s, 1, "Which branch?");
    subagent_asks(&mut s, 1, "Which folder?");
    lead_asks(&mut s, 1, "Reply now or wait?");
    assert_eq!(proposals(&s).count(), 3);
    s.command(Command::Continue(one, "The release branch".into()))
        .unwrap();
    let look = proposals(&s);
    assert_eq!(look.count(), 2);
    assert!(look.page().contains(&"Which folder?"));
    say(&mut s, 1, "Wait, and use the shared folder");
    assert_eq!(proposals(&s).count(), 2);
}

#[test]
fn closed_and_archived_questions_stay_quiet() {
    let mut s = seeded();
    let id = lead_asks(&mut s, 1, "Reply now or wait?");
    s.close_question(1, id, Asked::Answered).unwrap();
    lead_asks(&mut s, 1, "And now?");
    subagent_asks(&mut s, 1, "Which folder?");
    let dir = tempfile::tempdir().unwrap();
    let (mut db, empty) = Store::open(dir.path()).unwrap();
    db.commit(&empty, &s).unwrap();
    drop(db);
    let (_, mut s) = Store::open(dir.path()).unwrap();
    s.recover();
    assert_eq!(proposals(&s).count(), 2);
    s.command(Command::Archive(1)).unwrap();
    quiet(&s);
}

// A stand-in for Claude Code: "call {…}" uses one of Armageddon's own tools, over the
// relay that a real session gets.
const CALLS: &str = r##"#!/usr/bin/env python3
import json,os,sys,pathlib,subprocess
args=sys.argv
def arg(key):return args[args.index(key)+1]
def send(**r):print(json.dumps(r),flush=True)
sid=arg("--resume") if "--resume" in args else arg("--session-id")
data=json.loads(json.loads(sys.stdin.readline())["message"]["content"].splitlines()[-2])
task=data["task"]
send(type="system",subtype="init",session_id=sid,model="test-model")
if task.startswith("call "):
    server=json.loads(pathlib.Path(arg("--mcp-config")).read_text())["mcpServers"]["armageddon"]
    relay=subprocess.Popen([sys.executable,"-c",'''
import sys,socket,os
s=socket.socket(socket.AF_UNIX)
s.connect(sys.argv[1])
s.sendall((os.environ["RUN_SECRET"]+"\\n").encode())
stream=s.makefile('rb')
for line in sys.stdin:
 s.sendall(line.encode())
 print(stream.readline().decode(),end='',flush=True)
''',server["args"][-1]],env={"RUN_SECRET":next(iter(server["env"].values()))},stdin=subprocess.PIPE,stdout=subprocess.PIPE,text=True)
    def rpc(i,method,**params):
        print(json.dumps(dict(jsonrpc="2.0",id=i,method=method,params=params)),file=relay.stdin,flush=True)
        return json.loads(relay.stdout.readline())["result"]
    rpc(1,"initialize",protocolVersion="2025-03-26",capabilities={},clientInfo={"name":"mock","version":"1"})
    call=json.loads(task[5:])
    answer=rpc(2,"tools/call",name=call["tool"],arguments=call["arguments"])
    assert not answer.get("isError"),answer
    relay.stdin.close(); relay.wait()
send(type="result",subtype="success",session_id=sid,is_error=False,result="Done",total_cost_usd=0.01,usage={"output_tokens":1})
"##;

#[test]
fn questions_asked_with_the_real_tool_show_until_they_are_answered() {
    if !isolated_cli(
        "backend::tests::notices::questions_asked_with_the_real_tool_show_until_they_are_answered",
        CALLS,
        "",
    ) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (backend, _) = Backend::open(Context::default(), dir.path()).unwrap();
    let submit = |c| assert!(backend.submit(c).is_ok());
    let tell = |text: String| {
        submit(Command::Send {
            stream: 1,
            text,
            events: vec![],
        })
    };
    let call = |tool: &str, arguments: serde_json::Value| {
        format!(
            "call {}",
            serde_json::json!({"tool":tool,"arguments":arguments})
        )
    };
    // The window shows the setup of a new profile until then.
    submit(Command::Setup(crate::setup::Move::Skip));
    submit(Command::Create {
        name: "Release".into(),
        first: String::new(),
        group: String::new(),
    });
    tell(call(
        "ask_user",
        serde_json::json!({"question":"Reply now or wait?","choices":[{"title":"Reply now"},{"title":"Wait"}]}),
    ));
    let view = wait_for(&backend, |s| {
        s.tasks.iter().any(|t| terminal(&t.status)) && s.messages.len() > 1
    });
    let look = proposals(&view);
    assert_eq!(look.count(), 1);
    assert!(look.dot("Release"));
    assert_eq!(look.group("Questions")[0], "Reply now or wait?");
    let choices = view.questions(1)[0].choices();
    assert!(choices.len() == 2 && choices[1].title == "Wait");

    // The Lead changes it and then closes it, by the numbers that it was given.
    let first = view.questions(1)[0].id;
    let ended = |s: &State, n| s.tasks.len() == n && s.tasks.iter().all(|t| terminal(&t.status));
    tell(call(
        "ask_user",
        serde_json::json!({"question":"Reply today?","replaces":first}),
    ));
    let view = wait_for(&backend, |s| ended(s, 2));
    let look = proposals(&view);
    assert_eq!(look.count(), 1);
    assert_eq!(look.group("Questions")[0], "Reply today?");
    tell(call(
        "withdraw_question",
        serde_json::json!({"question_id":view.questions(1)[0].id,"reason":"Priya found it"}),
    ));
    let view = wait_for(&backend, |s| ended(s, 3));
    quiet(&view);

    // It starts a subagent, which asks something itself.
    let question = call("ask_user", serde_json::json!({"question":"Which branch?"}));
    tell(call(
        "spawn_subagent",
        serde_json::json!({"label":"Reviewer","task":question,"capability":"read_only"}),
    ));
    let view = wait_for(&backend, |s| {
        s.tasks
            .iter()
            .any(|t| t.question.is_some() && terminal(&t.status))
    });
    let look = proposals(&view);
    assert_eq!(look.count(), 1);
    let rows = look.group("Questions");
    assert_eq!(rows[0], "Which branch?");
    assert!(rows[2].contains("Release") && rows[2].contains("Reviewer"));
    let child = view.tasks.iter().find(|t| t.question.is_some()).unwrap().id;
    submit(Command::Continue(child, "The release branch".into()));
    let view = wait_for(&backend, |s| {
        s.messages
            .iter()
            .any(|m| m.text.contains("The release branch"))
    });
    assert_eq!(proposals(&view).count(), 0);
}
