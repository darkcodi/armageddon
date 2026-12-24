use super::*;
use crate::domain::{
    self, Connection, Delivery, Guideline, GuidelineScope, Proposal, Source, State, Status,
    Workspace,
};
use serde_json::json;

const HOUR: Time = 3600;

/// Workstreams 1 and 2, bridge 3, and the events 11 to 20, an hour apart. The last two still
/// wait to be sorted.
pub(crate) fn state() -> State {
    let mut s = State {
        next: 20,
        intake_cursor: Some(20),
        ..Default::default()
    };
    for (id, name) in [(1, "Checkout"), (2, "Support")] {
        s.streams.push(Workspace {
            id,
            name: name.into(),
            ..Default::default()
        });
    }
    s.connections.push(Connection {
        id: 3,
        source: Source::Slack,
        name: "Slack".into(),
        account: "me".into(),
        enabled: true,
        revision: 1,
        ..Default::default()
    });
    for id in 11..=20 {
        s.events.push(event(id));
    }
    s
}
pub(crate) fn event(id: Id) -> Event {
    Event {
        id,
        connection: 3,
        source: Source::Slack,
        data: Delivery {
            key: format!("m{id}"),
            title: format!("Message {id}"),
            at: id as Time * HOUR,
            target: json!({"object":format!("slack:thread:{}", id / 3)}),
            ..Default::default()
        }
        .into(),
        received: 100 * HOUR,
        revision: 1,
        pending: id > 18,
        ..Default::default()
    }
}
pub(crate) fn suggestion(id: Id, name: &str, events: &[Id]) -> Proposal {
    Proposal {
        id,
        body: name.into(),
        events: events.to_vec(),
        change: domain::Change::Create,
        revision: 1,
        ..Default::default()
    }
}
pub(crate) fn hat_rule(id: Id, name: &str, text: &str) -> Guideline {
    Guideline {
        scope: GuidelineScope::sorting_hat(),
        id,
        name: name.into(),
        text: text.into(),
        revision: 1,
    }
}
pub(crate) fn because(events: &[Id], sure: bool) -> Vec<Reason> {
    let reason = |&event: &Id| Reason {
        event,
        why: format!("Says so in #{event}"),
        sure,
    };
    events.iter().map(reason).collect()
}
pub(crate) fn create(title: &str, goal: Goal, events: Vec<Reason>) -> Change {
    Change::Create {
        draft: Box::new(Draft {
            title: title.into(),
            goal,
            selected: true,
            activity: Activity::Ongoing,
            why: "Open review".into(),
            summary: format!("About {title}"),
            briefing: format!("History of {title}"),
            ..Default::default()
        }),
        events,
    }
}
pub(crate) fn rule(name: &str, text: &str) -> Change {
    Change::Suggest {
        rule: Box::new(Rule {
            name: name.into(),
            text: text.into(),
            ..Default::default()
        }),
    }
}

/// A review and the workspace that it looks at.
struct Run {
    d: Discovery,
    s: State,
}
impl Run {
    fn new() -> Self {
        let d = Discovery {
            id: 9,
            revision: 1,
            from: 0,
            to: 50 * HOUR,
            through: 20,
            stage: Stage::Ready,
            ..Default::default()
        };
        Self { d, s: state() }
    }
    /// “Retries” (21) has 11 to 14 for sure and maybe 15. “Login” (22) has 16 and 17, and maybe
    /// 15 as well.
    fn two() -> Self {
        let mut run = Self::new();
        let mut first = because(&[11, 12, 13, 14], true);
        first.extend(because(&[15], false));
        let mut second = because(&[16, 17], true);
        second.extend(because(&[15], false));
        run.hat(create("Retries", Goal::New, first)).unwrap();
        run.hat(create("Login", Goal::New, second)).unwrap();
        assert_eq!(run.ids(), [21, 22]);
        run
    }
    fn by(&mut self, by: By, changes: Vec<Change>) -> Result<(), String> {
        let mut next = self.s.next;
        let done = self.d.edit(changes, by, &self.s, &mut next);
        assert!(done.is_ok() || next == self.s.next);
        self.s.next = next;
        done
    }
    fn hat(&mut self, c: Change) -> Result<(), String> {
        self.by(By::Hat, vec![c])
    }
    fn person(&mut self, c: Change) -> Result<(), String> {
        self.by(By::Person, vec![c])
    }
    /// It says why, and leaves everything as it was.
    fn refused(&mut self, by: By, c: Change, why: &str) {
        let before = self.d.clone();
        // Not even what came before it in the same edit stays.
        let first = rule("Before", "Something else");
        let error = self.by(by, vec![first, c]).unwrap_err();
        assert!(error.contains(why), "{error}");
        assert_eq!(self.d, before);
    }
    fn ids(&self) -> Vec<Id> {
        self.d.drafts.iter().map(|d| d.id).collect()
    }
    fn draft(&self, id: Id) -> &Draft {
        self.d.draft(id).unwrap()
    }
    fn row(&self, draft: Id, event: Id) -> &Evidence {
        let mut rows = self.draft(draft).evidence.iter();
        rows.find(|row| row.event == event).unwrap()
    }
    fn events(&self, draft: Id) -> Vec<Id> {
        let rows = self.draft(draft).evidence.iter();
        let mut ids: Vec<_> = rows.map(|row| row.event).collect();
        ids.sort_unstable();
        ids
    }
    fn included(&self, draft: Id) -> Vec<Id> {
        let rows = self.draft(draft).evidence.iter();
        let mut ids: Vec<_> = rows
            .filter(|row| row.included)
            .map(|row| row.event)
            .collect();
        ids.sort_unstable();
        ids
    }
    fn fresh(&self) -> Vec<Id> {
        let fresh = self.d.drafts.iter().filter(|d| d.fresh);
        fresh.map(|d| d.id).collect()
    }
    fn event(&mut self, id: Id) -> &mut Event {
        self.s.events.iter_mut().find(|e| e.id == id).unwrap()
    }
    /// What an edit restores, without what only tells changes apart.
    fn content(&self) -> (Vec<Draft>, Vec<Rule>) {
        let mut d = self.d.clone();
        for draft in &mut d.drafts {
            (draft.fresh, draft.revision) = (false, 0);
        }
        for rule in &mut d.rules {
            (rule.fresh, rule.revision) = (false, 0);
        }
        (d.drafts, d.rules)
    }
}

#[test]
fn possible_events_start_left_out_and_only_one_draft_includes_an_event() {
    let mut run = Run::two();
    assert_eq!(run.events(21), [11, 12, 13, 14, 15]);
    assert_eq!(run.included(21), [11, 12, 13, 14]);
    assert_eq!(run.included(22), [16, 17]);
    assert_eq!(run.row(21, 11).reason, "Says so in #11");

    let include = |draft, on| Change::Include {
        draft,
        event: 15,
        on,
    };
    run.person(include(21, true)).unwrap();
    assert_eq!(run.included(21), [11, 12, 13, 14, 15]);
    // The other draft still lists it. Taking it in there leaves it out here, for all to see.
    run.person(include(22, true)).unwrap();
    assert_eq!(run.included(21), [11, 12, 13, 14]);
    assert_eq!(run.included(22), [15, 16, 17]);
    assert_eq!(run.fresh(), [21, 22]);

    // For sure it is only ever in one. The other one loses it.
    let sure = Change::Add {
        draft: 21,
        events: because(&[15, 16], true),
    };
    run.hat(sure).unwrap();
    assert_eq!(run.included(21), [11, 12, 13, 14, 15, 16]);
    assert_eq!(run.events(22), [17]);
    // What is certain here can still be possible there, but stays left out.
    let maybe = Change::Add {
        draft: 22,
        events: because(&[11], false),
    };
    run.hat(maybe).unwrap();
    assert!(run.row(21, 11).included && !run.row(22, 11).included);

    // What the person puts somewhere is in, and nowhere else.
    let event = |event| Reason {
        event,
        why: String::new(),
        sure: false,
    };
    let add = Change::Add {
        draft: 22,
        events: vec![event(12), event(18)],
    };
    run.person(add).unwrap();
    assert!(!run.events(21).contains(&12));
    let (moved, new) = (run.row(22, 12), run.row(22, 18));
    assert_eq!(
        (moved.reason.as_str(), moved.sure, moved.included),
        ("Says so in #12", true, true)
    );
    assert_eq!(
        (new.reason.as_str(), new.sure, new.included),
        ("Added by you.", false, true)
    );
    // A draft that has given everything away is gone.
    let rest = because(&[11, 13, 14, 15, 16], true);
    run.hat(Change::Add {
        draft: 22,
        events: rest,
    })
    .unwrap();
    assert_eq!(run.ids(), [22]);
}

#[test]
fn a_refused_change_says_why_and_takes_the_whole_edit_back() {
    let mut run = Run::two();
    run.event(18).data.target["deleted"] = json!(true);
    run.event(20).data.at = 60 * HOUR;
    let late = event(23);
    run.s.events.push(late);
    run.d.through = 20;
    let long = "x".repeat(9000);
    let add = |event| Change::Add {
        draft: 21,
        events: because(&[event], true),
    };
    let rename = |title: &str| Change::Rename {
        draft: 21,
        title: title.into(),
    };
    let merge = |into, from: &[Id]| Change::Merge {
        into,
        from: from.into(),
        title: None,
    };
    let split = |parts: &[&[Id]], sure| Change::Split {
        draft: 21,
        parts: parts
            .iter()
            .map(|ids| Part {
                title: "Part".into(),
                events: because(ids, sure),
            })
            .collect(),
    };
    let describe = |summary: &str| Change::Describe {
        draft: 21,
        activity: None,
        summary: Some(summary.into()),
        briefing: None,
    };
    let unknown = Change::Remove { draft: 99 };
    let include = |event| Change::Include {
        draft: 21,
        event,
        on: true,
    };
    let aim = |goal| Change::Aim { draft: 21, goal };
    let cases = [
        (unknown, "Draft #99 isn't in this review"),
        (add(99), "Event #99 isn't available"),
        (add(23), "isn't among those"),
        (add(20), "isn't among those"),
        (add(18), "was deleted"),
        (include(17), "isn't in “Retries”"),
        (rename("  "), "Enter a title"),
        (rename(&long), "within 200 bytes"),
        (rename("Two\nlines"), "one line"),
        (describe(&long), "within 2000 bytes"),
        (merge(21, &[]), "at least two"),
        (merge(21, &[21]), "at least two"),
        (merge(21, &[22, 22]), "only be merged once"),
        (merge(21, &[99]), "Draft #99"),
        (split(&[], true), "Name the events"),
        (split(&[&[]], true), "Name the events"),
        (split(&[&[16]], true), "isn't in “Retries”"),
        (split(&[&[11, 11]], true), "once in a part"),
        (split(&[&[11], &[11, 12]], true), "two drafts"),
        (aim(Goal::Stream(0)), "active workstream"),
        (aim(Goal::Stream(99)), "active workstream"),
        (aim(Goal::Proposal(5, 1)), "suggestion has changed"),
        (create("", Goal::New, because(&[11], true)), "Enter a title"),
        (create("Empty", Goal::New, vec![]), "at least one event"),
        (rule("", "Text"), "a name for the guideline"),
        (rule("Name", " "), "Enter the guideline"),
        (rule("Name", &long), "within 4000 bytes"),
        (rule(&"x".repeat(101), "Text"), "up to 100 characters"),
    ];
    for (change, why) in cases {
        run.refused(By::Hat, change, why);
    }
    // A sure event can't come without a reason, except from the person.
    let bare = Change::Add {
        draft: 21,
        events: vec![Reason {
            event: 19,
            why: " ".into(),
            sure: true,
        }],
    };
    run.refused(By::Hat, bare, "Say why event #19");
    let twice = vec![
        Change::Merge {
            into: 21,
            from: vec![22],
            title: None,
        },
        Change::Merge {
            into: 21,
            from: vec![22],
            title: None,
        },
    ];
    let before = run.d.clone();
    assert!(run.by(By::Person, twice).unwrap_err().contains("once"));
    assert!(run.by(By::Person, vec![]).is_err());
    let many = (0..201).map(|_| rename("Again")).collect();
    assert!(run.by(By::Person, many).is_err());
    assert_eq!(run.d, before);
}

#[test]
fn a_merge_keeps_each_event_once_with_its_stronger_reason() {
    let mut run = Run::two();
    run.person(Change::Select {
        draft: 21,
        on: false,
    })
    .unwrap();
    let state = Change::Describe {
        draft: 21,
        activity: Some((Activity::Completed, "Merged".into())),
        summary: None,
        briefing: None,
    };
    run.hat(state).unwrap();
    // The same event for sure here, only possible there, and with another reason.
    let sure = Change::Add {
        draft: 22,
        events: vec![Reason {
            event: 15,
            why: "Same ticket".into(),
            sure: true,
        }],
    };
    run.hat(sure).unwrap();
    let maybe = Change::Add {
        draft: 21,
        events: because(&[15], false),
    };
    run.hat(maybe).unwrap();
    run.hat(Change::Merge {
        into: 21,
        from: vec![22],
        title: Some(" Payments ".into()),
    })
    .unwrap();
    assert_eq!(run.ids(), [21]);
    assert_eq!(run.events(21), [11, 12, 13, 14, 15, 16, 17]);
    let row = run.row(21, 15);
    assert_eq!(
        (row.reason.as_str(), row.sure, row.included),
        ("Same ticket", true, true)
    );
    let d = run.draft(21);
    assert_eq!((d.title.as_str(), d.selected), ("Payments", true));
    // What is still going on decides, and neither history is lost.
    assert_eq!(
        (d.activity, d.why.as_str()),
        (Activity::Ongoing, "Open review")
    );
    assert_eq!(d.briefing, "History of Retries\n\nHistory of Login");
    assert!(d.fresh);

    run.d.undo().unwrap();
    assert_eq!(run.ids(), [21, 22]);
    assert_eq!(run.draft(21).title, "Retries");
    assert!(!run.draft(21).selected && run.draft(22).selected);
    assert_eq!(run.row(22, 15).reason, "Same ticket");
    assert!(!run.row(21, 15).sure);
}

#[test]
fn a_merge_goes_where_one_of_the_drafts_already_goes() {
    let mut run = Run::two();
    run.event(16).removed_links = vec![1];
    run.event(11).removed_links = vec![1];
    run.hat(create("More", Goal::Stream(1), because(&[18], true)))
        .unwrap();
    run.hat(Change::Merge {
        into: 21,
        from: vec![22, 23],
        title: None,
    })
    .unwrap();
    assert_eq!(run.draft(21).goal, Goal::Stream(1));
    // They took these out of that workstream before. A merge doesn't bring them back.
    assert!(!run.row(21, 11).included && !run.row(21, 16).included);
    assert!(run.row(21, 12).included && run.row(21, 18).included);
}

/// They agreed to a move to the place that the draft had, not to any.
#[test]
fn a_merge_into_a_draft_for_another_place_takes_back_what_they_agreed_to() {
    let mut run = Run::new();
    run.event(11).links = vec![2];
    let retries = create("Retries", Goal::New, because(&[11, 12], true));
    let checkout = create("Checkout", Goal::Stream(1), because(&[14], true));
    run.by(By::Hat, vec![retries, checkout]).unwrap();
    run.person(Change::AllowMove {
        draft: 21,
        event: 11,
        on: true,
    })
    .unwrap();
    for (into, from) in [(22, 21), (21, 22)] {
        let before = run.d.clone();
        run.hat(Change::Merge {
            into,
            from: vec![from],
            title: None,
        })
        .unwrap();
        assert_eq!(run.draft(into).goal, Goal::Stream(1));
        assert!(run.row(into, 11).included && !run.row(into, 11).moves);
        run.d = before;
    }
}

#[test]
fn a_split_moves_some_events_and_leaves_doubtful_ones_to_the_person() {
    let mut run = Run::two();
    let out = Change::Include {
        draft: 21,
        event: 12,
        on: false,
    };
    run.person(out).unwrap();
    let part = |title: &str, sure: &[Id], maybe: &[Id]| Part {
        title: title.into(),
        events: [because(sure, true), because(maybe, false)].concat(),
    };
    let parts = vec![
        part("Backend", &[11, 12], &[13]),
        part("Product", &[15], &[13]),
    ];
    run.hat(Change::Split { draft: 21, parts }).unwrap();
    // The new ones come right after it, and what wasn't named has stayed.
    assert_eq!(run.ids(), [21, 23, 24, 22]);
    assert_eq!(run.events(21), [14]);
    assert_eq!(run.events(23), [11, 12, 13]);
    // They had left out 12 themselves. 13 could go either way.
    assert_eq!(run.included(23), [11]);
    assert_eq!(run.events(24), [13, 15]);
    assert_eq!(run.included(24), [15]);
    // It is sure there now, so the other draft no longer lists it.
    assert_eq!(run.events(22), [16, 17]);
    assert!(run.draft(23).selected && run.draft(24).selected);
    assert_eq!(run.draft(24).activity, Activity::Ongoing);

    run.d.undo().unwrap();
    assert_eq!(run.ids(), [21, 22]);
    assert_eq!(run.events(21), [11, 12, 13, 14, 15]);
    assert_eq!(run.events(22), [15, 16, 17]);

    // Without anything left it makes way for its parts.
    let parts = vec![part("All", &[11, 12, 13, 14], &[15])];
    run.hat(Change::Split { draft: 21, parts }).unwrap();
    assert_eq!(run.ids(), [25, 22]);
}

#[test]
fn undo_brings_back_one_edit_as_a_whole() {
    let mut run = Run::two();
    run.hat(rule("Naming", "Use short names")).unwrap();
    let id = run.d.rules[0].id;
    run.person(Change::SelectRule { rule: id, on: true })
        .unwrap();
    let before = run.content();
    let revision = run.d.revision;
    let edit = vec![
        Change::Rename {
            draft: 22,
            title: "Sign-in".into(),
        },
        Change::Select {
            draft: 22,
            on: false,
        },
        Change::Include {
            draft: 22,
            event: 15,
            on: true,
        },
        Change::Remove { draft: 21 },
        create("Third", Goal::New, because(&[18], true)),
        rule("Naming", "Use short English names"),
    ];
    run.by(By::Hat, edit).unwrap();
    assert_eq!(run.d.revision, revision + 1);
    let r = &run.d.rules[0];
    assert_eq!((r.id, r.selected, r.fresh), (id, false, true));
    assert_eq!(r.before, "Use short names");
    let after = run.content();
    run.person(Change::Rename {
        draft: 22,
        title: "Accounts".into(),
    })
    .unwrap();

    run.d.undo().unwrap();
    assert_eq!(run.content(), after);
    run.d.undo().unwrap();
    assert_eq!(run.content(), before);
    // It is a change like any other. Nothing that was made for an earlier state fits again.
    assert_eq!(run.d.revision, revision + 4);
    assert_eq!(run.fresh(), [21, 22]);
    assert!(run.draft(21).revision == run.d.revision && run.d.rules[0].fresh);
    while run.d.undo().is_ok() {}
    assert!(run.d.drafts.is_empty() && run.d.rules.is_empty());
}

#[test]
fn only_real_changes_count_and_the_steps_to_undo_have_a_limit() {
    let mut run = Run::two();
    let before = run.d.clone();
    run.person(Change::Select {
        draft: 21,
        on: true,
    })
    .unwrap();
    assert_eq!(run.d, before);
    // The person sees their own check mark, and a change by the Sorting Hat is pointed out.
    let select = |on| Change::Select { draft: 21, on };
    run.person(select(false)).unwrap();
    assert!(run.fresh().is_empty() && run.d.revision == before.revision + 1);
    run.hat(select(true)).unwrap();
    assert_eq!(run.fresh(), [21]);

    for n in 0..80 {
        let title = format!("Name {n}");
        run.person(Change::Rename { draft: 22, title }).unwrap();
    }
    assert_eq!(run.d.undo.len(), 50);
    // A step only holds what it changed.
    assert!(run.d.undo.iter().all(|e| e.drafts.len() == 1));

    // Steps with much evidence are fewer.
    for id in 24..=1000 {
        run.s.events.push(event(id));
    }
    run.d.through = 2000;
    run.d.to = Time::MAX;
    let events: Vec<_> = (24..=1000).collect();
    run.s.next = 2000;
    run.hat(create("Big", Goal::New, because(&events, true)))
        .unwrap();
    let big = *run.ids().last().unwrap();
    for n in 0..20 {
        let title = format!("Big {n}");
        run.person(Change::Rename { draft: big, title }).unwrap();
    }
    assert_eq!(run.d.undo.len(), 8);
    assert!(run.d.undo().is_ok());
    assert_eq!(run.draft(big).title, "Big 18");
}

#[test]
fn a_review_has_room_for_only_so_much() {
    let mut run = Run::new();
    for id in 24..=6000 {
        run.s.events.push(event(id));
    }
    run.d.through = 6000;
    run.d.to = Time::MAX;
    run.s.next = 6000;
    let events: Vec<Id> = (24..=6000).collect();
    let big = |n: usize| {
        let ids = &events[n * 1000..][..1000];
        create("Big", Goal::New, because(ids, true))
    };
    let all = because(&events[..1001], true);
    assert!(run.hat(create("All", Goal::New, all)).is_err());
    run.by(By::Hat, (0..4).map(big).collect()).unwrap();
    assert!(run.hat(big(4)).unwrap_err().contains("4000"));

    let mut run = Run::new();
    let small = |_| create("Small", Goal::New, because(&[11], false));
    run.by(By::Hat, (0..60).map(small).collect()).unwrap();
    assert!(run.hat(small(0)).unwrap_err().contains("60 drafts"));
    let rules = (0..12).map(|n| rule(&format!("Rule {n}"), &format!("Do {n}")));
    run.by(By::Hat, rules.collect()).unwrap();
    assert!(run.hat(rule("One more", "Do more")).is_err());
}

#[test]
fn the_sorting_hat_cannot_agree_in_the_persons_place() {
    let mut run = Run::two();
    run.event(11).links = vec![1, 2];
    run.event(12).removed_links = vec![2];
    run.d.refresh(&run.s);
    run.hat(rule("Naming", "Use short names")).unwrap();
    let id = run.d.rules[0].id;
    let check = |on| Change::SelectRule { rule: id, on };
    run.refused(By::Hat, check(true), "Only the person");
    run.person(check(true)).unwrap();
    run.hat(check(false)).unwrap();

    let allow = |event| Change::AllowMove {
        draft: 21,
        event,
        on: true,
    };
    run.refused(By::Hat, allow(11), "Only the person");
    run.refused(By::Person, allow(13), "in no other workstream");
    run.person(allow(11)).unwrap();
    assert!(run.row(21, 11).moves);
    // They agreed to a move to that place, not to any.
    run.hat(Change::Aim {
        draft: 21,
        goal: Goal::Stream(2),
    })
    .unwrap();
    assert!(!run.row(21, 11).moves);

    // The person took 12 out of that workstream. It only comes back with their word.
    assert!(!run.row(21, 12).included && run.row(21, 13).included);
    let include = Change::Include {
        draft: 21,
        event: 12,
        on: true,
    };
    run.refused(By::Hat, include.clone(), "Only they can add it");
    let again = Change::Add {
        draft: 21,
        events: because(&[12], true),
    };
    run.hat(again).unwrap();
    assert!(!run.row(21, 12).included);
    run.person(include).unwrap();
    assert!(run.row(21, 12).included);
    let more = create("More", Goal::Stream(2), because(&[12], true));
    run.hat(more).unwrap();
    assert!(!run.row(run.ids()[2], 12).included);
}

#[test]
fn a_guideline_is_offered_once_and_never_checked_by_itself() {
    let mut run = Run::two();
    run.s.guidelines.push(hat_rule(
        5,
        "Pipelines",
        "Fold failed pipelines into their project.",
    ));
    run.s.guidelines.push(Guideline {
        scope: GuidelineScope::all(),
        ..hat_rule(6, "Tone", "Be brief")
    });
    let one = |run: &Run| {
        assert_eq!(run.d.rules.len(), 1);
        run.d.rules[0].clone()
    };
    let mut first = Rule {
        name: "Review naming".into(),
        text: "Name it “Review !<number> for <author>”.".into(),
        example: "Review !93 for Alex".into(),
        selected: true,
        ..Default::default()
    };
    let suggest = |rule: &Rule| Change::Suggest {
        rule: Box::new(rule.clone()),
    };
    run.hat(suggest(&first)).unwrap();
    let r = one(&run);
    assert!(!r.selected && r.fresh && r.before.is_empty());
    let check = Change::SelectRule {
        rule: r.id,
        on: true,
    };
    run.person(check.clone()).unwrap();

    // The same words again change nothing. Others under the same name change the same draft.
    let same = one(&run);
    run.hat(rule("Reviews", "name it  “review !<number> for <author>”"))
        .unwrap();
    assert_eq!(one(&run), same);
    first.text = "Name it “[<project>] Review !<number> for <author>”.".into();
    run.hat(suggest(&first)).unwrap();
    let r = one(&run);
    assert!(!r.selected && r.fresh && r.id == same.id);
    assert_eq!(r.before, same.text);

    // Dismissed, it isn't offered again here, unless the person takes that back.
    run.person(Change::DropRule { rule: r.id }).unwrap();
    assert!(run.d.rules.is_empty());
    run.refused(By::Hat, suggest(&first), "Don't offer it again");
    run.d.undo().unwrap();
    assert_eq!(one(&run).text, r.text);
    assert!(run.d.declined.is_empty());
    run.person(Change::DropRule { rule: r.id }).unwrap();

    // The Sorting Hat has this one already.
    run.hat(rule(
        "Failures",
        "fold failed pipelines into their  project",
    ))
    .unwrap();
    assert!(run.d.rules.is_empty());
    // By its name it is a change to the saved one, whose words are shown.
    run.hat(rule("pipelines", "Ignore failed pipelines"))
        .unwrap();
    let r = one(&run);
    assert_eq!(r.guideline, Some((5, 1)));
    assert_eq!(r.before, "Fold failed pipelines into their project.");
    let by_id = Change::Suggest {
        rule: Box::new(Rule {
            name: "CI".into(),
            text: "Ignore CI".into(),
            guideline: Some((5, 1)),
            ..Default::default()
        }),
    };
    run.hat(by_id).unwrap();
    assert_eq!((one(&run).id, one(&run).name.as_str()), (r.id, "CI"));
    assert_eq!(
        one(&run).before,
        "Fold failed pipelines into their project."
    );

    // One that Leads go by as well is never changed from here.
    let shared = Rule {
        guideline: Some((6, 1)),
        ..first.clone()
    };
    // They dismissed these words, but may still write what they want.
    run.refused(By::Person, suggest(&shared), "not only for the Sorting Hat");
    for (old, why) in [((5, 2), "has changed"), ((7, 1), "isn't there")] {
        let rule = Rule {
            id: r.id,
            guideline: Some(old),
            ..first.clone()
        };
        run.refused(By::Person, suggest(&rule), why);
    }
    run.hat(rule("Tone", "Use formal titles")).unwrap();
    let r = &run.d.rules[1];
    assert!(r.guideline.is_none() && r.conflict.contains("“Tone”"));
}

#[test]
fn a_saved_guideline_gets_another_name_without_another_text() {
    let mut run = Run::two();
    for (id, name, text) in [(5, "Pipelines", "Fold them"), (6, "Tone", "Be brief")] {
        run.s.guidelines.push(hat_rule(id, name, text));
    }
    let change = |name: &str, text: &str| Change::Suggest {
        rule: Box::new(Rule {
            name: name.into(),
            text: text.into(),
            guideline: Some((5, 1)),
            ..Default::default()
        }),
    };
    let shown = |run: &Run| {
        assert_eq!(run.d.rules.len(), 1);
        let r = &run.d.rules[0];
        (r.name.clone(), r.text.clone(), r.before.clone())
    };
    let is = |name: &str, text: &str| (name.to_owned(), text.to_owned(), "Fold them".to_owned());
    // The same once more is no change, and two of them never have one name.
    run.hat(change("Pipelines", "")).unwrap();
    assert!(run.d.rules.is_empty());
    run.refused(By::Hat, change("tone", ""), "called “tone” already");
    run.hat(change("CI noise", "")).unwrap();
    assert_eq!(shown(&run), is("CI noise", "Fold them"));

    // What was offered before stays when only the other one changes.
    run.hat(change("", "Ignore them")).unwrap();
    assert_eq!(shown(&run), is("CI noise", "Ignore them"));
    run.hat(change("Builds", "")).unwrap();
    assert_eq!(shown(&run), is("Builds", "Ignore them"));
    run.hat(change("CI noise", "Fold them")).unwrap();
    assert_eq!(shown(&run), is("CI noise", "Fold them"));

    // Dismissed, that name doesn't come back, but another one or another text may.
    let drop = Change::DropRule {
        rule: run.d.rules[0].id,
    };
    run.person(drop.clone()).unwrap();
    run.refused(By::Hat, change("CI noise", ""), "Don't offer it again");
    run.d.undo().unwrap();
    assert!(run.d.declined.is_empty());
    run.person(drop).unwrap();
    run.hat(change("Failed builds", "")).unwrap();

    // The person has other words for it meanwhile. The name alone doesn't take them back.
    let g = run.s.guidelines.iter_mut().find(|g| g.id == 5).unwrap();
    g.text = "Fold them quickly".into();
    g.revision = 2;
    assert!(!run.d.is_current(&run.s));
    run.d.refresh(&run.s);
    let r = &run.d.rules[0];
    assert_eq!(
        (r.name.as_str(), r.text.as_str(), r.guideline),
        ("Failed builds", "Fold them quickly", Some((5, 2)))
    );
}

#[test]
fn a_draft_that_goes_on_from_a_suggestion_shows_all_its_events() {
    let mut run = Run::two();
    run.d.from = 13 * HOUR;
    run.s
        .proposals
        .push(suggestion(5, "Retry work", &[11, 16, 19]));
    let aim = |draft, revision| Change::Aim {
        draft,
        goal: Goal::Proposal(5, revision),
    };
    run.refused(By::Hat, aim(21, 2), "suggestion has changed");
    run.hat(aim(21, 1)).unwrap();
    // 16 is in the other draft, and stays there until the person says otherwise.
    assert_eq!(run.events(21), [11, 12, 13, 14, 15, 16, 19]);
    assert_eq!(run.included(21), [11, 12, 13, 14, 19]);
    run.refused(By::Hat, aim(22, 1), "“Retries” already goes on");
    // Dropping one of them leaves it out, or else nobody would see that it isn't linked.
    let drop = Change::Drop {
        draft: 21,
        events: vec![15, 19],
    };
    run.hat(drop).unwrap();
    assert_eq!(run.events(21), [11, 12, 13, 14, 16, 19]);
    assert!(!run.row(21, 19).included);

    // Another event has joined the suggestion since.
    let p = &mut run.s.proposals[0];
    p.events.push(18);
    p.revision = 2;
    assert!(!run.d.is_current(&run.s));
    run.d.refresh(&run.s);
    assert_eq!(run.draft(21).goal, Goal::Proposal(5, 2));
    assert!(run.row(21, 18).included && run.draft(21).selected);
    assert_eq!(run.fresh(), [21]);

    // Approved elsewhere, it is a workstream. Declined, there is none.
    let p = &mut run.s.proposals[0];
    (p.status, p.stream) = (Status::Approved, 2);
    let mut approved = run.d.clone();
    approved.refresh(&run.s);
    let d = approved.draft(21).unwrap();
    assert_eq!((d.goal, d.selected), (Goal::Stream(2), true));
    run.s.proposals[0].status = Status::Rejected;
    run.d.refresh(&run.s);
    assert_eq!(
        (run.draft(21).goal, run.draft(21).selected),
        (Goal::New, false)
    );
    assert!(run.d.is_current(&run.s));
}

/// Only what is new in a suggestion joins its draft. What was taken out of the draft stays out,
/// wherever it went.
#[test]
fn a_changed_suggestion_brings_back_nothing_that_left_its_draft() {
    let split = |sure| Change::Split {
        draft: 21,
        parts: vec![Part {
            title: "Noise".into(),
            events: because(&[16, 17], sure),
        }],
    };
    let drop = Change::Drop {
        draft: 21,
        events: vec![16, 17],
    };
    let add = |events: &[Id]| create("Another", Goal::New, because(events, true));
    let leave_out = Change::Include {
        draft: 22,
        event: 17,
        on: false,
    };
    let remove = || Change::Remove { draft: 22 };
    let merge = Change::Merge {
        into: 23,
        from: vec![21],
        title: None,
    };
    for (name, edits) in [
        ("dropped", vec![drop]),
        ("split off as doubtful", vec![split(false)]),
        ("split off, then left out", vec![split(true), leave_out]),
        ("split off, then removed", vec![split(true), remove()]),
        ("moved, then removed", vec![add(&[11, 16, 17]), remove()]),
        // Another draft goes on from the suggestion then.
        ("merged", vec![split(true), remove(), add(&[12]), merge]),
    ] {
        let mut run = Run::new();
        run.s
            .proposals
            .push(suggestion(5, "Sign-in", &[15, 16, 17]));
        run.hat(create("Login", Goal::Proposal(5, 1), vec![]))
            .unwrap();
        edits.into_iter().for_each(|c| run.hat(c).unwrap());
        let draft = if name == "merged" { 23 } else { 21 };
        let mut left = run.included(draft);
        assert!(left.contains(&15) && !left.contains(&16), "{name}");
        // Only its name is another one, and then an event joins it.
        for (revision, new) in [(2, None), (3, Some(18))] {
            let p = &mut run.s.proposals[0];
            p.revision = revision;
            p.events.extend(new);
            run.d.refresh(&run.s);
            left.extend(new);
            assert_eq!(run.included(draft), left, "{name}");
        }
    }
}

#[test]
fn a_refresh_points_out_what_changed_and_forgets_what_was_agreed_for_it() {
    let mut run = Run::two();
    run.event(11).links = vec![1];
    run.event(12).links = vec![1];
    run.d.refresh(&run.s);
    for event in [11, 12] {
        run.person(Change::AllowMove {
            draft: 21,
            event,
            on: true,
        })
        .unwrap();
    }
    run.s.guidelines.push(hat_rule(5, "Pipelines", "Fold them"));
    run.hat(rule("Pipelines", "Ignore them")).unwrap();
    let id = run.d.rules[0].id;
    run.person(Change::SelectRule { rule: id, on: true })
        .unwrap();
    assert!(run.d.is_current(&run.s));
    let revision = run.d.revision;

    // Sorted elsewhere, edited, and deleted.
    let e = run.event(11);
    (e.links, e.revision) = (vec![2], 2);
    run.event(12).revision = 2;
    let e = run.event(13);
    (e.data.target["deleted"], e.revision) = (json!(true), 2);
    let g = &mut run.s.guidelines[0];
    (g.text, g.revision) = ("Fold them quickly".into(), 2);
    assert!(!run.d.is_current(&run.s));
    run.d.refresh(&run.s);
    assert!(run.d.is_current(&run.s));
    assert_eq!(run.d.revision, revision + 1);
    assert_eq!(run.fresh(), [21]);
    let row = run.row(21, 11);
    assert_eq!(
        (&row.links[..], row.moves, row.included),
        (&[2][..], false, true)
    );
    assert!(run.row(21, 12).moves);
    assert!(run.row(21, 13).gone && !run.row(21, 13).included);
    let include = |event| Change::Include {
        draft: 21,
        event,
        on: true,
    };
    run.refused(By::Person, include(13), "was deleted");
    let r = &run.d.rules[0];
    assert_eq!(
        (r.guideline, r.selected, r.fresh),
        (Some((5, 2)), false, true)
    );
    assert_eq!(r.before, "Fold them quickly");

    // Its bridge was removed. The person can still take the event in, and that holds.
    run.s.connections.retain(|_| false);
    run.s.guidelines[0].scope = GuidelineScope::all();
    run.s.streams[1].archived = true;
    run.d.refresh(&run.s);
    assert!(run.included(21).is_empty() && run.included(22).is_empty());
    let r = &run.d.rules[0];
    assert!(r.guideline.is_none() && !r.conflict.is_empty());
    run.person(include(14)).unwrap();
    assert!(run.d.is_current(&run.s));

    // An archived workstream leaves a new one, which they haven't agreed to.
    let mut run = Run::two();
    run.hat(Change::Aim {
        draft: 21,
        goal: Goal::Stream(2),
    })
    .unwrap();
    run.s.streams[1].archived = true;
    run.d.refresh(&run.s);
    let d = run.draft(21);
    assert_eq!((d.goal, d.selected, d.fresh), (Goal::New, false, true));
}
