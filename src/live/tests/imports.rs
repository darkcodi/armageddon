//! Choosing how far back a bridge goes, and what its page says about it.
use super::*;
use crate::{
    history::{Answer, Asked, DAY, History, Lookback, Trouble},
    scans::Window,
};
use armageddon_proto::ErrorCode;
use chrono::{Datelike, Days, Local, NaiveDate, TimeZone};

const CONNECT: &str = "Connect and scan";
const OLDER: &str = "Import older events";

impl Harness {
    pub(super) fn texts(&mut self) -> Vec<String> {
        self.frame(vec![]);
        self.frame(vec![]).into_iter().map(|(s, _)| s).collect()
    }
    #[track_caller]
    pub(super) fn sees(&mut self, text: &str) {
        let texts = self.texts();
        assert!(texts.iter().any(|s| s == text), "{text} in {texts:?}");
    }
    #[track_caller]
    pub(super) fn misses(&mut self, text: &str) {
        let texts = self.texts();
        assert!(!texts.iter().any(|s| s == text), "{text} in {texts:?}");
    }
    pub(super) fn key(&mut self, key: Key) {
        for pressed in [true, false] {
            self.frame(vec![Event::Key {
                key,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: Modifiers::NONE,
            }]);
        }
        self.frame(vec![]);
    }
    pub(super) fn write(&mut self, text: &str) {
        self.frame(vec![Event::Text(text.into())]);
        self.frame(vec![]);
    }
    /// The text in the widget that has the focus.
    pub(super) fn focused(&mut self) -> Option<String> {
        let labels = self.frame(vec![]);
        let id = self.ctx.memory(|m| m.focused())?;
        let r = self.ctx.read_response(id)?.rect;
        // There can be other text below a list that is open.
        let on = |at: Pos2| r.contains(at) && (at.y - r.center().y).abs() < 1.;
        let inside = labels
            .into_iter()
            .filter(|(text, at)| !text.is_empty() && on(*at));
        let first = inside.min_by(|(_, a), (_, b)| a.x.total_cmp(&b.x));
        first.map(|(text, _)| text)
    }
    pub(super) fn tab_to(&mut self, text: &str) {
        for _ in 0..40 {
            self.key(Key::Tab);
            if self.focused().as_deref() == Some(text) {
                return;
            }
        }
        panic!("Tab doesn't reach {text}");
    }
}

fn form(source: &str) -> Harness {
    let mut h = Harness::new(State::default());
    h.label("Connect bridge");
    h.label(source);
    h
}

fn sent(h: &mut Harness) -> Lookback {
    h.label(CONNECT);
    match h.commands.pop() {
        Some(Command::ConnectBuiltin { history, .. }) => history,
        _ => panic!("not connected"),
    }
}

fn today() -> NaiveDate {
    Local::now().date_naive()
}
fn since(day: NaiveDate) -> Lookback {
    let midnight = day.and_hms_opt(0, 0, 0).unwrap();
    let at = Local.from_local_datetime(&midnight).earliest().unwrap();
    Lookback::Since(at.timestamp())
}

#[test]
fn every_choice_is_sent_with_the_connection() {
    assert_eq!(sent(&mut form("Slack")), Lookback::Now);
    for (name, wanted) in [
        ("Last 24 hours", Lookback::Days(1)),
        ("Last 7 days", Lookback::Days(7)),
        ("Last 30 days", Lookback::Days(30)),
        ("Last 90 days", Lookback::Days(90)),
    ] {
        let mut h = form("Slack");
        h.misses(name);
        h.label("From now on");
        h.sees("Custom date");
        h.label(name);
        h.misses("Custom date");
        h.sees(name);
        assert_eq!(sent(&mut h), wanted);
    }
}

#[test]
fn the_form_says_what_happens_to_past_events_in_few_words() {
    for source in Source::BUILT_INS {
        let texts = form(source.name()).texts();
        let has = |part: &str| texts.iter().filter(|text| text.contains(part)).count();
        assert_eq!(
            has("Past events are searchable. Only new activity goes to the"),
            1
        );
        assert_eq!(has("Import history"), 1);
        assert_eq!(has("analyzes incoming events"), 0);
        assert_eq!(has("Actions need your approval by default."), 1);
    }
}

#[test]
fn a_typed_date_counts_from_its_midnight_here() {
    let day = today() - Days::new(40);
    let mut h = form("Slack");
    h.label("From now on");
    h.label("Custom date");
    // The field has the focus already.
    h.write(&day.to_string());
    h.sees(&day.format("%B %Y").to_string());
    h.key(Key::Enter);
    h.misses("Mo");
    assert_eq!(sent(&mut h), since(day));

    // It counts without Enter too.
    let mut h = form("Slack");
    h.label("From now on");
    h.label("Custom date");
    h.write(&day.to_string());
    assert_eq!(sent(&mut h), since(day));
}

#[test]
fn a_date_that_cant_be_used_says_why_and_changes_nothing() {
    let mut h = form("Slack");
    h.label("From now on");
    h.label("Custom date");
    h.write("soon");
    let wrong = |h: &mut Harness| {
        let texts = h.texts();
        texts.into_iter().find(|text| text.ends_with("-01."))
    };
    assert_eq!(wrong(&mut h), None, "not while they are typing");
    h.key(Key::Enter);
    let text = wrong(&mut h).expect("an error");
    assert!(text.starts_with("Write a date like 2"), "{text}");
    // The field is still theirs to correct.
    h.frame(vec![Event::Key {
        key: Key::A,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::COMMAND,
    }]);
    h.write(&(today() + Days::new(1)).to_string());
    assert_eq!(wrong(&mut h), None);
    h.sees("Choose a date in the past.");
    h.key(Key::Enter);
    h.sees("Choose a date in the past.");
    h.key(Key::Escape);
    h.misses("Mo");
    assert_eq!(sent(&mut h), Lookback::Now);
}

#[test]
fn a_day_can_be_picked_from_another_month() {
    let mut h = form("Slack");
    h.label("From now on");
    h.label("Custom date");
    let month = |day: NaiveDate| day.format("%B %Y").to_string();
    let title = month(today());
    let labels = h.frame(vec![]);
    let (_, at) = labels.iter().find(|(text, _)| *text == title).unwrap();
    let start = labels.iter().find(|(text, _)| text == "Mo").unwrap().1.x;
    let (earlier, later) = (pos2(start + 181., at.y), pos2(start + 215., at.y));
    // There is nothing to choose after this month.
    h.click(later);
    h.sees(&title);
    h.click(earlier);
    h.click(earlier);
    h.click(later);
    let before = today().with_day0(0).unwrap() - Days::new(1);
    h.sees(&month(before));
    h.label("15");
    h.misses("Mo");
    let day = before.with_day0(14).unwrap();
    assert_eq!(sent(&mut h), since(day));
}

#[test]
fn everything_works_without_a_pointer() {
    let mut h = form("Slack");
    h.tab_to("From now on");
    h.key(Key::Enter);
    h.sees("Custom date");
    assert_eq!(h.focused().as_deref(), Some("From now on"));
    for _ in 0..3 {
        h.key(Key::ArrowDown);
    }
    assert_eq!(h.focused().as_deref(), Some("Last 30 days"));
    h.key(Key::Enter);
    h.misses("Custom date");
    // The button has the focus again, and opens at the choice.
    assert_eq!(h.focused().as_deref(), Some("Last 30 days"));
    h.key(Key::Enter);
    h.key(Key::Escape);
    h.misses("Custom date");
    h.key(Key::Enter);
    for _ in 0..2 {
        h.key(Key::ArrowDown);
    }
    assert_eq!(h.focused().as_deref(), Some("Custom date"));
    h.key(Key::Enter);
    h.sees("Mo");
    // Down from the field into the month, a day back and a week up.
    h.key(Key::ArrowDown);
    h.key(Key::ArrowLeft);
    h.key(Key::ArrowUp);
    let day = today() - Days::new(8);
    h.sees(&day.to_string());
    // Not into the future.
    for _ in 0..3 {
        h.key(Key::ArrowDown);
    }
    h.sees(&today().to_string());
    h.key(Key::ArrowLeft);
    h.key(Key::Enter);
    h.misses("Mo");
    assert_eq!(sent(&mut h), since(today() - Days::new(1)));
}

/// A bridge that has signed in just now.
fn bridge(places: &[&str], wanted: Lookback) -> Connection {
    let now = domain::now();
    let scopes: Vec<_> = places
        .iter()
        .map(|id| serde_json::json!({"id":id,"kind":"room","label":format!("Room {id}")}))
        .collect();
    let hello = serde_json::from_value(serde_json::json!({
        "protocol":"1.0","bridge":{"name":"Mock","version":"1"},"base_url":"http://127.0.0.1:8888",
        "system":"echo","account":{"id":"alice"},"state":"ok","scopes":scopes,"event_kinds":[],
        "action_kinds":[],"request_kinds":[{"kind":"scan"},{"kind":"history"}]
    }))
    .unwrap();
    let mut c = Connection {
        id: 6,
        name: "Mock".into(),
        source: Source::Protocol,
        account: "alice".into(),
        enabled: true,
        interval: 5,
        status: "Ready".into(),
        scopes: places.iter().map(|&s| s.into()).collect(),
        history: History {
            wanted,
            ..Default::default()
        },
        wire: Some(Box::new(domain::Registration {
            online: true,
            hello: Some(hello),
            ..Default::default()
        })),
        ..Default::default()
    };
    c.prepare_scans(now, false);
    c.signed_in(now);
    c
}

/// Has the next windows answered.
fn answer(c: &mut Connection, most: usize, what: impl Fn(&str, Window) -> Answer) {
    let now = domain::now();
    for n in 0..most {
        let Some((scope, window)) = c.next_import(now) else {
            return;
        };
        let request: armageddon_proto::RequestId = format!("req_{n:026}").parse().unwrap();
        c.import_asked(Asked {
            request: request.clone(),
            scope: scope.clone(),
            window,
            until: now + 60,
            answered: false,
        });
        c.import_answered(&request, what(&scope, window), now);
        c.history.put_aside();
    }
}
fn complete(_: &str, w: Window) -> Answer {
    Answer::Complete {
        from: w.from,
        note: String::new(),
    }
}
/// A service that keeps this many days.
fn keeps(days: i64) -> impl Fn(&str, Window) -> Answer {
    let first = domain::now() - days * DAY;
    move |_, w| Answer::Complete {
        from: first.max(w.from),
        note: format!("Kept for {days} days."),
    }
}

/// The page of a bridge, all of it in view.
fn page(c: Connection) -> Harness {
    let mut s = state();
    s.connections.push(c);
    let mut h = Harness::new(s);
    h.size.y = 1600.;
    h.label("Settings");
    h.label("Mock");
    assert_eq!(h.live.screen, Bridge(6));
    h
}
fn long(at: domain::Time) -> String {
    let at = chrono::DateTime::from_timestamp(at, 0).unwrap();
    at.with_timezone(&Local).format("%B %-d, %Y").to_string()
}

#[test]
fn a_bridge_from_now_on_can_import_older_events() {
    let mut h = page(bridge(&["a"], Lookback::Now));
    let now = domain::now();
    h.sees("Event history");
    let dates = h.texts().into_iter().filter(|text| *text == long(now));
    assert_eq!(dates.count(), 2, "both dates are the same instant");
    h.misses("Discover my work");
    h.misses("Try again");
    h.label(OLDER);
    h.misses(OLDER);
    // The next choice that reaches further back is there already. The page begins with these words.
    let shown = h.frame(vec![]);
    let mut same = shown.iter().filter(|(text, _)| text == "Last 24 hours");
    let (_, chosen) = same.next_back().unwrap();
    h.click(*chosen);
    h.misses("From now on");
    h.label("Last 7 days");
    assert!(h.commands.is_empty(), "nothing starts before Import");
    h.label("Import");
    let command = h.commands.pop();
    assert!(matches!(
        command,
        Some(Command::Import(6, Lookback::Days(7)))
    ));
    h.sees(OLDER);

    h.label(OLDER);
    h.label("Cancel");
    h.sees(OLDER);
    assert!(h.commands.is_empty());
}

#[test]
fn only_periods_that_reach_further_back_are_offered() {
    let mut c = bridge(&["a"], Lookback::Days(30));
    answer(&mut c, 99, complete);
    let mut h = page(c);
    h.label(OLDER);
    h.label("Last 90 days");
    h.sees("Custom date");
    h.misses("Last 30 days");
    h.misses("Last 7 days");

    // With more than that here already, only a date is left.
    let from = today() - Days::new(120);
    let mut c = bridge(&["a"], since(from));
    answer(&mut c, 199, complete);
    let mut h = page(c);
    h.label(OLDER);
    h.label("Import");
    assert!(h.commands.is_empty());
    h.label("Choose a date");
    h.misses("Custom date");
    h.write(&from.to_string());
    let texts = h.texts();
    let refused = texts
        .iter()
        .any(|text| text.starts_with("Choose a date before "));
    assert!(refused, "{texts:?}");
    h.key(Key::Escape);
    h.label("Choose a date");
    let day = from - Days::new(1);
    h.write(&day.to_string());
    h.key(Key::Enter);
    h.label("Import");
    let command = h.commands.pop();
    assert!(matches!(command, Some(Command::Import(6, back)) if back == since(day)));
}

#[test]
fn a_running_import_shows_its_progress_and_can_be_cancelled() {
    let mut c = bridge(&["a", "b"], Lookback::Days(30));
    let from = c.history.from.unwrap();
    let mut h = page(c.clone());
    h.sees("Importing…");
    answer(&mut c, 20, complete);
    c.history.scopes.get_mut("a").unwrap().events = 1412;
    h.state.connections[0] = c;
    let at = chrono::DateTime::from_timestamp(domain::now() - 10 * DAY, 0).unwrap();
    let at = at.with_timezone(&Local);
    let texts = h.texts();
    let text = texts
        .iter()
        .find(|text| text.starts_with("Importing… 1,412 events, back to"));
    let text = text.unwrap_or_else(|| panic!("{texts:?}"));
    assert!(text.contains(&at.format("%b %-d").to_string()), "{text}");
    h.sees("Importing since");
    h.sees(&long(from));
    for text in [
        "Room a",
        OLDER,
        "Try again",
        "Discover my work",
        "Imported since",
    ] {
        // The places are named above, but not as lines of the import.
        let count = h.texts().iter().filter(|shown| *shown == text).count();
        assert_eq!(count, usize::from(text == "Room a"), "{text}");
    }
    h.label("Cancel");
    assert!(matches!(h.commands.pop(), Some(Command::CancelImport(6))));

    // Cancelled, it says what is missing, and goes on from there.
    h.state.connections[0].history.cancel();
    h.sees("Not imported yet.");
    h.sees("Imported since");
    h.sees(OLDER);
    h.misses("Discover my work");
    h.label("Try again");
    let command = h.commands.pop();
    assert!(matches!(command, Some(Command::Import(6, Lookback::Now))));
}

#[test]
fn a_complete_import_leads_to_discovery() {
    let mut c = bridge(&["a", "b"], Lookback::Days(3));
    answer(&mut c, 99, complete);
    let from = c.history.from.unwrap();
    let mut h = page(c);
    h.sees("Imported since");
    h.sees(&long(from));
    h.sees("Automatic sorting from");
    h.misses("Try again");
    h.misses("Cancel");
    // There is nothing to discover without events.
    h.misses("Discover my work");
    let c = &mut h.state.connections[0];
    c.history.scopes.get_mut("a").unwrap().events = 1;
    h.label("Discover my work");
    assert_eq!(h.live.screen, Discover);
    h.frame(vec![]);
    let only_checks = h.commands.iter().all(|c| matches!(c, Command::CheckAgent));
    assert!(only_checks, "it waits for the person");
}

#[test]
fn a_gap_says_which_dates_and_why_and_can_be_tried_again() {
    let mut c = bridge(&["a", "b"], Lookback::Days(9));
    let now = domain::now();
    let bad = Window {
        from: now - 6 * DAY,
        to: now - 5 * DAY,
    };
    answer(&mut c, 99, |scope, w| {
        if scope == "b" && w.from < bad.to && bad.from < w.to {
            Answer::Partial(Trouble {
                code: ErrorCode::TooLarge,
                why: "More than 1,000 messages.".into(),
                hopeless: false,
            })
        } else {
            complete(scope, w)
        }
    });
    let from = c.history.from.unwrap();
    let mut h = page(c);
    h.sees("More than 1,000 messages.");
    h.sees(&long(from));
    let count = |h: &mut Harness, name| h.texts().iter().filter(|text| *text == name).count();
    assert_eq!(count(&mut h, "Room b"), 2, "above and with its gap");
    assert_eq!(count(&mut h, "Room a"), 1);
    h.label("Try again");
    let command = h.commands.pop();
    assert!(matches!(command, Some(Command::Import(6, Lookback::Now))));
}

#[test]
fn what_the_service_no_longer_has_cant_be_tried_again() {
    let mut c = bridge(&["a", "b"], Lookback::Days(30));
    answer(&mut c, 99, keeps(5));
    let mut h = page(c);
    // Nobody has anything older, so that is where the history begins.
    h.sees(&long(domain::now() - 5 * DAY));
    let count = h
        .texts()
        .iter()
        .filter(|text| *text == "Kept for 5 days.")
        .count();
    assert_eq!(count, 1, "once for all places");
    h.misses("Try again");
    h.sees(OLDER);
}

#[test]
fn a_bridge_that_is_away_goes_on_later() {
    let mut c = bridge(&["a"], Lookback::Days(30));
    answer(&mut c, 3, complete);
    let mut h = page(c.clone());
    h.state.connections[0].wire.as_mut().unwrap().online = false;
    h.sees("Continues when the bridge is back.");
    h.misses("Importing…");
    h.sees("Cancel");
    h.state.connections[0] = c.clone();
    h.state.connections[0].enabled = false;
    h.sees("Continues when the bridge is back.");

    // One that has never signed in has no dates yet, and no places.
    let mut c = Connection {
        history: History {
            wanted: Lookback::Days(30),
            ..Default::default()
        },
        status: "Starting bridge…".into(),
        ..c
    };
    c.watches.clear();
    c.wire.as_mut().unwrap().hello = None;
    let mut h = page(c);
    h.sees("Starts when the bridge is connected.");
    h.sees("Last 30 days");
    h.label("Cancel");
    assert!(matches!(h.commands.pop(), Some(Command::CancelImport(6))));
}

/// It has no places then, so it can't say yet that it has a past.
#[test]
fn a_bridge_that_never_signed_in_still_waits_with_its_import() {
    for state in ["needs_settings", "error"] {
        let mut c = bridge(&[], Lookback::Now);
        c.account.clear();
        c.history = History {
            wanted: Lookback::Days(30),
            ..Default::default()
        };
        let hello = c.wire.as_mut().unwrap().hello.as_mut().unwrap();
        hello.account = None;
        hello.state = serde_json::from_value(serde_json::json!(state)).unwrap();
        hello.request_kinds = Default::default();
        let mut h = page(c.clone());
        h.label("Coverage");
        h.sees("Last 30 days");
        h.sees("Starts when the bridge is connected.");
        let texts = h.texts();
        let never = |text: &String| text.contains("can’t import older events");
        assert!(!texts.iter().any(never), "{state}: {texts:?}");
        // Another choice is noted until then.
        c.import(Lookback::Days(7), domain::now()).unwrap();
        assert_eq!(c.history.wanted, Lookback::Days(7));
    }
}

#[test]
fn a_bridge_without_history_says_so_and_has_no_button() {
    for wanted in [Lookback::Now, Lookback::Days(30)] {
        let mut c = bridge(&["a"], wanted);
        let hello = c.wire.as_mut().unwrap().hello.as_mut().unwrap();
        hello.request_kinds = Default::default();
        let mut h = page(c);
        h.sees("This bridge can’t import older events.");
        h.sees("Automatic sorting from");
        for text in [
            OLDER,
            "Cancel",
            "Try again",
            "Imported since",
            "Importing since",
        ] {
            h.misses(text);
        }
    }
}

#[test]
fn a_place_that_waits_says_when_it_goes_on() {
    let mut c = bridge(&["a"], Lookback::Days(30));
    answer(&mut c, 1, |_, _| {
        Answer::Failed(Trouble {
            code: ErrorCode::RateLimited,
            why: "Too many requests.".into(),
            hopeless: false,
        })
    });
    let mut h = page(c);
    let texts = h.texts();
    let waits = texts
        .iter()
        .any(|text| text.starts_with("Trying again at "));
    assert!(waits, "{texts:?}");
}

#[test]
fn the_list_of_bridges_says_which_one_is_importing() {
    let mut s = state();
    s.connections.push(bridge(&["a"], Lookback::Days(30)));
    let mut h = Harness::new(s);
    h.size.y = 1600.;
    h.label("Settings");
    h.sees("Importing…");
    h.misses("Connected");
    // Trouble with the bridge matters more.
    h.state.connections[0].wire.as_mut().unwrap().online = false;
    h.sees("Offline");
    h.misses("Importing…");
    h.state.connections[0] = bridge(&["a"], Lookback::Now);
    h.sees("Connected");
}

#[test]
fn all_of_it_fits_into_the_smallest_window() {
    for source in Source::BUILT_INS {
        for own in [false, true] {
            let mut h = form(source.name());
            h.size = vec2(960., 650.);
            // The dropdown is further down than the window reaches.
            let scroll = Event::MouseWheel {
                source: MouseWheelSource::Wheel,
                unit: MouseWheelUnit::Point,
                delta: vec2(0., -5000.),
                phase: TouchPhase::Move,
                modifiers: Modifiers::NONE,
            };
            h.frame(vec![Event::PointerMoved(pos2(600., 400.))]);
            h.frame(vec![scroll]);
            (0..30).for_each(|_| _ = h.frame(vec![]));
            let before = h.frame(vec![]);
            h.label("From now on");
            if own {
                h.label("Custom date");
            }
            let shown = h.frame(vec![]);
            let popup: Vec<_> = shown
                .iter()
                .filter(|label| !before.contains(label))
                .collect();
            assert!(popup.len() > 6, "{source:?} {popup:?}");
            for (text, at) in popup {
                let inside = Rect::from_min_size(Pos2::ZERO, h.size)
                    .shrink(8.)
                    .contains(*at);
                assert!(inside, "{source:?} {text} at {at}");
            }
        }
    }
    let mut c = bridge(&["a", "b"], Lookback::Days(9));
    answer(&mut c, 99, |scope, w| match scope {
        "a" => Answer::Failed(Trouble {
            code: ErrorCode::UpstreamError,
            why: "The service has refused this for a reason that takes a lot of words. ".repeat(4),
            hopeless: true,
        }),
        _ => complete(scope, w),
    });
    c.history.scopes.get_mut("b").unwrap().events = 4;
    let mut h = page(c);
    h.size.x = 960.;
    let labels = h.frame(vec![]);
    let at = |name: &str| labels.iter().find(|(text, _)| text == name).unwrap().1;
    let (discover, again, older) = (at("Discover my work"), at("Try again"), at(OLDER));
    assert_eq!((discover.y, again.y), (older.y, older.y));
    assert!(discover.x + 90. < again.x && again.x + 110. < older.x);
    let (_, why) = labels
        .iter()
        .find(|(text, _)| text.starts_with("The service has refused"))
        .unwrap();
    assert!(
        why.x > SIDE && why.x < 960. - 100.,
        "cut off at the edge: {why}"
    );
}
