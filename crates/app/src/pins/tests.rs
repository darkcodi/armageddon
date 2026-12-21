//! The Pins page against the fake daemon.

/// The words the pins drew, kept while a test asks for them.
pub(crate) mod probe {
    use std::cell::RefCell;

    thread_local! {
        static DRAWN: RefCell<Option<Vec<String>>> = const { RefCell::new(None) };
    }

    /// Keeps what the next draws say.
    pub fn start() {
        DRAWN.with(|d| *d.borrow_mut() = Some(Vec::new()));
    }

    /// What they said, and stops keeping it.
    pub fn take() -> Vec<String> {
        DRAWN.with(|d| d.borrow_mut().take()).unwrap_or_default()
    }

    /// A bar drawn: where, and its colour.
    pub type Bar = (gpui::Bounds<gpui::Pixels>, gpui::Hsla);

    thread_local! {
        static BARS: RefCell<Option<Vec<Bar>>> =
            const { RefCell::new(None) };
        static RUNS: RefCell<Option<Vec<crate::inbox::markdown::Piece>>> =
            const { RefCell::new(None) };
    }

    /// Keeps the bars and the text's pieces the next draws give.
    pub fn start_shapes() {
        BARS.with(|d| *d.borrow_mut() = Some(Vec::new()));
        RUNS.with(|d| *d.borrow_mut() = Some(Vec::new()));
    }

    /// The bars painted, each with its colour.
    pub fn take_bars() -> Vec<Bar> {
        BARS.with(|d| d.borrow_mut().take()).unwrap_or_default()
    }

    /// The text's pieces drawn, with their looks.
    pub fn take_runs() -> Vec<crate::inbox::markdown::Piece> {
        RUNS.with(|d| d.borrow_mut().take()).unwrap_or_default()
    }

    pub(crate) fn bar(at: gpui::Bounds<gpui::Pixels>, color: gpui::Hsla) {
        BARS.with(|d| {
            if let Some(d) = d.borrow_mut().as_mut() {
                d.push((at, color));
            }
        });
    }

    pub(crate) fn runs(pieces: &[crate::inbox::markdown::Piece]) {
        RUNS.with(|d| {
            if let Some(d) = d.borrow_mut().as_mut() {
                d.extend(pieces.iter().cloned());
            }
        });
    }

    pub(crate) fn put(s: &str) {
        DRAWN.with(|d| {
            if let Some(d) = d.borrow_mut().as_mut() {
                d.push(s.to_owned());
            }
        });
    }
}

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::time::{Duration, Instant};

use armageddon_proto::local_api::wire::{ApiError, ApiErrorCode, Request, Response};
use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext, px, size};
use serde_json::{Value, json};

use super::*;
use crate::api::fake::FakeDaemon;
use crate::api::store::{Config, StoreHandle};

const ONCALL: &str = "pin_01JFQ00000000000000ONCALL1";
const TESTS: &str = "pin_01JFQ000000000000000TESTS1";
const BILLING: &str = "pin_01JFQ0000000000000BILLINGQ";
const MRS: &str = "pin_01JFQ000000000000000MYMRS1";
const TODAY: &str = "pin_01JFQ000000000000000TODAY1";
const PLAN: &str = "pin_01JFQ00000000000000PLAN120";

fn fixture(name: &str) -> Value {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/local_api")
        .join(name);
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

/// The frame's six pins.
fn golden() -> Vec<Value> {
    serde_json::from_value(fixture("objects/pins.json")).unwrap()
}

struct Rig {
    view: Entity<Pins>,
    fake: FakeDaemon,
    _dir: tempfile::TempDir,
}

impl Rig {
    fn requests(&self, method: &str) -> Vec<Request> {
        self.fake
            .received()
            .into_iter()
            .filter(|r| r.method == method)
            .collect()
    }

    fn push(&self, msg: Value) {
        self.fake
            .send(&armageddon_proto::local_api::wire::encode_line(&msg).unwrap())
            .unwrap();
    }

    fn pins(&self, cx: &mut VisualTestContext) -> Option<Vec<String>> {
        cx.update(|_, cx| {
            Store::global(cx)?
                .read(cx)
                .client()
                .pins
                .as_ref()
                .map(|l| l.pins.iter().map(|p| p.id.as_str().to_owned()).collect())
        })
    }
}

/// Waits, a few seconds at most, for `done`.
fn wait(cx: &mut VisualTestContext, what: &str, done: impl Fn(&mut VisualTestContext) -> bool) {
    let until = Instant::now() + Duration::from_secs(6);
    loop {
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        assert!(Instant::now() < until, "{what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The page against a fake that serves `pins` (the golden's when `None` is not asked for).
fn rig(
    cx: &mut TestAppContext,
    pins: Option<Vec<Value>>,
    setup: impl FnOnce(&FakeDaemon),
) -> (Rig, &mut VisualTestContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
    if let Some(pins) = pins {
        fake.handle("subscribe", move |r| {
            (r.params["topic"] == "pins").then(|| {
                let snapshot = json!({"topic": "pins", "seq": 12, "snapshot": {"pins": pins}});
                (Response::ok(r.id, &snapshot).unwrap(), vec![])
            })
        });
    }
    setup(&fake);
    let config = Config {
        socket: Ok(fake.path().to_owned()),
        cache: None,
        backoff: vec![Duration::from_millis(200)],
        start_patience: Duration::from_secs(10),
        starter: Arc::new(|| Err(std::io::Error::other("fixture"))),
        binary: None,
    };
    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::theme::init(cx).unwrap();
        cx.set_global(Clock::Fixed("2026-12-15T11:24:00Z".parse().unwrap()));
        let store = cx.new(|cx| Store::live(config, cx));
        cx.set_global(StoreHandle(store));
    });
    let mut view = None;
    let (_, cx) = cx.add_window_view(|w, cx| {
        let v = cx.new(Pins::new);
        view = Some(v.clone());
        gpui_component::Root::new(v, w, cx)
    });
    cx.simulate_resize(size(px(1440.), px(900.)));
    let rig = Rig {
        view: view.unwrap(),
        fake,
        _dir: dir,
    };
    (rig, cx)
}

/// The golden's pins, live: the page once they are drawn.
fn live(cx: &mut TestAppContext) -> (Rig, &mut VisualTestContext) {
    let (rig, cx) = rig(cx, Some(golden()), |_| {});
    wait(cx, "the pins come", |cx| {
        cx.update(|_, cx| {
            let c = Store::global(cx).unwrap().read(cx).client();
            c.live() && c.has_snapshot(&Topic::Pins)
        })
    });
    (rig, cx)
}

fn drawn(cx: &mut VisualTestContext) -> Vec<String> {
    probe::start();
    cx.update(|w, _| w.refresh());
    cx.run_until_parked();
    probe::take()
}

fn click(cx: &mut VisualTestContext, selector: &str) {
    let b = cx
        .debug_bounds(Box::leak(selector.to_owned().into_boxed_str()))
        .unwrap_or_else(|| panic!("{selector} isn't drawn"));
    cx.simulate_click(b.center(), Default::default());
    cx.run_until_parked();
}

fn drawn_at(cx: &mut VisualTestContext, selector: &str) -> bool {
    cx.debug_bounds(Box::leak(selector.to_owned().into_boxed_str()))
        .is_some()
}

fn presses(rig: &Rig) -> Vec<Value> {
    rig.requests("pins.press")
        .into_iter()
        .map(|r| r.params)
        .collect()
}

#[gpui::test]
fn the_snapshot_draws_the_frames_pins_in_order(cx: &mut TestAppContext) {
    let (_rig, cx) = live(cx);
    let words = drawn(cx);
    let titles: Vec<&str> = [
        "On-call: checkout p95",
        "Minor units: tests",
        "Billing: two questions",
        "My MRs",
        "Today",
        "Plan: fix test_proration",
    ]
    .into_iter()
    .collect();
    let at: Vec<usize> = titles
        .iter()
        .map(|t| {
            words
                .iter()
                .position(|w| w == t)
                .unwrap_or_else(|| panic!("{t}: {words:?}"))
        })
        .collect();
    assert!(at.windows(2).all(|w| w[0] < w[1]), "{at:?}");
    for w in [
        "910 ms",
        "up from 420 ms before v2.31.0",
        "14",
        " of 22",
        "Fixed",
        "8 left",
        "7 Dec",
        "18 Dec",
        "Subagent",
        "· 1 min ago",
        "Subagent",
        "· 20 min ago",
        "You",
        "Alert firing since 11:02",
        "· /payments/authorize leads",
        "Round half-even or half-up?",
        "Half-even",
        "!123",
        "Refund rounding fix",
        "Passed",
        "1 of 2",
        "Standup notes",
        "Chase Priya on OPS-7",
        "Run `cargo test -p billing`",
        "Ask for changes",
        "Approve",
    ] {
        assert!(words.iter().any(|x| x == w), "{w}: {words:?}");
    }
    // Past an hour, the time: 08:45 UTC where the clock reads it.
    let at: jiff::Timestamp = "2026-12-15T08:45:00Z".parse().unwrap();
    let now: jiff::Timestamp = "2026-12-15T11:24:00Z".parse().unwrap();
    let when = format!("· {}", crate::clock::when(at, now, &TimeZone::system()));
    assert!(words.contains(&when), "{when}: {words:?}");
    // The amber dot only where a pin waits on you.
    for (id, waits) in [
        (ONCALL, false),
        (TESTS, false),
        (BILLING, true),
        (MRS, false),
        (TODAY, false),
        (PLAN, true),
    ] {
        assert_eq!(drawn_at(cx, &format!("pin-{id}-waits")), waits, "{id}");
    }
}

#[gpui::test]
fn a_bridge_behind_says_so_in_its_pins_byline(cx: &mut TestAppContext) {
    let (_rig, cx) = live(cx);
    wait(cx, "the Inbox's summary", |cx| {
        cx.update(|_, cx| Store::global(cx).unwrap().read(cx).inbox().is_some())
    });
    let words = drawn(cx);
    // The golden Inbox has GitLab rate-limited: My MRs says so in place of "GitLab".
    assert!(
        words.iter().any(|w| w == "GitLab is rate-limited"),
        "{words:?}"
    );
    assert!(!words.iter().any(|w| w == "GitLab"), "{words:?}");
}

#[gpui::test]
fn pushes_change_add_and_remove_pins_and_a_gap_resyncs(cx: &mut TestAppContext) {
    let (rig, cx) = live(cx);
    let topic = fixture("topics/pins.json");
    for push in topic["pushes"].as_array().unwrap() {
        rig.push(push.clone());
    }
    wait(cx, "the tests pin goes", |cx| {
        rig.pins(cx).is_some_and(|p| !p.contains(&TESTS.to_owned()))
    });
    let mut changed = golden()[2].clone();
    changed["id"] = json!("pin_01JFQ00000000000000000NEW1");
    changed["title"] = json!("A new question");
    rig.push(json!({"topic":"pins","seq":15,"data":{"change":"changed","pin":changed}}));
    wait(cx, "the new pin comes last", |cx| {
        rig.pins(cx)
            .is_some_and(|p| p.last().map(String::as_str) == Some("pin_01JFQ00000000000000000NEW1"))
    });
    assert!(drawn(cx).iter().any(|w| w == "A new question"));
    // seq 17 after 15: a fresh snapshot.
    rig.push(json!({"topic":"pins","seq":17,"data":{"change":"removed","id":TODAY}}));
    wait(cx, "a resubscribe", |_| {
        rig.requests("subscribe")
            .iter()
            .filter(|r| r.params["topic"] == "pins")
            .count()
            == 2
    });
    wait(cx, "the snapshot's six", |cx| {
        rig.pins(cx).is_some_and(|p| p.len() == 6)
    });
}

#[gpui::test]
fn a_choice_sends_the_golden_press_then_says_what_you_chose(cx: &mut TestAppContext) {
    let (rig, cx) = live(cx);
    click(cx, &format!("pin-{BILLING}-0-choice-0"));
    wait(cx, "the press", |_| !presses(&rig).is_empty());
    let golden = fixture("methods/pins.press.json");
    assert_eq!(presses(&rig)[0], golden["request"]["params"]);
    // The answer, version 4, has it chosen.
    wait(cx, "the answer", |cx| {
        cx.update(|_, cx| {
            Store::global(cx)
                .unwrap()
                .read(cx)
                .client()
                .pins
                .as_ref()
                .is_some_and(|l| {
                    l.pins
                        .iter()
                        .any(|p| p.id.as_str() == BILLING && p.version == 4)
                })
        })
    });
    let words = drawn(cx);
    assert!(words.iter().any(|w| w == "You chose"), "{words:?}");
    assert!(!drawn_at(cx, &format!("pin-{BILLING}-0-choice-0")));
    // Change brings the choices back; another goes at the version now drawn.
    click(cx, &format!("pin-{BILLING}-0-change"));
    click(cx, &format!("pin-{BILLING}-0-choice-1"));
    wait(cx, "the second press", |_| presses(&rig).len() == 2);
    assert_eq!(
        presses(&rig)[1],
        json!({"pin":BILLING,"version":4,"block":"rounding","press":{"press":"choose","index":1}})
    );
}

#[gpui::test]
fn a_button_and_a_tick_answer_at_the_version_drawn(cx: &mut TestAppContext) {
    let (rig, cx) = live(cx);
    click(cx, &format!("pin-{PLAN}-1-button-approve"));
    wait(cx, "the button's press", |_| presses(&rig).len() == 1);
    assert_eq!(
        presses(&rig)[0],
        json!({"pin":PLAN,"version":1,"block":"plan","press":{"press":"button","id":"approve"}})
    );
    // The fake answers with the golden Billing pin: Plan stays as it was.
    wait(cx, "the answer", |cx| {
        rig.view.read_with(cx, |v, _| {
            v.local
                .get(&PLAN.parse::<PinId>().unwrap())
                .is_none_or(|l| l.pressing.is_none())
        })
    });
    let tick = format!("pin-{TODAY}-0-tick-dana");
    let b = cx.debug_bounds(Box::leak(tick.into_boxed_str())).unwrap();
    // The box, at the row's left.
    cx.simulate_click(
        gpui::point(b.left() + px(8.), b.center().y),
        Default::default(),
    );
    wait(cx, "the tick's press", |_| presses(&rig).len() == 2);
    assert_eq!(
        presses(&rig)[1],
        json!({"pin":TODAY,"version":2,"block":"today","press":{"press":"tick","item":"dana","done":true}})
    );
}

#[gpui::test]
fn a_press_in_flight_takes_no_other(cx: &mut TestAppContext) {
    let (rig, cx) = live(cx);
    rig.fake.silence("pins.press");
    click(cx, &format!("pin-{BILLING}-0-choice-0"));
    wait(cx, "the press", |_| presses(&rig).len() == 1);
    click(cx, &format!("pin-{BILLING}-0-choice-1"));
    click(cx, &format!("pin-{BILLING}-1-choice-0"));
    cx.run_until_parked();
    std::thread::sleep(Duration::from_millis(50));
    cx.run_until_parked();
    assert_eq!(presses(&rig).len(), 1);
}

#[gpui::test]
fn a_conflict_says_to_look_again(cx: &mut TestAppContext) {
    let (rig, cx) = live(cx);
    let conflict = fixture("errors/conflict.pin.json");
    rig.fake.answer_with(
        "pins.press",
        serde_json::from_value(conflict["response"].clone()).unwrap(),
    );
    click(cx, &format!("pin-{BILLING}-1-choice-1"));
    wait(cx, "the refusal", |cx| {
        drawn(cx)
            .iter()
            .any(|w| w == "It changed in the meantime. Look again, then try again")
    });
}

/// `unavailable` is its agent finished, or the store briefly away: the pin rests until it
/// changes, and stays.
#[gpui::test]
fn unavailable_rests_the_pin_until_it_changes(cx: &mut TestAppContext) {
    let (rig, cx) = live(cx);
    rig.fake.answer_with(
        "pins.press",
        Response::error(0, ApiError::new(ApiErrorCode::Unavailable, "ended")),
    );
    click(cx, &format!("pin-{BILLING}-0-choice-0"));
    wait(cx, "the words", |cx| {
        drawn(cx).iter().any(|w| w == AGENT_GONE)
    });
    click(cx, &format!("pin-{BILLING}-1-choice-0"));
    std::thread::sleep(Duration::from_millis(50));
    cx.run_until_parked();
    assert_eq!(presses(&rig).len(), 1, "its controls rest");
    assert!(
        rig.pins(cx).unwrap().contains(&BILLING.to_owned()),
        "the pin stays"
    );
    // A new version: it takes presses again, and the words go.
    let mut again = golden()[2].clone();
    again["version"] = json!(5);
    rig.push(json!({"topic":"pins","seq":13,"data":{"change":"changed","pin":again}}));
    wait(cx, "the new version", |cx| {
        !drawn(cx).iter().any(|w| w == AGENT_GONE)
    });
    click(cx, &format!("pin-{BILLING}-1-choice-0"));
    wait(cx, "a second press", |_| presses(&rig).len() == 2);
    assert_eq!(presses(&rig)[1]["version"], json!(5));
}

#[gpui::test]
fn unpin_sends_the_golden_and_the_pin_goes_on_its_push(cx: &mut TestAppContext) {
    let (rig, cx) = live(cx);
    click(cx, &format!("pin-{TESTS}-more"));
    click(cx, &format!("pin-{TESTS}-unpin"));
    wait(cx, "the unpin", |_| !rig.requests("pins.unpin").is_empty());
    let golden = fixture("methods/pins.unpin.json");
    assert_eq!(
        rig.requests("pins.unpin")[0].params,
        golden["request"]["params"]
    );
    rig.push(json!({"topic":"pins","seq":13,"data":{"change":"removed","id":TESTS}}));
    wait(cx, "it goes", |cx| !drawn_at(cx, &format!("pin-{TESTS}")));
}

#[gpui::test]
fn unserved_says_so_and_a_later_snapshot_fills_the_page(cx: &mut TestAppContext) {
    let served = Arc::new(AtomicBool::new(false));
    let flag = served.clone();
    let (rig, cx) = rig(cx, None, move |fake| {
        fake.handle("subscribe", move |r| {
            if r.params["topic"] != "pins" {
                return None;
            }
            let answer = if flag.load(AtomicOrdering::SeqCst) {
                let snapshot = json!({"topic":"pins","seq":1,"snapshot":{"pins":golden()}});
                Response::ok(r.id, &snapshot).unwrap()
            } else {
                Response::error(
                    r.id,
                    ApiError::new(ApiErrorCode::Unavailable, "pins aren't served yet"),
                )
            };
            Some((answer, vec![]))
        });
    });
    wait(cx, "the refusal", |_| {
        rig.requests("subscribe")
            .iter()
            .any(|r| r.params["topic"] == "pins")
    });
    let words = drawn(cx);
    assert!(words.iter().any(|w| w == UNSERVED), "{words:?}");
    assert!(!words.iter().any(|w| w == "Minor units: tests"));
    served.store(true, AtomicOrdering::SeqCst);
    wait(cx, "the pins, on the retry", |cx| {
        cx.executor().advance_clock(Duration::from_millis(250));
        drawn(cx).iter().any(|w| w == "Minor units: tests")
    });
    assert!(!drawn(cx).iter().any(|w| w == UNSERVED));
}

#[gpui::test]
fn no_pins_says_nothing_is_pinned(cx: &mut TestAppContext) {
    let (_rig, cx) = rig(cx, Some(vec![]), |_| {});
    wait(cx, "the empty list", |cx| {
        drawn(cx).iter().any(|w| w == EMPTY)
    });
}

/// Nothing a pin says becomes a link, and what would hide itself shows as its escape.
#[gpui::test]
fn nothing_on_a_pin_is_a_link(cx: &mut TestAppContext) {
    let mut pins = golden();
    pins[5]["title"] = json!("Read https://evil.test/x");
    pins[5]["blocks"][0]["items"][0]["text"] =
        json!("See [docs](https://evil.test) and <a href=\"https://evil.test\">here</a>");
    // What would hide itself the wire refuses: its head, as its escape, and no blocks.
    pins[4]["title"] = json!("Today\u{202e}gnp.exe");
    let (_rig, cx) = rig(cx, Some(pins), |_| {});
    wait(cx, "the pins", |cx| {
        drawn(cx).iter().any(|w| w.starts_with("Read "))
    });
    let words = drawn(cx);
    assert!(
        words.iter().any(|w| w == "Read https://evil.test/x"),
        "{words:?}"
    );
    let today = words.iter().find(|w| w.starts_with("Today")).unwrap();
    assert!(
        !today.contains('\u{202e}') && today.contains("gnp.exe"),
        "{today}"
    );
    assert_eq!(words.iter().filter(|w| *w == UNSHOWN).count(), 1);
    assert!(!words.iter().any(|w| w == "Standup notes"));
    assert!(
        words.iter().any(
            |w| w == "See [docs](https://evil.test) and <a href=\"https://evil.test\">here</a>"
        ),
        "{words:?}"
    );
    // A click anywhere on the pin opens nothing.
    let b = cx
        .debug_bounds(Box::leak(format!("pin-{PLAN}").into_boxed_str()))
        .unwrap();
    for (x, y) in [(0.2, 0.08), (0.4, 0.12), (0.4, 0.3), (0.6, 0.3)] {
        let at = gpui::point(b.left() + b.size.width * x, b.top() + b.size.height * y);
        cx.simulate_click(at, Default::default());
    }
    cx.run_until_parked();
    assert_eq!(cx.opened_url(), None);
}

/// A sortable column sorts on a click, and again the other way; another doesn't.
#[gpui::test]
fn a_sortable_column_sorts_here_only(cx: &mut TestAppContext) {
    let (rig, cx) = live(cx);
    let order = |cx: &mut VisualTestContext| {
        let words = drawn(cx);
        // The table's rows: those after its head.
        let from = words.iter().position(|w| w == "Waiting on").unwrap();
        let rows = &words[from..];
        let mut at: Vec<(usize, &str)> = ["Sam", "Pipeline", "Coder"]
            .into_iter()
            .map(|w| (rows.iter().position(|x| x == w).unwrap(), w))
            .collect();
        at.sort();
        at.into_iter()
            .map(|(_, w)| w.to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(order(cx), ["Sam", "Pipeline", "Coder"]);
    click(cx, &format!("pin-{MRS}-0-col-0"));
    assert_eq!(order(cx), ["Sam", "Pipeline", "Coder"], "MR isn't sortable");
    click(cx, &format!("pin-{MRS}-0-col-3"));
    assert_eq!(order(cx), ["Coder", "Pipeline", "Sam"]);
    click(cx, &format!("pin-{MRS}-0-col-3"));
    assert_eq!(order(cx), ["Sam", "Pipeline", "Coder"]);
    assert!(
        rig.requests("pins.press").is_empty(),
        "a sort is the page's own"
    );
}

#[gpui::test]
fn a_pin_past_its_until_is_gone_and_one_past_its_bounds_says_so(cx: &mut TestAppContext) {
    let mut pins = golden();
    pins[1]["until"] = json!("2026-12-15T11:00:00Z");
    pins[4]["waits_on_you"] = json!(true);
    pins[5]["blocks"]
        .as_array_mut()
        .unwrap()
        .insert(0, json!({"block":"hologram"}));
    let (_rig, cx) = rig(cx, Some(pins), |_| {});
    wait(cx, "the pins", |cx| drawn(cx).iter().any(|w| w == "My MRs"));
    let words = drawn(cx);
    assert!(
        !words.iter().any(|w| w == "Minor units: tests"),
        "past its until"
    );
    // Today says it waits while nothing in it does: its head, and no blocks.
    assert!(words.iter().any(|w| w == "Today") && words.iter().any(|w| w == UNSHOWN));
    assert!(!words.iter().any(|w| w == "Standup notes"));
    // An unknown block is left out; the rest of the plan draws.
    assert!(
        words.iter().any(|w| w == "Move test fixtures to cents"),
        "{words:?}"
    );
    assert_eq!(words.iter().filter(|w| *w == UNSHOWN).count(), 1);
}

#[gpui::test]
fn a_wide_pin_takes_two_columns_of_four_or_both_of_two(cx: &mut TestAppContext) {
    let (_rig, cx) = live(cx);
    let width = |cx: &mut VisualTestContext, id: &str| {
        f32::from(
            cx.debug_bounds(Box::leak(format!("pin-{id}").into_boxed_str()))
                .unwrap()
                .size
                .width,
        )
    };
    let (wide, narrow) = (width(cx, ONCALL), width(cx, TESTS));
    assert!((wide - (2. * narrow + GAP)).abs() < 1., "{wide} {narrow}");
    cx.simulate_resize(size(px(1024.), px(680.)));
    cx.run_until_parked();
    let (wide, narrow) = (width(cx, ONCALL), width(cx, TESTS));
    assert!((wide - (2. * narrow + GAP)).abs() < 1., "{wide} {narrow}");
    assert!(narrow > 400., "two columns: {narrow}");
}

/// A chart's every point stays in its canvas, whatever the values.
#[gpui::test]
fn a_chart_stays_inside_its_canvas(cx: &mut TestAppContext) {
    // On-call alone: the one chart drawn.
    let mut pins = vec![golden()[0].clone()];
    pins[0]["blocks"][1]["points"][3]["value"] = json!(1e300);
    pins[0]["blocks"][1]["points"][4]["value"] = json!(-1e300);
    crate::chart::drawn::start();
    let (_rig, cx) = rig(cx, Some(pins), |_| {});
    wait(cx, "the chart", |_| {
        let mut seen = false;
        crate::chart::drawn::with(|d| seen = d.canvas.is_some() && !d.points.is_empty());
        seen
    });
    let d = crate::chart::drawn::take();
    let c = d.canvas.unwrap();
    for p in &d.points {
        assert!(
            p.x >= c.left() - px(12.)
                && p.x <= c.right() + px(12.)
                && p.y >= c.top() - px(1.)
                && p.y <= c.bottom() + px(1.),
            "{p:?} outside {c:?}"
        );
    }
}

struct ShellHost(gpui::Entity<Pins>);
impl gpui::Render for ShellHost {
    fn render(&mut self, _: &mut gpui::Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
        gpui::div()
            .size_full()
            .key_context(crate::keys::SHELL)
            .child(self.0.clone())
    }
}

/// The whole window, its keys bound, on the Pins page with the golden pins: the folder, the
/// fake daemon and the page.
fn shell_rig(
    cx: &mut TestAppContext,
) -> (
    tempfile::TempDir,
    FakeDaemon,
    gpui::Entity<Pins>,
    &mut VisualTestContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
    let pins = golden();
    fake.handle("subscribe", move |r| {
        (r.params["topic"] == "pins").then(|| {
            let snapshot = json!({"topic": "pins", "seq": 12, "snapshot": {"pins": pins}});
            (Response::ok(r.id, &snapshot).unwrap(), vec![])
        })
    });
    let config = Config {
        socket: Ok(fake.path().to_owned()),
        cache: None,
        backoff: vec![Duration::from_millis(200)],
        start_patience: Duration::from_secs(10),
        starter: Arc::new(|| Err(std::io::Error::other("fixture"))),
        binary: None,
    };
    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::theme::init(cx).unwrap();
        crate::keys::bind(cx);
        cx.set_global(Clock::Fixed("2026-12-15T11:24:00Z".parse().unwrap()));
        let store = cx.new(|cx| Store::live(config, cx));
        cx.set_global(StoreHandle(store));
    });
    let mut view_handle = None;
    let (_, cx) = cx.add_window_view(|w, cx| {
        let pins = cx.new(Pins::new);
        view_handle = Some(pins.clone());
        let shell = cx.new(|_| ShellHost(pins));
        gpui_component::Root::new(shell, w, cx)
    });
    cx.simulate_resize(size(px(1440.), px(900.)));
    let view = view_handle.unwrap();
    wait(cx, "the pins", |cx| {
        drawn(cx).iter().any(|w| w == "Waiting on")
    });
    (dir, fake, view, cx)
}

/// A sortable column's head is a tab stop in the window's order, and sorts on Enter and Space;
/// an unsortable one isn't.
#[gpui::test]
fn a_sortable_column_sorts_by_keys(cx: &mut TestAppContext) {
    let (_dir, fake, view, cx) = shell_rig(cx);
    let order = |cx: &mut VisualTestContext| {
        let words = drawn(cx);
        let from = words.iter().position(|w| w == "Waiting on").unwrap();
        let rows = &words[from..];
        let mut at: Vec<(usize, &str)> = ["Sam", "Pipeline", "Coder"]
            .into_iter()
            .map(|w| (rows.iter().position(|x| x == w).unwrap(), w))
            .collect();
        at.sort();
        at.into_iter()
            .map(|(_, w)| w.to_owned())
            .collect::<Vec<_>>()
    };
    let handle = |key: &str, cx: &mut VisualTestContext| {
        view.read_with(cx, |v, _| v.handles.get(key).cloned())
    };
    assert!(
        handle(&format!("pin-{MRS}-0-col-0"), cx).is_none(),
        "MR isn't a stop"
    );
    let waiting = handle(&format!("pin-{MRS}-0-col-3"), cx).unwrap();
    let mut tabs = 0;
    while !cx.update(|w, _| waiting.is_focused(w)) {
        assert!(tabs < 80, "Tab never reached Waiting on");
        cx.simulate_keystrokes("tab");
        tabs += 1;
    }
    assert!(
        cx.update(|w, _| crate::ui::ring_shown(&waiting, w)),
        "its ring"
    );
    // Unsorted, as the pin came: no arrow.
    let arrow = |cx: &mut VisualTestContext| {
        let col = format!("pin-{MRS}-0-col-3");
        ["up", "down"].into_iter().find(|way| {
            cx.debug_bounds(Box::leak(format!("{col}-{way}").into_boxed_str()))
                .is_some()
        })
    };
    assert_eq!(order(cx), ["Sam", "Pipeline", "Coder"]);
    assert_eq!(arrow(cx), None);
    // Each key does what one click does: A→Z, ↑, then Z→A, ↓.
    press(cx, "enter");
    assert_eq!(order(cx), ["Coder", "Pipeline", "Sam"]);
    assert_eq!(arrow(cx), Some("up"));
    press(cx, "space");
    assert_eq!(order(cx), ["Sam", "Pipeline", "Coder"]);
    assert_eq!(arrow(cx), Some("down"));
    press(cx, "enter");
    assert_eq!(order(cx), ["Coder", "Pipeline", "Sam"]);
    assert!(fake.received().iter().all(|r| r.method != "pins.press"));
}

/// A key pressed and released with the window's focus where it is, as a person presses it: GPUI
/// clicks a focused element on the release.
fn press(cx: &mut VisualTestContext, key: &'static str) {
    let keystroke = gpui::Keystroke::parse(key).unwrap();
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke });
    cx.run_until_parked();
}

/// Frame pins-blocks' blocks, each group on a pin of its own: (pin id, its blocks' indices).
fn sheet() -> Vec<Value> {
    let blocks: Vec<Value> = serde_json::from_value(fixture("objects/pin-blocks.json")).unwrap();
    let groups: [&[usize]; 16] = [
        &[0],
        &[1],
        &[2],
        &[3],
        &[4],
        &[5],
        &[6],
        &[7],
        &[8],
        &[9],
        &[10, 11],
        &[12, 13],
        &[14],
        &[15],
        &[16],
        &[17],
    ];
    groups
        .iter()
        .enumerate()
        .map(|(n, at)| {
            let blocks: Vec<Value> = at.iter().map(|i| blocks[*i].clone()).collect();
            let waits = blocks
                .iter()
                .any(|b| b["block"] == "choice" && b["chosen"].is_null());
            json!({
                "id": format!("pin_01JFQ00000000000000BLOCK{n:02}"),
                "kind": "agent",
                "title": format!("Sheet {n}"),
                "by": {"by": "agent", "kind": "subagent",
                       "session": "ses_01JFN0000000000INVESTIGAT1"},
                "version": 1,
                "updated_at": "2026-12-15T11:23:00Z",
                "waits_on_you": waits,
                "blocks": blocks,
            })
        })
        .collect()
}

fn sheet_pin(n: usize) -> String {
    format!("pin_01JFQ00000000000000BLOCK{n:02}")
}

fn sheet_rig(cx: &mut TestAppContext) -> (Rig, &mut VisualTestContext) {
    let (rig, cx) = rig(cx, Some(sheet()), |_| {});
    wait(cx, "the sheet", |cx| {
        drawn(cx).iter().any(|w| w == "Sheet 15")
    });
    (rig, cx)
}

#[gpui::test]
fn every_block_of_the_sheet_draws_its_words(cx: &mut TestAppContext) {
    let (_rig, cx) = sheet_rig(cx);
    let words = drawn(cx);
    for w in [
        // Pills.
        "Slack",
        "GitLab",
        "rate-limited",
        "Confluence",
        "needs settings",
        "Pipeline",
        "running",
        // Facts.
        "Service",
        "checkout",
        "Top endpoint",
        "/payments/authorize",
        "Region",
        "eu-west-1",
        // Bar and area captions.
        "5xx per 10 min · 09:30",
        "11:20",
        "Slack events · 24 h",
        "now",
        // Text: a paragraph read whole, then its list.
        "Latency rose 4 min after v2.31.0 reached production. The DB pool change in !121 is the likely cause.",
        "Roll back v2.31.0",
        "Re-run the p95 search after 15 min",
        // Sections: titles, counts, the open one's lines.
        "Queries run",
        "3",
        "p95 by endpoint, last 2 h",
        "Deploys, today",
        "Ruled out",
        "2",
        // A field's button, and the buttons after it.
        "Send",
        "Re-run search",
        // Flow.
        "checkout",
        "payments",
        "db pool",
        "The request path behind the p95 rise",
    ] {
        assert!(words.iter().any(|x| x == w), "{w}: {words:?}");
    }
    // A folded section's lines aren't drawn.
    assert!(!words.iter().any(|w| w == "A Splunk ingest delay"));
    // Nothing is left unshown.
    assert!(!words.iter().any(|w| w == UNSHOWN), "{words:?}");
}

#[gpui::test]
fn text_reads_bold_and_code_and_nothing_else(cx: &mut TestAppContext) {
    let (_rig, cx) = sheet_rig(cx);
    probe::start_shapes();
    drawn(cx);
    let runs = probe::take_runs();
    let look = |text: &str| {
        runs.iter()
            .find(|p| p.text == text)
            .unwrap_or_else(|| panic!("{text}: {runs:?}"))
            .look
    };
    assert!(look("v2.31.0").bold && !look("v2.31.0").code);
    assert!(look("!121").code && !look("!121").bold);
    assert_eq!(
        look(" reached production. The DB pool change in "),
        Default::default()
    );
}

#[test]
fn markdown_parts_are_paragraphs_and_lists() {
    use super::blocks::{Part, parts};
    assert_eq!(
        parts("One line\nand the next\n\n- a\n- b\n  more of b\n\n1. first\n2. second\nAfter"),
        vec![
            Part::Paragraph("One line and the next".into()),
            Part::Bullets(vec!["a".into(), "b more of b".into()]),
            Part::Numbered(vec!["first".into(), "second After".into()]),
        ]
    );
    // A blank line ends a list; "10. x" is an item, "2026. y" isn't.
    assert_eq!(
        parts("* x\n\n* y\n\n10. ten\n\n2026. year"),
        vec![
            Part::Bullets(vec!["x".into()]),
            Part::Bullets(vec!["y".into()]),
            Part::Numbered(vec!["ten".into()]),
            Part::Paragraph("2026. year".into()),
        ]
    );
}

#[gpui::test]
fn a_section_folds_and_opens_by_click_and_by_keys(cx: &mut TestAppContext) {
    let (rig, cx) = sheet_rig(cx);
    let pin = sheet_pin(10);
    let ruled = format!("pin-{pin}-1-section");
    assert!(!drawn(cx).iter().any(|w| w == "A Splunk ingest delay"));
    click(cx, &ruled);
    assert!(
        drawn(cx).iter().any(|w| w == "A Splunk ingest delay"),
        "opened"
    );
    // By keys: its head has the focus, Enter folds it, Space opens it.
    let focus = rig
        .view
        .read_with(cx, |v, _| v.handles.get(&ruled).cloned())
        .unwrap();
    cx.update(|w, cx| focus.focus(w, cx));
    press(cx, "enter");
    assert!(
        !drawn(cx).iter().any(|w| w == "A Splunk ingest delay"),
        "folded"
    );
    press(cx, "space");
    assert!(
        drawn(cx).iter().any(|w| w == "A Splunk ingest delay"),
        "open again"
    );
    // The other stays as it was, and nothing went to the owner.
    assert!(drawn(cx).iter().any(|w| w == "Deploys, today"));
    assert!(rig.requests("pins.press").is_empty());
}

#[gpui::test]
fn bars_rise_from_zero_with_one_accent(cx: &mut TestAppContext) {
    let mut pins = sheet();
    // A negative value draws no bar.
    pins[7]["blocks"][0]["points"][1]["value"] = json!(-5);
    probe::start_shapes();
    let (_rig, cx) = rig(cx, Some(pins), |_| {});
    wait(cx, "the bars", |_| {
        let bars = probe::take_bars();
        probe::start_shapes();
        !bars.is_empty()
    });
    drawn(cx);
    let bars = probe::take_bars();
    let chart = &sheet()[7]["blocks"][0];
    let n = chart["points"].as_array().unwrap().len();
    assert_eq!(bars.len(), n - 1, "all but the negative one");
    let accent = chart["accent"].as_u64().unwrap() as usize;
    let hot = cx.update(|_, cx| cx.theme().chart_1);
    let lit: Vec<usize> = (0..bars.len()).filter(|i| bars[*i].1 == hot).collect();
    // The accent is the bar at its index among the points, one fewer for the bar left out.
    assert_eq!(lit, vec![accent - 1]);
    // One baseline: every bar ends on it, and the tallest is the largest value.
    let bottom = bars[0].0.bottom();
    assert!(
        bars.iter()
            .all(|(b, _)| (b.bottom() - bottom).abs() < px(0.5))
    );
    let tallest = bars
        .iter()
        .map(|(b, _)| b.size.height)
        .fold(px(0.), |a, b| a.max(b));
    assert!((tallest - px(80.)).abs() < px(0.5), "{tallest:?}");
}

/// The field of the sheet's input block, and its key.
fn field(rig: &Rig, cx: &mut VisualTestContext) -> gpui::Entity<gpui_component::input::InputState> {
    let key = format!("pin-{}-0-input", sheet_pin(11));
    rig.view
        .read_with(cx, |v, _| v.inputs.get(&key).map(|(s, _)| s.clone()))
        .unwrap()
}

fn value(
    state: &gpui::Entity<gpui_component::input::InputState>,
    cx: &mut VisualTestContext,
) -> String {
    cx.update(|_, cx| state.read(cx).value().to_string())
}

#[gpui::test]
fn a_field_sends_its_words_on_send_or_enter_then_clears(cx: &mut TestAppContext) {
    let (rig, cx) = sheet_rig(cx);
    let state = field(&rig, cx);
    let send = format!("pin-{}-0-send", sheet_pin(11));
    // Blank: nothing goes.
    click(cx, &send);
    cx.update(|w, cx| gpui::Focusable::focus_handle(state.read(cx), cx).focus(w, cx));
    cx.simulate_input("   ");
    cx.simulate_keystrokes("enter");
    std::thread::sleep(Duration::from_millis(50));
    cx.run_until_parked();
    assert!(presses(&rig).is_empty());
    // Words, by Send.
    cx.update(|w, cx| state.update(cx, |s, cx| s.set_value("", w, cx)));
    cx.simulate_input("Check the canary too");
    click(cx, &send);
    wait(cx, "the press", |_| presses(&rig).len() == 1);
    assert_eq!(
        presses(&rig)[0],
        json!({"pin": sheet_pin(11), "version": 1, "block": "note",
               "press": {"press": "input", "text": "Check the canary too"}})
    );
    wait(cx, "the field clears", |cx| value(&state, cx).is_empty());
    // And by Enter.
    cx.update(|w, cx| gpui::Focusable::focus_handle(state.read(cx), cx).focus(w, cx));
    cx.simulate_input("And the replicas");
    cx.simulate_keystrokes("enter");
    wait(cx, "the second press", |_| presses(&rig).len() == 2);
    assert_eq!(presses(&rig)[1]["press"]["text"], json!("And the replicas"));
}

#[gpui::test]
fn a_field_keeps_its_words_when_refused(cx: &mut TestAppContext) {
    let (rig, cx) = sheet_rig(cx);
    rig.fake.answer_with(
        "pins.press",
        serde_json::from_value(fixture("errors/conflict.pin.json")["response"].clone()).unwrap(),
    );
    let state = field(&rig, cx);
    cx.update(|w, cx| gpui::Focusable::focus_handle(state.read(cx), cx).focus(w, cx));
    cx.simulate_input("Keep me");
    cx.simulate_keystrokes("enter");
    wait(cx, "the refusal", |cx| {
        drawn(cx)
            .iter()
            .any(|w| w == "It changed in the meantime. Look again, then try again")
    });
    assert_eq!(value(&state, cx), "Keep me");
}

/// The field takes what `Press::Input` carries and stops there: nothing longer is sent.
#[gpui::test]
fn a_field_stops_at_the_wires_limit(cx: &mut TestAppContext) {
    use armageddon_proto::local_api::pins::MAX_INPUT_CHARS;
    let (rig, cx) = sheet_rig(cx);
    let state = field(&rig, cx);
    cx.update(|w, cx| gpui::Focusable::focus_handle(state.read(cx), cx).focus(w, cx));
    let full = "é".repeat(MAX_INPUT_CHARS);
    cx.simulate_input(&full);
    assert_eq!(value(&state, cx).chars().count(), MAX_INPUT_CHARS);
    // One more character, typed or pasted with more, isn't taken.
    cx.simulate_input("x");
    cx.simulate_input("yz");
    assert_eq!(value(&state, cx), full);
    cx.simulate_keystrokes("enter");
    wait(cx, "the press", |_| presses(&rig).len() == 1);
    let sent = presses(&rig)[0]["press"]["text"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(sent.chars().count(), MAX_INPUT_CHARS);
    // A line break is never taken either.
    assert!(!super::blocks::fits("two\nlines"));
}

/// Where the sheet's blocks sit: the frame's arrow, icon, flow and the buttons after a field.
#[gpui::test]
fn the_sheets_layout_follows_the_frame(cx: &mut TestAppContext) {
    let (_rig, cx) = sheet_rig(cx);
    let bounds = |cx: &mut VisualTestContext, s: String| {
        cx.debug_bounds(Box::leak(s.clone().into_boxed_str()))
            .unwrap_or_else(|| panic!("{s} isn't drawn"))
    };
    // The table comes sorted descending by Waiting on: its arrow points down.
    let table = sheet_pin(3);
    assert!(drawn_at(cx, &format!("pin-{table}-0-col-3-down")));
    assert!(!drawn_at(cx, &format!("pin-{table}-0-col-3-up")));
    // Re-run search: its icon before its words, at the button's start.
    let rerun = format!("pin-{}-1-button-rerun", sheet_pin(11));
    let (button, icon) = (
        bounds(cx, rerun.clone()),
        bounds(cx, format!("{rerun}-icon")),
    );
    assert!(
        icon.left() - button.left() < px(16.),
        "{icon:?} in {button:?}"
    );
    // It sits 12 under the field, not at the pin's foot.
    let input = bounds(cx, format!("pin-{}-0-input", sheet_pin(11)));
    assert!(
        (button.top() - input.bottom() - px(12.)).abs() < px(1.),
        "{input:?} {button:?}"
    );
    // Text: a list 8 under its paragraph, as the frame's `p + ul`.
    let text = format!("pin-{}-0", sheet_pin(9));
    let (p, ul) = (
        bounds(cx, format!("{text}-part-0")),
        bounds(cx, format!("{text}-part-1")),
    );
    assert_eq!(ul.top() - p.bottom(), px(8.));
    // The flow's boxes fit their figure, the outlined one no wider for its note.
    let at = "flow-checkout-payments-db pool";
    let figure = bounds(cx, format!("{at}-figure"));
    let boxes: Vec<_> = (0..3)
        .map(|n| bounds(cx, format!("{at}-box-{n}")))
        .collect();
    for b in &boxes {
        assert!(
            b.left() >= figure.left() && b.right() <= figure.right(),
            "{b:?} {figure:?}"
        );
    }
    assert!(boxes[1].size.width <= px(96.), "{:?}", boxes[1]);
}

/// A bare area ends with no dot; a line keeps its own (frame pins-blocks).
#[gpui::test]
fn an_area_draws_no_latest_dot(cx: &mut TestAppContext) {
    let sheet = sheet();
    let (line, area) = (sheet[5].clone(), sheet[8].clone());
    assert_eq!(line["blocks"][0]["style"], json!("line"));
    assert_eq!(area["blocks"][0]["style"], json!("area"));
    let (_rig, cx) = rig(cx, Some(vec![line, area]), |_| {});
    wait(cx, "both charts", |cx| {
        drawn(cx).iter().any(|w| w == "Sheet 8")
    });
    crate::chart::drawn::start();
    drawn(cx);
    assert_eq!(crate::chart::drawn::take().dots, 1);
}

/// A list's side note takes at most half its row, cut short, and the item keeps its words.
#[gpui::test]
fn a_long_side_note_is_cut_and_leaves_the_item_its_words(cx: &mut TestAppContext) {
    let (_rig, cx) = sheet_rig(cx);
    let at = format!("pin-{}-0-item-2", sheet_pin(4));
    let row = cx
        .debug_bounds(Box::leak(at.clone().into_boxed_str()))
        .unwrap();
    let note = cx
        .debug_bounds(Box::leak(format!("{at}-note").into_boxed_str()))
        .unwrap();
    assert!(
        note.size.width <= row.size.width / 2. + px(0.5),
        "{note:?} in {row:?}"
    );
    assert!(note.right() <= row.right(), "{note:?} in {row:?}");
    // Here the note (152 px whole) is longer than half the row: it stops at the half.
    assert!(drawn(cx).iter().any(|w| w == "Asks to run a search"));
    assert!(
        (note.size.width - row.size.width / 2.).abs() < px(0.5),
        "{note:?}: not cut"
    );
}

/// A checklist's note follows the list's rule: at most half the row.
#[gpui::test]
fn a_long_checklist_note_is_cut_too(cx: &mut TestAppContext) {
    let mut pins = sheet();
    pins[14]["blocks"][0]["items"][1]["note"] =
        json!("Waiting on Dana to answer the thread from Monday");
    let (_rig, cx) = rig(cx, Some(pins), |_| {});
    wait(cx, "the sheet", |cx| {
        drawn(cx).iter().any(|w| w == "Sheet 14")
    });
    let at = format!("pin-{}-0-tick-dana", sheet_pin(14));
    let row = cx
        .debug_bounds(Box::leak(at.clone().into_boxed_str()))
        .unwrap();
    let note = cx
        .debug_bounds(Box::leak(format!("{at}-note").into_boxed_str()))
        .unwrap();
    assert!(
        note.size.width <= row.size.width / 2. + px(0.5),
        "{note:?} in {row:?}"
    );
    assert!(note.right() <= row.right(), "{note:?} in {row:?}");
}

/// Stats wrapped in a narrow pin sit 16 under each other, not their 40 across.
#[gpui::test]
fn stats_wrap_16_under_each_other(cx: &mut TestAppContext) {
    let (_rig, cx) = sheet_rig(cx);
    let mut at = |n: usize| {
        let s = format!("pin-{}-0-stat-{n}", sheet_pin(0));
        cx.debug_bounds(Box::leak(s.into_boxed_str())).unwrap()
    };
    let (a, b) = (at(0), at(1));
    // 101 + 40 + 152 is more than the pin's 288: the second wraps.
    assert_eq!(a.left(), b.left(), "{a:?} {b:?}");
    assert_eq!(b.top() - a.bottom(), px(16.));
}

/// Enter down and up: GPUI clicks a focused element on its release.
fn enter(cx: &mut VisualTestContext) {
    let keystroke = gpui::Keystroke::parse("enter").unwrap();
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke });
    cx.run_until_parked();
}

/// ⋯ by keys: open, its item has the focus; the arrows keep it there; Escape closes it back to ⋯.
#[gpui::test]
fn the_pins_menu_works_by_keys(cx: &mut TestAppContext) {
    let (_dir, fake, view, cx) = shell_rig(cx);
    let more_key = format!("pin-{TESTS}-more");
    let more = view
        .read_with(cx, |v, _| v.handles.get(&more_key).cloned())
        .unwrap();
    cx.update(|w, cx| more.focus(w, cx));
    enter(cx);
    let unpin_key = format!("pin-{TESTS}-unpin");
    assert!(
        cx.debug_bounds(Box::leak(unpin_key.clone().into_boxed_str()))
            .is_some()
    );
    let unpin = view
        .read_with(cx, |v, _| v.handles.get(&unpin_key).cloned())
        .unwrap();
    assert!(cx.update(|w, _| unpin.is_focused(w)), "its item");
    for key in ["down", "up", "end", "home"] {
        cx.simulate_keystrokes(key);
        assert!(cx.update(|w, _| unpin.is_focused(w)), "after {key}");
    }
    cx.simulate_keystrokes("escape");
    assert!(
        cx.debug_bounds(Box::leak(unpin_key.clone().into_boxed_str()))
            .is_none()
    );
    assert!(cx.update(|w, _| more.is_focused(w)), "back on ⋯");
    // Open again, Enter unpins.
    enter(cx);
    enter(cx);
    wait(cx, "the unpin", |_| {
        fake.received().iter().any(|r| r.method == "pins.unpin")
    });
}

/// QA d40e5041/01: a pin by You has no agent to finish. A daemon that refuses its tick as
/// unavailable is quoted, never "Its agent has finished", and the pin keeps taking presses.
#[gpui::test]
fn your_own_pin_never_reads_as_its_agent_gone(cx: &mut TestAppContext) {
    let (rig, cx) = live(cx);
    rig.fake.answer_with(
        "pins.press",
        Response::error(
            0,
            ApiError::new(
                ApiErrorCode::Unavailable,
                "This pin has no agent to answer.",
            ),
        ),
    );
    let tick = |cx: &mut VisualTestContext| {
        let b = cx
            .debug_bounds("pin-pin_01JFQ000000000000000TODAY1-0-tick-dana")
            .unwrap();
        cx.simulate_click(
            gpui::point(b.left() + px(8.), b.center().y),
            Default::default(),
        );
    };
    tick(cx);
    wait(cx, "the words", |cx| {
        drawn(cx)
            .iter()
            .any(|w| w == "This pin has no agent to answer.")
    });
    assert!(!drawn(cx).iter().any(|w| w == AGENT_GONE));
    tick(cx);
    wait(cx, "a second press", |_| presses(&rig).len() == 2);
    assert_eq!(presses(&rig)[1]["pin"], TODAY);
}

/// A press the daemon finds invalid says the daemon's words, and the pin stays pressable.
#[gpui::test]
fn a_refused_choice_says_why_and_stays_pressable(cx: &mut TestAppContext) {
    let (rig, cx) = live(cx);
    rig.fake.answer_with(
        "pins.press",
        Response::error(
            0,
            ApiError::new(ApiErrorCode::InvalidParams, "This pin takes no answers."),
        ),
    );
    click(cx, &format!("pin-{BILLING}-0-choice-0"));
    wait(cx, "the words", |cx| {
        drawn(cx).iter().any(|w| w == "This pin takes no answers.")
    });
    assert!(!drawn(cx).iter().any(|w| w == AGENT_GONE));
    click(cx, &format!("pin-{BILLING}-1-choice-0"));
    wait(cx, "a second press", |_| presses(&rig).len() == 2);
}

/// An unpin refused on a pin no agent owns says the daemon's words, never that its agent ended.
#[gpui::test]
fn an_unpin_refused_on_your_pin_says_why(cx: &mut TestAppContext) {
    let (rig, cx) = live(cx);
    rig.fake.answer_with(
        "pins.unpin",
        Response::error(0, ApiError::new(ApiErrorCode::Unavailable, "Not now.")),
    );
    click(cx, &format!("pin-{TODAY}-more"));
    click(cx, &format!("pin-{TODAY}-unpin"));
    wait(cx, "the words", |cx| {
        drawn(cx).iter().any(|w| w == "Not now.")
    });
    assert!(!drawn(cx).iter().any(|w| w == AGENT_GONE));
    assert_eq!(rig.requests("pins.unpin").len(), 1);
}

/// A resting pin never draws the amber waits_on_you dot (even if inconsistent), disables every
/// pressable block (Choice unanswered & Change, Checklist, Buttons, Input click & Enter), keeps
/// local reading controls (Section, Table sort), and still lets you Unpin it.
#[gpui::test]
fn a_resting_pin_draws_no_dot_rests_every_pressable_block_and_still_unpins(
    cx: &mut TestAppContext,
) {
    let blocks: Vec<Value> = serde_json::from_value(fixture("objects/pin-blocks.json")).unwrap();
    let pin_id = "pin_01JFQ00000000000000RESTALL";
    let bad_id = "pin_01JFQ00000000000000RESTBAD";
    let mut answered = blocks[15].clone();
    answered["id"] = json!("rounding2");
    // Start active so we can focus the input before resting flips true, proving a stale
    // PressEnter on a previously-focused field cannot fire a press.
    let active = json!({
        "id": pin_id,
        "kind": "agent",
        "title": "Ended investigator",
        "by": {"by": "agent", "kind": "subagent", "session": "ses_01JFN0000000000INVESTIGAT1"},
        "wide": true,
        "version": 2,
        "updated_at": "2026-12-15T11:23:00Z",
        "waits_on_you": true,
        "resting": false,
        "blocks": [
            blocks[14].clone(), // Choice unanswered
            answered,           // Choice answered (Change)
            blocks[16].clone(), // Checklist
            blocks[13].clone(), // Buttons (re-run)
            blocks[12].clone(), // Input
            blocks[11].clone(), // Section (folded: "A Splunk ingest delay")
            blocks[3].clone(),  // Table (sortable col 3)
        ],
    });
    // Invalid inconsistent pin (resting + waits_on_you) still must not draw an amber dot.
    let bad = json!({
        "id": bad_id,
        "kind": "agent",
        "title": "Inconsistent rest",
        "by": {"by": "agent", "kind": "subagent", "session": "ses_01JFN000000000000000CODER1"},
        "wide": false,
        "version": 1,
        "updated_at": "2026-12-15T11:23:00Z",
        "waits_on_you": true,
        "resting": true,
        "blocks": [blocks[14].clone()],
    });
    let (rig, cx) = rig(cx, Some(vec![active.clone(), bad]), |_| {});
    wait(cx, "the pins", |cx| {
        drawn(cx).iter().any(|w| w == "Ended investigator")
    });
    assert!(drawn_at(cx, &format!("pin-{pin_id}-waits")));
    assert!(
        !drawn_at(cx, &format!("pin-{bad_id}-waits")),
        "resting pin never draws amber dot even if waits_on_you is true"
    );

    // Focus and type into the input before the session ends.
    let input_key = format!("pin-{pin_id}-4-input");
    let state = rig
        .view
        .read_with(cx, |v, _| v.inputs.get(&input_key).map(|(s, _)| s.clone()))
        .unwrap();
    cx.update(|w, cx| gpui::Focusable::focus_handle(state.read(cx), cx).focus(w, cx));
    cx.simulate_input("Check again");

    // Push resting: true at the same version.
    let mut resting = active.clone();
    resting["resting"] = json!(true);
    resting["waits_on_you"] = json!(false);
    rig.push(json!({"topic": "pins", "seq": 13, "data": {"change": "changed", "pin": resting}}));
    wait(cx, "resting applied", |cx| {
        !drawn_at(cx, &format!("pin-{pin_id}-waits"))
    });

    // Try every pressable control: unanswered Choice, answered Change, Checklist, Buttons, Input.
    click(cx, &format!("pin-{pin_id}-0-choice-0"));
    click(cx, &format!("pin-{pin_id}-1-change"));
    assert!(
        !drawn_at(cx, &format!("pin-{pin_id}-1-choice-0")),
        "Change must stay disabled on a resting pin"
    );
    let tick = cx
        .debug_bounds(Box::leak(
            format!("pin-{pin_id}-2-tick-dana").into_boxed_str(),
        ))
        .unwrap();
    cx.simulate_click(
        gpui::point(tick.left() + px(8.), tick.center().y),
        Default::default(),
    );
    click(cx, &format!("pin-{pin_id}-3-button-rerun"));
    click(cx, &format!("pin-{pin_id}-4-send"));
    // Keyboard activation on the previously-focused input must not fire a press either.
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    std::thread::sleep(Duration::from_millis(50));
    cx.run_until_parked();
    assert!(
        presses(&rig).is_empty(),
        "no pressable block may fire on a resting pin: {:?}",
        presses(&rig)
    );

    // Local reading controls (Section fold and Table sort) still work on a resting pin.
    assert!(!drawn(cx).iter().any(|w| w == "A Splunk ingest delay"));
    click(cx, &format!("pin-{pin_id}-5-section"));
    assert!(drawn(cx).iter().any(|w| w == "A Splunk ingest delay"));
    assert!(drawn_at(cx, &format!("pin-{pin_id}-6-col-3-down")));
    click(cx, &format!("pin-{pin_id}-6-col-3"));
    assert!(drawn_at(cx, &format!("pin-{pin_id}-6-col-3-up")));

    // ⋯ -> Unpin still works on a resting pin.
    click(cx, &format!("pin-{pin_id}-more"));
    click(cx, &format!("pin-{pin_id}-unpin"));
    wait(cx, "unpin sent", |_| !rig.requests("pins.unpin").is_empty());
    assert_eq!(rig.requests("pins.unpin")[0].params, json!({"pin": pin_id}));
}

/// Live `resting: false -> true -> false` at the same version disables and re-enables controls,
/// and settles an answered Choice that was mid-"Change" back to "You chose …".
#[gpui::test]
fn live_resting_and_resuming_at_same_version_toggles_controls_and_clears_change(
    cx: &mut TestAppContext,
) {
    let mut initial = golden();
    initial[2]["blocks"][0]["chosen"] = json!(0);
    let (rig, cx) = rig(cx, Some(initial.clone()), |_| {});
    wait(cx, "the pins", |cx| {
        drawn(cx).iter().any(|w| w == "Billing: two questions")
    });
    // BILLING has block 0 (answered, chosen: 0) and block 1 (unanswered).
    assert!(drawn_at(cx, &format!("pin-{BILLING}-waits")));
    click(cx, &format!("pin-{BILLING}-0-change"));
    assert!(drawn_at(cx, &format!("pin-{BILLING}-0-choice-0")));

    // Session ends: resting: true at the same version (3).
    let mut rest = initial[2].clone();
    rest["resting"] = json!(true);
    rest["waits_on_you"] = json!(false);
    rig.push(json!({"topic": "pins", "seq": 13, "data": {"change": "changed", "pin": rest}}));
    wait(cx, "rested", |cx| {
        !drawn_at(cx, &format!("pin-{BILLING}-waits"))
    });
    assert!(
        !drawn_at(cx, &format!("pin-{BILLING}-0-choice-0")),
        "mid-Change settles back to You chose"
    );
    click(cx, &format!("pin-{BILLING}-1-choice-0"));
    std::thread::sleep(Duration::from_millis(50));
    cx.run_until_parked();
    assert!(presses(&rig).is_empty());

    // Session resumes: resting: false at the exact same version (3).
    let mut resumed = initial[2].clone();
    resumed["resting"] = json!(false);
    resumed["waits_on_you"] = json!(true);
    rig.push(json!({"topic": "pins", "seq": 14, "data": {"change": "changed", "pin": resumed}}));
    wait(cx, "resumed", |cx| {
        drawn_at(cx, &format!("pin-{BILLING}-waits"))
    });
    assert!(
        !drawn_at(cx, &format!("pin-{BILLING}-0-choice-0")),
        "cleared Change stays settled on resume"
    );
    click(cx, &format!("pin-{BILLING}-1-choice-0"));
    wait(cx, "press after resume", |_| presses(&rig).len() == 1);
    assert_eq!(presses(&rig)[0]["version"], json!(3));
}

/// Press race (`Unavailable` -> `local.stopped` + `AGENT_GONE`) followed by `resting: true` and
/// later `resting: false` at the same version wakes the pin's controls and clears `AGENT_GONE`.
#[gpui::test]
fn press_race_unavailable_wakes_on_same_version_resume(cx: &mut TestAppContext) {
    let (rig, cx) = live(cx);
    rig.fake.answer_with(
        "pins.press",
        Response::error(0, ApiError::new(ApiErrorCode::Unavailable, "ended")),
    );
    click(cx, &format!("pin-{BILLING}-1-choice-0"));
    wait(cx, "agent gone", |cx| {
        drawn(cx).iter().any(|w| w == AGENT_GONE)
    });

    // Resting push catches up at the same version: controls stay rested and AGENT_GONE stays.
    let mut rest = golden()[2].clone();
    rest["resting"] = json!(true);
    rest["waits_on_you"] = json!(false);
    rig.push(json!({"topic": "pins", "seq": 13, "data": {"change": "changed", "pin": rest}}));
    wait(cx, "rest push", |cx| {
        !drawn_at(cx, &format!("pin-{BILLING}-waits"))
    });
    assert!(drawn(cx).iter().any(|w| w == AGENT_GONE));
    click(cx, &format!("pin-{BILLING}-1-choice-1"));
    std::thread::sleep(Duration::from_millis(50));
    cx.run_until_parked();
    assert_eq!(presses(&rig).len(), 1);

    // Session resumes at the exact same version (3): AGENT_GONE clears and next press sends.
    let mut resumed = golden()[2].clone();
    resumed["resting"] = json!(false);
    resumed["waits_on_you"] = json!(true);
    rig.push(json!({"topic": "pins", "seq": 14, "data": {"change": "changed", "pin": resumed}}));
    wait(cx, "woke up", |cx| {
        drawn_at(cx, &format!("pin-{BILLING}-waits")) && !drawn(cx).iter().any(|w| w == AGENT_GONE)
    });
    click(cx, &format!("pin-{BILLING}-1-choice-1"));
    wait(cx, "second press at same version", |_| {
        presses(&rig).len() == 2
    });
    assert_eq!(presses(&rig)[1]["version"], json!(3));
}

/// If `resting: true` arrives while a press is in flight, then `Unavailable` returns, a later
/// `resting: false` at the same version still wakes the pin cleanly.
#[gpui::test]
fn resting_before_unavailable_still_wakes_on_same_version_resume(cx: &mut TestAppContext) {
    let (rig, cx) = live(cx);
    rig.fake.silence("pins.press");
    click(cx, &format!("pin-{BILLING}-1-choice-0"));
    wait(cx, "press sent", |_| presses(&rig).len() == 1);
    let req_id = rig.requests("pins.press")[0].id;

    // resting: true arrives before the RPC response.
    let mut rest = golden()[2].clone();
    rest["resting"] = json!(true);
    rest["waits_on_you"] = json!(false);
    rig.push(json!({"topic": "pins", "seq": 13, "data": {"change": "changed", "pin": rest}}));
    wait(cx, "rest push", |cx| {
        !drawn_at(cx, &format!("pin-{BILLING}-waits"))
    });

    // Now the in-flight RPC returns Unavailable.
    let err = Response::error(req_id, ApiError::new(ApiErrorCode::Unavailable, "ended"));
    rig.fake
        .send(&armageddon_proto::local_api::wire::encode_line(&err).unwrap())
        .unwrap();
    wait(cx, "agent gone", |cx| {
        drawn(cx).iter().any(|w| w == AGENT_GONE)
    });

    // Session resumes at the same version (3).
    let mut resumed = golden()[2].clone();
    resumed["resting"] = json!(false);
    resumed["waits_on_you"] = json!(true);
    rig.push(json!({"topic": "pins", "seq": 14, "data": {"change": "changed", "pin": resumed}}));
    wait(cx, "woke up", |cx| {
        drawn_at(cx, &format!("pin-{BILLING}-waits")) && !drawn(cx).iter().any(|w| w == AGENT_GONE)
    });
    click(cx, &format!("pin-{BILLING}-1-choice-1"));
    wait(cx, "second press", |_| presses(&rig).len() == 2);
    assert_eq!(presses(&rig)[1]["version"], json!(3));
}
