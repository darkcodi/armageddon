//! Phase 5: a new profile, from the first page to the first automatic batch.
use super::*;
use crate::setup::Readiness;
use Source::{GitLab, Jira as Tickets, Slack as Chat};
use discovery::Change as Edit;

const MONTH: Lookback = Lookback::Days(30);

fn ready(home: &mut Home) {
    home.until("the sign-in", |s| s.readiness == Readiness::Ready);
}
/// Everything that the profile and the agents have on disk, except for the keys.
fn on_disk(home: &Home) -> Vec<u8> {
    fn read(dir: &std::path::Path, all: &mut Vec<u8>) {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                if path.file_name().unwrap() != "armageddon-test-keys" {
                    read(&path, all);
                }
            } else if let Ok(bytes) = std::fs::read(&path) {
                all.extend(bytes);
            }
        }
    }
    let mut all = vec![];
    read(home.folder(), &mut all);
    read(&super::super::lab::home(), &mut all);
    all
}
fn holds(bytes: &[u8], text: &str) -> bool {
    bytes
        .windows(text.len())
        .any(|part| part == text.as_bytes())
}
fn discover(home: &mut Home, back: Lookback) -> Id {
    home.go(Move::Options {
        without: vec![],
        back,
    });
    let from = home.state().setup.back.from(now()).unwrap();
    home.send(Command::FindWork {
        sources: vec![],
        from,
    });
    assert_eq!(home.state().setup.step, Step::Review);
    home.quiet();
    home.review().id
}
fn change(home: &mut Home, changes: Vec<Edit>) {
    let (id, revision) = (home.review().id, home.review().revision);
    home.send(Command::EditReview {
        id,
        revision,
        changes,
    });
}
fn ask(home: &mut Home, text: &str) {
    let (id, text) = (home.review().id, text.into());
    home.send(Command::AskReview { id, text });
    home.quiet();
}
fn confirm(home: &mut Home) {
    let (id, revision) = (home.review().id, home.review().revision);
    home.send(Command::ConfirmReview { id, revision });
}

/// Its drafts are the candidates, and it offers the one guideline that is asked for here.
const HAT: &str = r##"
if role == "Lead": return note("lead", task)
if task.startswith("Make drafts"): return note("made", edit(*(make(c) for c in data["candidates"])))
if "failed builds" in task:
    note("rule", edit(dict(op="suggest_guideline", name="Builds", text="Leave failed builds alone.", their_words=task)))
    return "You can save that as a guideline."
if "Look up" in task:
    slack = next(t for t in tools if t.startswith("bridge_read") and t.endswith("__search") and "connection_%s_" % SLACK in t.replace("-", "_"))
    note("asked", call(slack, params=dict(body="Alex"), why="To answer"))
"##;
const RULE: &str = "Leave failed builds alone.";

#[derive(Clone, Copy, PartialEq)]
enum End {
    Confirmed,
    /// Reply A was left out of its draft.
    WithoutA,
    /// The app was killed right before.
    AfterCrash,
    Skipped,
}
/// The timeline of the specification, with an urgent event, a late historical one and duplicates.
fn timeline(end: End) {
    let mut home = Home::new();
    let told = story(&mut home);
    assert_eq!(home.state().setup.step, Step::Welcome);
    home.go(Move::To(Step::Tools));
    home.go(Move::Choose(vec![GitLab, Chat, Tickets, Source::Sentry]));
    // 10:00, 10:02
    home.connect(GitLab, MONTH);
    home.go(Move::Next);
    assert_eq!(home.state().setup.tool(), Some(Chat));
    let slack = home.connect(Chat, MONTH);
    let since = home.state().connection(slack).unwrap().history.sort_from;
    home.go(Move::Next);
    // Everything old is here, and what happened a minute before it connected shows up only now.
    home.imported();
    let late = home
        .slack
        .say(PAYMENTS, "alex", 60, "Deploying the gateway");
    // 10:03, 10:04
    let a = home
        .slack
        .reply(&told.talk, "dana", 0, "It is still so today");
    let urgent = "<@U07ZZZ0WARD> can you look at the gateway?";
    let urgent = home.slack.say(PAYMENTS, "alex", 0, urgent);
    home.connect(Tickets, MONTH);
    home.go(Move::Next);
    assert_eq!(home.state().setup.tool(), Some(Source::Sentry));
    home.go(Move::Pass);
    assert_eq!(home.state().setup.step, Step::Discover);
    home.scan();
    let ids = |home: &Home, keys: &[&String]| {
        let ids = keys.iter().map(|key| home.event(key).id);
        ids.collect::<BTreeSet<_>>()
    };
    let waiting = |home: &Home| home.pending().into_iter().collect::<BTreeSet<_>>();
    assert_eq!(waiting(&home), ids(&home, &[&a, &urgent]));
    assert!(!home.event(&late).imported, "a scan has brought it");
    home.imported();
    ready(&mut home);
    // 10:06
    home.plan(&HAT.replace("SLACK", &slack.to_string()));
    discover(&mut home, MONTH);
    let title = "Customers are charged twice";
    let has = |home: &Home, key: &str| {
        let id = home.event(key).id;
        let rows = home.draft(title).evidence.iter();
        rows.clone().any(|row| row.event == id && row.included)
    };
    assert!(has(&home, &a) && has(&home, &told.talk));
    // 10:09, and everything once more
    let b = home.slack.say(PAYMENTS, "dana", 0, "The build is red");
    home.scan();
    home.scan();
    let e = home.event(&b).clone();
    assert!(e.pending && !home.review().covers(&e));
    assert_eq!(waiting(&home), ids(&home, &[&a, &urgent, &b]));
    ask(&mut home, "Leave failed builds alone from now on.");
    let rule = home.review().rules[0].id;
    let mut changes = vec![Edit::SelectRule { rule, on: true }];
    if end == End::WithoutA {
        changes.push(Edit::Include {
            draft: home.draft(title).id,
            event: home.event(&a).id,
            on: false,
        });
    }
    // One project only.
    let others = home.review().drafts.iter().filter(|d| d.title != title);
    changes.extend(others.map(|d| Edit::Select {
        draft: d.id,
        on: false,
    }));
    let draft = home.draft(title).id;
    let title = "Double charges";
    changes.push(Edit::Rename {
        draft,
        title: title.into(),
    });
    change(&mut home, changes);
    // Long after a normal deadline nothing has been sorted, and nobody was woken.
    home.later();
    home.round();
    let s = home.state();
    assert!(s.sort_at.is_none() && s.tasks.iter().all(|t| t.role == "Discover"));
    assert!(s.streams.is_empty() && s.guidelines.is_empty() && home.waited.is_empty());
    assert!(home.batches().is_empty());

    if end == End::AfterCrash {
        let (setup, review) = (home.state().setup.clone(), home.review().clone());
        home.crash();
        assert_eq!((&home.state().setup, home.review()), (&setup, &review));
        assert_eq!(waiting(&home), ids(&home, &[&a, &urgent, &b]));
        assert!(home.state().sort_at.is_none() && home.state().guidelines.is_empty());
    }
    // 10:12
    let left = if end == End::Skipped {
        // A lookup that still waits for the person goes with the setup.
        home.send(Command::Policy(slack, "search".into(), Policy::Ask));
        ask(&mut home, "Look up what Alex said.");
        assert_eq!(home.state().review_reads(home.review().id).len(), 1);
        home.go(Move::Skip);
        assert!(home.state().waiting().is_empty());
        assert_eq!(home.review().stage, Stage::Closed);
        assert_eq!(home.state().setup.step, Step::Closed);
        ids(&home, &[&a, &urgent, &b])
    } else {
        confirm(&mut home);
        confirm(&mut home);
        let setup = &home.state().setup;
        assert_eq!((setup.step, setup.holding), (Step::Finished, false));
        let done = setup.totals.unwrap();
        assert_eq!((done.created, done.guidelines), (1, 1));
        assert_eq!(
            done.linked,
            home.state()
                .events
                .iter()
                .filter(|e| !e.links.is_empty())
                .count()
        );
        if end == End::AfterCrash {
            // The Lead hasn't begun with its briefing, and the last page isn't shown again.
            home.crash();
            assert_eq!(home.state().setup, Default::default());
        }
        match end {
            End::WithoutA => ids(&home, &[&a, &urgent, &b]),
            _ => ids(&home, &[&urgent, &b]),
        }
    };
    assert_eq!(waiting(&home), left);
    assert!(home.state().sort_at.is_some());
    // The bridges come with something new, and with the same things, at that very moment.
    let c = home.slack.say(PAYMENTS, "dana", 0, "Green again");
    home.scan();
    let mut left = left;
    left.insert(home.event(&c).id);
    let sorted = home.sorted();
    let mut seen: Vec<_> = sorted.iter().flat_map(|(ids, _)| ids.clone()).collect();
    seen.sort_unstable();
    assert_eq!(seen, left.iter().copied().collect::<Vec<_>>());
    let rules: &[&str] = if end == End::Skipped { &[] } else { &[RULE] };
    assert!(sorted.iter().all(|(_, given)| given == rules), "{sorted:?}");
    home.scan();
    assert!(home.pending().is_empty() && home.state().sort_at.is_none());

    let s = home.state();
    let streams = usize::from(end != End::Skipped);
    assert!(s.streams.iter().all(|w| w.name == title));
    assert_eq!(
        (s.streams.len(), home.notes("lead").len()),
        (streams, streams)
    );
    assert_eq!(s.guidelines.len(), streams);
    let linked = home.event(&a).links.len();
    assert_eq!(
        linked,
        usize::from(matches!(end, End::Confirmed | End::AfterCrash))
    );
    // Only for the last three weeks, whatever was delivered when: the bridge's date is as it was.
    let c = s.connection(slack).unwrap();
    assert_eq!(c.history.sort_from, since);
    let e = home.event(&late);
    assert!(!e.pending && e.links.is_empty());
    // The last page is only shown once.
    home.restart();
    assert_eq!(home.state().setup, Default::default());
    assert_eq!(home.state().streams.len(), streams);
    assert!(home.pending().is_empty());
}

#[test]
fn the_timeline_ends_with_the_first_batch_under_the_new_guideline() {
    if alone("wizard::the_timeline_ends_with_the_first_batch_under_the_new_guideline") {
        timeline(End::Confirmed);
    }
}
#[test]
fn an_event_that_was_taken_out_of_its_draft_is_sorted_after_the_setup() {
    if alone("wizard::an_event_that_was_taken_out_of_its_draft_is_sorted_after_the_setup") {
        timeline(End::WithoutA);
    }
}
#[test]
fn a_crash_right_before_the_end_of_the_setup_loses_nothing() {
    if alone("wizard::a_crash_right_before_the_end_of_the_setup_loses_nothing") {
        timeline(End::AfterCrash);
    }
}
#[test]
fn a_skipped_setup_sorts_all_that_waits_under_the_old_guidelines() {
    if alone("wizard::a_skipped_setup_sorts_all_that_waits_under_the_old_guidelines") {
        timeline(End::Skipped);
    }
}

/// A service that refuses, one that is left out, the way back and a restart in between.
#[test]
fn a_refused_service_is_tried_again_without_a_second_connection() {
    if !alone("wizard::a_refused_service_is_tried_again_without_a_second_connection") {
        return;
    }
    let mut home = Home::new();
    story(&mut home);
    home.go(Move::To(Step::Tools));
    home.go(Move::Choose(vec![Tickets, Chat, GitLab]));
    let wrong = "made-up-but-wrong";
    let form = home.form(GitLab, wrong, MONTH);
    home.send(form);
    let refused = |s: &State| {
        let c = &s.connections[0];
        c.condition(now()) == Condition::NeedsSettings
            && c.wire.as_ref().unwrap().settings.is_some()
    };
    home.until("a refusal", refused);
    let c = home.state().connections[0].clone();
    assert!(
        c.status.contains("GitLab refused the token"),
        "{}",
        c.status
    );
    assert!(
        home.refused(Command::Setup(Move::Next))
            .contains("hasn't connected")
    );
    // The others go on without it.
    home.go(Move::Pass);
    let slack = home.connect(Chat, MONTH);
    home.go(Move::Next);
    home.until("an import", |s| {
        s.connection(slack).unwrap().import_summary(now()).events > 0
    });
    assert_eq!(home.state().setup.tool(), Some(Tickets));
    home.go(Move::Pass);
    assert_eq!(home.state().setup.step, Step::Discover);
    assert_eq!(home.state().setup.skipped, [GitLab, Tickets]);
    // Back to the first, and the app is closed and opened there.
    for _ in 0..3 {
        home.go(Move::Back);
    }
    assert_eq!(home.state().setup.tool(), Some(GitLab));
    home.restart();
    assert_eq!(home.state().setup.tool(), Some(GitLab));
    home.until("a refusal", refused);
    let id = home.connect(GitLab, MONTH);
    assert_eq!(id, c.id);
    home.go(Move::Next);
    assert_eq!(home.state().setup.tool(), Some(Chat));
    home.go(Move::Next);
    home.go(Move::Pass);
    let s = home.state();
    assert_eq!(s.connections.len(), 2);
    assert_eq!(s.setup.connected, [(GitLab, id), (Chat, slack)]);
    assert_eq!(s.setup.skipped, [Tickets]);
    home.imported();
    for id in [id, slack] {
        let c = home.state().connection(id).unwrap();
        let summary = c.import_summary(now());
        assert_eq!(summary.state, Progress::Complete, "{summary:#?}");
        let (from, to) = (summary.from.unwrap(), summary.sort_from.unwrap());
        assert_eq!(to - from, 30 * DAY);
        assert!(summary.events > 0);
    }
    assert!(home.has("gitlab:mr:pay/api!121") && home.pending().is_empty());
    // An agent sees all of it, too.
    ready(&mut home);
    home.plan(HAT);
    discover(&mut home, MONTH);
    let saved = on_disk(&home);
    assert!(holds(&saved, "Idempotency keys"));
    for token in [GITLAB_TOKEN, wrong] {
        assert!(!holds(&saved, token), "{token} is on the disk");
    }
}

/// Every way of having no agent, and none keeps the person from the app or loses an import.
#[test]
fn without_claude_code_there_is_another_try_and_a_way_out() {
    if !alone("wizard::without_claude_code_there_is_another_try_and_a_way_out") {
        return;
    }
    let mut home = Home::new();
    story(&mut home);
    home.go(Move::To(Step::Tools));
    home.go(Move::Choose(vec![GitLab, Chat]));
    home.connect(GitLab, MONTH);
    home.go(Move::Next);
    // Slack goes through Claude Code as well. It says so itself, and is tried again in place.
    for (flag, why) in [
        ("signed-out", "not logged in"),
        ("slack-off", "can't reach Slack"),
    ] {
        home.flag(flag, true);
        let form = home.form(Chat, "", MONTH);
        home.send(form);
        home.until("what is wrong", |s| {
            let c = s.connections.last().unwrap();
            c.condition(now()) == Condition::NeedsSettings
                && c.status.contains(why)
                && c.wire.as_ref().unwrap().settings.is_some()
        });
        home.flag(flag, false);
    }
    home.connect(Chat, MONTH);
    assert_eq!(home.state().connections.len(), 2);
    home.imported();
    let program = super::super::lab::home().join("claude");
    let away = program.with_extension("away");
    std::fs::rename(&program, &away).unwrap();
    home.go(Move::Next);
    let not = |s: &State| matches!(s.readiness, Readiness::Not(_));
    home.until("an answer", not);
    // A search that begins anyway says why it failed, and what is imported stays.
    let count = home.state().events.len();
    let id = discover(&mut home, MONTH);
    let stage = &home.review().stage;
    assert!(
        matches!(stage, Stage::Failed(why) if why.contains("Install Claude Code")),
        "{stage:?}"
    );
    std::fs::rename(&away, &program).unwrap();
    home.flag("signed-out", true);
    home.go(Move::Back);
    assert_eq!(home.state().setup.step, Step::Discover);
    home.until(
        "an answer",
        |s| matches!(&s.readiness, Readiness::Not(why) if why.contains("claude auth login")),
    );
    home.flag("signed-out", false);
    home.send(Command::CheckAgent);
    ready(&mut home);

    // It is killed in the middle of the next try, and what it still says counts for nothing.
    home.go(Move::To(Step::Review));
    home.plan(&format!("slow(role)\n{HAT}"));
    home.flag("slow-Discover", true);
    home.send(Command::RetryReview(id));
    home.until_here("a turn", |home| !home.notes("began").is_empty());
    home.crash();
    assert_eq!(home.state().setup.step, Step::Review);
    let why = Stage::Failed("The search was interrupted.".into());
    assert_eq!((home.review().id, &home.review().stage), (id, &why));
    home.flag("go", true);
    home.send(Command::RetryReview(id));
    home.quiet();
    assert_eq!(home.review().stage, Stage::Ready);
    let titles: BTreeSet<_> = home.review().drafts.iter().map(|d| &d.title).collect();
    assert_eq!(
        titles.len(),
        home.review().drafts.len(),
        "a draft is there twice"
    );
    assert!(!titles.is_empty());

    // Closed without saving, it leads back to the choices. An hour without any work of the person
    // says so, and is no dead end either.
    home.send(Command::CloseReview(id));
    assert_eq!(home.state().setup.step, Step::Discover);
    let turns = home.notes("began").len();
    discover(&mut home, Lookback::Since(now() - HOUR));
    let d = home.review();
    assert!(d.stage == Stage::Ready && d.drafts.is_empty());
    assert!(
        d.missing[0].contains("no events from GitLab and Slack"),
        "{:?}",
        d.missing
    );
    assert_eq!(home.notes("began").len(), turns);
    home.go(Move::Skip);
    let s = home.state();
    assert_eq!((s.setup.step, s.events.len()), (Step::Closed, count));
    assert_eq!(home.review().stage, Stage::Closed);
    home.restart();
    assert_eq!(home.state().setup.step, Step::Closed);
    assert_eq!(home.state().connections.len(), 2);
}

/// Part of the period can't be read, and the search says which.
#[test]
fn a_search_beside_an_import_with_a_gap_says_what_is_missing() {
    if !alone("wizard::a_search_beside_an_import_with_a_gap_says_what_is_missing") {
        return;
    }
    let mut home = Home::new();
    story(&mut home);
    // Only the import reads merge requests like this.
    home.gitlab.lock().unwrap().refuses = Some(("created_before".into(), 500));
    home.go(Move::To(Step::Tools));
    home.go(Move::Choose(vec![GitLab, Chat]));
    let gitlab = home.connect(GitLab, MONTH);
    home.go(Move::Next);
    home.connect(Chat, Lookback::Days(7));
    home.go(Move::Next);
    home.until("a failure", |s| {
        let places = s.connection(gitlab).unwrap().import_summary(now()).places;
        places.iter().any(|place| place.waits_until.is_some())
    });
    ready(&mut home);
    home.plan(HAT);
    let id = discover(&mut home, MONTH);
    let missing = &home.review().missing;
    let says = |words: &str| missing.iter().any(|line| line.starts_with(words));
    assert!(
        says("GitLab is still importing older events"),
        "{missing:?}"
    );
    assert!(says("Slack has nothing from before"), "{missing:?}");
    // The person stops waiting for it, which leaves gaps, and takes them up once GitLab is back.
    home.send(Command::CloseReview(id));
    home.send(Command::CancelImport(gitlab));
    let summary = home
        .state()
        .connection(gitlab)
        .unwrap()
        .import_summary(now());
    assert!(summary.can_retry() && summary.places.iter().all(|p| !p.gaps.is_empty()));
    home.gitlab.lock().unwrap().refuses = None;
    home.send(Command::Import(gitlab, Lookback::Now));
    home.imported();
    assert!(home.has("gitlab:mr:pay/api!121"));
    discover(&mut home, MONTH);
    let missing = &home.review().missing;
    assert!(
        !missing.iter().any(|line| line.contains("importing")),
        "{missing:?}"
    );
    // Without the ticket, that both name it makes one project of two merge requests.
    assert!(home.draft("Retry budget").selected);
    assert!(home.state().setup.holding && home.state().sort_at.is_none());
}

/// A person is ignored from the first batch on, unless they mention you.
#[test]
fn a_guideline_alone_is_saved_whole_and_holds_for_the_first_batch() {
    if !alone("wizard::a_guideline_alone_is_saved_whole_and_holds_for_the_first_batch") {
        return;
    }
    let mut home = Home::new();
    story(&mut home);
    let before = home
        .slack
        .say(PAYMENTS, "john", 4 * DAY, "PAY-421: works for me");
    home.go(Move::To(Step::Tools));
    home.go(Move::Choose(vec![Chat]));
    home.connect(Chat, MONTH);
    home.go(Move::Next);
    home.imported();
    let report = home
        .slack
        .say(PAYMENTS, "john", 0, "The weekly report is out");
    let text = "<@U07ZZZ0WARD> is PAY-421 done?";
    let mention = home.slack.say(PAYMENTS, "john", 0, text);
    home.scan();
    ready(&mut home);
    let rule = "When sorting incoming events, ignore events authored by John Smith unless he directly mentions me.";
    home.plan(&format!(
        r##"
if role == "Lead": return note("lead", task)
if task.startswith("Make drafts"): return note("made", edit(*(make(c) for c in data["candidates"])))
ops, johns = [], []
for d in review["drafts"]:
    own = [e["event"] for e in d["events"] if "John Smith" in e["what"]]
    if own: ops.append(dict(op="drop", draft=d["draft"], events=own))
if ops:
    note("dropped", edit(*ops))
    return "I removed John's activity. Should I ignore future activity too?"
note("rule", edit(dict(op="suggest_guideline", name="Ignore John Smith's activity", text="{rule}", their_words="Future activity too, unless he mentions me")))
"##
    ));
    discover(&mut home, MONTH);
    let has = |home: &Home, key: &str| {
        let id = home.event(key).id;
        let mut rows = home.review().drafts.iter().flat_map(|d| &d.evidence);
        rows.any(|row| row.event == id)
    };
    assert!(has(&home, &before));
    ask(
        &mut home,
        "We're ignoring John Smith's activity for now. Take it out.",
    );
    assert!(!has(&home, &before) && !has(&home, &mention));
    assert!(home.review().rules.is_empty());
    ask(
        &mut home,
        "Future activity too, unless he mentions me directly.",
    );
    let offered = home.review().rules[0].clone();
    assert_eq!(offered.text, rule);
    let drafts = home.review().drafts.iter().map(|d| d.id);
    let none = drafts.map(|draft| Edit::Select { draft, on: false });
    let mut changes: Vec<_> = none.collect();
    // With nothing selected there is nothing to save.
    change(&mut home, changes.clone());
    let revision = home.review().revision;
    let id = home.review().id;
    home.refused(Command::ConfirmReview { id, revision });
    changes = vec![Edit::SelectRule {
        rule: offered.id,
        on: true,
    }];
    change(&mut home, changes);

    // The disk is full when the setup itself would be saved, after the guideline.
    let db = || rusqlite::Connection::open(home.folder().join("armageddon.db")).unwrap();
    db().execute_batch(
        "CREATE TRIGGER full BEFORE INSERT ON records WHEN NEW.kind='metadata'
         BEGIN SELECT RAISE(ABORT, 'disk full'); END",
    )
    .unwrap();
    let shown = home.state().clone();
    home.app.obey({
        let (id, revision) = (home.review().id, home.review().revision);
        Command::ConfirmReview { id, revision }
    });
    assert!(home.state().notice.contains("Work stopped"));
    let db = rusqlite::Connection::open(home.folder().join("armageddon.db")).unwrap();
    db.execute_batch("DROP TRIGGER full").unwrap();
    drop(db);
    home.crash();
    let s = home.state();
    assert!(s.guidelines.is_empty() && s.streams.is_empty());
    assert_eq!((&s.setup, &s.reviews), (&shown.setup, &shown.reviews));
    assert!(s.setup.holding);

    confirm(&mut home);
    let s = home.state();
    let done = s.setup.totals.unwrap();
    assert_eq!((done.guidelines, done.created, done.linked), (1, 0, 0));
    assert_eq!(s.guidelines[0].scope, GuidelineScope::sorting_hat());
    let sorted = home.sorted();
    let mut both = [&report, &mention].map(|key| home.event(key).id);
    both.sort_unstable();
    assert_eq!(sorted, [(both.to_vec(), vec![rule.to_owned()])]);
    assert!(home.event(&mention).data.urgent);
    assert!(home.notes("lead").is_empty());
    home.plan(r##"note("found", call("events_search", query="John Smith"))"##);
    home.send(Command::Send {
        stream: 0,
        text: "What did John write?".into(),
        events: vec![],
    });
    home.quiet();
    let found = home.notes("found").pop().unwrap();
    assert!(
        found.contains("weekly report") && found.contains("is PAY-421 done"),
        "{found}"
    );
}

/// Again from Settings, while new events arrive.
#[test]
fn the_setup_from_settings_leaves_sorting_on_and_adds_to_what_is_there() {
    if !alone("wizard::the_setup_from_settings_leaves_sorting_on_and_adds_to_what_is_there") {
        return;
    }
    let mut told = None;
    let (mut home, [gitlab, slack, jira]) = Home::at_work(MONTH, |home| told = Some(story(home)));
    let told = told.unwrap();
    home.send(Command::Policy(
        gitlab,
        "change.comment".into(),
        Policy::Never,
    ));
    home.send(Command::Create {
        name: "Payments".into(),
        first: String::new(),
        group: String::new(),
    });
    let stream = home.state().streams[0].id;
    let e = home.event(&told.talk);
    let events = vec![(e.id, e.revision)];
    home.send(Command::LinkAll { events, stream });
    home.quiet();
    let before = home.state().clone();
    home.plan(HAT);
    home.go(Move::Open);
    assert!(!home.state().setup.holding);
    assert_eq!(home.state().setup.tools, [GitLab, Chat, Tickets]);
    home.go(Move::Choose(vec![GitLab, Chat, Tickets]));
    assert_eq!(home.state().setup.step, Step::Discover);
    ready(&mut home);
    let calls = home.calls();
    discover(&mut home, MONTH);
    assert_eq!(home.calls(), calls);

    // Sorting goes on beside it. The Sorting Hat puts the new message where one draft goes to.
    let live = home.slack.reply(&told.talk, "dana", 0, "Twice again today");
    home.scan();
    assert!(home.state().sort_at.is_some());
    let sort = format!("rows[0].update(links=[{stream}], reason='Same thread')");
    std::fs::write(super::super::lab::home().join("sort.py"), sort).unwrap();
    assert_eq!(home.sorted()[0].0, [home.event(&live).id]);
    assert_eq!(home.event(&live).links, [stream]);
    let leads = home.notes("lead").len();

    let draft = home.draft("Customers are charged twice").clone();
    assert_eq!(draft.goal, Goal::Stream(stream));
    let id = home.event(&told.talk).id;
    assert!(!draft.evidence.iter().any(|row| row.event == id));
    let others = home.review().drafts.iter().filter(|d| d.id != draft.id);
    let others = others.map(|d| Edit::Select {
        draft: d.id,
        on: false,
    });
    let changes = others.collect();
    change(&mut home, changes);
    confirm(&mut home);
    home.quiet();
    let s = home.state();
    assert_eq!(s.setup.step, Step::Finished);
    assert_eq!((s.streams.len(), s.setup.totals.unwrap().extended), (1, 1));
    assert_eq!(home.notes("lead").len(), leads + 1);
    assert_eq!(home.event(&told.talk).links, [stream]);
    assert_eq!(home.event("gitlab:mr:pay/api!121").links, [stream]);
    let kept = |s: &State| {
        let all = [gitlab, slack, jira].map(|id| s.connection(id).unwrap().clone());
        all.map(|c| (c.history, c.policies, c.scopes, c.account))
    };
    assert_eq!(kept(home.state()), kept(&before));
    home.go(Move::Enter);
    assert_eq!(home.state().setup, Default::default());
}
