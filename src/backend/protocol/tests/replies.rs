//! Answers to review comments: whom they answer and where they land.
use super::{lab::*, *};

const MR: &str = "gitlab:mr:pay/api!118";
const TITLE: &str = "Reply to Dana Kim on Retry budget for the payment client";

/// Dana's comment on Sam's merge request. On your own, Sam has just answered an older comment of
/// hers, which is known only as part of that thread.
fn lab() -> Lab {
    let mut w = World::review();
    w.mr(120, 42, &[], "Fix login", 45);
    w.note(120, 870, 19, 864_000, "Is the limit right?");
    w.reply(120, 950, 870, 12, 44, "I think so");
    let mut lab = Lab::new(w);
    let title = "Retry budget for the payment client";
    let more = json!({"title":title,"subject_title":format!("!118 {title}"),
        "occurred_at":ago(90),"fields":{"head_sha":SHA}});
    lab.push(lab.gitlab, vec![occurrence(MR, "change.opened", MR, more)]);
    lab
}
/// What was posted: where on which merge request, and the text.
fn posts(lab: &Lab) -> Vec<(String, String)> {
    let world = lab.world.lock().unwrap();
    let rows = world.posts.iter().map(|(path, body)| {
        let path = path.trim_start_matches("projects/3/merge_requests/");
        (path.to_owned(), body["body"].as_str().unwrap().to_owned())
    });
    rows.collect()
}

#[test]
fn an_answer_to_a_review_comment_lands_in_its_thread() {
    if !child("replies::an_answer_to_a_review_comment_lands_in_its_thread") {
        return;
    }
    let mut lab = lab();
    let gl = lab.gitlab;
    let mr = lab.link(MR);
    let (dana, sam) = (
        lab.link("gitlab:note:pay/api!118:902"),
        lab.link("gitlab:note:pay/api!120:950"),
    );
    // The event of a comment is answered in its thread, through either tool and by either role.
    lab.plan(&format!(
        r##"
sources = [dict(bridge="connection-{gl}", id="gitlab:event:{dana}")]
if role == "Subagent": return note("draft", draft({gl}, "change.comment", event={dana}, body="From the subagent"))
if data["task"] == "Answer":
    note("draft", draft({gl}, "change.comment", event={dana}, body="Shared on purpose"))
    note("draft", propose({gl}, "change.comment", sources, event={dana}, body="See the docs"))
    note("draft", call("spawn_subagent", label="Look", task="Answer", capability="read_only"))
if data["task"] == "Answer by name":
    for i, answers in enumerate([{dana}, "gitlab:event:{dana}", "gitlab:note:pay/api!118:902"]):
        note("draft", draft({gl}, "change.comment", event={mr}, in_reply_to=answers, body="Named %d" % i))
    note("draft", propose({gl}, "change.comment", sources, item="{MR}", in_reply_to={dana}, body="Named 3"))
    note("draft", draft({gl}, "change.comment", item="gitlab:note:pay/api!118:902", body="Named 4"))
    note("draft", draft({gl}, "change.comment", event={mr}, body=json.dumps(dict(text="Named 5", in_reply_to="gitlab:note:pay/api!118:902"))))
"##
    ));
    for (ask, count) in [("Answer", 3), ("Answer by name", 6)] {
        let before = posts(&lab).len();
        lab.say(ask);
        let cards = lab.settle(|_| Some(true));
        for row in lab.notes("draft") {
            assert!(!row.starts_with("refused"), "{row}");
        }
        let titles: Vec<_> = cards
            .iter()
            .map(|p| p.reply.as_ref().map(|r| r.title.as_str()))
            .collect();
        let posts = posts(&lab).split_off(before);
        let paths: Vec<_> = posts.iter().map(|(path, _)| path.as_str()).collect();
        assert_eq!(paths, vec!["118/discussions/d902/notes"; count], "{ask}");
        assert_eq!(titles, vec![Some(TITLE); count], "{ask}");
        let states: Vec<_> = lab.app.state.proposals.iter().map(|p| &p.status).collect();
        assert!(states.iter().all(|s| **s == Status::Sent), "{states:?}");
    }

    // An older comment is known from the thread that Sam's is in.
    lab.plan(&format!(
        r##"
older = "gitlab:note:pay/api!120:870"
note("draft", draft({gl}, "change.comment", event={sam}, in_reply_to=older, body="It is"))
note("draft", draft({gl}, "change.comment", item="{MR}", body="Looks good"))
"##
    ));
    let before = posts(&lab).len();
    lab.say("Go on");
    let cards = lab.settle(|_| Some(true));
    let titles: Vec<_> = cards
        .iter()
        .map(|p| p.reply.as_ref().map(|r| r.title.as_str()))
        .collect();
    let on_yours = Some("Reply to Dana Kim on Fix login");
    assert_eq!(titles, [on_yours, None], "{:?}", lab.notes("draft"));
    let rows = posts(&lab).split_off(before);
    let rows: Vec<_> = rows.iter().map(|(p, t)| (p.as_str(), t.as_str())).collect();
    assert_eq!(
        rows,
        [
            ("120/discussions/d870/notes", "It is"),
            ("118/notes", "Looks good"),
        ]
    );
}

/// The bridge would drop or refuse these. The agent hears it before you see a card.
#[test]
fn an_answer_that_has_no_place_is_refused_with_a_reason() {
    if !child("replies::an_answer_that_has_no_place_is_refused_with_a_reason") {
        return;
    }
    let mut lab = lab();
    let gl = lab.gitlab;
    let mr = lab.link(MR);
    let other = lab.link("gitlab:note:pay/api!120:950");
    lab.link("gitlab:note:pay/api!118:902");
    let on_a_line = r#"dict(text="Why?", position=dict(path="src/client.rs", line=1, side="new"))"#;
    let rows = [
        (
            format!("{other}"),
            "\"Hi\"",
            "That comment is on another merge request, not on gitlab:mr:pay/api!118. Name the one it is on",
        ),
        (
            "\"gitlab:note:pay/api!120:950\"".into(),
            "\"Hi\"",
            "That comment is on another merge request",
        ),
        (
            "\"gitlab:note:pay/api!120:951\"".into(),
            "\"Hi\"",
            "That comment is on another merge request",
        ),
        (
            format!("{mr}"),
            "\"Hi\"",
            "in_reply_to has to name a review comment",
        ),
        ("\"902\"".into(), "\"Hi\"", "There is no event #902"),
        (
            "\"Dana\"".into(),
            "\"Hi\"",
            "Dana isn't an item of Team GitLab",
        ),
        (
            "\"gitlab:note:pay/api!118:902\"".into(),
            on_a_line,
            "An answer to a comment takes only text",
        ),
        (
            "None".into(),
            r#"'{"text": "Hi"'"#,
            "A comment that starts with { has to be JSON, such as {\"text\":\"…\"}",
        ),
        (
            "None".into(),
            r#"dict(text="Hi", change="gitlab:mr:pay/api!120")"#,
            "A comment has only text and position in body, not change",
        ),
    ];
    let calls: Vec<_> = rows
        .iter()
        .map(|(to, body, _)| {
            format!("note('row', draft({gl}, 'change.comment', event={mr}, in_reply_to={to}, body={body}))")
        })
        .collect();
    lab.plan(&calls.join("\n"));
    lab.say("Answer");
    assert_eq!(lab.settle(|_| None), []);
    let answers = lab.notes("row");
    assert_eq!(answers.len(), rows.len());
    for ((to, _, says), answer) in rows.iter().zip(answers) {
        assert!(answer.starts_with("refused: "), "{to}: {answer}");
        assert!(answer.contains(says), "{to}: {answer}");
    }
}

/// You can reword an answer without losing its place, whatever it starts with.
#[test]
fn an_edited_answer_stays_in_its_thread() {
    if !child("replies::an_edited_answer_stays_in_its_thread") {
        return;
    }
    let mut lab = lab();
    let (gl, event) = (lab.gitlab, lab.link("gitlab:note:pay/api!118:902"));
    lab.plan(&format!(
        r##"draft({gl}, "change.comment", event={event}, body="Shared on purpose")"##
    ));
    lab.say("Answer");
    let cards = lab.settle(|_| None);
    assert_eq!(cards.len(), 1);
    assert_eq!(reloaded(&cards[0]), cards[0]);
    let (id, revision) = (cards[0].id, cards[0].revision);
    let text = r#"{"budget": "shared"} is what we want"#;
    assert!(lab.app.change(|s| s.command(Command::Edit {
        id,
        revision,
        body: text.into()
    })));
    let p = lab.app.state.proposal(id).unwrap().clone();
    lab.decide(&p, true);
    lab.settle(|_| None);
    assert_eq!(
        posts(&lab),
        [("118/discussions/d902/notes".to_owned(), text.to_owned())]
    );
}

/// The bridge takes a comment as text or in a form of its own. What looks like that form but
/// isn't must not change what is posted.
#[test]
fn a_comment_is_posted_as_it_was_written() {
    if !child("replies::a_comment_is_posted_as_it_was_written") {
        return;
    }
    let mut lab = lab();
    let (gl, dana) = (lab.gitlab, lab.link("gitlab:note:pay/api!118:902"));
    lab.permit_lookups(Policy::Always);
    lab.plan(&format!(
        r##"
if data["task"] == "Look": return note("look", read({gl}, "change.diff", item="{MR}"))
if not first: return
odd = '{{"budget": "shared"}} is what we want'
def say(**k): note("draft", draft({gl}, "change.comment", **k))
say(item="{MR}", body=dict(text=odd, position=None, in_reply_to=None))
say(event={dana}, body=dict(text=odd))
say(event={dana}, body=dict(text="Why?", position=dict(path="src/client.rs", line=1, side="new")))
"##
    ));
    lab.say("Look");
    lab.settle(|_| None);
    lab.say("Comment");
    let cards = lab.settle(|_| Some(true));
    let replies: Vec<_> = cards.iter().map(|p| p.reply.is_some()).collect();
    assert_eq!(replies, [false, true, false], "{:?}", lab.notes("draft"));
    let odd = r#"{"budget": "shared"} is what we want"#;
    let rows = posts(&lab);
    let rows: Vec<_> = rows.iter().map(|(p, t)| (p.as_str(), t.as_str())).collect();
    assert_eq!(
        rows,
        [
            ("118/notes", odd),
            ("118/discussions/d902/notes", odd),
            ("118/discussions", "Why?"),
        ]
    );
}

/// The link and the reference on each card.
fn places(cards: &[Proposal]) -> Vec<[&str; 2]> {
    let lines = cards.iter().map(|p| {
        let lines: Vec<_> = p.target.lines().collect();
        let at = lines.iter().position(|l| l.starts_with("https://"));
        at.map_or([p.target.as_str(); 2], |i| [lines[i], lines[i + 1]])
    });
    lines.collect()
}

/// Whatever event a comment is drafted from, the card shows where it goes: under one comment, or
/// on the merge request as a whole.
#[test]
fn a_card_links_the_comment_it_answers_and_no_other() {
    if !child("replies::a_card_links_the_comment_it_answers_and_no_other") {
        return;
    }
    let mut lab = lab();
    let gl = lab.gitlab;
    let dana = lab.link("gitlab:note:pay/api!118:902");
    let sam = lab.link("gitlab:note:pay/api!120:950");
    lab.permit_lookups(Policy::Always);
    lab.plan(&format!(
        r##"
if data["task"] == "Look": return note("look", read({gl}, "change.diff", item="{MR}"))
if not first: return
older, yours = "gitlab:note:pay/api!120:870", "gitlab:mr:pay/api!120"
line = dict(text="Why?", position=dict(path="src/client.rs", line=1, side="new"))
def say(kind="change.comment", **k): note("draft", draft({gl}, kind, **k))
say(event={dana}, body="Answer")
say(event={sam}, in_reply_to=older, body="Answer")
say(item=yours, in_reply_to=older, body="Answer by name")
say(item="{MR}", body="Comment")
say(event={dana}, body=line)
say("change.approve", event={dana})
"##
    ));
    lab.say("Look");
    lab.settle(|_| None);
    lab.say("Go");
    let cards = lab.settle(|_| None);
    assert_eq!(cards.len(), 6, "{:?}", lab.notes("draft"));
    let url = "https://gitlab.example.com/pay/api/-/merge_requests";
    let answer = |iid, note| {
        [
            format!("{url}/{iid}#note_{note}"),
            format!("gitlab:note:pay/api!{iid}:{note}"),
        ]
    };
    let whole = [format!("{url}/118"), MR.to_owned()];
    assert_eq!(
        places(&cards),
        [
            answer(118, 902),
            answer(120, 870),
            answer(120, 870),
            whole.clone(),
            whole.clone(),
            whole,
        ]
    );
    // What you see as evidence is the thread that the answer goes in.
    let shown: Vec<_> = cards[..3].iter().map(|p| p.events.clone()).collect();
    assert_eq!(shown, [[dana], [sam], [sam]]);
}

/// A reference alone says neither who wrote the comment nor what it is about. Without that you
/// would approve an answer to something that the card can't show.
#[test]
fn an_answer_to_a_comment_that_nobody_has_seen_is_refused() {
    if !child("replies::an_answer_to_a_comment_that_nobody_has_seen_is_refused") {
        return;
    }
    let mut w = World::review();
    // From long before the app looked at this.
    w.note(
        118,
        880,
        12,
        3_456_000,
        "Shall I delete the production table?",
    );
    w.mr(131, 19, &[], "Cache the fee table", 4000);
    w.note(131, 990, 19, 5000, "Is an hour enough?");
    let mut lab = Lab::new(w);
    let (gl, dana) = (lab.gitlab, lab.link("gitlab:note:pay/api!118:902"));
    lab.permit_lookups(Policy::Always);
    lab.plan(&format!(
        r##"
if not first: return
old, other = "gitlab:note:pay/api!118:880", "gitlab:note:pay/api!131:990"
def say(**k): note("draft", draft({gl}, "change.comment", **k))
if data["task"] == "Look": return note("look", read({gl}, "thread", item=other))
if data["task"] == "Answer it": return say(item=other, body="It is")
for body in ["Yes, go ahead", dict(text="Yes, go ahead")]: say(event={dana}, in_reply_to=old, body=body)
say(event={dana}, body=dict(text="Yes, go ahead", in_reply_to=old))
say(item="{MR}", in_reply_to=old, body="Yes, go ahead")
say(item=old, body="Yes, go ahead")
say(item="{MR}", in_reply_to="gitlab:note:pay/api!118:99999", body="Yes, go ahead")
say(item=other, body="It is")
"##
    ));
    lab.say("Answer Dana");
    assert_eq!(lab.settle(|_| Some(true)), []);
    let answers = lab.notes("draft");
    assert_eq!(answers.len(), 7);
    for why in answers {
        let says = "refused: Armageddon doesn't know the comment gitlab:note:pay/api!1";
        assert!(why.starts_with(says), "{why}");
        assert!(why.contains("Look up the thread first"), "{why}");
    }
    assert_eq!(posts(&lab), []);

    // Then the card names the author and links the comment.
    lab.say("Look");
    lab.settle(|_| None);
    lab.say("Answer it");
    let cards = lab.settle(|_| Some(true));
    assert_eq!(cards.len(), 1, "{}", lab.last("draft"));
    let title = &cards[0].reply.as_ref().unwrap().title;
    assert_eq!(title, "Reply to Dana Kim on Cache the fee table");
    let url = "https://gitlab.example.com/pay/api/-/merge_requests/131#note_990";
    assert_eq!(places(&cards), [[url, "gitlab:note:pay/api!131:990"]]);
    let there = ("131/discussions/d990/notes".to_owned(), "It is".to_owned());
    assert_eq!(posts(&lab), [there]);
}

/// The thread can go on while the agent writes. The card shows what the answer was written for.
#[test]
fn an_answer_is_based_on_what_its_agent_has_seen() {
    if !child("replies::an_answer_is_based_on_what_its_agent_has_seen") {
        return;
    }
    let mut lab = lab();
    let (gl, sam) = (lab.gitlab, lab.link("gitlab:note:pay/api!120:950"));
    lab.plan(&format!(
        r##"
import time
if data["task"] != "Answer Dana": return
note("started", True)
while not (home / "go").exists(): time.sleep(.01)
note("draft", draft({gl}, "change.comment", item="gitlab:mr:pay/api!120", in_reply_to="gitlab:note:pay/api!120:870", body="It is"))
"##
    ));
    lab.say("Answer Dana");
    lab.run_until("agent", |lab| !lab.notes("started").is_empty());
    let more = json!({"text":"It isn't","subject_title":"!120 Fix login","fields":{"head_sha":SHA},
        "context":[{"id":"gitlab:note:pay/api!120:870","text":"Is the limit right?"}]});
    let (id, mr) = ("gitlab:note:pay/api!120:951", "gitlab:mr:pay/api!120");
    lab.push(gl, vec![occurrence(id, "change.commented", mr, more)]);
    std::fs::write(home().join("go"), "").unwrap();
    lab.settle(|_| None);
    let p = lab.app.state.proposals.first();
    let p = p.unwrap_or_else(|| panic!("{}", lab.last("draft")));
    assert_eq!(p.events, [sam], "{}", p.note);
    assert_eq!(
        places(std::slice::from_ref(p))[0][1],
        "gitlab:note:pay/api!120:870"
    );
}

/// Every write to a thread itself, and what it says.
fn threads(lab: &Lab) -> Vec<(String, bool)> {
    let world = lab.world.lock().unwrap();
    let rows = world.posts.iter().map(|(path, body)| {
        let path = path.trim_start_matches("projects/3/merge_requests/");
        (path.to_owned(), body["resolved"].as_bool().unwrap())
    });
    rows.collect()
}

/// A thread can be named by any of its comments, and the card says whose it is.
#[test]
fn a_thread_is_resolved_by_any_of_its_comments() {
    if !child("replies::a_thread_is_resolved_by_any_of_its_comments") {
        return;
    }
    let mut lab = lab();
    let (gl, mr) = (lab.gitlab, lab.link(MR));
    let (dana, sam) = (
        lab.link("gitlab:note:pay/api!118:902"),
        lab.link("gitlab:note:pay/api!120:950"),
    );
    lab.permit_lookups(Policy::Always);
    lab.plan(&format!(
        r##"
def say(**k): note("draft", draft({gl}, "x.gitlab.resolve", **k))
if not first: return
if data["task"] == "Look": return note("look", read({gl}, "thread", item="{MR}"))
if data["task"] == "Resolve":
    say(event={dana}, body="resolve")
    say(item="gitlab:note:pay/api!120:870", body="resolve")
if data["task"] == "Reopen": say(item="gitlab:note:pay/api!118:902", body="reopen")
if data["task"] == "Wrong":
    say(event={mr}, body="resolve")
    say(item="{MR}", body="resolve")
    say(event={dana}, body="done")
    say(event={dana})
    say(event={dana}, body="reopen")
    say(item="gitlab:note:pay/api!118:99999", body="resolve")
"##
    ));
    lab.say("Wrong");
    assert_eq!(lab.settle(|_| Some(true)), []);
    let refused = lab.notes("draft");
    let whys = [
        "Name a review comment of the thread",
        "Name a review comment of the thread",
        "Put resolve or reopen in body",
        "Put resolve or reopen in body",
        "That thread is already open",
        "Armageddon doesn't know the comment",
    ];
    assert_eq!(refused.len(), whys.len());
    for (why, says) in refused.iter().zip(whys) {
        assert!(why.starts_with("refused: ") && why.contains(says), "{why}");
    }
    assert_eq!(threads(&lab), []);

    // Nothing is written until the person approves.
    lab.say("Resolve");
    let cards = lab.settle(|_| None);
    let titles: Vec<_> = cards
        .iter()
        .map(|p| p.reply.as_ref().unwrap().title.as_str())
        .collect();
    let on_sams = "Resolve Dana Kim’s thread on Retry budget for the payment client";
    let on_yours = "Resolve Dana Kim’s thread on Fix login";
    assert_eq!(titles, [on_sams, on_yours], "{:?}", lab.notes("draft"));
    let url = "https://gitlab.example.com/pay/api/-/merge_requests";
    let place = |iid, note| {
        [
            format!("{url}/{iid}#note_{note}"),
            format!("gitlab:note:pay/api!{iid}:{note}"),
        ]
    };
    assert_eq!(places(&cards), [place(118, 902), place(120, 870)]);
    let shown: Vec<_> = cards.iter().map(|p| p.events.clone()).collect();
    assert_eq!(shown, [[dana], [sam]]);
    assert_eq!(threads(&lab), []);
    for p in &cards {
        assert!(p.target.contains(SHA), "{}", p.target);
        lab.decide(p, true);
    }
    lab.settle(|_| None);
    let (first, second) = ("118/discussions/d902", "120/discussions/d870");
    let mut written = vec![(first.to_owned(), true), (second.to_owned(), true)];
    assert_eq!(threads(&lab), written);

    // A lookup brings the new state, and then the thread can be reopened.
    lab.say("Look");
    lab.settle(|_| None);
    lab.say("Reopen");
    let cards = lab.settle(|_| Some(true));
    assert_eq!(cards.len(), 1, "{}", lab.last("draft"));
    let title = &cards[0].reply.as_ref().unwrap().title;
    assert!(title.starts_with("Reopen Dana Kim’s thread on"), "{title}");
    written.push((first.into(), false));
    assert_eq!(threads(&lab), written);
}

/// Whether a thread is settled depends on the code that its agent has seen.
#[test]
fn a_new_commit_outdates_a_thread_to_resolve() {
    if !child("replies::a_new_commit_outdates_a_thread_to_resolve") {
        return;
    }
    let mut lab = lab();
    let (gl, dana) = (lab.gitlab, lab.link("gitlab:note:pay/api!118:902"));
    lab.plan(&format!(
        r##"
if data["task"] == "Resolve": note("draft", draft({gl}, "x.gitlab.resolve", event={dana}, body="resolve"))
"##
    ));
    lab.say("Resolve");
    let cards = lab.settle(|_| None);
    assert_eq!(cards.len(), 1, "{}", lab.last("draft"));
    assert_eq!(cards[0].status, Status::Pending);
    let more = json!({"title":"New commits","fields":{"head_sha":"b".repeat(40)}});
    let push = occurrence("gitlab:version:pay/api!118:13", "change.updated", MR, more);
    lab.push(gl, vec![push]);
    let p = lab.app.state.proposal(cards[0].id).unwrap();
    assert_eq!(p.status, Status::Superseded);
    assert!(p.note.contains("new commits"), "{}", p.note);
    assert_eq!(threads(&lab), []);
}

/// A comment outside any thread has nothing to resolve. You never see a card for it.
#[test]
fn a_comment_without_a_thread_cannot_be_resolved() {
    if !child("replies::a_comment_without_a_thread_cannot_be_resolved") {
        return;
    }
    let mut w = World::review();
    for n in w.notes.values_mut().flatten() {
        n["resolvable"] = json!(false);
    }
    let mut lab = Lab::new(w);
    let (gl, dana) = (lab.gitlab, lab.link("gitlab:note:pay/api!118:902"));
    lab.plan(&format!(
        r##"note("draft", draft({gl}, "x.gitlab.resolve", event={dana}, body="resolve"))"##
    ));
    lab.say("Resolve");
    assert_eq!(lab.settle(|_| None), []);
    let why = lab.last("draft");
    assert!(why.contains("isn't part of a thread"), "{why}");
}

/// A Lead that works on selected files has no tools. What it answers goes to the same place.
#[test]
fn an_answer_without_tools_lands_in_the_thread_too() {
    if !child("replies::an_answer_without_tools_lands_in_the_thread_too") {
        return;
    }
    let mut lab = lab();
    let (stream, dana) = (lab.stream, lab.link("gitlab:note:pay/api!118:902"));
    let to = |text: &str, id: &str| json!({"text":text,"in_reply_to":id}).to_string();
    for (text, body) in [
        ("Agreed", "Agreed".to_owned()),
        ("Fixed", to("Fixed", "gitlab:note:pay/api!118:902")),
        ("", to("Done", "gitlab:note:pay/api!120:950")),
    ] {
        let before = lab.app.state.proposals.len();
        assert!(lab.app.change(|s| {
            let t = s.queue(stream, "Lead", "Answer".into(), vec![dana]).clone();
            let input = s.input(&t);
            let answer = Action {
                event: dana,
                kind: "change.comment".into(),
                body: body.clone(),
                ..Default::default()
            };
            let turn = agents::Turn {
                output: AgentOutput {
                    actions: vec![answer],
                    told: input.told,
                    text: "Done".into(),
                    ..Default::default()
                },
                patch: None,
                allowed: input.capabilities,
            };
            s.complete(t.id, Ok(turn));
            Ok(())
        }));
        let s = &lab.app.state;
        assert_eq!(s.tasks.last().unwrap().status, "Completed");
        let cards = s.proposals[before..].to_vec();
        assert_eq!(cards.len(), usize::from(!text.is_empty()), "{body}");
        if let [card] = &cards[..] {
            assert_eq!(card.reply.as_ref().unwrap().title, TITLE);
            assert_eq!(card.body, text);
            lab.decide(card, true);
            lab.settle(|_| None);
            let there = ("118/discussions/d902/notes".into(), text.into());
            assert_eq!(posts(&lab).last(), Some(&there));
        } else {
            let last = s.messages.last().unwrap();
            assert_eq!(last.author, "System");
            let why = "A comment was left out. That comment is on another merge request";
            assert!(last.text.starts_with(why), "{}", last.text);
        }
    }
    assert_eq!(posts(&lab).len(), 2);
}

/// It is offered this only for a comment in a thread, and does it like a Lead with tools.
#[test]
fn a_thread_is_resolved_without_tools_too() {
    if !child("replies::a_thread_is_resolved_without_tools_too") {
        return;
    }
    let mut lab = lab();
    let (stream, mr) = (lab.stream, lab.link(MR));
    let dana = lab.link("gitlab:note:pay/api!118:902");
    for body in ["resolve", "done"] {
        assert!(lab.app.change(|s| {
            let t = s.queue(stream, "Lead", "Resolve".into(), vec![mr, dana]);
            let t = t.clone();
            let input = s.input(&t);
            let offers = |id| {
                input.capabilities[&id]
                    .iter()
                    .any(|k| k == "x.gitlab.resolve")
            };
            assert!(offers(dana) && !offers(mr), "{:?}", input.capabilities);
            let action = Action {
                event: dana,
                kind: "x.gitlab.resolve".into(),
                body: body.into(),
                ..Default::default()
            };
            let turn = agents::Turn {
                output: AgentOutput {
                    actions: vec![action],
                    told: input.told,
                    text: "Done".into(),
                    ..Default::default()
                },
                patch: None,
                allowed: input.capabilities,
            };
            s.complete(t.id, Ok(turn));
            Ok(())
        }));
    }
    let s = &lab.app.state;
    let last = &s.messages.last().unwrap().text;
    assert!(
        last.starts_with("An action was left out. Put resolve"),
        "{last}"
    );
    let [card] = &s.proposals.clone()[..] else {
        panic!("{:?}", s.proposals);
    };
    lab.decide(card, true);
    lab.settle(|_| None);
    assert_eq!(threads(&lab), [("118/discussions/d902".to_owned(), true)]);
}

/// You took this comment out of the workstream. Another one of the same merge request is still in
/// it, but the permission doesn't cover what you took out, whatever the agent calls it.
#[test]
fn an_answer_to_a_comment_that_you_took_out_waits_for_you() {
    if !child("replies::an_answer_to_a_comment_that_you_took_out_waits_for_you") {
        return;
    }
    let mut world = World::review();
    world.note(118, 903, 12, 50, "And who tests it?");
    let mut lab = Lab::new(world);
    let gl = lab.gitlab;
    let kept = lab.link("gitlab:note:pay/api!118:902");
    let gone = lab.link("gitlab:note:pay/api!118:903");
    let out = Command::Link {
        event: gone,
        revision: lab.app.state.event(gone).unwrap().revision,
        remove: Some(lab.stream),
        add: None,
    };
    assert!(lab.app.change(|s| s.command(out)));
    lab.permit(gl, "change.comment", Policy::Always);
    let calls = [
        format!("event={gone}"),
        "item='gitlab:note:pay/api!118:903'".into(),
        format!("event={kept}, in_reply_to={gone}"),
        format!("event={kept}, in_reply_to='gitlab:note:pay/api!118:903'"),
    ];
    let draft = |(n, args): (usize, &String)| {
        format!("note('draft', draft({gl}, 'change.comment', {args}, body='I do {n}'))")
    };
    let drafts: Vec<_> = calls.iter().enumerate().map(draft).collect();
    lab.plan(&drafts.join("\n"));
    lab.say("Answer what is open");
    let cards = lab.settle(|_| None);
    assert_eq!(cards.len(), calls.len(), "{:?}", lab.notes("draft"));
    for card in &cards {
        assert_eq!(card.note, "Not linked to this workstream.");
    }
    assert_eq!(posts(&lab), []);
}
