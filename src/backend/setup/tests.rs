//! The setup as the coordinator sees it: what a new profile is, where each move leads, and what
//! becomes of the events that arrive in the meantime.
use super::*;
use crate::{
    backend::tests::isolated_cli,
    discovery::{Discovery, Draft},
};
use serde_json::json;
use std::path::Path;

fn first() -> State {
    State::new_profile()
}
fn go(s: &mut State, m: Move) {
    s.command(Command::Setup(m)).unwrap();
}
fn refused(s: &mut State, m: Move) -> String {
    let before = s.setup.clone();
    let why = s.command(Command::Setup(m)).unwrap_err();
    assert_eq!(s.setup, before, "{why}");
    why
}
fn settings(source: Source) -> armageddon_proto::SettingsPut {
    let (values, token) = match source {
        Source::Slack => (json!({"watch_dms": true}), None),
        Source::Jira => (
            json!({"site": "https://example.atlassian.net", "email": "me@example.com"}),
            Some("api_token"),
        ),
        _ => (json!({"base_url": "https://gitlab.com"}), Some("token")),
    };
    let secrets: serde_json::Map<_, _> = token
        .into_iter()
        .map(|t| (t.to_owned(), json!("made-up")))
        .collect();
    let put = json!({"base_revision": "r0", "values": values, "secrets": secrets});
    serde_json::from_value(put).unwrap()
}
fn connect(s: &mut State, dir: &Path, source: Source) -> Id {
    let name = source.name().into();
    let root = dir.join("bridges");
    s.connect_builtin(
        &root,
        source,
        name,
        None,
        settings(source),
        Lookback::Days(30),
    )
    .unwrap();
    s.connections.last().unwrap().id
}
/// What the first hello of a bridge brings.
fn sign_in(s: &mut State, id: Id, at: Time) {
    let c = s.connections.iter_mut().find(|c| c.id == id).unwrap();
    c.account = "me".into();
    c.status = "Ready".into();
    c.scopes = vec!["all".into()];
    c.prepare_scans(at, false);
}

/// What a start does with a stored profile.
fn opened(dir: &Path) -> State {
    let (mut store, saved) = Store::open(dir).unwrap();
    let mut s = saved.clone();
    s.recover();
    store.commit(&saved, &s).unwrap();
    s
}
fn restarted(dir: &Path, s: &State) -> State {
    let (mut store, saved) = Store::open(dir).unwrap();
    store.commit(&saved, s).unwrap();
    drop(store);
    opened(dir)
}

#[test]
fn a_new_profile_starts_in_the_setup_once() {
    let dir = tempfile::tempdir().unwrap();
    // It ended after making the database and before saving anything.
    assert_eq!(Store::open(dir.path()).unwrap().1.setup, Setup::first());
    assert!(dir.path().join("armageddon.db").exists());

    let mut s = opened(dir.path());
    assert_eq!(s.setup.step, Step::Welcome);
    assert!(s.setup.holding);
    go(&mut s, Move::To(Step::Tools));
    let mut s = restarted(dir.path(), &s);
    assert_eq!(s.setup.step, Step::Tools);
    assert!(s.setup.holding);
    go(&mut s, Move::Skip);
    // No bridge and no workstream, and still not new any more.
    for _ in 0..2 {
        s = restarted(dir.path(), &s);
        assert_eq!(s.setup, Setup::default());
    }
}

#[test]
fn a_stored_workspace_opens_as_before() {
    // One from before there was a setup.
    let dir = tempfile::tempdir().unwrap();
    let mut old = serde_json::to_value(State::default()).unwrap();
    assert!(old.as_object_mut().unwrap().remove("setup").is_some());
    drop(Store::open(dir.path()).unwrap());
    rusqlite::Connection::open(dir.path().join("armageddon.db"))
        .unwrap()
        .execute(
            "INSERT INTO records(kind,id,data) VALUES('metadata',0,?)",
            [serde_json::to_vec(&old).unwrap()],
        )
        .unwrap();
    assert_eq!(opened(dir.path()).setup, Setup::default());

    // One of v0.3, which is moved aside, also when that is as far as the start got.
    let dir = tempfile::tempdir().unwrap();
    rusqlite::Connection::open(dir.path().join("armageddon.db"))
        .unwrap()
        .execute_batch("PRAGMA application_id=0x41524D33; PRAGMA user_version=1;")
        .unwrap();
    for _ in 0..2 {
        let (_, s) = Store::open(dir.path()).unwrap();
        assert_eq!(s.setup, Setup::default());
        assert!(!s.settings.tools.is_empty());
    }
}

#[test]
fn the_demo_is_never_in_a_setup() {
    let mut demo = demo::Demo::new().unwrap();
    assert_eq!(demo.state().setup, Setup::default());
    assert!(demo.state().sort_at.is_some());
    demo.submit(Command::Setup(Move::Open));
    assert_eq!(demo.state().setup, Setup::default());
    demo.submit(Command::CheckAgent);
    assert_eq!(demo.state().readiness, Readiness::Ready);
}

#[test]
fn each_step_allows_only_what_belongs_to_it() {
    use Step::*;
    let at = |step| {
        let mut s = first();
        s.reviews.push(Discovery {
            id: 7,
            ..Default::default()
        });
        s.connections.push(Connection {
            id: 1,
            enabled: true,
            account: "me".into(),
            source: Source::Protocol,
            wire: Some(Box::new(Registration {
                mode: BridgeMode::Builtin(Source::GitLab),
                ..Default::default()
            })),
            ..Default::default()
        });
        s.setup = Setup {
            step,
            tools: vec![Source::GitLab],
            connected: vec![(Source::GitLab, 1)],
            review: Some(7),
            holding: s.setup.holding && !matches!(step, Closed | Finished),
            ..s.setup
        };
        s
    };
    let options = || Move::Options {
        without: vec![1, 99],
        back: Lookback::Days(14),
    };
    let steps = [Closed, Welcome, Tools, Connect, Discover, Review, Finished];
    let moves = || {
        [
            Move::Open,
            Move::To(Welcome),
            Move::To(Tools),
            Move::To(Connect),
            Move::To(Discover),
            Move::To(Review),
            Move::To(Finished),
            Move::To(Closed),
            Move::Choose(vec![Source::Slack]),
            Move::Pass,
            Move::Next,
            Move::Back,
            options(),
            Move::Skip,
            Move::Enter,
        ]
    };
    // Where each of them leads. None is refused.
    let leads = |step| match step {
        Closed => "T............CC",
        Welcome => ".WT..........C.",
        Tools => ".WTCD...C..W.C.",
        Connect => "..TCD....DDT.C.",
        Discover => "..TCDR.....CDC.",
        Review => "....DR.....D.C.",
        Finished => ".............CC",
    };
    for step in steps {
        for (i, m) in moves().into_iter().enumerate() {
            let mut s = at(step);
            let what = format!("{step:?} {m:?}");
            let expected = match (leads(step).as_bytes()[i], &m) {
                (b'.', _) => None,
                (b'W', _) => Some(Welcome),
                (b'T', _) => Some(Tools),
                (b'D', _) => Some(Discover),
                (b'R', _) => Some(Review),
                (_, Move::Skip | Move::Enter) => Some(Closed),
                _ => Some(Connect),
            };
            let Some(expected) = expected else {
                assert!(!refused(&mut s, m).is_empty(), "{what}");
                continue;
            };
            go(&mut s, m);
            assert_eq!(s.setup.step, expected, "{what}");
            let held = !matches!(expected, Closed | Finished) && step != Closed;
            assert_eq!(s.setup.holding, held, "{what}");
        }
    }
    let mut s = at(Discover);
    go(&mut s, options());
    assert_eq!(
        (s.setup.back, &s.setup.without),
        (Lookback::Days(14), &vec![1])
    );
    for back in [Lookback::Now, Lookback::Since(now() + 60)] {
        let without = vec![];
        assert!(refused(&mut s, Move::Options { without, back }).contains("past"));
    }
}

#[test]
fn services_are_connected_one_by_one_and_each_can_be_left_out() {
    use Source::*;
    let dir = tempfile::tempdir().unwrap();
    let mut s = first();
    go(&mut s, Move::To(Step::Tools));
    assert!(refused(&mut s, Move::Choose(vec![])).contains("connect one later"));
    go(&mut s, Move::Choose(vec![Jira, Slack, GitLab, Slack]));
    assert_eq!(s.setup.tools, [GitLab, Slack, Jira]);
    assert_eq!(s.setup.tool(), Some(GitLab));

    // It has to sign in first. Until then it can only be left out.
    assert!(refused(&mut s, Move::Next).contains("Connect GitLab first"));
    let gitlab = connect(&mut s, dir.path(), GitLab);
    assert_eq!(s.setup.connected, [(GitLab, gitlab)]);
    assert!(refused(&mut s, Move::Next).contains("GitLab hasn't connected yet"));
    sign_in(&mut s, gitlab, now());
    go(&mut s, Move::Next);

    // Nothing of a failed one stands in the way of the others, and nothing of it is lost.
    let slack = connect(&mut s, dir.path(), Slack);
    assert!(refused(&mut s, Move::To(Step::Discover)).contains("Connect Slack first"));
    go(&mut s, Move::Pass);
    assert_eq!(s.setup.tool(), Some(Jira));
    assert_eq!(s.setup.skipped, [Slack]);
    go(&mut s, Move::Back);
    assert_eq!(s.setup.tool(), Some(Slack));
    let mut s = restarted(dir.path(), &s);
    assert_eq!(s.setup.tool(), Some(Slack));
    assert_eq!(s.setup.connection(Slack), Some(slack));
    assert_eq!(s.connections.len(), 2);
    assert_eq!(
        s.connection(slack).unwrap().history.wanted,
        Lookback::Days(30)
    );
    sign_in(&mut s, slack, now());
    go(&mut s, Move::Next);
    assert!(s.setup.skipped.is_empty());
    go(&mut s, Move::Pass);
    assert_eq!(s.setup.step, Step::Discover);
    assert_eq!(s.readiness, Readiness::Checking);

    // Back at the list, only what is new or was left out comes up again.
    go(&mut s, Move::To(Step::Tools));
    go(&mut s, Move::Choose(vec![GitLab, Slack]));
    assert_eq!(s.setup.step, Step::Discover);
    go(&mut s, Move::Back);
    assert_eq!(s.setup.tool(), Some(Slack));
    go(&mut s, Move::Back);
    go(&mut s, Move::Back);
    go(&mut s, Move::Choose(vec![GitLab, Slack, Jira]));
    assert_eq!(s.setup.tool(), Some(Jira));
    assert!(s.setup.holding);

    // A bridge that is disconnected elsewhere is gone from here, too.
    go(&mut s, Move::Pass);
    let (without, back) = (vec![gitlab, slack], Lookback::Days(14));
    go(&mut s, Move::Options { without, back });
    s.command(Command::Disconnect(gitlab)).unwrap();
    assert_eq!(s.setup.connected, [(Slack, slack)]);
    assert_eq!(s.setup.without, [slack]);

    // No secret is kept with any of it.
    let saved = serde_json::to_string(&s.setup).unwrap();
    assert!(!saved.contains("made-up") && !saved.contains("example.com"));
}

#[test]
fn a_bridge_that_was_refused_or_changed_its_account_does_not_count_as_connected() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = first();
    go(&mut s, Move::To(Step::Tools));
    go(&mut s, Move::Choose(vec![Source::GitLab]));
    let id = connect(&mut s, dir.path(), Source::GitLab);
    sign_in(&mut s, id, now());
    let hello = json!({
        "protocol": "1.0", "bridge": {"name": "GitLab", "version": "1"}, "system": "gitlab",
        "scopes": [], "event_kinds": [], "action_kinds": [], "request_kinds": [],
        "base_url": "http://127.0.0.1:9", "state": "needs_settings"
    });
    let hello = serde_json::from_value(hello).unwrap();
    s.connections[0].wire.as_mut().unwrap().hello = Some(hello);
    assert!(refused(&mut s, Move::Next).contains("hasn't connected"));
    let wire = s.connections[0].wire.as_mut().unwrap();
    wire.hello.as_mut().unwrap().state = armageddon_proto::BridgeState::Degraded;
    s.connections[0].status = OTHER_ACCOUNT.into();
    assert!(refused(&mut s, Move::Next).contains("hasn't connected"));
    s.connections[0].status = "Limited service".into();
    go(&mut s, Move::Next);
}

fn search(s: &mut State) -> Id {
    let id = s.id();
    s.reviews.push(Discovery {
        id,
        stage: Stage::Ready,
        drafts: vec![Draft {
            id: 1,
            title: "Payment retries".into(),
            selected: true,
            ..Default::default()
        }],
        ..Default::default()
    });
    s.setup_review(id);
    id
}
fn at_discover() -> State {
    let mut s = first();
    s.setup.step = Step::Discover;
    s
}

#[test]
fn drafts_stay_until_the_setup_is_skipped_or_confirmed() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = at_discover();
    assert!(refused(&mut s, Move::To(Step::Review)).contains("nothing to review"));
    let old = search(&mut s);
    assert_eq!((s.setup.step, s.setup.review), (Step::Review, Some(old)));
    let mut s = restarted(dir.path(), &s);
    assert_eq!((s.setup.step, s.setup.review), (Step::Review, Some(old)));
    go(&mut s, Move::Back);
    assert_eq!(s.setup.step, Step::Discover);
    go(&mut s, Move::To(Step::Review));
    assert!(s.discovery(old).unwrap().open());

    // Another search takes its place.
    go(&mut s, Move::Back);
    let new = search(&mut s);
    assert!(!s.discovery(old).unwrap().open());
    assert_eq!(s.setup.review, Some(new));

    // Whoever closes it leaves the person at the choices for the next one.
    let mut closed = s.clone();
    closed.close_review(new).unwrap();
    closed.follow_setup();
    let setup = &closed.setup;
    assert_eq!((setup.step, setup.review), (Step::Discover, None));

    // Skipping saves nothing of it and creates nothing.
    let mut skipped = s.clone();
    go(&mut skipped, Move::Skip);
    assert_eq!(skipped.discovery(new).unwrap().stage, Stage::Closed);
    assert_eq!(skipped.setup, Setup::default());
    assert!(skipped.streams.is_empty() && skipped.guidelines.is_empty());

    // A confirmed one ends the setup with what it has saved, also if nobody says so.
    let totals = Totals {
        created: 2,
        ..Default::default()
    };
    let review = s.reviews.last_mut().unwrap();
    (review.stage, review.done) = (Stage::Confirmed, Some(totals));
    s.follow_setup();
    assert_eq!(s.setup.step, Step::Finished);
    assert_eq!(s.setup.totals, Some(totals));
    assert!(!s.setup.holding);
    let after = s.clone();
    s.end_setup(Some(Totals::default()));
    s.end_setup(None);
    assert_eq!(s, after);
    // The last page is for once. A restart opens the regular app.
    assert_eq!(restarted(dir.path(), &s).setup, Setup::default());
    go(&mut s, Move::Enter);
    assert_eq!(s.setup, Setup::default());
    assert_eq!(s.discovery(new).unwrap().stage, Stage::Confirmed);
}

#[test]
fn running_it_again_from_settings_changes_nothing_that_is_there() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = first();
    go(&mut s, Move::Skip);
    let gitlab = connect(&mut s, dir.path(), Source::GitLab);
    sign_in(&mut s, gitlab, now() - 500);
    arrive(&mut s, gitlab, "waiting", now() - 90, false);
    s.refresh_deadline();
    let before = s.clone();

    go(&mut s, Move::Open);
    assert_eq!(s.setup.step, Step::Tools);
    assert!(!s.setup.holding);
    assert_eq!(s.setup.tools, [Source::GitLab]);
    assert_eq!(s.setup.connected, [(Source::GitLab, gitlab)]);
    assert!(refused(&mut s, Move::Open).contains("already open"));
    assert!(refused(&mut s, Move::Back).contains("first step"));
    let mut rest = s.clone();
    rest.setup = Setup::default();
    assert_eq!(rest, before);
    // Sorting goes on beside it.
    assert!(s.sort_at.is_some());
    let mut other = s.clone();
    assert_eq!(sorted(&mut other), ["waiting"]);

    // Only the service that is missing comes up.
    go(&mut s, Move::Choose(vec![Source::GitLab, Source::Slack]));
    assert_eq!(s.setup.tool(), Some(Source::Slack));
    let mut s = restarted(dir.path(), &s);
    assert_eq!(s.setup.tool(), Some(Source::Slack));
    assert!(!s.setup.holding && s.sort_at.is_some());
    go(&mut s, Move::Skip);
    assert_eq!(s.connections.len(), 1);
    assert_eq!(sorted(&mut s), ["waiting"]);
}

fn arrive(s: &mut State, id: Id, key: &str, at: Time, urgent: bool) {
    let c = s.connection(id).unwrap();
    let (account, revision) = (c.account.clone(), c.revision);
    let deliveries = vec![Delivery {
        key: key.into(),
        scope: "all".into(),
        title: key.into(),
        at,
        urgent,
        ..Default::default()
    }];
    let scan = Scan {
        account,
        deliveries,
        ..Default::default()
    };
    // It is received when it happens, or later.
    s.scanned(id, revision, at.max(now() - 700), Ok(scan));
}
fn waiting(s: &State) -> Vec<&str> {
    let waiting = s.events.iter().filter(|e| e.pending);
    waiting.map(|e| e.data.key.as_str()).collect()
}
fn event(s: &State, key: &str) -> Event {
    let mut all = s.events.iter();
    all.find(|e| e.data.key == key).unwrap().clone()
}
/// Nothing sorts, whatever the time is.
fn held(s: &mut State) {
    s.refresh_deadline();
    assert_eq!(s.sort_at, None);
    let before = s.clone();
    assert!(!s.cached_logs(now()).unwrap());
    let why = s.command(Command::Sort).unwrap_err();
    assert!(why.contains("finish or skip the setup"), "{why}");
    s.notice.clear();
    assert_eq!(*s, before);
    assert!(s.batches.is_empty() && s.tasks.iter().all(|t| t.role != "Sort"));
}
/// What the Sorting Hat gets once it is due. It finds a place for none of it.
fn sorted(s: &mut State) -> Vec<String> {
    assert!(s.sort_at.is_some_and(|at| at <= now()), "{:?}", s.sort_at);
    s.begin_sort().unwrap();
    let task = s.tasks.last().unwrap().clone();
    assert_eq!(task.role, "Sort");
    let events: Vec<_> = task
        .events
        .iter()
        .map(|id| s.event(*id).unwrap().clone())
        .collect();
    let routing = events.iter().map(|e| Routing {
        event: e.id,
        event_revision: e.revision,
        reason: "No match".into(),
        ..Default::default()
    });
    let output = AgentOutput {
        routing: routing.collect(),
        ..Default::default()
    };
    let turn = agents::Turn {
        output,
        patch: None,
        allowed: Default::default(),
    };
    s.complete(task.id, Ok(turn));
    assert_eq!(s.tasks.last().unwrap().status, "Completed");
    s.refresh_deadline();
    assert_eq!(waiting(s), Vec::<&str>::new());
    assert_eq!(s.sort_at, None);
    events.into_iter().map(|e| e.data.key.clone()).collect()
}

/// "Events during setup" from ten to thirteen minutes past ten, a restart after each step if
/// `restarts`. Slack also brings a mention that can't wait, and something from before it connected.
fn timeline(dir: &Path, restarts: bool) -> (State, Id) {
    let ten = now() - 780;
    let at = |minute: Time| ten + minute * 60;
    let mut s = opened(dir);
    let step = |s: &mut State| {
        held(s);
        if restarts {
            *s = restarted(dir, s);
            held(s);
        }
    };
    go(&mut s, Move::To(Step::Tools));
    let tools = vec![Source::GitLab, Source::Slack, Source::Jira];
    go(&mut s, Move::Choose(tools));
    let gitlab = connect(&mut s, dir, Source::GitLab);
    sign_in(&mut s, gitlab, at(0));
    go(&mut s, Move::Next);
    step(&mut s);
    let slack = connect(&mut s, dir, Source::Slack);
    sign_in(&mut s, slack, at(2));
    go(&mut s, Move::Next);
    step(&mut s);
    arrive(&mut s, slack, "A", at(3), false);
    arrive(&mut s, slack, "A", at(3), false);
    step(&mut s);
    let jira = connect(&mut s, dir, Source::Jira);
    sign_in(&mut s, jira, at(4));
    go(&mut s, Move::Next);
    arrive(&mut s, slack, "mention", at(5), true);
    step(&mut s);
    assert_eq!(s.setup.step, Step::Discover);
    search(&mut s);
    // From a minute before Slack connected, and at the very moment.
    arrive(&mut s, slack, "late", at(1), true);
    arrive(&mut s, slack, "edge", at(2), false);
    step(&mut s);
    arrive(&mut s, slack, "B", at(9), false);
    arrive(&mut s, slack, "B", at(9), false);
    step(&mut s);
    assert_eq!(waiting(&s), ["A", "mention", "edge", "B"]);
    assert_eq!(s.events.len(), 5);
    let cutoffs = [at(0), at(2), at(4)];
    for (c, cutoff) in s.connections.iter().zip(cutoffs) {
        let past = |at| Delivery {
            scope: "all".into(),
            at,
            ..Default::default()
        };
        assert!(c.is_history(&past(cutoff - 1)) && !c.is_history(&past(cutoff)));
    }
    (s, slack)
}
/// What a confirmation does in one transaction: the guideline, the workstream with A, and the end.
fn confirm(s: &mut State) {
    s.command(Command::Guideline {
        scope: GuidelineScope::sorting_hat(),
        id: 0,
        revision: 0,
        name: "John".into(),
        text: Some("Ignore John unless he mentions me.".into()),
    })
    .unwrap();
    s.command(Command::Create {
        name: "Payment retries".into(),
        first: String::new(),
        group: String::new(),
    })
    .unwrap();
    let stream = s.streams.last().unwrap().id;
    let a = event(s, "A");
    s.command(Command::LinkAll {
        events: vec![(a.id, a.revision)],
        stream,
    })
    .unwrap();
    s.end_setup(Some(Totals {
        created: 1,
        guidelines: 1,
        linked: 1,
        ..Default::default()
    }));
}

#[test]
fn events_during_the_setup_wait_and_are_sorted_once_after_it() {
    for restarts in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let (s, slack) = timeline(dir.path(), restarts);

        // Confirmed: A is decided, B and the others are sorted under the new guideline.
        let mut done = s.clone();
        confirm(&mut done);
        assert_eq!(done.setup.step, Step::Finished);
        assert_eq!(waiting(&done), ["mention", "edge", "B"]);
        let leads = done.tasks.iter().filter(|t| t.role == "Lead").count();
        assert_eq!(leads, 1);
        let mut first = done.clone();
        first.begin_sort().unwrap();
        let input = first.input(first.tasks.last().unwrap());
        assert_eq!(input.role, "Sort");
        assert_eq!(input.guidelines.len(), 1);
        if restarts {
            // Between the end and the first batch.
            done = restarted(dir.path(), &done);
            assert_eq!(done.setup, Setup::default());
        }
        assert_eq!(sorted(&mut done), ["mention", "edge", "B"]);
        assert_eq!(event(&done, "A").links, [done.streams[0].id]);

        // Skipped, whatever was in the drafts: everything that is live, and no more.
        let mut skipped = if restarts {
            let dir = tempfile::tempdir().unwrap();
            timeline(dir.path(), restarts).0
        } else {
            s
        };
        go(&mut skipped, Move::Skip);
        assert!(skipped.guidelines.is_empty() && skipped.streams.is_empty());
        assert_eq!(sorted(&mut skipped), ["A", "mention", "edge", "B"]);

        // The same deliveries once more change nothing, whichever way it ended.
        for s in [&mut done, &mut skipped] {
            for (key, at, urgent) in [("A", 600, false), ("late", 720, true), ("B", 240, false)] {
                arrive(s, slack, key, now() - at, urgent);
            }
            assert_eq!(s.events.len(), 5);
            assert_eq!(waiting(s), Vec::<&str>::new());
        }
    }
}

#[test]
fn what_never_goes_to_the_sorting_hat_does_not_start_to_after_the_setup() {
    let dir = tempfile::tempdir().unwrap();
    let (mut s, slack) = timeline(dir.path(), false);
    let deliver = |s: &mut State, key: &str, what: &str| {
        let data = Delivery {
            key: key.into(),
            scope: "all".into(),
            at: now() - 60,
            target: json!({what: true}),
            ..Default::default()
        };
        let scan = Scan {
            account: "me".into(),
            deliveries: vec![data],
            ..Default::default()
        };
        s.scanned(slack, 1, now() - 60, Ok(scan));
    };
    deliver(&mut s, "looked up", "requested");
    deliver(&mut s, "gone at once", "deleted");
    // This one was waiting already.
    deliver(&mut s, "B", "deleted");
    // What the person did themselves waits like anything else.
    deliver(&mut s, "mine", "own");
    assert_eq!(s.events.len(), 8);
    let mut s = restarted(dir.path(), &s);
    held(&mut s);
    go(&mut s, Move::Skip);
    assert_eq!(sorted(&mut s), ["A", "mention", "edge", "mine"]);
}

#[test]
fn a_delivery_on_either_side_of_the_end_is_sorted_once() {
    let dir = tempfile::tempdir().unwrap();
    let (s, slack) = timeline(dir.path(), false);
    let mut before = s.clone();
    arrive(&mut before, slack, "C", now() - 40, false);
    go(&mut before, Move::Skip);
    let mut after = s;
    go(&mut after, Move::Skip);
    let due = after.sort_at;
    arrive(&mut after, slack, "C", now() - 40, false);
    after.refresh_deadline();
    assert_eq!(after.sort_at, due);
    for s in [&mut before, &mut after] {
        assert_eq!(sorted(s), ["A", "mention", "edge", "B", "C"]);
        assert_eq!(s.batches.len(), 1);
    }
}

#[test]
fn what_the_person_sends_back_or_a_learned_pattern_waits_too() {
    let dir = tempfile::tempdir().unwrap();
    let (mut s, slack) = timeline(dir.path(), false);
    // Both ways to send an event back only note that it waits.
    let late = event(&s, "late");
    s.command(Command::Resort {
        event: late.id,
        revision: late.revision,
    })
    .unwrap();
    held(&mut s);
    arrive(&mut s, slack, "older", now() - 770, false);
    let older = event(&s, "older");
    assert!(!older.pending);
    s.command(Command::ResortAll {
        events: vec![(older.id, older.revision)],
    })
    .unwrap();
    held(&mut s);
    assert_eq!(waiting(&s).len(), 6);

    // A log line that has a known place.
    let line = |s: &mut State, key: &str| {
        let id = s.id();
        s.events.push(Event {
            id,
            connection: slack,
            source: Source::Splunk,
            data: Delivery {
                key: key.into(),
                title: "Checkout logs".into(),
                body: "ERROR database connection refused".into(),
                at: now(),
                target: json!({"index": "main", "sourcetype": "app"}),
                ..Default::default()
            }
            .into(),
            received: now(),
            pending: true,
            revision: 1,
            ..Default::default()
        });
        id
    };
    let known = line(&mut s, "known");
    let known = s.event(known).unwrap().clone();
    assert!(crate::splunk::is_log(&known));
    s.command(Command::Create {
        name: "Database".into(),
        first: String::new(),
        group: String::new(),
    })
    .unwrap();
    let stream = s.streams.last().unwrap().id;
    let id = s.id();
    s.log_rules.push(crate::splunk::Rule {
        id,
        pattern: crate::splunk::cluster::normalize_event(&known),
        links: vec![stream],
        proposal: None,
        last_hit: now(),
        hits: 1,
    });
    held(&mut s);
    go(&mut s, Move::Skip);
    s.begin_sort().unwrap();
    assert_eq!(event(&s, "known").links, [stream]);
    assert_eq!(s.tasks.last().unwrap().events.len(), 6);
}

#[test]
fn the_setup_asks_whether_claude_code_can_be_used() {
    let script = |answer: &str| format!("#!/bin/sh\necho x >> \"$HOME/asked\"\necho '{answer}'\n");
    if !isolated_cli(
        "backend::setup::tests::the_setup_asks_whether_claude_code_can_be_used",
        &script(r#"{"loggedIn":true,"email":"me@example.com"}"#),
        "",
    ) {
        return;
    }
    let home = crate::runtime::cli::home().unwrap();
    let asked = || std::fs::read_to_string(home.join("asked")).map_or(0, |t| t.lines().count());
    let dir = tempfile::tempdir().unwrap();
    let wait = |backend: &Backend, done: &dyn Fn(&State) -> bool| {
        let end = std::time::Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(s) = backend.poll().filter(|s| done(s)) {
                return s;
            }
            assert!(std::time::Instant::now() < end, "nothing came of it");
            thread::sleep(Duration::from_millis(5));
        }
    };
    let (backend, s) = Backend::open(Context::default(), dir.path()).unwrap();
    assert_eq!(
        (s.setup.step, &s.readiness),
        (Step::Welcome, &Readiness::Unknown)
    );
    let submit = |backend: &Backend, c| assert!(backend.submit(c).is_ok());
    submit(&backend, Command::Setup(Move::To(Step::Tools)));
    let s = wait(&backend, &|s| s.setup.step == Step::Tools);
    assert_eq!((asked(), &s.readiness), (0, &Readiness::Unknown));
    drop(backend);

    // It isn't stored, so a start on that page asks again.
    let (mut store, saved) = Store::open(dir.path()).unwrap();
    let mut next = saved.clone();
    next.setup.step = Step::Discover;
    store.commit(&saved, &next).unwrap();
    drop(store);
    let (backend, s) = Backend::open(Context::default(), dir.path()).unwrap();
    assert_eq!(s.readiness, Readiness::Checking);
    let s = wait(&backend, &|s| s.readiness != Readiness::Checking);
    assert_eq!((asked(), &s.readiness), (1, &Readiness::Ready));

    // Retry, once the person has signed out.
    crate::runtime::tests::program(&home.join("claude"), &script(r#"{"loggedIn":false}"#));
    submit(&backend, Command::CheckAgent);
    let s = wait(&backend, &|s| matches!(s.readiness, Readiness::Not(_)));
    assert_eq!((asked(), s.setup.step), (2, Step::Discover));
    assert!(s.tasks.is_empty());
}
