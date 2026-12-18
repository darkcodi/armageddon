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
const SPRINT: &str = "pin_01JFQ000000000000000SPRINT";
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
        "Sprint 48",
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
        "Done",
        "Ends Fri 18 Dec",
        "7 Dec",
        "18 Dec",
        "Investigator",
        "· 1 min ago",
        "Jira",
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
        (SPRINT, false),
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
    wait(cx, "Sprint goes", |cx| {
        rig.pins(cx)
            .is_some_and(|p| !p.contains(&SPRINT.to_owned()))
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
    click(cx, &format!("pin-{SPRINT}-more"));
    click(cx, &format!("pin-{SPRINT}-unpin"));
    wait(cx, "the unpin", |_| !rig.requests("pins.unpin").is_empty());
    let golden = fixture("methods/pins.unpin.json");
    assert_eq!(
        rig.requests("pins.unpin")[0].params,
        golden["request"]["params"]
    );
    rig.push(json!({"topic":"pins","seq":13,"data":{"change":"removed","id":SPRINT}}));
    wait(cx, "it goes", |cx| !drawn_at(cx, &format!("pin-{SPRINT}")));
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
    assert!(!words.iter().any(|w| w == "Sprint 48"));
    served.store(true, AtomicOrdering::SeqCst);
    wait(cx, "the pins, on the retry", |cx| {
        cx.executor().advance_clock(Duration::from_millis(250));
        drawn(cx).iter().any(|w| w == "Sprint 48")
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
    assert!(!words.iter().any(|w| w == "Sprint 48"), "past its until");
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
    let (wide, narrow) = (width(cx, ONCALL), width(cx, SPRINT));
    assert!((wide - (2. * narrow + GAP)).abs() < 1., "{wide} {narrow}");
    cx.simulate_resize(size(px(1024.), px(680.)));
    cx.run_until_parked();
    let (wide, narrow) = (width(cx, ONCALL), width(cx, SPRINT));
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

/// A sortable column's head is a tab stop in the window's order, and sorts on Enter and Space;
/// an unsortable one isn't.
#[gpui::test]
fn a_sortable_column_sorts_by_keys(cx: &mut TestAppContext) {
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
    let mut root = None;
    let (_, cx) = cx.add_window_view(|w, cx| {
        let shell = crate::app::main_shell(Default::default(), w, cx);
        root = Some(shell.clone());
        gpui_component::Root::new(shell, w, cx)
    });
    cx.simulate_resize(size(px(1440.), px(900.)));
    let shell = root.unwrap();
    wait(cx, "the shell's inbox", |cx| {
        cx.update(|_, cx| Store::global(cx).unwrap().read(cx).inbox().is_some())
    });
    cx.simulate_keystrokes("g p");
    let view = shell.read_with(cx, |s, _| s.pins().unwrap());
    wait(cx, "the pins", |cx| {
        drawn(cx).iter().any(|w| w == "Waiting on")
    });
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
    assert_eq!(order(cx), ["Sam", "Pipeline", "Coder"]);
    cx.simulate_keystrokes("enter");
    assert_eq!(order(cx), ["Coder", "Pipeline", "Sam"]);
    cx.simulate_keystrokes("space");
    assert_eq!(order(cx), ["Sam", "Pipeline", "Coder"]);
    assert!(fake.received().iter().all(|r| r.method != "pins.press"));
}
