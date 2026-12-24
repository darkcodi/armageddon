//! Phase 1: what an import brings, and what it leaves alone.
use super::*;

const CRASHES: u64 = 5;

/// Every place of a connection has everything since then, and says so.
fn assert_covered(c: &Connection, days: i64) {
    let summary = c.import_summary(now());
    assert_eq!(
        summary.state,
        Progress::Complete,
        "{}: {summary:#?}",
        c.name
    );
    let from = c.history.sort_from.unwrap() - days * DAY;
    assert!((from..from + 60).contains(&summary.from.unwrap()));
    assert!(summary.places.iter().all(|place| place.fraction == 1.));
}

/// The release check. The bridges are what they are for a person, and so are the services as
/// far as they matter here.
#[test]
fn thirty_days_become_ninety_with_a_restart_midway() {
    if !alone("past::thirty_days_become_ninety_with_a_restart_midway") {
        return;
    }
    let mut story_ = None;
    let (mut home, [gitlab, slack, jira]) = Home::at_work(Lookback::Days(30), |home| {
        story_ = Some(story(home));
    });
    let told = story_.unwrap();
    for id in [gitlab, slack, jira] {
        assert_covered(home.state().connection(id).unwrap(), 30);
    }
    for key in [
        &told.talk,
        &told.invoices,
        "gitlab:mr:pay/api!93",
        "gitlab:state:pay/api!93:merged",
        "gitlab:note:pay/api!121:902",
        "jira:issue:PAY-421",
        "jira:assignment:AUTH-9:created",
    ] {
        let e = home.event(key);
        assert!(e.imported && !e.pending && e.links.is_empty(), "{e:?}");
    }
    for key in [&told.rounding, "gitlab:mr:pay/api!60", "jira:issue:PAY-300"] {
        assert!(!home.has(key), "{key}");
    }
    let s = home.state();
    for c in &s.connections {
        let its = s
            .events
            .iter()
            .filter(|e| e.connection == c.id && e.imported);
        assert_eq!(c.import_summary(now()).events, its.count(), "{}", c.name);
    }
    assert!(s.tasks.is_empty() && s.proposals.is_empty() && s.messages.is_empty());
    assert!(home.waited.is_empty() && s.batches.is_empty() && s.sort_at.is_none());

    // The controls that there were before work with what is imported.
    home.send(Command::Create {
        name: "Payments".into(),
        first: String::new(),
        group: String::new(),
    });
    let stream = home.state().streams[0].id;
    let revision = |home: &Home, key: &str| (home.event(key).id, home.event(key).revision);
    let (kept, removed) = (told.talk.as_str(), told.lunch.as_str());
    let events = vec![revision(&home, kept), revision(&home, removed)];
    home.send(Command::LinkAll { events, stream });
    let events = vec![revision(&home, removed)];
    home.send(Command::UnlinkAll { events, stream });
    home.quiet();
    let before = home.state().clone();
    let dates = |s: &State| {
        let all = s.connections.iter();
        let dates = all.map(|c| {
            let since = c.watches.values().map(|w| w.watched_since());
            (c.history.sort_from, since.collect::<Vec<_>>())
        });
        dates.collect::<Vec<_>>()
    };

    // Two more months, new activity in the middle of that, and a crash.
    for id in [gitlab, slack, jira] {
        home.send(Command::Import(id, Lookback::Days(90)));
    }
    home.until("a part of it", |s| {
        let all = s.connections.iter().map(|c| c.import_summary(now()).state);
        let going = |state: &Progress| matches!(state, Progress::Running(part) if *part > 0.4);
        all.filter(going).count() > 0
    });
    let live = home.slack.say(PAYMENTS, "dana", 0, "Another double charge");
    home.gitlab
        .lock()
        .unwrap()
        .note(121, 950, 19, 0, "Looks good now");
    home.scan();
    assert_eq!(home.pending().len(), 2);
    let part = home.state().events.len();
    home.crash();
    assert_eq!(home.state().events.len(), part);
    assert_eq!(dates(home.state()), dates(&before));
    home.imported();
    for id in [gitlab, slack, jira] {
        assert_covered(home.state().connection(id).unwrap(), 90);
    }
    assert_eq!(dates(home.state()), dates(&before));
    for key in [&told.rounding, "gitlab:mr:pay/api!60", "jira:issue:PAY-300"] {
        let e = home.event(key);
        assert!(e.imported && !e.pending, "{e:?}");
    }
    let s = home.state();
    let keys: BTreeSet<_> = s
        .events
        .iter()
        .map(|e| (e.connection, &e.data.key))
        .collect();
    assert_eq!(keys.len(), s.events.len(), "nothing is here twice");
    assert_eq!(home.event(kept).links, [stream]);
    let e = home.event(removed);
    assert!(e.links.is_empty() && e.removed_links == [stream]);
    // None of it made any work.
    assert_eq!(
        (&s.tasks, &s.proposals, &s.messages, &s.batches),
        (
            &before.tasks,
            &before.proposals,
            &before.messages,
            &before.batches
        )
    );
    assert!(home.waited.is_empty());

    // Only what is new goes to the Sorting Hat, and it goes there once, also when the bridges
    // read it again.
    let note = "gitlab:note:pay/api!121:950";
    let both = BTreeSet::from([home.event(&live).id, home.event(note).id]);
    assert_eq!(home.pending().into_iter().collect::<BTreeSet<_>>(), both);
    let sorted = home.sorted();
    assert_eq!(sorted.len(), 1);
    assert_eq!(sorted[0].0.iter().copied().collect::<BTreeSet<_>>(), both);
    home.scan();
    home.send(Command::Import(slack, Lookback::Now));
    home.imported();
    assert!(home.pending().is_empty() && home.state().sort_at.is_none());

    // An old one goes there when the person sends it, and the chat finds the oldest.
    let events = vec![revision(&home, &told.rounding)];
    home.send(Command::ResortAll { events });
    assert_eq!(home.sorted()[0].0, [home.event(&told.rounding).id]);
    home.plan(r##"note("found", call("events_search", query="rounding PAY-300"))"##);
    home.send(Command::Send {
        stream: 0,
        text: "Find the imported events about rounding.".into(),
        events: vec![],
    });
    home.quiet();
    let found = home.notes("found").pop().unwrap();
    assert!(found.contains("Rounding looks wrong"), "{found}");
}

/// The person stops an import while a bridge is at work on it, and takes it up again later.
#[test]
fn a_cancelled_import_goes_on_where_it_was_once_it_is_asked_for_again() {
    if !alone("past::a_cancelled_import_goes_on_where_it_was_once_it_is_asked_for_again") {
        return;
    }
    let mut home = Home::new();
    let told = story(&mut home);
    home.go(Move::Skip);
    let slack = home.connect(Source::Slack, Lookback::Days(90));
    home.until("a part of it", |s| {
        let c = s.connection(slack).unwrap();
        let state = c.import_summary(now()).state;
        c.history.asked.is_some() && matches!(state, Progress::Running(part) if part > 0.1)
    });
    home.send(Command::CancelImport(slack));
    let summary = |home: &Home| {
        home.state()
            .connection(slack)
            .unwrap()
            .import_summary(now())
    };
    assert_eq!(summary(&home).state, Progress::Cancelled);
    assert!(summary(&home).can_retry());
    let calls = home.calls()[2];
    // Live scans go on as if nothing was.
    let live = home.slack.say(PAYMENTS, "dana", 0, "Is anybody here?");
    home.scan();
    assert_eq!(home.pending(), [home.event(&live).id]);
    assert_eq!(summary(&home).state, Progress::Cancelled);
    assert!(!home.has(&told.rounding));
    let part = home.calls()[2] - calls;
    home.send(Command::Import(slack, Lookback::Now));
    home.imported();
    assert_covered(home.state().connection(slack).unwrap(), 90);
    assert!(home.has(&told.rounding) && home.has(&told.talk));
    assert!(part < 40, "the bridge went on for {part} calls");
    let keys: BTreeSet<_> = home.state().events.iter().map(|e| &e.data.key).collect();
    assert_eq!(keys.len(), home.state().events.len());
}

/// However often and whenever the app is killed, everything is there in the end, and once.
#[test]
fn an_import_survives_a_crash_at_any_moment() {
    if !alone("past::an_import_survives_a_crash_at_any_moment") {
        return;
    }
    let mut home = Home::new();
    story(&mut home);
    home.go(Move::Skip);
    for source in SERVICES {
        let token = [GITLAB_TOKEN, JIRA_TOKEN][usize::from(source == Source::Jira)];
        let form = home.form(source, token, Lookback::Days(90));
        home.send(form);
    }
    for crash in 0..CRASHES {
        let wait = Duration::from_millis((crash * 7919 + u64::from(std::process::id()) * 31) % 700);
        let end = Instant::now() + wait;
        while Instant::now() < end {
            home.round();
        }
        home.crash();
    }
    for source in SERVICES {
        home.signed_in(source);
    }
    home.imported();
    for source in SERVICES {
        assert_covered(home.of(source), 90);
    }
    let s = home.state();
    let of = |system: &str| {
        let keys = s.events.iter().map(|e| e.data.key.as_str());
        let keys: Vec<_> = keys.filter(|key| key.starts_with(system)).collect();
        let once: BTreeSet<_> = keys.iter().collect();
        assert_eq!(once.len(), keys.len());
        keys.len()
    };
    assert_eq!((of("gitlab:"), of("jira:"), of("slack:")), (13, 13, 9));
    assert!(s.events.iter().all(|e| e.imported && !e.pending));
    assert!(s.tasks.is_empty() && home.waited.is_empty());
}

/// An agent can read a message before the bridge finds it by itself. It is new all the same.
#[test]
fn a_new_message_that_a_lookup_brings_first_is_still_sorted_once() {
    if !alone("past::a_new_message_that_a_lookup_brings_first_is_still_sorted_once") {
        return;
    }
    let mut told = None;
    let (mut home, [_, slack, _]) =
        Home::at_work(Lookback::Days(30), |home| told = Some(story(home)));
    let talk = told.unwrap().talk;
    let live = home.slack.reply(&talk, "dana", 0, "Is there news?");
    home.plan(&format!(
        r##"
if first: note("read", read({slack}, "thread", item="{talk}"))
"##
    ));
    home.send(Command::Send {
        stream: 0,
        text: "What do they say about the double charges?".into(),
        events: vec![],
    });
    home.quiet();
    let e = home.event(&live);
    assert!(!e.pending && e.data.target["requested"] == true);
    // The old ones that it has read again are as they were.
    assert!(home.event(&talk).imported && home.pending().is_empty());
    for _ in 0..2 {
        home.scan();
    }
    let sorted = home.sorted();
    assert_eq!(sorted.len(), 1);
    assert_eq!(sorted[0].0, [home.event(&live).id]);
}
