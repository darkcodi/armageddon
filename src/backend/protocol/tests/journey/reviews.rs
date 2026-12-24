//! Phase 4: drafts that the person and the Sorting Hat change together, and what is saved of them.
use super::*;
use discovery::Change as Edit;

/// The agent of these reviews. It does what the person asks for in their words here.
const HAT: &str = r##"
if role == "Lead": return note("lead", task)
def words(d): return " ".join(e["what"] for e in d["events"])
def events(title, *parts):
    d = next(d for d in review["drafts"] if d["title"] == title)
    return [e["event"] for e in d["events"] if any(part in e["what"] for part in parts)]
if task.startswith("Make drafts"):
    note("made", edit(*(make(c) for c in data["candidates"])))
    return "I found %d possible workstreams." % len(data["candidates"])
if "Combine them" in task:
    one, two = named("Move the login to OAuth"), named("Refactor the authentication")
    edit(dict(op="merge", into=one, **{"from": [two]}, title="Authentication modernization"))
    return "I combined them into Authentication modernization."
if "Split payment retries" in task:
    code = events("Customers are charged twice", "GitLab")
    talk = events("Customers are charged twice", "#payments")
    both = events("Customers are charged twice", "Jira")
    note("split", edit(dict(op="split", draft=named("Customers are charged twice"), parts=[
        dict(title="Payment retries implementation", events=code + both),
        dict(title="Payment retries requirements", events=talk + both)])))
    return "%d events could belong to either group." % len(both)
if "database migration" in task:
    found = call("find_related", text="database migration")
    c = json.loads(found)["candidates"][0]
    note("found", edit(make(c, "Migrate to Postgres 18", events=[c["matches"][0]["event"]], sure=True, selected=True)))
    return "I found a discussion about it."
rules = [
    ("I need to review", "Review !154 for Sam", 'When I need to review someone else\'s MR, name the workstream "Review !<number> for <author>".'),
    ("Add the project name", "pay Review !154 for Sam", 'When I need to review someone else\'s MR, name the workstream "<project> Review !<number> for <author>".'),
    ("Put it in brackets", "[pay] Review !154 for Sam", 'When I need to review someone else\'s MR, name the workstream "[<project>] Review !<number> for <author>".'),
]
for ask, title, text in rules:
    if ask not in task: continue
    old = next(d for d in review["drafts"] if "fee table" in d["title"] or "!154" in d["title"])
    offered = [r["rule"] for r in review["guidelines_offered"]]
    note("rule", edit(dict(op="rename", draft=old["draft"], title=title), dict(op="suggest_guideline",
        name="Merge request review naming", text=text, their_words=ask, example=title,
        **(dict(rule=offered[0]) if offered else {}))))
    return "I renamed it. You can save this format as a guideline."
"##;

/// All of the work of the last month, as drafts.
fn drafts(home: &mut Home) -> Id {
    home.plan(HAT);
    home.send(Command::FindWork {
        sources: vec![],
        from: now() - 30 * DAY,
    });
    home.quiet();
    assert_eq!(home.review().stage, Stage::Ready);
    home.review().id
}
fn edit(home: &mut Home, changes: Vec<Edit>) {
    let (id, revision) = (home.review().id, home.review().revision);
    home.send(Command::EditReview {
        id,
        revision,
        changes,
    });
}
fn undo(home: &mut Home) {
    let (id, revision) = (home.review().id, home.review().revision);
    home.send(Command::UndoReview { id, revision });
}
fn ask(home: &mut Home, text: &str) {
    let (id, text) = (home.review().id, text.into());
    home.send(Command::AskReview { id, text });
    home.quiet();
}
fn titles(home: &Home) -> Vec<String> {
    let drafts = home.review().drafts.iter();
    drafts.map(|d| d.title.clone()).collect()
}
/// What the person sees of the drafts and guidelines, without the numbers of revisions.
fn seen(home: &Home) -> Vec<Value> {
    let d = home.review();
    let drafts = d.drafts.iter().map(|d| {
        let rows = d.evidence.iter();
        let rows: Vec<_> = rows.map(|r| json!([r.event, r.included, r.sure])).collect();
        json!([d.id, d.title, d.selected, rows])
    });
    let rules = d.rules.iter();
    let rules = rules.map(|r| json!([r.id, r.text, r.selected]));
    drafts.chain(rules).collect()
}

/// The release check, up to a confirmation with a guideline that was refined twice.
#[test]
fn drafts_are_merged_split_and_undone_and_only_the_chosen_ones_are_saved() {
    if !alone("reviews::drafts_are_merged_split_and_undone_and_only_the_chosen_ones_are_saved") {
        return;
    }
    let mut told = None;
    let (mut home, _) = Home::at_work(Lookback::Days(30), |home| told = Some(story(home)));
    let told = told.unwrap();
    let before = home.state().clone();
    let id = drafts(&mut home);
    let count = home.review().drafts.len();
    assert!(count >= 5, "{:?}", titles(&home));
    // The first drafts are where the person begins, and not something to undo.
    assert!(home.review().undo.is_empty());

    // By hand, and taken back.
    let first = seen(&home);
    let of = |home: &Home, title: &str| home.draft(title).id;
    let [one, two] = ["Move the login to OAuth", "Refactor the authentication"];
    let merge = Edit::Merge {
        into: of(&home, one),
        from: vec![of(&home, two)],
        title: Some("Login".into()),
    };
    edit(&mut home, vec![merge]);
    assert_eq!(home.review().drafts.len(), count - 1);
    undo(&mut home);
    assert_eq!(seen(&home), first);
    // By talk. What both had is there once.
    ask(
        &mut home,
        "OAuth migration and authentication refactoring are the same project. Combine them.",
    );
    let auth = home.draft("Authentication modernization");
    let ids: BTreeSet<_> = auth.evidence.iter().map(|row| row.event).collect();
    assert_eq!(ids.len(), auth.evidence.len());
    assert!(auth.fresh && auth.selected);
    let said = &home.review().talk;
    assert!(said.last().unwrap().text.contains("I combined them"));

    ask(
        &mut home,
        "Split payment retries into backend implementation and discussions with the product team.",
    );
    let part = |title: &str| {
        let rows = home.draft(title).evidence.iter();
        let (sure, open) = rows.partition::<Vec<_>, _>(|row| row.sure);
        assert!(sure.iter().all(|row| row.included) && open.iter().all(|row| !row.included));
        let ids = |rows: Vec<&discovery::Evidence>| -> BTreeSet<Id> {
            rows.iter().map(|row| row.event).collect()
        };
        (ids(sure), ids(open))
    };
    let (code, both) = part("Payment retries implementation");
    let (talk, same) = part("Payment retries requirements");
    assert!(!both.is_empty() && both == same && code.is_disjoint(&talk));
    assert!(code.contains(&home.event("gitlab:mr:pay/api!121").id));
    assert!(talk.contains(&home.event(&told.alex).id));
    assert!(!titles(&home).contains(&"Customers are charged twice".into()));

    // One message less, one draft less, and one that was missing.
    let requirements = of(&home, "Payment retries requirements");
    let message = home.event(&told.alex).id;
    let without = Edit::Include {
        draft: requirements,
        event: message,
        on: false,
    };
    edit(&mut home, vec![without]);
    ask(
        &mut home,
        "I also worked on a database migration. Did you find anything?",
    );
    let postgres = home.event(&told.postgres).id;
    let rows = &home.draft("Migrate to Postgres 18").evidence;
    assert!(rows.iter().any(|row| row.event == postgres && row.included));
    let off = Edit::Select {
        draft: of(&home, "Authentication modernization"),
        on: false,
    };
    edit(&mut home, vec![off]);

    // A preference for later, in three versions of one guideline.
    ask(
        &mut home,
        "For other people's merge requests that I need to review, use “Review !93 for Alex”.",
    );
    assert!(titles(&home).contains(&"Review !154 for Sam".into()));
    let rule = home.review().rules[0].clone();
    assert!(!rule.selected && rule.fresh && rule.guideline.is_none());
    let check = Edit::SelectRule {
        rule: rule.id,
        on: true,
    };
    edit(&mut home, vec![check.clone()]);
    let checked = seen(&home);
    ask(
        &mut home,
        "Add the project name at the beginning. Different projects can have the same MR number.",
    );
    let refined = home.review().rules[0].clone();
    assert_eq!((refined.id, &refined.before), (rule.id, &rule.text));
    assert!(!refined.selected && refined.text != rule.text);
    // Undo brings back the wording, the title and the check mark together.
    undo(&mut home);
    assert_eq!(seen(&home), checked);
    ask(&mut home, "Add the project name at the beginning, please.");
    ask(&mut home, "Put it in brackets.");
    let last = "[pay] Review !154 for Sam";
    assert!(titles(&home).contains(&last.into()));
    assert_eq!(home.review().rules.len(), 1);
    assert!(!home.review().rules[0].selected);
    edit(&mut home, vec![check]);

    // Up to here everything is only a draft.
    let s = home.state();
    assert_eq!(
        (&s.streams, &s.guidelines, &s.events),
        (&before.streams, &before.guidelines, &before.events)
    );
    assert!(s.tasks.iter().all(|t| t.role == "Discover"));
    assert!(s.proposals.is_empty() && s.messages.is_empty());

    // Closed and opened again, it is all still there. Only the latest version can be saved.
    let shown = home.review().clone();
    home.restart();
    assert_eq!(home.review(), &shown);
    let revision = shown.revision;
    let stale = Command::ConfirmReview {
        id,
        revision: revision - 1,
    };
    assert!(home.refused(stale).contains("changed in the meantime"));
    let chosen = shown.drafts.iter().filter(|d| d.selected);
    let chosen: Vec<_> = chosen.map(|d| d.title.clone()).collect();
    assert!(chosen.contains(&last.into()));
    assert!(!chosen.contains(&"Authentication modernization".into()));
    let rows = shown.drafts.iter().filter(|d| d.selected);
    let rows = rows.flat_map(|d| &d.evidence).filter(|row| row.included);
    let linked: BTreeSet<_> = rows.map(|row| row.event).collect();
    for _ in 0..2 {
        home.send(Command::ConfirmReview { id, revision });
        home.quiet();
        home.crash();
    }
    let s = home.state();
    let made: Vec<_> = s.streams.iter().map(|w| w.name.clone()).collect();
    assert_eq!(made, chosen);
    let done = home.review().done.unwrap();
    assert_eq!((done.created, done.guidelines), (chosen.len(), 1));
    let events = s.events.iter().filter(|e| !e.links.is_empty());
    let events: Vec<_> = events.map(|e| (e.id, e.links.len())).collect();
    assert!(events.iter().all(|(_, links)| *links == 1));
    let events: BTreeSet<_> = events.into_iter().map(|(id, _)| id).collect();
    assert_eq!(events, linked);
    assert!(!linked.contains(&message));
    assert_eq!(s.guidelines.len(), 1);
    assert_eq!(s.guidelines[0].scope, GuidelineScope::sorting_hat());
    assert!(s.guidelines[0].text.contains("[<project>]"));
    // One briefing for each of them, and nothing for anybody else.
    let mut turns: Vec<_> = s.tasks.iter().filter(|t| t.role == "Lead").collect();
    turns.sort_by_key(|t| t.stream);
    let turns: Vec<_> = turns.iter().map(|t| t.stream).collect();
    assert_eq!(turns, s.streams.iter().map(|w| w.id).collect::<Vec<_>>());
    assert_eq!(home.notes("lead").len(), chosen.len());
    let late = Edit::Rename {
        draft: requirements,
        title: "Late".into(),
    };
    let changes = vec![late];
    home.refused(Command::EditReview {
        id,
        revision: home.review().revision,
        changes,
    });
}

/// The same again with the guideline unchecked, and a newer edit of the person that wins.
#[test]
fn a_guideline_that_is_not_checked_leaves_only_the_names() {
    if !alone("reviews::a_guideline_that_is_not_checked_leaves_only_the_names") {
        return;
    }
    let (mut home, _) = Home::at_work(Lookback::Days(30), |home| {
        story(home);
    });
    let id = drafts(&mut home);
    // The person renames something while the Sorting Hat still thinks.
    home.plan(&format!(
        r##"
if role == "Discover" and "I need to review" in task:
    slow("Discover")
{HAT}
"##
    ));
    home.flag("slow-Discover", true);
    let text =
        "For other people's merge requests that I need to review, use “Review !93 for Alex”.";
    home.send(Command::AskReview {
        id,
        text: text.into(),
    });
    home.until_here("a turn", |home| !home.notes("began").is_empty());
    let draft = home.draft("Describe the deployment").id;
    let title = String::from("Deployment handbook");
    edit(&mut home, vec![Edit::Rename { draft, title }]);
    let mine = seen(&home);
    home.flag("go", true);
    home.quiet();
    let refused = home.notes("rule").pop().unwrap();
    assert!(refused.contains("changed since you last saw"), "{refused}");
    assert_eq!(seen(&home), mine);

    ask(&mut home, text);
    let rule = home.review().rules[0].clone();
    // Dismissed, it doesn't come back in this review, and the name stays.
    edit(&mut home, vec![Edit::DropRule { rule: rule.id }]);
    ask(&mut home, text);
    assert!(home.review().rules.is_empty());
    assert!(
        home.notes("rule")
            .pop()
            .unwrap()
            .contains("dismissed this guideline")
    );
    ask(&mut home, "Add the project name at the beginning.");
    let rule = &home.review().rules[0];
    assert!(!rule.selected);
    let revision = home.review().revision;
    home.send(Command::ConfirmReview { id, revision });
    home.quiet();
    let s = home.state();
    assert!(s.guidelines.is_empty() && s.proposals.is_empty());
    let mut names = s.streams.iter().map(|w| w.name.as_str());
    assert!(names.any(|name| name == "pay Review !154 for Sam"));
    assert!(!s.streams.iter().any(|w| w.name == "Deployment handbook"));
}

/// New activity while a review is open. It is sorted as ever, the drafts take it in only when the
/// person asks for it, and what they have changed stays.
#[test]
fn what_arrives_meanwhile_joins_a_review_when_the_person_asks() {
    if !alone("reviews::what_arrives_meanwhile_joins_a_review_when_the_person_asks") {
        return;
    }
    let mut told = None;
    let (mut home, _) = Home::at_work(Lookback::Days(30), |home| told = Some(story(home)));
    let told = told.unwrap();
    home.send(Command::Create {
        name: "Incidents".into(),
        first: String::new(),
        group: String::new(),
    });
    let incidents = home.state().streams[0].id;
    let id = drafts(&mut home);
    let draft = home.draft("Customers are charged twice").id;
    let title = String::from("Charged twice");
    edit(&mut home, vec![Edit::Rename { draft, title }]);
    let mine = seen(&home);

    let live = home.slack.reply(&told.talk, "dana", 0, "Twice again today");
    home.scan();
    let live = home.event(&live).id;
    assert_eq!(seen(&home), mine);
    // One of its events gets another place in the meantime. The person has to see that first.
    let revision = home.review().revision;
    let moved = home.event(&told.alex).clone();
    home.send(Command::Link {
        event: moved.id,
        revision: moved.revision,
        remove: None,
        add: Some(incidents),
    });
    let changed = home.draft("Charged twice");
    let row = changed.evidence.iter().find(|row| row.event == moved.id);
    assert!(changed.fresh && row.unwrap().links == [incidents]);
    home.refused(Command::ConfirmReview { id, revision });
    assert_eq!(home.sorted()[0].0, [live]);

    home.plan(
        r##"
if role != "Discover": return
for c in data["candidates"]:
    note("in_drafts", c.get("in_drafts"))
    old = [d["draft"] for d in c.get("in_drafts", [])]
    note("added", edit(dict(op="add", draft=old[0], candidate=c["candidate"]) if old else make(c)))
"##,
    );
    let (revision, from) = (home.review().revision, home.review().from);
    home.send(Command::WidenReview { id, revision, from });
    home.quiet();
    let titles = titles(&home);
    assert_eq!(titles.len(), mine.len(), "{titles:?}");
    let d = home.draft("Charged twice");
    assert_eq!(d.id, draft);
    assert!(
        d.evidence
            .iter()
            .any(|row| row.event == live && row.included)
    );
    let revision = home.review().revision;
    home.send(Command::ConfirmReview { id, revision });
    home.quiet();
    let stream = home
        .state()
        .streams
        .iter()
        .find(|w| w.name == "Charged twice");
    let stream = stream.unwrap().id;
    assert_eq!(home.state().event(live).unwrap().links, [stream]);
    // Nobody has agreed to take it away from where it is.
    assert_eq!(home.event(&told.alex).links, [incidents, stream]);
    assert!(home.pending().is_empty());
}

/// A draft that goes on from a suggestion which the person approves before they confirm it.
#[test]
fn a_suggestion_that_is_approved_meanwhile_gets_the_rest_and_no_twin() {
    if !alone("reviews::a_suggestion_that_is_approved_meanwhile_gets_the_rest_and_no_twin") {
        return;
    }
    let (mut home, [gitlab, ..]) = Home::at_work(Lookback::Days(30), |home| {
        story(home);
    });
    let mr = home.event("gitlab:mr:pay/api!121").id;
    home.plan(&format!(
        r##"
if role == "Hat":
    event = dict(bridge="connection-{gitlab}", id="gitlab:event:{mr}")
    note("routed", call("propose_routing", events=[event], propose="Idempotent payments", proposal_key="new_1", reason="Your merge request"))
    note("rule", call("propose_guideline", scope=["sorting_hat"], name="Titles", text="Prefer short titles.", reason="You said so"))
if role == "Discover":
    note("open", data["pending_streams"])
    c = next(c for c in data["candidates"] if c["title"] == "Customers are charged twice")
    key = data["pending_streams"][0]["key"]
    note("made", edit(dict(op="create", title=c["title"], candidate=c["candidate"], proposal_key=key, selected=True)))
"##
    ));
    // The chat offers a workstream and a guideline, and the person decides about each by itself.
    home.send(Command::Send {
        stream: 0,
        text: "Find a place for !121. I prefer short titles.".into(),
        events: vec![],
    });
    home.quiet();
    let open = |home: &Home, change: fn(&Change) -> bool| {
        let mut all = home.state().proposals.iter();
        all.find(|p| change(&p.change)).unwrap().clone()
    };
    let rule = open(&home, |c| matches!(c, Change::Guideline(_)));
    let work = open(&home, |c| *c == Change::Create);
    assert!(rule.status == Status::Pending && work.status == Status::Pending);
    let decide = |p: &Proposal, approve| Command::Decide {
        id: p.id,
        revision: p.revision,
        approve,
    };
    home.send(decide(&rule, true));
    assert_eq!(
        home.state().guidelines[0].scope,
        GuidelineScope::sorting_hat()
    );
    assert!(home.state().streams.is_empty());

    home.send(Command::FindWork {
        sources: vec![],
        from: now() - 30 * DAY,
    });
    home.quiet();
    let id = home.review().id;
    let revision = home.review().revision;
    assert!(matches!(home.review().drafts[0].goal, Goal::Proposal(id, _) if id == work.id));
    home.send(decide(&work, true));
    home.quiet();
    let stream = home.state().streams[0].id;
    assert_eq!(home.review().drafts[0].goal, Goal::Stream(stream));
    home.refused(Command::ConfirmReview { id, revision });
    let revision = home.review().revision;
    home.send(Command::ConfirmReview { id, revision });
    home.quiet();
    assert_eq!(home.state().streams.len(), 1);
    for key in [
        "gitlab:mr:pay/api!121",
        "gitlab:mr:pay/api!93",
        "jira:issue:PAY-421",
    ] {
        assert_eq!(home.event(key).links, [stream], "{key}");
    }
    let done = home.review().done.unwrap();
    assert_eq!((done.created, done.extended), (0, 1));
}
