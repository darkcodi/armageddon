//! What an agent was told counts for its drafts, also in its later turns. Here a stand-in for
//! Claude Code has the sessions, and each test has a process of its own.
use super::{lab::*, *};
use crate::backend::tests::isolated_cli;

const MR: &str = "gitlab:mr:pay/api!118";

/// Somebody pushes to !118, and the app finds it.
fn pushed(lab: &mut Lab, number: u32) -> String {
    let sha = format!("{number:040x}");
    lab.world.lock().unwrap().commit(118, &sha);
    let more = json!({"title": "New commits", "fields": {"head_sha": sha}});
    let id = format!("gitlab:version:pay/api!118:{number}");
    lab.push(
        lab.gitlab,
        vec![occurrence(&id, "change.updated", MR, more)],
    );
    sha
}
fn approved(lab: &Lab) -> Vec<String> {
    let world = lab.world.lock().unwrap();
    let posts = world.posts.iter().map(|(path, body)| {
        assert_eq!(path, "projects/3/merge_requests/118/approve");
        body["sha"].as_str().unwrap().to_owned()
    });
    posts.collect()
}

/// It looks at the changes, the app is started again, and it goes on from there.
#[test]
fn a_session_knows_what_it_has_looked_at_after_a_restart() {
    if !child("told::a_session_knows_what_it_has_looked_at_after_a_restart") {
        return;
    }
    for role in ["Lead", "Subagent"] {
        let _ = std::fs::remove_file(home().join("notes"));
        let mut lab = Lab::new(World::review());
        let gl = lab.gitlab;
        lab.link("gitlab:note:pay/api!118:902");
        lab.permit_lookups(Policy::Always);
        lab.permit(gl, "change.approve", Policy::Always);
        lab.plan(&format!(
            r##"
if not first: return
note(role, sid)
if data["task"] == "Start": note("spawned", call("spawn_subagent", label="Look", task="Approve", capability="read_only"))
if data["task"] == "Look": note("look", read({gl}, "object", item="{MR}"))
if data["task"] == "Approve": note("draft", draft({gl}, "change.approve", item="{MR}"))
"##
        ));
        if role == "Subagent" {
            lab.say("Start");
            lab.settle(|_| None);
        }
        // The next turn of the same session.
        let next = |lab: &mut Lab, text: &str| {
            let tasks = lab.app.state.tasks.iter();
            let last = tasks.rev().find(|t| t.role == "Subagent");
            match last.map(|t| t.id) {
                Some(id) => {
                    let go_on = Command::Continue(id, text.into());
                    let done = lab.app.change(|s| s.command(go_on));
                    assert!(done, "{}", lab.app.state.notice);
                }
                None => lab.say(text),
            }
            assert_eq!(lab.settle(|_| None), []);
            lab.last("draft")
        };
        let why = next(&mut lab, "Approve");
        assert!(why.contains("Look at the changes first"), "{role}: {why}");
        next(&mut lab, "Look");
        lab.restart();
        let said = next(&mut lab, "Approve");
        assert_eq!(approved(&lab), [SHA], "{role}: {said}");

        // Nobody tells it that there is something new.
        let sha = pushed(&mut lab, 13);
        lab.restart();
        let why = next(&mut lab, "Approve");
        assert!(why.contains("has new commits"), "{role}: {why}");
        next(&mut lab, "Look");
        let said = next(&mut lab, "Approve");
        assert_eq!(approved(&lab), [SHA, &sha], "{role}: {said}");

        // Compaction gives it nothing new to read.
        pushed(&mut lab, 14);
        lab.link("gitlab:version:pay/api!118:14");
        next(&mut lab, "/compact");
        let last = lab.app.state.tasks.last().unwrap();
        assert!(last.compact && last.told.is_empty(), "{:?}", last.told);
        let mut sessions = lab.notes(role);
        sessions.dedup();
        assert_eq!(sessions.len(), 1, "{role}: {sessions:?}");
    }
}

/// The Lead delegates the look and goes by the report, at once or after another start of the app.
#[test]
fn a_lead_approves_what_its_subagent_has_reported() {
    if !child("told::a_lead_approves_what_its_subagent_has_reported") {
        return;
    }
    let mut lab = Lab::new(World::review());
    let gl = lab.gitlab;
    lab.link("gitlab:note:pay/api!118:902");
    lab.permit_lookups(Policy::Always);
    lab.permit(gl, "change.approve", Policy::Always);
    lab.plan(&format!(
        r##"
task = data["task"]
if role == "Subagent":
    if first: note("look", read({gl}, "object", item="{MR}"))
elif task in ("Review and approve", "Review"): call("spawn_subagent", label=task, task="Review", capability="read_only")
elif "\nReview ·" not in task: note("draft", draft({gl}, "change.approve", item="{MR}"))
"##
    ));
    lab.say("Review and approve");
    assert_eq!(lab.settle(|_| None), []);
    assert_eq!(approved(&lab), [SHA], "{}", lab.last("draft"));

    let sha = pushed(&mut lab, 13);
    lab.say("Review");
    assert_eq!(lab.settle(|_| None), []);
    assert_eq!((lab.notes("look").len(), approved(&lab).len()), (2, 1));
    lab.restart();
    lab.say("Approve");
    assert_eq!(lab.settle(|_| None), []);
    assert_eq!(approved(&lab), [SHA, &sha], "{}", lab.last("draft"));
}

/// A turn has only the newest events. What the agent finds beyond those tells it as much, also
/// when you have turned the lookups off.
#[test]
fn an_agent_knows_the_events_that_it_has_found() {
    if !child("told::an_agent_knows_the_events_that_it_has_found") {
        return;
    }
    let mut world = World::review();
    world.mr(120, 42, &[], "Fix login", 90);
    world.note(120, 870, 19, 95, "Is the limit right?");
    let mut lab = Lab::new(world);
    let gl = lab.gitlab;
    let old = lab.link("gitlab:note:pay/api!120:870");
    let rows = (0..12).map(|n| {
        let more = json!({"text": format!("Comment {n}"), "fields": {"head_sha": SHA}});
        occurrence(
            &format!("gitlab:note:pay/api!118:{}", 910 + n),
            "change.commented",
            MR,
            more,
        )
    });
    lab.push(gl, rows.collect());
    for n in 0..12 {
        lab.link(&format!("gitlab:note:pay/api!118:{}", 910 + n));
    }
    lab.plan(&format!(
        r##"
if data["task"] != "Answer": return
assert all(e["id"] != {old} for e in data["events"])
def answer(body): return draft({gl}, "change.comment", event={old}, body=body)
if role == "Lead":
    note("early", answer("It is"))
    note("found", call("events_search", query="is the limit"))
    note("draft", answer("It is"))
    note("spawned", call("spawn_subagent", label="Look", task="Answer", capability="read_only"))
else:
    note("early", answer("Ten a minute"))
    note("found", call("events_get", events=[dict(bridge="connection-{gl}", id="gitlab:event:{old}")]))
    note("draft", answer("Ten a minute"))
"##
    ));
    for off in [false, true] {
        if off {
            lab.permit_lookups(Policy::Never);
        }
        lab.app.change(|s| {
            // Another session, which hasn't found anything yet.
            s.streams[0].lead_session = None;
            Ok(())
        });
        lab.say("Answer");
        let cards = lab.settle(|_| Some(false));
        assert_eq!(cards.len(), 2, "{:?}", lab.notes("draft"));
        assert!(cards.iter().all(|p| p.target.ends_with(SHA)));
        let early = lab.notes("early");
        let how = [
            "Look it up with object",
            "Find its events with events_search",
        ];
        for why in &early[early.len() - 2..] {
            assert!(why.contains(how[usize::from(off)]), "{why}");
        }
    }
}

/// A Lead that works on selected files proposes with its answer, so it gets no refusal. It hears
/// of it in another turn.
#[test]
fn a_lead_with_selected_files_has_to_look_too() {
    if !isolated_cli(
        "backend::protocol::tests::told::a_lead_with_selected_files_has_to_look_too",
        r##"#!/usr/bin/env python3
import json, pathlib, sys
args, data = sys.argv, json.loads(sys.stdin.read())
sid = args[args.index("--resume" if "--resume" in args else "--session-id") + 1]
ask, out = data["task"], dict(text="Done", actions=[], reads=[], updates=[], guidelines=[], tasks=[], withdrawals=[], archive=False)
event = data["events"][0]["id"]
if ask.startswith("Review the outdated"): out["reads"] = [dict(event=event, kind="object", body="")]
elif ask == "Approve" or "bridge_results" in data: out["actions"] = [dict(event=event, kind="change.approve", body="approve", depends_on=[])]
with open(pathlib.Path.home() / "notes", "a") as f:
    f.write(json.dumps(["turn", [sid, ask, [p["reason"] for p in data["proposals"]]]]) + "\n")
print(json.dumps(dict(type="system", subtype="init", session_id=sid, tools=["StructuredOutput"], mcp_servers=[])), flush=True)
print(json.dumps(dict(type="result", subtype="success", is_error=False, session_id=sid, structured_output=out)))
"##,
        "",
    ) {
        return;
    }
    let mut lab = Lab::new(World::review());
    let gl = lab.gitlab;
    lab.link("gitlab:note:pay/api!118:902");
    lab.permit_lookups(Policy::Always);
    lab.permit(gl, "change.approve", Policy::Always);
    assert!(lab.app.change(|s| {
        s.streams[0].files = vec!["src/client.rs".into()];
        s.settings.tools.insert("Read".into(), Policy::Never);
        Ok(())
    }));
    for number in [0, 13] {
        let sha = match number {
            0 => SHA.to_owned(),
            n => pushed(&mut lab, n),
        };
        let before = lab.notes("turn").len();
        lab.say("Approve");
        // It replaces one that you didn't see, so it waits at any permission.
        let cards = lab.settle(|_| None);
        let turns = lab.notes("turn").split_off(before);
        assert_eq!(turns.len(), 3, "{turns:#?} {:?}", lab.app.state.tasks);
        let why = match number {
            0 => "No agent has looked at this commit.",
            _ => "The merge request has new commits.",
        };
        assert!(turns[1].contains(why), "{turns:#?}");
        assert_eq!(cards.len(), 1, "{turns:#?}");
        assert!(cards[0].target.ends_with(&sha));
        let sent = approved(&lab).len();
        lab.decide(&cards[0], false);

        // It has looked now, and the session remembers it.
        lab.say("Approve");
        assert_eq!(lab.settle(|_| None), []);
        assert_eq!(approved(&lab)[sent..], [sha]);
    }
    let mut sessions = lab.notes("turn");
    sessions.iter_mut().for_each(|t| t.truncate(38));
    sessions.dedup();
    assert_eq!(sessions.len(), 1, "{sessions:?}");
}
