//! The setup in the window, with the coordinator's own rules for what follows what. Bridges and the
//! Sorting Hat don't run: the tests say what came of them.
use super::*;
use crate::{
    backend::tests::obey,
    discovery::{Discovery, Draft, Evidence, Goal, Purpose, Stage},
    history::{DAY, Lookback},
    setup::{Readiness, Setup},
};
use armageddon_proto::BridgeState;
use serde_json::json;
use tempfile::TempDir;

const TOKEN: &str = "made-up-token";
const CONNECT: &str = "Connect and continue";
const LATER: &str = "I’ll do it later";
const SMALL: Vec2 = vec2(960., 650.);

/// The window with a coordinator that answers after each click.
struct Run {
    h: Harness,
    dir: TempDir,
    /// What it was asked for, without secrets.
    asked: Vec<String>,
}

impl Run {
    fn new(s: State) -> Self {
        Self {
            h: Harness::new(s),
            dir: tempfile::tempdir().unwrap(),
            asked: vec![],
        }
    }
    /// A profile that is at one of the steps, as it is after a restart.
    fn at(step: Step, change: impl FnOnce(&mut State)) -> Self {
        let mut s = State {
            readiness: Readiness::Ready,
            ..State::new_profile()
        };
        s.setup.step = step;
        change(&mut s);
        Self::new(s)
    }
    fn answer(&mut self) {
        for c in std::mem::take(&mut self.h.commands) {
            self.asked.push(told(&c));
            obey(&mut self.h.state, c, self.dir.path());
        }
        self.h.frame(vec![]);
    }
    fn press(&mut self, name: &str) {
        self.h.label(name);
        self.answer();
    }
    /// Claude Code has said that it can be used, whenever the coordinator asked.
    fn search(&mut self) {
        self.h.state.readiness = Readiness::Ready;
        self.press("Discover my work");
    }
    /// The arrow at the top left.
    fn back(&mut self) {
        self.h.click(pos2(34., 34.));
        self.answer();
    }
    fn key(&mut self, key: Key) {
        self.h.key(key);
        self.answer();
    }
    fn write(&mut self, text: &str) {
        self.h.write(text);
    }
    #[track_caller]
    fn sees(&mut self, text: &str) {
        self.h.sees(text);
    }
    #[track_caller]
    fn misses(&mut self, text: &str) {
        self.h.misses(text);
    }
    fn step(&self) -> Step {
        self.h.state.setup.step
    }
    /// What it was asked for since the last time.
    fn asked(&mut self) -> Vec<String> {
        std::mem::take(&mut self.asked)
    }
    fn wait(&mut self) {
        for _ in 0..80 {
            self.h.frame(vec![]);
        }
        self.answer();
    }
    fn connection(&mut self, source: Source) -> &mut Connection {
        let id = self.h.state.setup.connection(source).unwrap();
        let mut all = self.h.state.connections.iter_mut();
        all.find(|c| c.id == id).unwrap()
    }
    /// What the bridge of a service says about itself.
    fn hello(&mut self, source: Source, state: BridgeState, status: &str) {
        said(self.connection(source), source, state, status);
        self.h.frame(vec![]);
        self.answer();
    }
    fn form_token(&self) -> Option<&str> {
        let form = self.h.live.wizard_form()?;
        Some(form.secret.as_str())
    }
}

fn said(c: &mut Connection, source: Source, state: BridgeState, status: &str) {
    let ok = state == BridgeState::Ok;
    let account = ok.then(|| json!({"id":"me","display_name":"Dana Kim"}));
    let hello = json!({
        "protocol":"1.0","bridge":{"name":"Mock","version":"1"},"base_url":"http://127.0.0.1:9",
        "system":"mock","account":account,"state":state,"event_kinds":[],"action_kinds":[],
        "scopes":[{"id":"a/b","kind":"room","label":"a/b"}],
        "request_kinds":[{"kind":"scan"},{"kind":"history"}]
    });
    let settings = json!({
        "revision":format!("r{}", c.revision),
        "values":match source {
            Source::Slack => json!({"channels":["C06NKSERR6V"]}),
            _ => json!({"base_url":"https://gitlab.example.com","projects":["a/b"]}),
        },
        "secrets_set": if source.needs_token() {vec!["token"]} else {vec![]},
    });
    let w = c.wire.as_mut().unwrap();
    w.hello = Some(serde_json::from_value(hello).unwrap());
    w.settings = Some(serde_json::from_value(settings).unwrap());
    (w.online, w.edited) = (true, w.edited && !ok);
    c.status = status.into();
    if ok {
        c.account = "me".into();
        c.scopes = vec!["a/b".into()];
        c.prepare_scans(domain::now(), false);
        c.signed_in(domain::now());
    }
}

fn told(c: &Command) -> String {
    match c {
        Command::Setup(m) => format!("{m:?}"),
        Command::ConnectBuiltin {
            source, history, ..
        } => format!("Connect {source:?} {history:?}"),
        Command::FindWork { sources, from } => {
            let days = (domain::now() - from + 60) / DAY;
            format!("FindWork {sources:?} {days}")
        }
        Command::Import(id, back) => format!("Import {id} {back:?}"),
        Command::Enable(id, on) => format!("Enable {id} {on}"),
        Command::Disconnect(id) => format!("Disconnect {id}"),
        Command::CloseReview(id) => format!("Close {id}"),
        Command::ConfirmReview { id, .. } => format!("Confirm {id}"),
        Command::Decide { id, approve, .. } => format!("Decide {id} {approve}"),
        Command::SetDark(on) => format!("SetDark {on}"),
        Command::CheckAgent => "CheckAgent".into(),
        Command::ClearNotice => "ClearNotice".into(),
        _ => "Something else".into(),
    }
}

/// A connection with a service, of which 30 days are here.
fn connected(s: &mut State, id: Id, source: Source) {
    let mut c = Connection {
        id,
        source: Source::Protocol,
        name: source.name().into(),
        enabled: true,
        revision: 1,
        wire: Some(Box::new(domain::Registration {
            mode: domain::BridgeMode::Builtin(source),
            ..Default::default()
        })),
        ..Default::default()
    };
    c.history.wanted = Lookback::Days(30);
    said(&mut c, source, BridgeState::Ok, "Ready");
    for (scope, watch) in &c.watches {
        let to = watch.watched_since();
        let past = c.history.scopes.entry(scope.clone()).or_default();
        past.cover(crate::scans::Window {
            from: to - 30 * DAY,
            to,
        });
        past.events = 40;
    }
    s.connections.push(c);
    s.setup.connected.push((source, id));
    s.next = s.next.max(id);
}
fn event(s: &mut State, connection: Id) -> Id {
    s.next += 1;
    s.events.push(domain::Event {
        id: s.next,
        connection,
        source: Source::GitLab,
        data: Delivery {
            title: "Fix the retries".into(),
            at: domain::now() - DAY,
            ..Default::default()
        }
        .into(),
        revision: 1,
        ..Default::default()
    });
    s.next
}
/// At the choices for a search, with GitLab and Slack and an event from yesterday.
fn at_discover(change: impl FnOnce(&mut State)) -> Run {
    Run::at(Step::Discover, |s| {
        connected(s, 2, Source::GitLab);
        connected(s, 3, Source::Slack);
        s.setup.tools = vec![Source::GitLab, Source::Slack];
        event(s, 2);
        change(s);
    })
}
/// The search has found a workstream.
fn found(s: &mut State) {
    let event = s.events[0].id;
    let next = s.next;
    let d = s.reviews.last_mut().unwrap();
    d.stage = Stage::Ready;
    d.drafts = vec![Draft {
        id: next + 1,
        revision: d.revision,
        title: "Payment retries".into(),
        selected: true,
        evidence: vec![Evidence {
            event,
            revision: 1,
            sure: true,
            included: true,
            ..Default::default()
        }],
        ..Default::default()
    }];
    s.next += 1;
    s.tasks = Default::default();
}
fn at_review() -> Run {
    let mut r = at_discover(|_| {});
    r.search();
    found(&mut r.h.state);
    r.h.frame(vec![]);
    r.asked();
    r
}

#[test]
fn a_new_profile_sees_the_welcome_and_one_that_is_through_the_app() {
    let mut r = Run::new(State::new_profile());
    r.sees("Welcome to Armageddon");
    // Nothing of the app around it, and nowhere to go back to.
    for name in ["Proposals", "Settings", "Workstreams", "Create workstream"] {
        r.misses(name);
    }
    r.back();
    assert_eq!(r.step(), Step::Welcome);
    r.press("Get started");
    assert_eq!(r.asked(), ["To(Tools)"]);
    r.sees("Where do you work?");
    r.back();
    r.sees("Welcome to Armageddon");
    r.press("Skip setup");
    assert_eq!(r.asked(), ["Back", "Skip"]);
    for name in ["Proposals", "Settings", "Workstreams"] {
        r.sees(name);
    }
    r.misses("Get started");

    let mut r = Run::new(State::default());
    r.sees("Proposals");
    r.misses("Skip setup");
}

#[test]
fn only_the_chosen_services_are_connected() {
    let mut r = Run::at(Step::Tools, |_| {});
    for source in Source::BUILT_INS {
        r.press(source.name());
    }
    for name in ["Slack", "Sentry", "Splunk"] {
        r.press(name);
    }
    assert!(r.asked().is_empty());
    r.press("Continue");
    assert_eq!(r.asked(), ["Choose([GitLab, Jira])"]);
    r.sees("Connect GitLab");
    r.sees("Step 1 of 2");
    r.press("Skip GitLab");
    r.sees("Connect Jira");
    r.sees("Step 2 of 2");
    r.back();
    r.sees("Connect GitLab");
    r.back();
    // The choice is still there.
    r.press("Continue");
    r.press("Skip GitLab");
    r.press("Skip Jira");
    let all = [
        "Pass",
        "Back",
        "Back",
        "Choose([GitLab, Jira])",
        "Pass",
        "Pass",
    ];
    assert_eq!(r.asked(), all);
    // Nothing is connected, so there is nothing to look at.
    r.sees("Nothing is connected yet");
    r.press("Open Armageddon");
    assert_eq!(r.step(), Step::Closed);
}

#[test]
fn without_a_choice_it_goes_on_with_what_is_there_or_into_the_app() {
    let mut r = Run::at(Step::Tools, |_| {});
    r.misses("Continue");
    // Enter twice on the first page must not end the setup.
    r.key(Key::Enter);
    assert!(r.asked().is_empty());
    r.press("Connect later");
    assert_eq!(r.asked(), ["Skip"]);
    r.sees("Proposals");

    let mut r = Run::at(Step::Tools, |s| {
        let id = 9;
        s.connections.push(Connection {
            id,
            name: "My own".into(),
            source: Source::Protocol,
            enabled: true,
            wire: Some(Box::default()),
            ..Default::default()
        });
    });
    r.misses("Connect later");
    r.press("Continue");
    assert_eq!(r.asked(), ["Choose([])"]);
    r.sees("What have you been working on?");
}

fn connecting(tools: &[Source]) -> Run {
    Run::at(Step::Connect, |s| s.setup.tools = tools.into())
}
/// Types a token into the form.
fn type_token(r: &mut Run) {
    r.h.label("Enter token");
    r.write(TOKEN);
    assert_eq!(r.form_token(), Some(TOKEN));
}

#[test]
fn a_service_that_signs_in_makes_way_for_the_next_one() {
    let mut r = connecting(&[Source::GitLab, Source::Slack]);
    // Not without a token.
    r.press(CONNECT);
    assert!(r.asked().is_empty());
    type_token(&mut r);
    assert!(!r.h.texts().iter().any(|text| text.contains(TOKEN)));
    r.h.label("From now on");
    r.h.label("Last 30 days");
    r.press(CONNECT);
    assert_eq!(r.asked(), ["Connect GitLab Days(30)"]);
    let id = r.h.state.connections[0].id;
    r.sees("Connecting to GitLab");
    r.misses(CONNECT);
    r.wait();
    assert_eq!((r.asked().len(), r.step()), (0, Step::Connect));

    r.hello(Source::GitLab, BridgeState::Ok, "Ready");
    assert_eq!(r.asked(), ["Next"]);
    // The import has only begun, and goes on behind the next page.
    assert!(r.connection(Source::GitLab).history.running);
    r.sees("Connect Slack");
    r.sees("Step 2 of 2");
    r.press(CONNECT);
    assert_eq!(r.asked(), ["Connect Slack Now"]);

    // Whoever goes back finds it connected, and stays there.
    r.back();
    r.sees("GitLab is connected");
    r.sees("https://gitlab.example.com  ·  Dana Kim");
    assert!(
        r.h.texts()
            .iter()
            .any(|text| text.starts_with("Importing…"))
    );
    r.wait();
    assert_eq!(r.asked(), ["Back"]);
    r.press("Continue");
    // What was on its way before goes on by itself.
    r.sees("Connecting to Slack");
    r.hello(Source::Slack, BridgeState::Ok, "Ready");
    assert_eq!(r.asked(), ["Next", "Next"]);
    assert_eq!(r.step(), Step::Discover);
    let ids: Vec<_> = r.h.state.connections.iter().map(|c| c.id).collect();
    assert_eq!((ids.len(), ids[0]), (2, id));
}

#[test]
fn a_refused_token_can_be_tried_again_changed_or_skipped() {
    let mut r = connecting(&[Source::GitLab, Source::Slack]);
    type_token(&mut r);
    r.press(CONNECT);
    let id = r.h.state.connections[0].id;
    let refused = "Check settings · The token has expired";
    r.hello(Source::GitLab, BridgeState::NeedsSettings, refused);
    // The bridge's own words, with the settings that it has.
    r.sees("The token has expired");
    r.sees("https://gitlab.example.com");
    r.sees("Leave blank to keep current token");
    assert_eq!(r.form_token(), Some(""));
    assert_eq!(r.asked(), ["Connect GitLab Now"]);
    r.press("Try again");
    r.sees("Connecting to GitLab");
    r.hello(Source::GitLab, BridgeState::NeedsSettings, refused);
    r.sees("The token has expired");
    assert_eq!(r.asked(), ["Connect GitLab Now"]);

    // Skipping it leaves the others, and it comes up again when asked for.
    r.press("Skip GitLab");
    r.sees("Connect Slack");
    r.back();
    r.sees("The token has expired");
    r.h.label("Leave blank to keep current token");
    r.write(TOKEN);
    r.press("Try again");
    r.hello(Source::GitLab, BridgeState::Ok, "Ready");
    assert_eq!(r.asked(), ["Pass", "Back", "Connect GitLab Now", "Next"]);
    r.sees("Connect Slack");
    assert_eq!(r.h.state.connections.len(), 1);
    assert_eq!(r.h.state.connections[0].id, id);
}

#[test]
fn a_refusal_by_the_app_keeps_what_was_typed() {
    let mut r = connecting(&[Source::GitLab]);
    type_token(&mut r);
    r.h.label(CONNECT);
    r.sees("Connecting to GitLab");
    r.h.commands.clear();
    r.h.state.notice = "Unlock your credential store.".into();
    r.h.frame(vec![]);
    r.sees("Unlock your credential store.");
    assert_eq!(r.form_token(), Some(TOKEN));
    r.press(CONNECT);
    assert_eq!(r.asked(), ["ClearNotice", "Connect GitLab Now"]);
    r.misses("Unlock your credential store.");
    r.sees("Connecting to GitLab");

    // Something wrong with a field is said beside the button, too.
    let mut r = connecting(&[Source::GitLab]);
    type_token(&mut r);
    r.h.label("https://gitlab.com");
    r.write("nonsense ");
    r.press(CONNECT);
    assert!(r.asked().is_empty());
    assert!(r.h.live.wizard_form().unwrap().problem().is_some());
}

#[test]
fn typed_secrets_go_with_the_page() {
    for leave in ["Skip GitLab", "Skip setup", "back"] {
        let mut r = connecting(&[Source::GitLab, Source::Slack]);
        type_token(&mut r);
        if leave == "back" {
            r.h.click(pos2(34., 34.));
        } else {
            r.h.label(leave);
        }
        // At once, before the coordinator has answered.
        assert_eq!(r.form_token().unwrap_or_default(), "", "{leave}");
        r.answer();
        assert_eq!(r.form_token().unwrap_or_default(), "", "{leave}");
        let saved = serde_json::to_string(&r.h.state).unwrap();
        assert!(!saved.contains(TOKEN), "{leave}");
        if r.step() == Step::Closed {
            continue;
        }
        if leave == "back" {
            r.press("Continue");
        } else {
            r.back();
        }
        r.sees("Enter token");
        assert_eq!(r.form_token(), Some(""), "{leave}");
    }
}

#[test]
fn another_account_says_so_and_can_take_the_place_of_the_first() {
    let mut r = Run::at(Step::Connect, |s| {
        s.setup.tools = vec![Source::GitLab, Source::Slack];
        connected(s, 2, Source::GitLab);
        let c = &mut s.connections[0];
        (c.enabled, c.status) = (false, domain::OTHER_ACCOUNT.into());
    });
    r.sees("This is another account");
    r.key(Key::Enter);
    assert!(r.asked().is_empty());
    r.press("Disconnect GitLab");
    assert_eq!(r.asked(), ["Disconnect 2"]);
    r.sees("Connect GitLab");
    r.sees("Enter token");
    assert_eq!(r.step(), Step::Connect);
}

#[test]
fn a_bridge_that_does_not_run_can_be_started_again() {
    let away = |s: &mut State| {
        s.setup.tools = vec![Source::GitLab, Source::Slack];
        connected(s, 2, Source::GitLab);
        let c = &mut s.connections[0];
        c.account.clear();
        c.status = "Bridge exited. Check its configuration.".into();
        let w = c.wire.as_mut().unwrap();
        (w.online, w.hello, w.settings) = (false, None, None);
    };
    let mut r = Run::at(Step::Connect, away);
    r.sees("GitLab didn’t connect");
    r.sees("Bridge exited. Check its configuration.");
    r.press("Try again");
    assert_eq!(r.asked(), ["Enable 2 false", "Enable 2 true"]);
    r.sees("Connecting to GitLab");
    r.hello(Source::GitLab, BridgeState::Ok, "Ready");
    assert_eq!(r.asked(), ["Next"]);

    let mut r = Run::at(Step::Connect, away);
    r.press("Start over");
    r.sees("Enter token");
    let mut r = Run::at(Step::Connect, away);
    r.press("Skip GitLab");
    r.sees("Connect Slack");

    // One that is paused is resumed.
    let mut r = Run::at(Step::Connect, |s| {
        away(s);
        (s.connections[0].enabled, s.connections[0].status) = (false, "Paused".into());
    });
    r.sees("GitLab is paused");
    r.press("Resume");
    assert_eq!(r.asked(), ["Enable 2 true"]);
}

#[test]
fn the_settings_of_a_connected_service_can_be_changed() {
    let mut r = Run::at(Step::Connect, |s| {
        s.setup.tools = vec![Source::GitLab, Source::Slack];
        connected(s, 2, Source::GitLab);
    });
    r.sees("40 events imported");
    r.press("Change settings");
    r.sees("a/b");
    r.sees("Last 30 days");
    r.press("Cancel");
    r.sees("GitLab is connected");
    r.press("Change settings");
    r.press("Save and continue");
    assert_eq!(r.asked(), ["Connect GitLab Days(30)"]);
    // It was signed in before, which says nothing about the new settings.
    r.sees("Connecting to GitLab");
    r.connection(Source::GitLab).status = "Settings saved".into();
    r.wait();
    assert!(r.asked().is_empty());
    let refused = "Check settings · No such project";
    r.hello(Source::GitLab, BridgeState::NeedsSettings, refused);
    r.sees("No such project");
    r.press("Save and continue");
    r.hello(Source::GitLab, BridgeState::Ok, "Ready");
    assert_eq!(r.asked(), ["Connect GitLab Days(30)", "Next"]);
    r.sees("Connect Slack");
}

#[test]
fn the_form_has_its_own_words_and_connects_the_same_bridge_again() {
    let mut r = connecting(&[Source::Slack]);
    r.sees("Past events are searchable. Automatic sorting starts when you finish setup.");
    // With only one service there are no steps to count.
    assert!(!r.h.texts().iter().any(|text| text.starts_with("Step")));
    r.h.label(CONNECT);
    let command = r.h.commands.pop();
    let Some(Command::ConnectBuiltin { previous: None, .. }) = command else {
        panic!("not connected");
    };

    let mut r = Run::at(Step::Connect, |s| {
        s.setup.tools = vec![Source::Slack];
        connected(s, 2, Source::Slack);
        let w = s.connections[0].wire.as_mut().unwrap();
        w.settings = serde_json::from_value(json!({
            "revision":"r4","secrets_set":[],
            "values":{"channels":["C06NKSERR6V"],"watch_mentions":true,"interval_minutes":7}
        }))
        .ok();
    });
    r.press("Change settings");
    r.sees("Last 30 days");
    r.h.label("Save and continue");
    let Some(Command::ConnectBuiltin {
        previous: None,
        settings,
        history: Lookback::Days(30),
        ..
    }) = r.h.commands.pop()
    else {
        panic!("not connected again");
    };
    assert_eq!(crate::providers::values(&settings)["interval_minutes"], 7);
}

#[test]
fn a_restart_comes_back_to_the_same_page() {
    let tools = || vec![Source::GitLab, Source::Slack];
    for (step, text) in [
        (Step::Welcome, "Get started"),
        (Step::Tools, "Where do you work?"),
        (Step::Connect, "Connect GitLab"),
        (Step::Discover, "What have you been working on?"),
    ] {
        let mut r = Run::at(step, |s| {
            s.setup.tools = tools();
            if step == Step::Discover {
                connected(s, 2, Source::GitLab);
            }
        });
        r.sees(text);
        assert!(r.asked().is_empty(), "{step:?}");
    }
    // What was saved of a form is there, and its token has to be typed again.
    let mut r = connecting(&tools());
    type_token(&mut r);
    let mut r = Run::new(r.h.state);
    r.sees("Enter token");

    // A bridge that was about to sign in goes on.
    let mut r = connecting(&tools());
    type_token(&mut r);
    r.press(CONNECT);
    let mut r = Run::new(r.h.state);
    r.sees("Connecting to GitLab");
    r.hello(Source::GitLab, BridgeState::Ok, "Ready");
    assert_eq!(r.asked(), ["Next"]);

    let mut r = at_review();
    let mut again = Run::new(std::mem::take(&mut r.h.state));
    again.sees("I found 1 possible workstream");
}

#[test]
fn the_choices_for_a_search_are_kept() {
    let mut r = at_discover(|_| {});
    r.sees("Last 30 days");
    assert!(r.asked().is_empty());
    r.press("Slack");
    r.h.label("Last 30 days");
    r.press("Last 7 days");
    let last = "Options { without: [3], back: Days(7) }";
    let first = "Options { without: [3], back: Days(30) }";
    assert_eq!(r.asked(), [first, last]);
    let mut r = Run::new(r.h.state);
    r.sees("Last 7 days");
    r.back();
    r.press("Continue");
    r.sees("Last 7 days");
    r.asked();
    r.search();
    assert_eq!(r.asked(), ["FindWork [2] 7"]);
    r.sees("Discovering your work…");
    assert_eq!(
        r.h.state.setup.review,
        r.h.state.reviews.last().map(|d| d.id)
    );
}

#[test]
fn every_state_of_the_choices_has_a_way_on() {
    let why = "Claude Code isn't signed in.";
    let mut r = at_discover(|s| s.readiness = Readiness::Not(why.into()));
    r.sees(why);
    // One way past it is enough.
    r.misses("Skip setup");
    r.misses("Discover my work");
    r.press("Try again");
    assert_eq!(r.asked(), ["CheckAgent"]);
    assert_eq!(r.h.state.readiness, Readiness::Checking);
    r.press(LATER);
    assert_eq!(r.asked(), ["Skip"]);
    assert_eq!(r.h.state.connections.len(), 2);
    r.sees("Proposals");

    // Nothing from this period yet.
    let mut r = at_discover(|s| {
        s.events = Default::default();
        for c in &mut s.connections {
            c.history = Default::default();
            c.signed_in(domain::now() - 60);
        }
    });
    r.press("Import older events");
    assert_eq!(r.asked(), ["Import 2 Days(30)", "Import 3 Days(30)"]);
    r.sees(LATER);

    // Something that is missing can be asked for again.
    let mut r = at_discover(|s| {
        let past = &mut s.connections[1].history.scopes;
        let past = past.values_mut().next().unwrap();
        let now = domain::now();
        past.covered.clear();
        past.gaps.push(crate::history::Gap {
            window: crate::scans::Window {
                from: now - 30 * DAY,
                to: now - DAY,
            },
            why: "Too many".into(),
            lost: false,
        });
        s.connections[1].history.running = false;
    });
    r.sees("Some events from Slack may be missing.");
    r.press("Try again");
    assert_eq!(r.asked(), ["Import 3 Now"]);

    // One that never signed in isn't ready.
    let mut r = at_discover(|s| s.connections[1].account.clear());
    r.sees("Not connected");
}

#[test]
fn an_open_review_is_never_lost_to_another_search() {
    let mut r = at_review();
    r.back();
    r.sees("You have a review open");
    r.sees("1 possible workstream");
    r.press("Continue review");
    r.sees("I found 1 possible workstream");
    r.back();
    r.press("Discard and search again");
    let id = r.h.state.reviews[0].id;
    let asked = ["Back", "To(Review)", "Back", &format!("Close {id}")];
    assert_eq!(r.asked(), asked);
    r.search();
    r.sees("Discovering your work…");

    // That of the regular app is looked at there.
    let mut r = at_discover(|s| {
        s.setup.holding = false;
        s.reviews.push(Discovery {
            id: 50,
            revision: 1,
            purpose: Purpose::Work,
            ..Default::default()
        });
        found(s);
    });
    r.press("Continue review");
    assert_eq!(r.asked(), ["Skip"]);
    assert_eq!(r.h.live.screen, Drafts(50));
    assert!(r.h.state.reviews[0].open());
}

#[test]
fn a_search_can_be_cancelled_tried_again_or_left() {
    let search = || {
        let mut r = at_discover(|_| {});
        r.search();
        r.asked();
        r
    };
    let mut r = search();
    r.press("Cancel");
    assert_eq!(r.step(), Step::Discover);
    assert_eq!(r.h.state.reviews[0].stage, Stage::Closed);

    let mut r = search();
    r.h.state.reviews[0].stage = Stage::Failed("It was interrupted.".into());
    r.sees("It was interrupted.");
    r.sees("Try again");
    r.press("Change what to look at");
    r.sees("What have you been working on?");

    // Nothing found: more to look at, a clue, back to the choices, or into the app.
    let mut r = search();
    r.h.state.reviews[0].stage = Stage::Ready;
    r.h.state.tasks = Default::default();
    r.sees("I didn’t find ongoing work");
    r.back();
    r.search();
    r.h.state.reviews.last_mut().unwrap().stage = Stage::Ready;
    r.h.frame(vec![]);
    r.press("Close");
    assert_eq!(r.step(), Step::Closed);
    assert!(r.h.state.streams.is_empty());

    let mut r = search();
    r.press("Skip setup");
    assert_eq!(r.step(), Step::Closed);
    assert_eq!(r.h.state.reviews[0].stage, Stage::Closed);
}

#[test]
fn confirming_ends_the_setup_at_the_first_new_workstream() {
    let mut r = at_review();
    let id = r.h.state.reviews[0].id;
    r.press("Create 1 workstream");
    assert_eq!(r.asked(), [format!("Confirm {id}")]);
    assert_eq!(r.step(), Step::Finished);
    r.sees("You’re all set!");
    r.sees("1 workstream created");
    r.sees("2 bridges connected");
    r.sees("80 events imported");
    // Nothing was saved of the others, and nothing is left to skip.
    let texts = r.h.texts();
    assert!(
        !texts
            .iter()
            .any(|t| t.contains("guideline") || t.contains("importing"))
    );
    r.misses("Skip setup");
    r.press("Open Armageddon");
    assert_eq!(r.asked(), ["Enter"]);
    assert_eq!(r.step(), Step::Closed);
    let stream = r.h.state.streams[0].id;
    assert_eq!(r.h.live.screen, Chat(stream));
    r.sees("Proposals");

    // An existing workstream that got more comes after a new one.
    let mut r = at_review();
    let s = &mut r.h.state;
    s.setup.step = Step::Finished;
    s.setup.totals = Some(crate::discovery::Totals {
        created: 1,
        extended: 1,
        guidelines: 2,
        linked: 3,
    });
    let new = s.reviews[0].id + 1;
    let d = &mut s.reviews[0];
    d.stage = Stage::Confirmed;
    let draft = |id| Draft {
        goal: Goal::Stream(id),
        ..Default::default()
    };
    d.drafts = vec![draft(1), draft(new)];
    for id in [1, new] {
        s.streams.push(Workspace {
            id,
            ..Default::default()
        });
    }
    let c = &mut s.connections[1];
    c.history.running = true;
    c.history.scopes.clear();
    r.h.frame(vec![]);
    r.sees("1 workstream extended");
    r.sees("2 guidelines saved");
    r.sees("40 events imported");
    r.sees("Slack is still importing.");
    r.key(Key::Enter);
    assert_eq!(r.h.live.screen, Chat(new));
}

#[test]
fn a_review_without_a_selection_ends_the_setup_without_saving() {
    let mut r = at_review();
    r.h.state.reviews[0].drafts[0].selected = false;
    r.press("Finish without saving");
    assert_eq!(r.asked(), ["Skip"]);
    assert_eq!(r.step(), Step::Closed);
    assert_eq!(r.h.state.reviews[0].stage, Stage::Closed);
    assert!(r.h.state.streams.is_empty());
}

#[test]
fn lookups_and_refusals_show_above_the_review() {
    let mut r = at_review();
    let s = &mut r.h.state;
    let review = s.reviews.last().map(|d| d.id);
    s.next += 2;
    let (task, id) = (s.next - 1, s.next);
    s.tasks.push(domain::Task {
        id: task,
        role: "Discover".into(),
        status: "Running".into(),
        review,
        ..Default::default()
    });
    s.proposals.push(Proposal {
        id,
        change: Change::Read("search".into()),
        target: "Slack".into(),
        body: format!("PAY-448 double charges{}", "\n".repeat(6)),
        requester: Some(task),
        ..Default::default()
    });
    assert!(r.h.texts().iter().any(|text| text.starts_with("PAY-448")));
    // The review is still there below it.
    r.sees("Payment retries");
    r.h.label("Approve");
    let Some(Command::Decide {
        id: 0..,
        approve: true,
        ..
    }) = r.h.commands.pop()
    else {
        panic!("not approved");
    };
    r.h.label("Reject");
    assert_eq!(
        told(&r.h.commands.pop().unwrap()),
        format!("Decide {id} false")
    );

    // In a small window it has the page for itself, unless it is folded.
    let (mut r, _) = small(r);
    let bottom = |r: &mut Run, text: &str| {
        let texts = r.h.frame(vec![]);
        let found = texts.into_iter().find(|(t, _)| t == text);
        found.map(|(_, at)| at.y + 24.)
    };
    assert!(bottom(&mut r, "Approve").unwrap() < SMALL.y);
    r.misses("Payment retries");
    r.press("Search");
    r.misses("Approve");
    r.sees("Payment retries");
    r.sees("Create 1 workstream");
    r.press("Search");
    r.sees("Approve");
    r.h.size = vec2(1220., 850.);
    r.sees("Payment retries");
    r.sees("Approve");

    r.h.state.proposals[0].status = Status::Rejected;
    r.misses("Approve");

    r.h.state.notice = "This review has changed.".into();
    r.sees("This review has changed.");
    r.press("Dismiss");
    assert_eq!(r.asked(), ["ClearNotice"]);
    r.misses("This review has changed.");
}

#[test]
fn settings_can_run_it_again() {
    let mut s = State {
        next: 20,
        readiness: Readiness::Ready,
        ..state()
    };
    connected(&mut s, 8, Source::GitLab);
    s.setup = Setup::default();
    let mut r = Run::new(s);
    r.press("Settings");
    r.press("Run setup again");
    assert_eq!(r.asked(), ["Open"]);
    // Not as if it were the first time.
    r.sees("Where do you work?");
    r.sees("Connected");
    r.back();
    assert_eq!(r.step(), Step::Tools);
    assert!(r.asked().is_empty());
    // What is connected stays so.
    r.press("GitLab");
    r.press("Jira");
    r.press("Continue");
    assert_eq!(r.asked(), ["Choose([GitLab, Jira])"]);
    r.sees("Step 2 of 2");
    let sorting = |r: &mut Run, part: &str| r.h.texts().iter().any(|t| t.contains(part));
    // Sorting goes on this time.
    assert!(!sorting(&mut r, "when you finish setup"));
    assert!(sorting(&mut r, "Only new activity goes to the Sorting Hat"));
    r.back();
    r.sees("GitLab is connected");
    r.press("Skip setup");
    assert_eq!(r.h.live.screen, Bridges);
    r.sees("Run setup again");
    assert_eq!(r.h.state.connections.len(), 1);

    // The demo has none.
    let mut h = Harness::new(State {
        demo: true,
        ..state()
    });
    h.live.go(Bridges);
    h.misses("Run setup again");
}

#[test]
fn a_second_click_does_not_count_for_the_next_page() {
    let mut r = Run::at(Step::Welcome, |_| {});
    r.h.label("Get started");
    r.h.label("Get started");
    r.key(Key::Enter);
    assert_eq!(r.asked(), ["To(Tools)"]);
    // Without an answer it can be tried again.
    r.press("GitLab");
    r.h.label("Continue");
    r.h.commands.clear();
    for _ in 0..80 {
        r.h.frame(vec![]);
    }
    r.press("Continue");
    assert_eq!(r.asked(), ["Choose([GitLab])"]);
}

#[test]
fn the_keyboard_is_enough() {
    let mut r = Run::at(Step::Welcome, |_| {});
    r.key(Key::Enter);
    assert_eq!(r.step(), Step::Tools);
    // Tab follows the page: the services, the button, and then the bar.
    for name in [
        "GitLab",
        "Slack",
        "Jira",
        "Sentry",
        "Splunk",
        "Connect later",
    ] {
        r.h.key(Key::Tab);
        assert_eq!(r.h.focused().as_deref(), Some(name));
    }
    for _ in 0..5 {
        r.h.frame(vec![Event::Key {
            key: Key::Tab,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::SHIFT,
        }]);
    }
    r.key(Key::Enter);
    r.sees("Continue");
    assert!(r.asked() == ["To(Tools)"]);
    // Escape leaves the tile, and nothing else.
    r.key(Key::Escape);
    r.key(Key::Enter);
    assert_eq!(r.asked(), ["Choose([GitLab])"]);

    // In a field with one line, Enter connects. In one with several, it is a new line.
    r.h.label("Enter token");
    r.write(TOKEN);
    r.h.label("group/project");
    r.write("a/b");
    r.key(Key::Enter);
    assert!(r.asked().is_empty());
    r.h.tab_to("From now on");
    r.key(Key::Enter);
    r.key(Key::ArrowDown);
    r.key(Key::Enter);
    assert!(r.asked().is_empty());
    r.h.label("https://gitlab.com");
    r.key(Key::Escape);
    assert_eq!(r.form_token(), Some(TOKEN));
    r.h.label("https://gitlab.com");
    r.key(Key::Enter);
    assert_eq!(r.asked(), ["Connect GitLab Days(1)"]);

    let mut r = at_discover(|_| {});
    r.key(Key::Enter);
    assert_eq!(r.asked(), ["FindWork [2, 3] 30"]);
    // The review keeps its own ways. Enter there never saves by accident.
    found(&mut r.h.state);
    r.h.frame(vec![]);
    r.key(Key::Enter);
    r.key(Key::Escape);
    assert!(r.asked().is_empty());
    assert_eq!(r.step(), Step::Review);
}

#[test]
fn a_held_enter_goes_no_further_than_one_page() {
    let mut r = at_discover(|s| s.setup.step = Step::Tools);
    for _ in 0..5 {
        r.h.frame(vec![Event::Key {
            key: Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }]);
        r.answer();
        r.h.state.readiness = Readiness::Ready;
    }
    assert_eq!(r.asked(), ["Choose([GitLab, Slack])"]);
}

#[test]
fn the_theme_can_change_on_every_page() {
    for step in [Step::Welcome, Step::Tools, Step::Finished] {
        let mut r = Run::at(step, |_| {});
        r.h.click(pos2(1220. - 34., 34.));
        r.answer();
        assert_eq!(r.asked(), ["SetDark true"]);
        assert_eq!(r.step(), step);
    }
}

/// Every text and its place in a small window.
fn small(mut r: Run) -> (Run, Vec<(String, Pos2)>) {
    r.h.size = SMALL;
    r.h.frame(vec![]);
    let texts = r.h.frame(vec![]);
    (r, texts)
}

#[test]
fn the_action_is_in_view_in_a_small_window() {
    let gitlab = |s: &mut State| {
        s.setup.tools = Source::BUILT_INS.to_vec();
        connected(s, 2, Source::GitLab);
    };
    let form = |at| {
        Run::at(Step::Connect, |s| {
            s.setup.tools = Source::BUILT_INS.to_vec();
            s.setup.at = at;
        })
    };
    let many = at_discover(|s| {
        for id in 30..40 {
            connected(s, id, Source::Jira);
        }
        s.readiness = Readiness::Not("Claude Code isn't signed in. Run claude auth login with Armageddon's CLAUDE_CONFIG_DIR, then try again.".into());
        s.notice =
            "Something else went wrong, and it takes a few words to say what that was.".into();
    });
    for (r, action) in [
        (Run::at(Step::Welcome, |_| {}), "Get started"),
        (Run::at(Step::Tools, gitlab), "Continue"),
        (form(0), CONNECT),
        (form(1), CONNECT),
        (form(2), CONNECT),
        (form(3), CONNECT),
        (form(4), CONNECT),
        (Run::at(Step::Connect, gitlab), "Continue"),
        (at_discover(|_| {}), "Discover my work"),
        (many, "Try again"),
        (many_reviews(), "Create 8 workstreams"),
        (Run::at(Step::Finished, gitlab), "Open Armageddon"),
    ] {
        let (_, texts) = small(r);
        let at = texts.iter().rfind(|(text, _)| text == action);
        let (_, at) = at.unwrap_or_else(|| panic!("no {action} in {texts:?}"));
        assert!(at.y < SMALL.y - 20., "{action} at {at}");
        for (text, at) in texts.iter().filter(|(text, _)| !text.is_empty()) {
            assert!((0.0..SMALL.x).contains(&at.x), "{text} at {at}");
        }
    }
}

fn many_reviews() -> Run {
    let mut r = at_review();
    let d = &mut r.h.state.reviews[0];
    let one = d.drafts[0].clone();
    d.drafts = (0..8)
        .map(|n| Draft {
            id: 100 + n,
            title: format!("Workstream {n}"),
            ..one.clone()
        })
        .collect();
    r
}

#[test]
fn the_form_scrolls_below_its_button() {
    let (mut r, _) = small(connecting(&[Source::GitLab]));
    let place = |r: &mut Run, text: &str| {
        let texts = r.h.frame(vec![]);
        texts.into_iter().find(|(t, _)| t == text).unwrap().1.y
    };
    let button = place(&mut r, CONNECT);
    assert!(place(&mut r, "Advanced settings") > button);
    r.h.frame(vec![
        Event::PointerMoved(pos2(480., 300.)),
        Event::MouseWheel {
            unit: MouseWheelUnit::Point,
            delta: vec2(0., -900.),
            phase: TouchPhase::Move,
            source: MouseWheelSource::Unknown,
            modifiers: Modifiers::NONE,
        },
    ]);
    for _ in 0..30 {
        r.h.frame(vec![]);
    }
    assert!(place(&mut r, "Advanced settings") < button);
    assert_eq!(place(&mut r, CONNECT), button);
    // The next page starts at its top again.
    r.press("Skip GitLab");
    assert!(place(&mut r, "Nothing is connected yet") > 100.);
}

/// With the real coordinator and its database, but without a bridge or Claude Code.
#[test]
fn a_new_workspace_resumes_its_setup_until_it_is_skipped() {
    use super::start::Window;
    let dir = tempfile::tempdir().unwrap();
    let mut w = Window::open(dir.path());
    w.press("Get started");
    w.press("GitLab");
    w.press("Slack");
    w.press("Continue");
    w.wait("Connect GitLab");
    drop(w);
    let mut w = Window::open(dir.path());
    w.wait("Connect GitLab");
    assert!(w.shows("Step 1 of 2"));
    assert!(!w.shows("Proposals"));
    w.press("Skip setup");
    w.wait("Create workstream");
    drop(w);
    let mut w = Window::open(dir.path());
    w.wait("Create workstream");
    assert!(!w.shows("Skip setup"));
}
