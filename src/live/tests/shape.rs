//! The shared review: every control, what the button says, and what it does with a lot in it.
use super::{discover::told, *};
use crate::{
    discovery::{
        Activity, By, Discovery, Draft, Evidence, Goal, Purpose, Remark, Rule, Stage, Totals,
    },
    live::shape::{Leave, Plan},
};
use domain::{Event as Stored, Time};
use serde_json::json;

const DAY: Time = 86_400;

fn stored(id: Id, title: &str) -> Stored {
    Stored {
        id,
        connection: 8,
        source: Source::GitLab,
        data: Delivery {
            title: title.into(),
            body: format!("The words of {title}"),
            url: format!("https://gitlab.example.com/{id}"),
            at: domain::now() - DAY,
            target: json!({"v1": {"kind": "change.opened", "subject": format!("gitlab:mr:a/b!{id}")}}),
            ..Default::default()
        }
        .into(),
        revision: 1,
        ..Default::default()
    }
}
fn row(event: Id, sure: bool) -> Evidence {
    Evidence {
        event,
        revision: 1,
        reason: format!("Reason {event}"),
        sure,
        included: sure,
        ..Default::default()
    }
}
fn draft(id: Id, title: &str, events: &[Id]) -> Draft {
    Draft {
        id,
        revision: 3,
        title: title.into(),
        selected: true,
        activity: Activity::Ongoing,
        summary: format!("About {title}"),
        evidence: events.iter().map(|id| row(*id, true)).collect(),
        ..Default::default()
    }
}
fn guideline(id: Id, name: &str) -> Rule {
    Rule {
        id,
        revision: 3,
        name: name.into(),
        text: format!("The text of {name}"),
        ..Default::default()
    }
}

/// Workstream 5 and another one, 6. Review 20 at revision 3, with two drafts of two events.
pub(super) fn reviewed() -> State {
    let mut s = State {
        next: 60,
        ..state()
    };
    s.streams.push(Workspace {
        id: 6,
        name: "Checkout".into(),
        ..Default::default()
    });
    s.connections.push(Connection {
        id: 8,
        source: Source::GitLab,
        name: "GitLab".into(),
        enabled: true,
        ..Default::default()
    });
    for id in 11..=16 {
        s.events.push(stored(id, &format!("Item {id}")));
    }
    s.reviews.push(Discovery {
        id: 20,
        revision: 3,
        stage: Stage::Ready,
        from: domain::now() - 14 * DAY,
        to: domain::now(),
        through: 60,
        drafts: vec![draft(31, "Retries", &[11, 12]), draft(32, "Login", &[13])],
        ..Default::default()
    });
    s
}
fn review(h: &mut Harness) -> &mut Discovery {
    &mut h.state.reviews[0]
}
pub(super) fn open(s: State) -> Harness {
    let mut h = Harness::new(s);
    let id = h.state.reviews[0].id;
    h.live.go(Drafts(id));
    h.frame(vec![]);
    h
}
fn texts(h: &mut Harness) -> Vec<String> {
    h.frame(vec![]).into_iter().map(|(text, _)| text).collect()
}
fn has(h: &mut Harness, text: &str) -> bool {
    texts(h).iter().any(|t| t == text)
}
fn has_part(h: &mut Harness, part: &str) -> bool {
    texts(h).iter().any(|t| t.contains(part))
}
fn at(h: &mut Harness, text: &str) -> Pos2 {
    let labels = h.frame(vec![]);
    let found = labels.iter().find(|(t, _)| t == text);
    found
        .unwrap_or_else(|| panic!("missing {text} in {labels:?}"))
        .1
}
/// Clicks left of a text, where its checkbox is.
fn tick(h: &mut Harness, text: &str, left: f32) {
    let labels = h.frame(vec![]);
    let start = labels.iter().find(|(t, _)| t == text).unwrap().1;
    // The harness knows the middle of a text.
    let half = h.ctx.fonts_mut(|f| {
        let g = f.layout_no_wrap(text.into(), font(16., "M"), Color32::WHITE);
        g.size().x / 2.
    });
    h.click(start - vec2(half + left, 0.));
}
/// Does what the page asked for, as the coordinator does, and shows what came of it.
fn answer(h: &mut Harness) {
    for c in std::mem::take(&mut h.commands) {
        let s = h.state.clone();
        let mut next = h.state.next;
        match c {
            Command::EditReview {
                revision, changes, ..
            } => {
                let d = review(h);
                assert_eq!(d.revision, revision);
                d.edit(changes, By::Person, &s, &mut next).unwrap();
            }
            Command::UndoReview { revision, .. } => {
                let d = review(h);
                assert_eq!(d.revision, revision);
                d.undo().unwrap();
            }
            _ => panic!("Only edits are answered here"),
        }
        h.state.next = next;
    }
    h.frame(vec![]);
}

#[test]
fn the_button_says_exactly_what_it_does() {
    let mut s = reviewed();
    let stream = |id: Id, events: &[Id]| Draft {
        goal: Goal::Stream(id),
        ..draft(40 + id, "More", events)
    };
    let new = |id| draft(id, "New", &[11]);
    let rule = |id| Rule {
        selected: true,
        ..guideline(id, "Rule")
    };
    let changed = |id| Rule {
        guideline: Some((3, 1)),
        ..rule(id)
    };
    let mut moved = new(31);
    moved.evidence[0].links = vec![6];
    moved.evidence[0].moves = true;
    let mut linked = stream(5, &[11, 12, 13]);
    linked.evidence[0].links = vec![5];
    linked.evidence[1].included = false;
    let mut known = stream(5, &[11, 12]);
    for row in &mut known.evidence {
        row.links = vec![5];
    }
    let unchecked = Draft {
        selected: false,
        ..new(39)
    };
    let apply = "Apply selected changes";
    for (drafts, rules, button, steps) in [
        (vec![], vec![], "Finish without saving", &[][..]),
        (
            vec![unchecked.clone()],
            vec![guideline(9, "Off")],
            "Finish without saving",
            &[],
        ),
        (vec![new(31)], vec![], "Create 1 workstream", &[]),
        (
            vec![new(31), new(32), unchecked],
            vec![],
            "Create 2 workstreams",
            &[],
        ),
        (
            vec![new(31), new(32)],
            vec![rule(9)],
            "Create 2 workstreams and 1 guideline",
            &[],
        ),
        (vec![], vec![rule(9)], "Save 1 guideline", &[]),
        (vec![], vec![rule(9), changed(10)], "Save 2 guidelines", &[]),
        // Only what isn't there yet, and what is included.
        (vec![linked], vec![], "Add 1 event", &[]),
        (vec![known.clone()], vec![], "Finish without saving", &[]),
        (vec![new(31), known], vec![], "Create 1 workstream", &[]),
        (
            vec![stream(5, &[11]), stream(6, &[12, 13])],
            vec![],
            "Add 3 events to 2 workstreams",
            &[],
        ),
        (
            vec![new(31), stream(5, &[12])],
            vec![],
            apply,
            &["Create 1 workstream", "Add 1 event to Investigate"],
        ),
        (
            vec![new(31)],
            vec![changed(9)],
            apply,
            &["Create 1 workstream", "Change 1 guideline"],
        ),
        (
            vec![stream(6, &[12, 13])],
            vec![rule(9)],
            apply,
            &["Add 2 events to Checkout", "Save 1 new guideline"],
        ),
        (
            vec![moved],
            vec![],
            apply,
            &["Create 1 workstream", "Move 1 event out of Checkout"],
        ),
    ] {
        s.reviews[0].drafts = drafts;
        s.reviews[0].rules = rules;
        // Something to undo, so that an empty list isn't a search that found nothing.
        s.reviews[0].undo = vec![crate::discovery::Edit {
            order: vec![1],
            ..Default::default()
        }];
        let mut h = open(s.clone());
        assert!(has(&mut h, button), "{button}: {:?}", texts(&mut h));
        let line = steps.join("   ·   ");
        assert!(
            line.is_empty() || has(&mut h, &line),
            "{line}: {:?}",
            texts(&mut h)
        );
        assert_eq!(has_part(&mut h, "   ·   "), !line.is_empty(), "{button}");
        h.label(button);
        if button == "Finish without saving" {
            assert_eq!(told(&h), ["Close 20"]);
            assert_ne!(h.live.screen, Drafts(20));
        } else {
            assert_eq!(told(&h), ["Confirm 20@3"]);
            // It stays until the coordinator has saved it.
            assert_eq!(h.live.screen, Drafts(20));
        }
    }
}

#[test]
fn each_control_sends_its_edit_for_the_revision_that_it_shows() {
    let mut s = reviewed();
    let d = &mut s.reviews[0].drafts[0];
    d.evidence.push(row(14, false));
    d.evidence[1].links = vec![6];
    let mut h = open(s);
    assert!(has(&mut h, "I found 2 possible workstreams"));
    assert!(has(&mut h, "2 MRs  ·  Yesterday"));
    // There is nothing to take back yet.
    assert!(!has(&mut h, "Undo last change"));

    tick(&mut h, "Login", 23.);
    assert_eq!(told(&h), ["Edit 20@3 [Select { draft: 32, on: false }]"]);
    answer(&mut h);
    assert_eq!(review(&mut h).revision, 4);
    h.label("Undo last change");
    assert_eq!(told(&h), ["Undo 20@4"]);
    answer(&mut h);

    // The row opens to what is in the draft.
    assert!(!has_part(&mut h, "Reason 11"));
    let title = at(&mut h, "Retries");
    h.click(title + vec2(300., 20.));
    assert!(h.commands.is_empty());
    assert!(has(&mut h, "About Retries"));
    assert!(has(&mut h, "Possible matches"));
    assert!(has(&mut h, "Reason 14"));
    assert!(has(&mut h, "In Checkout  ·  Reason 12"));

    h.label("Move here");
    assert_eq!(
        told(&h),
        ["Edit 20@5 [AllowMove { draft: 31, event: 12, on: true }]"]
    );
    answer(&mut h);
    assert!(has(&mut h, "Moves here from Checkout  ·  Reason 12"));
    assert!(has(&mut h, "Apply selected changes"));
    h.label("Keep there");
    assert_eq!(
        told(&h),
        ["Edit 20@6 [AllowMove { draft: 31, event: 12, on: false }]"]
    );
    answer(&mut h);

    let line = at(&mut h, "Item 14");
    let left = at(&mut h, "Possible matches").x;
    assert!(line.y > at(&mut h, "Possible matches").y);
    tick(&mut h, "Possible matches", -9.);
    assert!(h.commands.is_empty(), "{left}");
    let x = title.x - 27.;
    h.click(pos2(x + 9., line.y + 10.));
    assert_eq!(
        told(&h),
        ["Edit 20@7 [Include { draft: 31, event: 14, on: true }]"]
    );
    answer(&mut h);

    // The words of an event are one click away.
    h.label("Item 14");
    assert!(has_part(&mut h, "The words of Item 14"));
    assert!(h.commands.is_empty());

    h.label("New workstream");
    // The sidebar has it too.
    let item = h.frame(vec![]).into_iter().rfind(|(t, _)| t == "Checkout");
    h.click(item.unwrap().1);
    assert_eq!(told(&h), ["Edit 20@8 [Aim { draft: 31, goal: Stream(6) }]"]);
    answer(&mut h);
    assert!(has_part(&mut h, "Already there"));
    assert!(has_part(&mut h, "Adds to Checkout  ·  "));

    h.label("Remove");
    assert_eq!(told(&h), ["Edit 20@9 [Remove { draft: 31 }]"]);
    answer(&mut h);
    assert!(has(&mut h, "I found 1 possible workstream"));
}

#[test]
fn a_title_is_renamed_in_place() {
    let mut h = open(reviewed());
    h.label("Retries");
    h.frame(vec![Event::Text(" of payments".into())]);
    h.frame(vec![key(Key::Escape)]);
    assert!(h.commands.is_empty());
    assert!(has(&mut h, "Retries"));

    h.label("Retries");
    h.frame(vec![Event::Text(" of payments".into())]);
    h.frame(vec![key(Key::Enter)]);
    let edit = "[Rename { draft: 31, title: \"Retries of payments\" }]";
    assert_eq!(told(&h), [format!("Edit 20@3 {edit}")]);
    // It was meant for older drafts. The present ones show, and what was typed is still there.
    h.commands.clear();
    review(&mut h).revision = 7;
    review(&mut h).drafts[1].title = "Sign-in".into();
    h.state.notice = "The drafts have changed in the meantime.".into();
    h.frame(vec![]);
    assert!(has(&mut h, "Sign-in"));
    assert!(has(&mut h, "Retries of payments"));
    assert!(has(&mut h, "The drafts have changed in the meantime."));
    h.label("Retries of payments");
    h.frame(vec![key(Key::Enter)]);
    assert_eq!(told(&h), [format!("Edit 20@7 {edit}")]);
    h.state.notice.clear();
    answer(&mut h);
    assert_eq!(review(&mut h).drafts[0].title, "Retries of payments");
    // The field is a title again: a click elsewhere saves nothing more.
    h.click(pos2(500., 80.));
    assert_eq!(told(&h), [""; 0]);

    // An unchanged or empty title is no edit.
    h.label("Sign-in");
    h.frame(vec![key(Key::Enter)]);
    assert!(h.commands.is_empty());
    assert!(has(&mut h, "Sign-in"));
}

#[test]
fn what_is_clicked_before_the_answer_waits_for_it() {
    let mut h = open(reviewed());
    tick(&mut h, "Login", 23.);
    tick(&mut h, "Retries", 23.);
    assert_eq!(told(&h).len(), 1);
    answer(&mut h);
    assert_eq!(told(&h), ["Edit 20@4 [Select { draft: 31, on: false }]"]);
    answer(&mut h);

    // A title that is still open is saved before what it belongs to.
    tick(&mut h, "Retries", 23.);
    answer(&mut h);
    h.label("Retries");
    h.frame(vec![Event::Text("!".into())]);
    h.label("Create 1 workstream");
    let rename = "[Rename { draft: 31, title: \"Retries!\" }]";
    assert_eq!(told(&h), [format!("Edit 20@6 {rename}")]);
    let refused = h.state.clone();
    answer(&mut h);
    assert_eq!(told(&h), ["Confirm 20@7"]);

    // If that is refused, nothing is confirmed under the old title.
    let mut h = open(refused);
    h.label("Retries");
    h.frame(vec![Event::Text("!".into())]);
    h.label("Create 1 workstream");
    h.state.notice = "Enter a title.".into();
    for _ in 0..100 {
        h.frame(vec![]);
    }
    assert_eq!(told(&h).len(), 1);
    assert!(has(&mut h, "Retries!"));
    // The next click works again.
    h.state.notice.clear();
    h.commands.clear();
    h.label("Create 1 workstream");
    assert_eq!(told(&h), [format!("Edit 20@6 {rename}")]);
}

#[test]
fn the_talk_keeps_the_list_and_shows_what_the_hat_does() {
    let mut h = open(reviewed());
    let field = at(&mut h, "Tell me what you’d like to change…");
    h.click(field);
    h.frame(vec![Event::Text("Combine them".into())]);
    h.frame(vec![key(Key::Enter)]);
    assert_eq!(told(&h), ["Ask 20 Combine them"]);
    assert!(has(&mut h, "Combine them"));
    // A refusal gives the words back.
    h.state.notice = "Disk full".into();
    h.frame(vec![]);
    h.state.notice.clear();
    h.frame(vec![Event::Text(" now".into())]);
    h.frame(vec![key(Key::Enter)]);
    assert_eq!(told(&h).last().unwrap(), "Ask 20 Combine them now");
    h.commands.clear();

    let remark = |mine, text: &str| Remark {
        at: 1,
        mine,
        text: text.into(),
    };
    review(&mut h).talk = vec![
        remark(false, "I left one out."),
        remark(true, "Combine them now"),
    ];
    h.state.tasks.push(domain::Task {
        id: 50,
        role: "Discover".into(),
        status: "Running".into(),
        review: Some(20),
        ..Default::default()
    });
    let all = texts(&mut h);
    for text in ["Combine them now", "Thinking…", "Stop", "Retries"] {
        assert!(all.iter().any(|t| t == text), "{text}: {all:?}");
    }
    // The field is empty again, and the last answer makes room for what runs.
    assert!(!all.iter().any(|t| t == "I left one out."));
    assert_eq!(all.iter().filter(|t| *t == "Combine them now").count(), 1);
    h.state.tasks[0].activity = vec!["Using mcp__armageddon__find_related".into()];
    assert!(has(&mut h, "Looking through your events…"));
    // The list can still be edited.
    tick(&mut h, "Login", 23.);
    assert_eq!(told(&h), ["Edit 20@3 [Select { draft: 32, on: false }]"]);
    answer(&mut h);
    h.label("Stop");
    assert_eq!(told(&h), ["Stop 20"]);

    h.state.tasks[0].status = "Completed".into();
    review(&mut h).talk.push(remark(false, "I combined them."));
    let all = texts(&mut h);
    assert!(all.iter().any(|t| t == "I combined them."));
    assert!(
        !all.iter()
            .any(|t| t == "Thinking…" || t == "Combine them now")
    );
    // The arrow at the end of the answer opens the earlier turns.
    let answer = at(&mut h, "I combined them.");
    h.click(pos2(264. + 478. + 360. - 14., answer.y));
    assert!(has(&mut h, "I left one out."));
    assert!(has(&mut h, "Combine them now"));
}

#[test]
fn a_guideline_is_shown_whole_and_chosen_on_its_own() {
    let mut s = reviewed();
    s.reviews[0].drafts.truncate(1);
    s.reviews[0].rules = vec![Rule {
        example: "Review !93 for Alex".into(),
        before: "How it read before".into(),
        conflict: "Another one says the opposite.".into(),
        guideline: Some((3, 2)),
        ..guideline(41, "Naming")
    }];
    let mut h = open(s);
    // The one draft opens by itself. Here the guideline is what counts.
    h.live.shape = Default::default();
    review(&mut h).stage = Stage::Ready;
    h.size.y = 1100.;
    let all = texts(&mut h);
    for text in [
        "Suggested guidelines",
        "Naming",
        "Changes a saved guideline  ·  Applies to The Sorting Hat",
        "The text of Naming",
        "Example:  Review !93 for Alex",
        "How it read before",
        "Another one says the opposite.",
        "Create 1 workstream",
    ] {
        assert!(all.iter().any(|t| t == text), "{text}: {all:?}");
    }
    // Another name shows beside the present one, and a text that stays shows once.
    h.state.guidelines.push(domain::Guideline {
        name: "Titles".into(),
        ..crate::discovery::tests::hat_rule(3, "", "The text of Naming")
    });
    review(&mut h).rules[0].before = "The text of Naming".into();
    let all = texts(&mut h);
    let renames = "Renames “Titles”  ·  Applies to The Sorting Hat";
    assert!(all.iter().any(|t| t == renames), "{all:?}");
    assert_eq!(all.iter().filter(|t| *t == "The text of Naming").count(), 1);
    tick(&mut h, "Naming", 23.);
    assert_eq!(told(&h), ["Edit 20@3 [SelectRule { rule: 41, on: true }]"]);
    answer(&mut h);
    assert!(has(&mut h, "Apply selected changes"));

    h.label("Edit");
    h.label("The text of Naming");
    h.frame(vec![key(Key::End)]);
    h.frame(vec![Event::Text(", in my words".into())]);
    let mine = "The text of Naming, in my words";
    // It would save the old text.
    h.label("Apply selected changes");
    assert!(h.commands.is_empty());
    h.label("Save");
    let sent = told(&h).remove(0);
    assert!(
        sent.starts_with("Edit 20@4 [Suggest { rule: Rule { id: 41, "),
        "{sent}"
    );
    assert!(sent.contains(&format!("text: {mine:?}")), "{sent}");
    assert!(sent.contains("guideline: Some((3, 2))"), "{sent}");
    // A refusal keeps the words.
    h.commands.clear();
    h.state.notice = "“Naming” has changed.".into();
    h.frame(vec![]);
    assert!(has(&mut h, mine));
    h.state.notice.clear();
    h.label("Cancel");
    h.label("Dismiss");
    for _ in 0..80 {
        h.frame(vec![]);
    }
    assert_eq!(told(&h), ["Edit 20@4 [DropRule { rule: 41 }]"]);
    answer(&mut h);
    assert!(!has(&mut h, "Suggested guidelines"));
}

#[test]
fn a_search_shows_real_steps_and_can_be_given_up() {
    let mut s = reviewed();
    s.reviews[0].drafts.clear();
    s.reviews[0].stage = Stage::Searching;
    let mut h = open(s);
    assert!(has(&mut h, "Discovering your work…"));
    assert!(has(&mut h, "Looking through your events"));
    assert!(!has_part(&mut h, "merge request"));
    let found = &mut review(&mut h).found;
    (found.changes, found.messages, found.connecting) = (1, 1234, true);
    for text in ["1 merge request", "1,234 messages", "Connecting them"] {
        assert!(has(&mut h, text), "{text}");
    }
    h.label("Cancel");
    assert_eq!(told(&h), ["Close 20", "CheckAgent"]);
    // Also while the coordinator hasn't closed it yet.
    assert_eq!(h.live.screen, Discover);

    // With drafts, only the search ends, and they stay.
    let mut s = reviewed();
    s.reviews[0].stage = Stage::Searching;
    let mut h = open(s);
    h.label("Create 2 workstreams");
    assert!(h.commands.is_empty());
    h.label("Stop");
    assert_eq!(told(&h), ["Stop 20"]);
}

#[test]
fn a_search_that_fails_or_finds_nothing_leaves_a_way_on() {
    let mut s = reviewed();
    s.reviews[0].stage = Stage::Failed("Claude Code has stopped.".into());
    let mut h = open(s.clone());
    assert!(has(&mut h, "Claude Code has stopped."));
    assert!(has(&mut h, "Create 2 workstreams"));
    h.label("Try again");
    assert_eq!(told(&h), ["Retry 20"]);

    s.reviews[0].drafts.clear();
    let mut h = open(s.clone());
    assert!(has(&mut h, "Claude Code has stopped."));
    h.label("Try again");
    h.label("Change what to look at");
    assert_eq!(told(&h), ["Retry 20", "Close 20", "CheckAgent"]);
    assert_eq!(h.live.screen, Discover);

    let d = &mut s.reviews[0];
    d.stage = Stage::Ready;
    d.sources = vec![8];
    d.found.events = 512;
    d.missing = vec!["Slack has nothing before Nov 3.".into()];
    let since = crate::live::shape::date(d.from, domain::now());
    let mut h = open(s);
    let looked = format!("I looked through 512 events from GitLab since {since}.");
    assert!(has_part(&mut h, &looked), "{:?}", texts(&mut h));
    assert!(has_part(&mut h, "Slack has nothing before Nov 3."));
    h.label("Look back 30 days");
    assert_eq!(told(&h), ["Widen 20@3 30"]);
    h.label("A channel, a teammate or a ticket could help…");
    h.frame(vec![Event::Text("PAY-1".into())]);
    h.frame(vec![key(Key::Enter)]);
    assert_eq!(told(&h).last().unwrap(), "Ask 20 PAY-1");
    h.label("Close");
    assert_eq!(told(&h).last().unwrap(), "Close 20");
}

#[test]
fn new_events_come_in_only_on_request() {
    let mut s = reviewed();
    let mut other = stored(62, "Elsewhere");
    other.connection = 9;
    let mut deleted = stored(63, "Deleted");
    deleted.data.target["deleted"] = json!(true);
    let mut old = stored(64, "Long ago");
    old.data.at = 5;
    for e in [stored(61, "New"), other, deleted, old, stored(65, "Newer")] {
        s.events.push(e);
    }
    s.reviews[0].sources = vec![8];
    let mut h = open(s);
    assert!(has(&mut h, "2 new events arrived"));
    h.label("Include them");
    assert_eq!(told(&h), ["Widen 20@3 14"]);
    // One that the review has looked up itself is in it already.
    review(&mut h).extra = vec![61];
    assert!(has(&mut h, "1 new event arrived"));
    review(&mut h).through = 65;
    assert!(!has_part(&mut h, "new event"));
}

#[test]
fn what_was_saved_leads_to_the_workstreams() {
    let mut s = reviewed();
    let d = &mut s.reviews[0];
    d.stage = Stage::Confirmed;
    for (draft, stream) in d.drafts.iter_mut().zip([5, 6]) {
        draft.goal = Goal::Stream(stream);
        draft.evidence.clear();
    }
    d.done = Some(Totals {
        created: 1,
        extended: 1,
        guidelines: 2,
        linked: 9,
    });
    let mut h = open(s);
    assert!(has(&mut h, "1 workstream created"));
    assert!(has(&mut h, "1 workstream extended  ·  2 guidelines saved"));
    let mut labels = h.frame(vec![]).into_iter();
    let link = labels.rfind(|(t, at)| t == "Checkout" && at.x > 300.);
    h.click(link.unwrap().1);
    assert_eq!(h.live.screen, Chat(6));
    // One that is gone says so.
    h.live.go(Drafts(99));
    assert!(has(&mut h, "This review isn’t there any more"));
}

#[test]
fn only_what_the_last_edit_changed_is_lit_and_only_for_a_moment() {
    let warm = Theme::new(false).warm.gamma_multiply(0.45);
    let lit = |h: &mut Harness, wait: f64| {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, h.size)),
            time: Some(h.ctx.input(|i| i.time) + wait),
            ..Default::default()
        };
        let mut out = h
            .ctx
            .run_ui(input, |ui| h.live.show(ui, &h.state, &mut |_| {}));
        out.textures_delta.clear();
        let shapes = out.shapes.iter();
        shapes
            .filter(|s| matches!(&s.shape, Shape::Rect(r) if r.fill == warm))
            .count()
    };
    let mut s = reviewed();
    for d in &mut s.reviews[0].drafts {
        d.fresh = true;
    }
    let mut h = open(s);
    // What was there from the start isn't news.
    assert_eq!(lit(&mut h, 0.1), 0);
    let d = review(&mut h);
    d.revision = 4;
    (d.drafts[0].fresh, d.drafts[1].revision) = (false, 4);
    assert_eq!(lit(&mut h, 0.1), 1);
    // It doesn't fade. It is there, and then it isn't.
    assert_eq!(lit(&mut h, 2.), 1);
    assert_eq!(lit(&mut h, 2.), 0);
}

#[test]
fn other_states_come_after_ongoing_work() {
    let mut s = reviewed();
    let drafts = [
        ("A", Activity::Completed),
        ("B", Activity::Ongoing),
        ("C", Activity::Inactive),
        ("D", Activity::Uncertain),
        ("E", Activity::Ongoing),
    ];
    let drafts = drafts.iter().zip(31..);
    let drafts = drafts.map(|((title, activity), id)| Draft {
        activity: *activity,
        ..draft(id, title, &[id - 20])
    });
    s.reviews[0].drafts = drafts.collect();
    let mut h = open(s);
    let mut rows: Vec<_> = ["A", "B", "C", "D", "E"]
        .map(|title| (at(&mut h, title).y as i32, title))
        .into();
    rows.sort_unstable();
    assert_eq!(rows.iter().map(|r| r.1).collect::<String>(), "BEDCA");
    for state in ["Uncertain", "Inactive", "Completed"] {
        assert!(has(&mut h, &format!("{state}  ·  1 MR  ·  Yesterday")));
    }
    assert!(!has_part(&mut h, "Ongoing"));
}

#[test]
fn tab_goes_through_the_list_and_then_to_the_button() {
    let mut s = reviewed();
    s.reviews[0].undo = vec![crate::discovery::Edit {
        order: vec![31],
        ..Default::default()
    }];
    let mut h = open(s);
    h.size = vec2(960., 650.);
    // From the header on: there is nothing that takes the focus before the list.
    let focus = |h: &Harness| h.ctx.memory(|m| m.focused()).unwrap();
    let place = |h: &Harness, id| h.ctx.read_response(id).unwrap().rect;
    let mut seen = vec![];
    for _ in 0..40 {
        h.frame(vec![key(Key::Tab)]);
        h.frame(vec![]);
        let id = focus(&h);
        if seen.contains(&id) {
            break;
        }
        seen.push(id);
    }
    let rects: Vec<_> = seen.iter().map(|id| place(&h, *id)).collect();
    let inside: Vec<_> = rects
        .iter()
        .filter(|r| r.left() > 264. && r.top() > 69.)
        .collect();
    // Two drafts with a checkbox, the row and its title, then the field, undo and confirm.
    let order: Vec<_> = inside.iter().map(|r| r.center().y as i32).collect();
    assert_eq!(inside.len(), 9, "{inside:?}");
    let lines: Vec<_> = [&order[..3], &order[3..6], &order[6..7], &order[7..]].into();
    for pair in lines.windows(2) {
        assert!(pair[0].iter().max() < pair[1].iter().min(), "{order:?}");
    }
    assert!(inside[7].right() < inside[8].left());
}

/// A review as large as they get: 60 drafts, and one of them with 1000 events.
fn huge() -> State {
    let mut s = reviewed();
    s.events = (1001..=2000)
        .map(|id| stored(id, &format!("Item {id}")))
        .collect::<Vec<_>>()
        .into();
    let all: Vec<Id> = (1001..=2000).collect();
    let d = &mut s.reviews[0];
    d.drafts = (101..=160)
        .map(|id| draft(id, &format!("Draft {id}"), &[id + 900]))
        .collect();
    d.drafts[0] = draft(101, "Draft 101", &all);
    s
}

#[test]
fn a_huge_review_draws_only_what_shows() {
    let mut h = open(huge());
    let drafts = |h: &mut Harness| texts(h).iter().filter(|t| t.starts_with("Draft ")).count();
    assert!((5..20).contains(&drafts(&mut h)), "{}", drafts(&mut h));
    let title = at(&mut h, "Draft 101");
    h.click(title + vec2(300., 20.));
    let items = |h: &mut Harness| -> Vec<String> {
        let all = texts(h).into_iter();
        all.filter(|t| t.starts_with("Item ")).collect()
    };
    let shown = items(&mut h);
    assert!((5..25).contains(&shown.len()), "{shown:?}");
    assert_eq!(shown[0], "Item 2000");

    let began = std::time::Instant::now();
    let far = Event::MouseWheel {
        unit: MouseWheelUnit::Point,
        delta: vec2(0., -30_000.),
        phase: TouchPhase::Move,
        source: MouseWheelSource::Wheel,
        modifiers: Modifiers::NONE,
    };
    h.frame(vec![Event::PointerMoved(pos2(740., 400.)), far]);
    for _ in 0..60 {
        h.frame(vec![]);
    }
    let shown = items(&mut h);
    assert!((5..25).contains(&shown.len()), "{shown:?}");
    assert!(!shown.contains(&"Item 2000".into()));
    // Without optimization, and with everything else that runs. A frame has 16 ms in the app.
    assert!(
        began.elapsed() < Duration::from_secs(6),
        "{:?}",
        began.elapsed()
    );
}

#[test]
fn the_keyboard_reaches_rows_below_the_list() {
    let mut h = open(huge());
    let title = at(&mut h, "Draft 101");
    h.click(title + vec2(300., 20.));
    let newest = |h: &mut Harness| has(h, "Item 2000");
    assert!(newest(&mut h));
    for _ in 0..60 {
        h.frame(vec![key(Key::Tab)]);
        h.frame(vec![]);
        h.frame(vec![]);
    }
    assert!(!newest(&mut h));
    // What has the focus is in view.
    let id = h.ctx.memory(|m| m.focused()).unwrap();
    let r = h.ctx.read_response(id).unwrap();
    assert!(r.interact_rect.height() > 20., "{:?}", r.interact_rect);
}

#[test]
fn everything_fits_a_small_window() {
    let mut s = reviewed();
    let long = "A very long title about the migration of all services ".repeat(4);
    let d = &mut s.reviews[0];
    d.drafts[0].title = long.trim().into();
    d.drafts[1].goal = Goal::Stream(6);
    d.missing = vec!["Slack has nothing before Nov 3, because the plan keeps only 90 days.".into()];
    d.talk = vec![Remark {
        at: 1,
        mine: false,
        text: "One thing to know about these drafts. ".repeat(30),
    }];
    s.streams[1].name = long;
    s.notice = "Something here has changed since.".into();
    let mut h = open(s);
    h.size = vec2(960., 650.);
    h.frame(vec![]);
    let input = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, h.size)),
        ..Default::default()
    };
    let mut out = h
        .ctx
        .run_ui(input, |ui| h.live.show(ui, &h.state, &mut |_| {}));
    out.textures_delta.clear();
    for s in &out.shapes {
        if let Shape::Text(text) = &s.shape
            && s.clip_rect.left() > 264.
        {
            let r = Rect::from_min_size(text.pos, text.galley.size());
            assert!(r.right() < 960. - 30., "{:?} at {r:?}", text.galley.text());
        }
    }
    let first = out.shapes.iter().find_map(|s| match &s.shape {
        Shape::Text(t) if t.galley.text().starts_with("A very long title") => {
            Some(s.clip_rect).filter(|r| r.left() > 264.)
        }
        _ => None,
    });
    // The list keeps room for a draft or two.
    let list = first.unwrap();
    assert!(list.height() > 130., "{list:?}");
    h.label("Apply selected changes");
    assert_eq!(told(&h), ["Confirm 20@3"]);
}

#[test]
fn odd_characters_show_as_what_they_are() {
    let mut s = reviewed();
    let odd = |what: &str| format!("{what}\u{202e}\u{200b}");
    let shown = |what: &str| format!("{what}\\u{{202e}}\\u{{200b}}");
    s.events[0].data.title = odd("headline");
    let d = &mut s.reviews[0];
    d.drafts.truncate(1);
    d.drafts[0].title = odd("title");
    d.drafts[0].summary = odd("summary");
    d.drafts[0].why = odd("why");
    d.drafts[0].evidence[0].reason = odd("reason");
    d.missing = vec![odd("missing")];
    d.talk = vec![Remark {
        at: 1,
        mine: false,
        text: odd("answer"),
    }];
    d.rules = vec![Rule {
        name: odd("name"),
        text: odd("rule"),
        example: odd("sample"),
        before: odd("before"),
        conflict: odd("conflict"),
        ..guideline(41, "")
    }];
    let mut h = open(s);
    h.size.y = 1400.;
    let all = texts(&mut h).join("\n");
    for what in [
        "headline", "title", "summary", "why", "reason", "missing", "answer", "name", "rule",
        "sample", "before", "conflict",
    ] {
        assert!(all.contains(&shown(what)), "{what}: {all}");
    }
    assert!(!all.contains('\u{202e}'), "{all}");
}

#[test]
fn a_source_opens_only_if_it_is_a_web_page() {
    let mut s = reviewed();
    s.reviews[0].drafts.truncate(1);
    s.events[0].data.url = "file:///etc/passwd".into();
    let mut h = open(s);
    // At the right end of each row.
    for (item, urls) in [("Item 11", 0), ("Item 12", 1)] {
        let y = at(&mut h, item).y + 10.;
        h.click(pos2(264. + 478. + 360. - 26., y));
        assert_eq!(h.opened_urls.len(), urls, "{item}");
    }
    assert_eq!(h.opened_urls, ["https://gitlab.example.com/12"]);
}

#[test]
fn an_event_that_was_deleted_stays_out() {
    let mut s = reviewed();
    s.reviews[0].drafts.truncate(1);
    s.events[0].data.target["deleted"] = json!(true);
    let gone = &mut s.reviews[0].drafts[0].evidence[0];
    (gone.gone, gone.included) = (true, false);
    let mut h = open(s);
    assert!(has(&mut h, "Deleted at its source  ·  Reason 11"));
    let y = at(&mut h, "Item 11").y + 10.;
    let x = at(&mut h, "Retries").x;
    for x in [x - 27. + 9., x - 20.] {
        h.click(pos2(x, y));
    }
    assert!(h.commands.is_empty());
}

#[test]
fn the_setup_can_show_a_review_in_a_window_of_its_own() {
    let mut h = Harness::new(reviewed());
    let run = |h: &mut Harness, events: Vec<Event>| {
        let r = Rect::from_min_size(Pos2::ZERO, h.size);
        let input = RawInput {
            events,
            screen_rect: Some(r),
            ..Default::default()
        };
        let (mut leave, mut labels) = (None, vec![]);
        let mut out = h.ctx.run_ui(input, |ui| {
            let t = Theme::new(false);
            let mut desktop = Desktop {
                v: &mut h.live,
                s: &h.state,
                send: &mut |c| h.commands.push(c),
                reasons: BTreeMap::new(),
            };
            leave = desktop.shape(ui, &t, r, 20).or(leave);
        });
        out.textures_delta.clear();
        for s in out.shapes {
            if let Shape::Text(t) = s.shape {
                labels.push((t.galley.text().to_owned(), t.pos + t.galley.size() / 2.));
            }
        }
        (leave, labels)
    };
    let press = |h: &mut Harness, name: &str| {
        let (_, labels) = run(h, vec![]);
        let pos = labels.iter().find(|(t, _)| t == name).unwrap().1;
        let click = |pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        run(h, vec![Event::PointerMoved(pos), click(true)]);
        run(h, vec![click(false)]).0
    };
    let (_, labels) = run(&mut h, vec![]);
    assert!(
        !labels
            .iter()
            .any(|(t, _)| t == "Workstreams" || t == "Proposals")
    );
    assert_eq!(press(&mut h, "Create 2 workstreams"), None);
    assert_eq!(told(&h), ["Confirm 20@3"]);
    // How it goes on is for the setup to say. This closes nothing.
    h.commands.clear();
    for d in &mut h.state.reviews[0].drafts {
        d.selected = false;
    }
    assert_eq!(press(&mut h, "Finish without saving"), Some(Leave::Finish));
    h.state.reviews[0].drafts.clear();
    h.state.reviews[0].stage = Stage::Searching;
    assert_eq!(press(&mut h, "Cancel"), Some(Leave::Options));
    assert!(h.commands.is_empty());
}

#[test]
fn a_chat_shows_its_searches_as_cards() {
    let mut s = reviewed();
    s.streams[0].name = "Investigate".into();
    s.reviews[0].purpose = Purpose::Related(Some(5));
    s.reviews[0].drafts.truncate(1);
    s.reviews[0].drafts[0].goal = Goal::Stream(5);
    s.reviews[0].drafts[0].evidence.push(row(14, false));
    let mut h = Harness::new(s);
    h.live.go(Chat(5));
    for text in [
        "Retries",
        "About Retries",
        "2 related events  ·  1 possible match",
    ] {
        assert!(has(&mut h, text), "{text}: {:?}", texts(&mut h));
    }
    h.label("Add events");
    assert_eq!(told(&h), ["Confirm 20@3"]);
    h.label("Review events");
    assert_eq!(h.live.screen, Drafts(20));
    // It is only in its own chat.
    for other in [Chat(6), Chat(0)] {
        h.live.go(other);
        assert!(!has(&mut h, "About Retries"));
    }
    h.commands.clear();
    h.live.go(Chat(5));
    review(&mut h).drafts[0].goal = Goal::New;
    assert!(has(&mut h, "Create workstream"));
    review(&mut h).drafts[0].selected = false;
    assert!(!has(&mut h, "Create workstream"));
    h.label("Dismiss");
    assert_eq!(told(&h), ["Close 20"]);

    // While a turn changes the drafts, stopping it doesn't throw them away.
    h.commands.clear();
    h.state.tasks.push(domain::Task {
        id: 50,
        role: "Discover".into(),
        status: "Running".into(),
        review: Some(20),
        ..Default::default()
    });
    h.label("Stop");
    assert_eq!(told(&h), ["Stop 20"]);
    // A turn of a review has no row of its own in the chat of the Sorting Hat.
    h.live.go(Chat(0));
    assert!(!has(&mut h, "Discover"));
    h.live.go(Chat(5));
    h.state.tasks = Default::default();
    h.commands.clear();

    let d = review(&mut h);
    d.drafts.clear();
    d.stage = Stage::Searching;
    assert!(has(&mut h, "Looking through your events…"));
    h.label("Cancel");
    review(&mut h).stage = Stage::Failed("Claude Code has stopped.".into());
    h.label("Try again");
    assert_eq!(told(&h), ["Close 20", "Retry 20"]);
    review(&mut h).stage = Stage::Ready;
    h.label("Give a clue");
    assert_eq!(h.live.screen, Drafts(20));

    // A finished one is a line, which leads to a workstream that is new.
    h.live.go(Chat(5));
    let d = review(&mut h);
    d.stage = Stage::Confirmed;
    d.done = Some(Totals {
        created: 1,
        linked: 2,
        ..Default::default()
    });
    d.drafts = vec![Draft {
        goal: Goal::Stream(6),
        ..draft(31, "Checkout", &[])
    }];
    h.label("1 workstream created  ·  Checkout");
    assert_eq!(h.live.screen, Chat(6));
    h.live.go(Chat(5));
    review(&mut h).stage = Stage::Closed;
    review(&mut h).done = None;
    assert!(has(&mut h, "Looked for related events  ·  Nothing added"));
}

#[test]
fn the_demo_goes_through_a_whole_review() {
    let mut demo = crate::backend::demo::Demo::new().unwrap();
    let mut h = Harness::new(demo.state().clone());
    let mut later = domain::now();
    let mut work = |h: &mut Harness, seconds: Time| {
        for c in h.commands.drain(..) {
            demo.submit(c);
        }
        later += seconds;
        demo.tick(later);
        h.state = demo.state().clone();
        h.frame(vec![]);
        h.frame(vec![]);
        assert_eq!(h.state.notice, "");
    };
    let streams = h.state.streams.len();
    h.live.go(Queue);
    h.label("Discover my work");
    h.frame(vec![]);
    work(&mut h, 0);
    let mut labels = h.frame(vec![]).into_iter();
    let button = labels.rfind(|(t, _)| t == "Discover my work");
    h.click(button.unwrap().1);
    work(&mut h, 0);
    assert!(has(&mut h, "Discovering your work…"));
    let mut connecting = false;
    for _ in 0..8 {
        work(&mut h, 1);
        connecting |= has(&mut h, "Connecting them");
    }
    assert!(connecting);
    let titles = |h: &Harness| -> Vec<String> {
        let d = h.state.reviews.last().unwrap();
        d.drafts.iter().map(|d| d.title.clone()).collect()
    };
    let found = titles(&h);
    assert_eq!(found[0], "Payment retries redesign");
    assert!(found.contains(&"OAuth migration".into()), "{found:?}");
    assert!(has(&mut h, "Apply selected changes"));

    for (say, reply) in [
        (
            "Merge payment retries and the OAuth migration",
            "I combined them",
        ),
        (
            "Split payment into code and discussions",
            "I moved the conversations",
        ),
        ("I always prefer Review !298 for Jon", "I renamed it."),
    ] {
        h.label("Tell me what you’d like to change…");
        h.frame(vec![Event::Text(say.into())]);
        h.frame(vec![key(Key::Enter)]);
        work(&mut h, 3);
        assert!(has_part(&mut h, reply), "{say}: {:?}", texts(&mut h));
        assert_ne!(titles(&h), found);
    }
    assert!(has(&mut h, "Suggested guidelines"));
    h.label("Undo last change");
    work(&mut h, 0);
    assert!(!has(&mut h, "Suggested guidelines"));
    let button = Plan::of(h.state.reviews.last().unwrap()).button();
    h.label(&button);
    work(&mut h, 0);
    let d = h.state.reviews.last().unwrap();
    assert_eq!(d.stage, Stage::Confirmed);
    assert!(h.state.streams.len() > streams);
    assert!(has_part(&mut h, "created"));
}

#[test]
fn a_change_of_the_hat_comes_into_view() {
    let mut s = reviewed();
    s.reviews[0].drafts = (101..=130)
        .map(|id| draft(id, &format!("Draft {id}"), &[11]))
        .collect();
    let mut h = open(s);
    assert!(has(&mut h, "Draft 101"));
    let d = review(&mut h);
    d.revision = 4;
    d.rules = vec![Rule {
        revision: 4,
        fresh: true,
        ..guideline(41, "Naming")
    }];
    for _ in 0..3 {
        h.frame(vec![]);
    }
    let room = h.size.y;
    let rule = at(&mut h, "The text of Naming");
    assert!(rule.y < room - 150., "{rule}");
    assert!(!has(&mut h, "Draft 101"));

    // An edit of their own leaves the list where it is.
    let before = at(&mut h, "Naming").y;
    tick(&mut h, "Naming", 23.);
    answer(&mut h);
    h.frame(vec![]);
    assert_eq!(at(&mut h, "Naming").y, before);
}

#[test]
fn drafts_that_changed_under_a_confirmation_stay_lit_with_its_notice() {
    let mut s = reviewed();
    s.reviews[0].drafts = (101..=130)
        .map(|id| draft(id, &format!("Draft {id}"), &[11]))
        .collect();
    let mut h = open(s);
    h.label("Create 30 workstreams");
    assert_eq!(told(&h), ["Confirm 20@3"]);
    let d = review(&mut h);
    d.revision = 4;
    let last = d.drafts.last_mut().unwrap();
    (last.revision, last.fresh) = (4, true);
    h.state.notice = "Something here has changed since.".into();
    for _ in 0..400 {
        h.frame(vec![]);
    }
    assert!(has(&mut h, "Draft 130"));
    assert!(h.live.shape.is_lit(true, 4));
    h.state.notice.clear();
    h.frame(vec![]);
    assert!(!h.live.shape.is_lit(true, 4));
}

/// Review 20 while the Sorting Hat works on it.
fn working(s: &mut State, status: &str) {
    s.tasks.push(domain::Task {
        id: 50,
        role: "Discover".into(),
        status: status.into(),
        review: Some(20),
        ..Default::default()
    });
}

#[test]
fn a_review_asks_for_the_lookups_that_wait_for_the_person() {
    // The turn that wants the lookup has ended, and nothing goes on before the person decides.
    let asking = |stage, purpose, drafts| {
        let mut s = reviewed();
        let d = &mut s.reviews[0];
        (d.stage, d.purpose, d.found.connecting) = (stage, purpose, true);
        d.drafts.truncate(drafts);
        working(&mut s, "Completed");
        s.proposals.push(Proposal {
            id: 51,
            revision: 1,
            change: Change::Read("thread".into()),
            requester: Some(50),
            target: "GitLab · pay/api!77".into(),
            ..Default::default()
        });
        Harness::new(s)
    };
    let related = Purpose::Related(Some(5));
    for (stage, purpose, drafts, screen, stop) in [
        (Stage::Searching, Purpose::Work, 0, Drafts(20), "Cancel"),
        (Stage::Searching, Purpose::Work, 2, Drafts(20), "Stop"),
        // The person has asked for a change.
        (Stage::Ready, Purpose::Work, 2, Drafts(20), "Stop"),
        (Stage::Ready, Purpose::Work, 0, Drafts(20), "Stop"),
        (Stage::Searching, related, 0, Chat(5), "Cancel"),
        (Stage::Searching, related, 1, Chat(5), "Stop"),
    ] {
        let mut h = asking(stage, purpose, drafts);
        h.live.go(screen);
        for text in ["GitLab · pay/api!77", "Waiting for your answer", stop] {
            h.sees(text);
        }
        for approve in [true, false] {
            h.label(if approve { "Approve" } else { "Reject" });
            let decided = h.commands.pop();
            assert!(
                matches!(decided, Some(Command::Decide { id: 51, approve: yes, .. }) if yes == approve)
            );
        }
        // Allowed, it goes on by itself.
        h.state.proposals[0].status = Status::Sending;
        h.misses("Approve");
        h.misses("Waiting for your answer");
        h.sees(stop);
    }
    // The Sorting Hat's own chat has it in its tray, and only there.
    let mut h = asking(Stage::Searching, Purpose::Related(None), 0);
    h.live.go(Chat(0));
    h.sees("1 approval waiting");
    let approve = h.texts().iter().filter(|t| *t == "Approve").count();
    assert_eq!(approve, 1);
}

#[test]
fn an_answer_without_drafts_shows_with_a_way_to_give_a_clue() {
    let mut s = reviewed();
    let d = &mut s.reviews[0];
    d.drafts.clear();
    d.sources = vec![8];
    d.from = 0;
    d.found.events = 342;
    d.talk = vec![Remark {
        at: 1,
        mine: false,
        text: "Which channel was it in?".into(),
    }];
    let shown = [
        "Which channel was it in?",
        "I looked through 342 events from GitLab.",
    ];
    let mut h = open(s);
    shown.iter().for_each(|text| h.sees(text));
    h.sees("A channel, a teammate or a ticket could help…");

    review(&mut h).purpose = Purpose::Related(Some(5));
    h.live.go(Chat(5));
    shown.iter().for_each(|text| h.sees(text));
    h.label("Give a clue");
    assert_eq!(h.live.screen, Drafts(20));
    shown.iter().for_each(|text| h.sees(text));
}

#[test]
fn everything_that_a_search_could_not_look_at_can_be_read() {
    let all = [
        "GitLab has nothing from before Dec 20.",
        "You declined to look up the discussion of pay/api!77 in GitLab.",
        "Slack is still importing older events.",
    ];
    let mut s = reviewed();
    let d = &mut s.reviews[0];
    d.purpose = Purpose::Related(Some(5));
    d.missing = all.map(Into::into).into();
    let read = |h: &mut Harness| {
        let line = h.frame(vec![]).into_iter();
        let mut line = line.filter(|(text, _)| text == all[0]);
        h.click(line.next().unwrap().1);
        all.iter().for_each(|text| h.sees(text));
        h.frame(vec![key(Key::Escape)]);
        h.misses(all[2]);
    };
    let mut h = open(s);
    h.misses(all[2]);
    read(&mut h);

    // Without any result, the coordinator says first where it has looked. The screens do, too.
    let d = review(&mut h);
    d.drafts.clear();
    d.found.events = 342;
    d.from = 0;
    d.missing
        .insert(0, "Nothing in 342 events from GitLab matches this.".into());
    for screen in [Drafts(20), Chat(5)] {
        h.live.go(screen);
        h.sees("I looked through 342 events.");
        assert!(!has_part(&mut h, "Nothing in 342"));
        read(&mut h);
    }
}

#[test]
fn a_second_click_on_stop_or_look_back_takes_nothing_away() {
    let mut s = reviewed();
    s.reviews[0].purpose = Purpose::Related(Some(5));
    s.reviews[0].drafts.truncate(1);
    working(&mut s, "Running");
    let mut h = Harness::new(s);
    h.live.go(Chat(5));
    let stop = at(&mut h, "Stop");
    h.click(stop);
    assert_eq!(told(&h), ["Stop 20"]);
    // The turn ends between the two clicks. The drafts are as they were.
    h.state.tasks[0].status = "Stopped".into();
    h.frame(vec![]);
    h.click(stop);
    assert_eq!(told(&h), ["Stop 20"]);

    // The next page has its “Cancel” about where the button was.
    let d = review(&mut h);
    d.purpose = Purpose::Work;
    d.drafts.clear();
    d.missing = vec!["Slack is still importing older events.".into()];
    h.live.go(Drafts(20));
    h.commands.clear();
    let more = at(&mut h, "Look back 30 days");
    h.click(more);
    review(&mut h).stage = Stage::Searching;
    h.frame(vec![]);
    h.click(more);
    assert_eq!(told(&h), ["Widen 20@3 30"]);
    for _ in 0..30 {
        h.frame(vec![]);
    }
    h.click(more);
    assert_eq!(told(&h)[1], "Close 20");
}

#[test]
fn a_typed_title_is_saved_although_its_row_was_scrolled_away() {
    let mut h = open(huge());
    h.label("Draft 101");
    h.write(" typed");
    let down = Event::MouseWheel {
        unit: MouseWheelUnit::Point,
        delta: vec2(0., -900.),
        phase: TouchPhase::Move,
        source: MouseWheelSource::Wheel,
        modifiers: Modifiers::NONE,
    };
    h.frame(vec![Event::PointerMoved(pos2(740., 400.)), down]);
    for _ in 0..60 {
        h.frame(vec![]);
    }
    assert!(!has_part(&mut h, "Draft 101"));
    h.label("Draft 118");
    let rename = "Edit 20@3 [Rename { draft: 101, title: \"Draft 101 typed\" }]";
    assert_eq!(told(&h), [rename]);
}

#[test]
fn two_guidelines_can_be_edited_side_by_side() {
    let mut s = reviewed();
    let naming = Rule {
        selected: true,
        ..guideline(41, "Naming")
    };
    s.reviews[0].rules = vec![naming, guideline(42, "Tickets")];
    let mut h = open(s);
    h.size.y = 1100.;
    for (name, more) in [("Naming", ", in my words"), ("Tickets", ", too")] {
        // The one before is a form now, so this belongs to the next.
        h.label("Edit");
        h.label(&format!("The text of {name}"));
        h.key(Key::End);
        h.write(more);
    }
    h.sees("The text of Naming, in my words");
    h.sees("The text of Tickets, too");
    // It would save the old texts.
    h.label("Create 2 workstreams and 1 guideline");
    assert!(h.commands.is_empty());
    h.label("Save");
    answer(&mut h);
    // In other words, it isn't what they had checked.
    h.label("Create 2 workstreams");
    assert!(h.commands.is_empty());
    h.label("Cancel");
    h.label("Create 2 workstreams");
    assert_eq!(told(&h), ["Confirm 20@4"]);
    let rules = review(&mut h).rules.iter().map(|r| r.text.as_str());
    let texts: Vec<_> = rules.collect();
    assert_eq!(
        texts,
        ["The text of Naming, in my words", "The text of Tickets"]
    );
}
