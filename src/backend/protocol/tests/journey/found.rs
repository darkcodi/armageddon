//! Phases 2 and 3: one project from a few words, and all of them for a period.
use super::*;

fn find(home: &mut Home, stream: Option<Id>, text: &str) -> Id {
    let text = text.into();
    home.send(Command::FindRelated { stream, text });
    home.quiet();
    home.review().id
}
fn leads(s: &State) -> Vec<&Task> {
    s.tasks.iter().filter(|t| t.role == "Lead").collect()
}
/// The included events of a draft, by what their bridges call them.
fn included(home: &Home, title: &str) -> BTreeSet<String> {
    let rows = home.draft(title).evidence.iter().filter(|row| row.included);
    let event = |row: &discovery::Evidence| home.state().event(row.event).unwrap();
    rows.map(|row| event(row).data.key.clone()).collect()
}

/// The release check of Phase 2.
#[test]
fn a_few_words_bring_back_a_project_once() {
    if !alone("found::a_few_words_bring_back_a_project_once") {
        return;
    }
    let mut told = None;
    let (mut home, _) = Home::at_work(Lookback::Days(30), |home| told = Some(story(home)));
    let told = told.unwrap();
    let before = home.state().clone();
    let calls = home.calls();
    home.plan(
        r##"
if role == "Lead": return note("lead", [task, data["events"]])
note("candidates", data["candidates"])
for c in data["candidates"]:
    # Words alone make nothing sure. The agent has read what is about the ticket and its two parts.
    about = ("PAY-421", "!93", "!121", "duplicate charges")
    sure = [m["event"] for m in c["matches"] if any(part in m["what"] for part in about)]
    note("made", edit(make(c, "Payment retries redesign", events=sure, sure=True, why="About PAY-421",
        summary="!93 is merged, !121 is in review.", briefing="It began with duplicate charges.")))
"##,
    );
    let clue = "I've spent the last few weeks working on payment retries. I discussed it with Alex in Slack, and I think I opened a couple of MRs.";
    let id = find(&mut home, None, clue);
    let title = "Payment retries redesign";
    let sure = included(&home, title);
    for key in [
        told.talk.as_str(),
        &told.alex,
        "jira:issue:PAY-421",
        "gitlab:mr:pay/api!93",
        "gitlab:mr:pay/api!121",
        "gitlab:note:pay/api!121:902",
    ] {
        assert!(sure.contains(key), "{key} in {sure:#?}");
    }
    // What is only written in #payments isn't about payments.
    let listed = home.draft(title).evidence.iter();
    let listed: Vec<_> = listed.map(|row| row.event).collect();
    for key in [&told.lunch, &told.oauth] {
        assert!(!listed.contains(&home.event(key).id), "{key}");
    }
    let foreign = ["AUTH", "DOC", "!127", "!101", &told.lunch, &told.oauth];
    assert!(
        sure.iter()
            .all(|key| !foreign.iter().any(|part| key.contains(part)))
    );
    // A chat about other retries is only possible, and the person decides about it.
    let (draft, guess) = (home.draft(title), home.event(&told.invoices).id);
    let row = draft
        .evidence
        .iter()
        .find(|row| row.event == guess)
        .unwrap();
    assert!(!row.sure && !row.included && !row.reason.is_empty());
    assert!(draft.evidence.iter().all(|row| row.links.is_empty()));
    let same = |s: &State| {
        let others = (s.streams.clone(), s.proposals.clone(), s.messages.clone());
        (s.events.clone(), others, leads(s).len())
    };
    assert_eq!(same(home.state()), same(&before));
    assert_eq!(home.calls(), calls, "no service was asked for anything");

    let (draft, revision) = (draft.id, home.review().revision);
    let changes = vec![discovery::Change::Include {
        draft,
        event: guess,
        on: true,
    }];
    home.send(Command::EditReview {
        id,
        revision,
        changes,
    });
    let revision = home.review().revision;
    // A click too many, and one more after a restart.
    home.send(Command::ConfirmReview { id, revision });
    home.send(Command::ConfirmReview { id, revision });
    home.quiet();
    home.restart();
    home.send(Command::ConfirmReview { id, revision });
    home.quiet();
    let s = home.state();
    assert_eq!(s.streams.len(), 1);
    let (stream, name) = (s.streams[0].id, s.streams[0].name.as_str());
    assert_eq!((name, leads(s).len()), (title, 1));
    let linked = |home: &Home| {
        let events = home.state().events.iter();
        let linked = events.filter(|e| e.links.contains(&stream));
        linked.map(|e| e.data.key.clone()).collect::<BTreeSet<_>>()
    };
    let mut all = sure.clone();
    all.insert(told.invoices.clone());
    assert_eq!(linked(&home), all);
    assert!(
        home.state()
            .events
            .iter()
            .all(|e| e.links.len() < 2 && !e.pending)
    );
    let briefing = home.notes("lead").pop().unwrap();
    assert!(briefing.contains("It began with duplicate charges."));
    assert!(briefing.contains("Payment retries ignore the first answer"));

    // Asked the same again, everything has its place.
    let turns = leads(home.state()).len();
    find(&mut home, None, clue);
    let made = home.notes("made");
    assert!(made.last().unwrap().contains("already"), "{made:?}");
    assert!(home.review().drafts.is_empty());
    // From the workstream itself there is nothing to add either.
    find(&mut home, Some(stream), "");
    assert!(
        home.review().drafts.is_empty(),
        "{:#?}",
        home.review().drafts
    );
    // What the person takes out stays out, also when the agent wants it back.
    let e = home.event(&told.invoices);
    let events = vec![(e.id, e.revision)];
    home.send(Command::UnlinkAll { events, stream });
    home.quiet();
    home.plan(&format!(
        r##"
if role == "Lead": return
note("candidates", data["candidates"])
note("again", edit(dict(op="create", title="More", workstream={stream}, events=[{guess}], why="Retries", sure=True)))
"##
    ));
    for of in [None, Some(stream)] {
        find(&mut home, of, "payment retries with Alex");
        let rows = home.review().drafts.iter().flat_map(|d| &d.evidence);
        assert!(rows.clone().all(|row| !row.included), "{of:?}");
        let revision = home.review().revision;
        let id = home.review().id;
        if home.review().drafts.is_empty() {
            continue;
        }
        home.refused(Command::ConfirmReview { id, revision });
    }
    all.remove(&told.invoices);
    assert_eq!(linked(&home), all);
    let s = home.state();
    assert_eq!((s.streams.len(), s.proposals.len()), (1, 0));
    // The unlinking was told, and nothing else was.
    assert_eq!(leads(s).len(), turns + 1);
}

/// The release check of Phase 3.
#[test]
fn two_weeks_of_work_are_found_and_another_period_moves_no_date() {
    if !alone("found::two_weeks_of_work_are_found_and_another_period_moves_no_date") {
        return;
    }
    let mut told = None;
    let (mut home, [gitlab, slack, jira]) =
        Home::at_work(Lookback::Days(90), |home| told = Some(story(home)));
    let told = told.unwrap();
    let before = home.state().connections.clone();
    let calls = home.calls();
    home.plan(
        r##"
note("candidates", [[c["title"], c["state"]] for c in data["candidates"]])
edit(*(make(c) for c in data["candidates"]))
same = ("Move the login to OAuth", "Refactor the authentication")
auth = [d["draft"] for d in review["drafts"] if d["title"] in same]
if auth: note("merged", edit(dict(op="merge", into=auth[0], **{"from": auth[1:]}, title="Authentication modernization")))
"##,
    );
    let from = now() - 14 * DAY;
    home.send(Command::FindWork {
        sources: vec![gitlab, slack, jira],
        from,
    });
    home.quiet();
    let d = home.review();
    assert_eq!(d.stage, Stage::Ready);
    assert!(
        d.found.events > 10 && d.found.changes >= 5 && d.found.tickets >= 3,
        "{:?}",
        d.found
    );
    // All of it is from these two weeks, and one project of two tickets is one draft.
    let event = |row: &discovery::Evidence| home.state().event(row.event).unwrap();
    let rows = d.drafts.iter().flat_map(|d| &d.evidence);
    assert!(rows.clone().all(|row| event(row).data.at >= from));
    let mut ids: Vec<_> = rows
        .filter(|row| row.included)
        .map(|row| row.event)
        .collect();
    let count = ids.len();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), count, "an event is in two drafts");
    let auth = included(&home, "Authentication modernization");
    for key in [
        "gitlab:mr:pay/api!127",
        "gitlab:mr:pay/api!130",
        "jira:issue:AUTH-7",
        "jira:issue:AUTH-9",
        &told.oauth,
    ] {
        assert!(auth.contains(key), "{key} in {auth:#?}");
    }
    let titles: Vec<_> = d.drafts.iter().map(|d| d.title.as_str()).collect();
    let find = |part: &str| {
        let mut drafts = d.drafts.iter();
        drafts
            .find(|d| d.title.contains(part))
            .unwrap_or_else(|| panic!("no {part} in {titles:?}"))
    };
    for (part, activity) in [
        ("Idempotency", Activity::Ongoing),
        ("fee table", Activity::Ongoing),
        ("deployment", Activity::Completed),
    ] {
        let d = find(part);
        assert_eq!(d.activity, activity, "{part}: {}", d.why);
        assert_eq!(d.selected, activity == Activity::Ongoing, "{part}");
        assert!(!d.why.is_empty());
    }
    let order = home.notes("candidates").pop().unwrap();
    let order: Vec<[String; 2]> = serde_json::from_str(&order).unwrap();
    let first = order
        .iter()
        .position(|[_, state]| state == "completed")
        .unwrap();
    assert!(
        order
            .iter()
            .skip(first)
            .all(|[_, state]| state == "completed"),
        "{order:?}"
    );
    assert!(!titles.iter().any(|title| title.contains("cent")));

    // Another period and other accounts, tomorrow or right away.
    let id = home.review().id;
    home.send(Command::CloseReview(id));
    home.send(Command::FindWork {
        sources: vec![gitlab, jira],
        from: now() - 80 * DAY,
    });
    home.quiet();
    let mut drafts = home.review().drafts.iter();
    let old = drafts.find(|d| d.title.contains("cent")).unwrap();
    assert_eq!(old.activity, Activity::Completed);
    let event = |row: &discovery::Evidence| home.state().event(row.event).unwrap();
    let rows = home.review().drafts.iter().flat_map(|d| &d.evidence);
    assert!(rows.clone().all(|row| event(row).connection != slack));
    // Neither has touched a bridge or asked it for anything.
    assert_eq!(home.state().connections, before);
    assert_eq!(home.calls(), calls);
    assert!(
        home.state()
            .events
            .iter()
            .all(|e| !e.pending && e.links.is_empty())
    );
    assert!(home.state().streams.is_empty() && home.state().proposals.is_empty());
}

/// The same from the real pages: what they send is what the coordinator takes, and they show what
/// came of it.
#[test]
fn the_pages_lead_from_the_search_to_the_workstreams() {
    if !alone("found::the_pages_lead_from_the_search_to_the_workstreams") {
        return;
    }
    use crate::live::tests::window::Window;
    let (mut home, _) = Home::at_work(Lookback::Days(30), |home| {
        story(home);
    });
    home.plan(
        r##"
if role == "Lead": return note("lead", task)
if task.startswith("Make drafts"):
    note("made", edit(*(make(c) for c in data["candidates"])))
    return "These are yours."
edit(dict(op="merge", into=named("Move the login to OAuth"), **{"from": [named("Refactor the authentication")]}))
"##,
    );
    let mut window = Window::discover(home.state().clone());
    let follow = |home: &mut Home, window: &mut Window| {
        for c in window.asked() {
            home.send(c);
        }
        home.quiet();
        home.until("the sign-in", |s| {
            s.readiness != crate::setup::Readiness::Checking
        });
        window.show(home.state().clone())
    };
    follow(&mut home, &mut window);
    window.press("Discover my work");
    let texts = follow(&mut home, &mut window);
    let has = |texts: &[String], part: &str| texts.iter().any(|text| text.contains(part));
    for part in [
        "Idempotency keys",
        "Cache the fee table",
        "These are yours.",
    ] {
        assert!(has(&texts, part), "no {part} in {texts:?}");
    }
    let id = home.review().id;
    let text = "The login and the authentication are one project.".into();
    home.send(Command::AskReview { id, text });
    let texts = follow(&mut home, &mut window);
    let chosen = home.review().drafts.iter().filter(|d| d.selected).count();
    assert!(chosen > 1 && !has(&texts, "Refactor the authentication"));
    window.press("Undo last change");
    follow(&mut home, &mut window);
    window.press(&format!("Create {} workstreams", chosen + 1));
    let texts = follow(&mut home, &mut window);
    assert_eq!(home.review().stage, Stage::Confirmed, "{texts:?}");
    assert_eq!(home.state().streams.len(), chosen + 1);
    assert_eq!(home.notes("lead").len(), chosen + 1);
    assert!(has(&texts, "Idempotency keys"), "{texts:?}");
}
