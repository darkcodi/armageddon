//! Real Shell, focus, and local API on a private socket.
use super::*;
use crate::{
    api::{
        fake::FakeDaemon,
        store::{Config, StoreHandle},
    },
    clock::Clock,
    keys,
};
use armageddon_proto::local_api::Topic;
use armageddon_proto::local_api::wire::{ApiError, ApiErrorCode, Request, Response, encode_line};
use gpui::{TestAppContext, VisualTestContext, size};
use serde_json::{Value, json};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

struct Rig {
    shell: Entity<Shell>,
    fake: FakeDaemon,
    _dir: tempfile::TempDir,
}
fn click(cx: &mut VisualTestContext, name: &'static str) {
    let b = cx
        .debug_bounds(name)
        .unwrap_or_else(|| panic!("missing {name}"));
    cx.simulate_click(b.center(), Default::default());
    cx.run_until_parked();
}

fn key(cx: &mut VisualTestContext, k: &'static str, held: bool) {
    let keystroke = gpui::Keystroke::parse(k).unwrap();
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: held,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke });
    cx.run_until_parked();
}

fn wait(cx: &mut VisualTestContext, done: impl Fn(&mut VisualTestContext) -> bool) {
    let (tx, rx) = flume::unbounded();
    let _watch = cx.update(|_, cx| {
        cx.observe(&Store::global(cx).unwrap(), move |_, _| {
            let _ = tx.send(());
        })
    });
    let until = Instant::now() + Duration::from_secs(6);
    loop {
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        assert!(Instant::now() < until, "Ask did not settle");
        let _ = rx.recv_timeout(Duration::from_millis(20));
    }
}

fn rig(cx: &mut TestAppContext, setup: impl FnOnce(&FakeDaemon)) -> (Rig, &mut VisualTestContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
    let cards = crate::fixture::load(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/app/cards.json"),
    )
    .unwrap()
    .api
    .proposals;
    fake.handle("proposals.get", move |r| {
        let p = cards
            .iter()
            .find(|p| p.brief.id.as_str() == r.params["id"])?;
        Some((Response::ok(r.id, p).ok()?, vec![]))
    });
    setup(&fake);
    let config = Config {
        socket: Ok(fake.path().to_owned()),
        cache: None,
        backoff: vec![Duration::from_secs(1)],
        start_patience: Duration::from_secs(10),
        starter: Arc::new(|| Err(std::io::Error::other("fixture"))),
        binary: None,
    };
    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::theme::init(cx).unwrap();
        keys::bind(cx);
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
    wait(cx, |cx| {
        cx.update(|_, cx| Store::global(cx).unwrap().read(cx).inbox().is_some())
    });

    wait(cx, |cx| {
        cx.update(|_, cx| {
            Store::global(cx)
                .unwrap()
                .read(cx)
                .client()
                .has_snapshot(&Topic::Coverage)
        })
    });
    cx.update(|w, _| w.activate_window());
    cx.run_until_parked();
    (
        Rig {
            shell: root.unwrap(),
            fake,
            _dir: dir,
        },
        cx,
    )
}
impl Rig {
    fn requests(&self, method: &str) -> Vec<Request> {
        self.fake
            .received()
            .into_iter()
            .filter(|r| r.method == method)
            .collect()
    }
    fn send(&self, msg: Value) {
        self.fake.send(&encode_line(&msg).unwrap()).unwrap();
    }
}
const PERIOD: &str = if cfg!(target_os = "macos") {
    "cmd-."
} else {
    "ctrl-."
};
const SEARCH: &str = if cfg!(target_os = "macos") {
    "cmd-k"
} else {
    "ctrl-k"
};
const LOOKUP: &str = "agents.assistant";
fn empty(f: &FakeDaemon) {
    f.answer_with(LOOKUP, Response::ok(0, &json!({})).unwrap());
}

#[gpui::test]
fn discover_without_starting(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, empty);
    key(cx, PERIOD, true);
    assert!(cx.debug_bounds("ask-panel").is_none());
    key(cx, PERIOD, false);
    assert!(cx.debug_bounds("ask-panel").is_some());
    wait(cx, |_| !r.requests(LOOKUP).is_empty());
    key(cx, PERIOD, true);
    assert!(cx.debug_bounds("ask-panel").is_some());
    key(cx, "escape", false);
    assert!(cx.debug_bounds("ask-panel").is_none());
    click(cx, "ask-toggle");
    assert!(r.requests("agents.ask").is_empty());
}

const ID: &str = "ses_01JFN00000000000ASSISTANT1";
const TOPIC: &str = "agent:ses_01JFN00000000000ASSISTANT1";
const ASK: &str = "agents.ask";
const DETAILS: &str = "agents.ask_details";
fn entry(n: u64, kind: &str, text: &str) -> Value {
    json!({"n":n,"at":"2026-12-15T11:24:00Z","what":{"entry":kind,"text":text}})
}
fn head(state: &str) -> Value {
    json!({"id":ID,"role":"assistant","model":"claude-opus-5-5","started_at":"2026-12-15T11:20:00Z","state":{"state":state},"ran_ms":0})
}
fn session(f: &FakeDaemon, state: &str) {
    f.answer_with(LOOKUP, Response::ok(0, &json!({"session":ID})).unwrap());
    let snapshot = json!({"head":head(state),"entries":[entry(11,"words","The answer"),entry(9,"you","Question")],"next":"older-page"});
    f.handle("subscribe", move |r| {
        (r.params["topic"] == TOPIC).then(|| {
            (
                Response::ok(r.id, &json!({"topic":TOPIC,"seq":10,"snapshot":snapshot})).unwrap(),
                vec![],
            )
        })
    });
    details(f, json!([]));
}
fn details(f: &FakeDaemon, rows: Value) {
    f.answer_with(
        DETAILS,
        Response::ok(0, &json!({"session":ID,"details":rows})).unwrap(),
    );
}
fn citation(f: &FakeDaemon, c: Value) {
    details(
        f,
        json!([{"detail":"answer","n":11,"question_n":9,"citations":[c]}]),
    );
}
impl Rig {
    fn start(&self, cx: &mut VisualTestContext) {
        wait(cx, |cx| {
            self.shell
                .read_with(cx, |s, cx| s.inbox.read(cx).card().is_some())
        });
        click(cx, "ask-toggle");
        wait(cx, |cx| {
            self.panel(cx, |p, cx| p.blocked(cx).is_none() || p.pending.is_some())
        });
    }
    fn panel<T>(&self, cx: &mut VisualTestContext, f: impl FnOnce(&Panel, &App) -> T) -> T {
        self.shell
            .read_with(cx, |s, cx| f(s.ask.as_ref().unwrap(), cx))
    }
    fn type_question(&self, cx: &mut VisualTestContext) {
        cx.simulate_input("What changed?");
        cx.run_until_parked();
        assert_eq!(
            self.panel(cx, |p, cx| p.input.read(cx).value().to_string()),
            "What changed?"
        );
    }
    fn source(&self, cx: &mut VisualTestContext) {
        self.start(cx);
        wait(cx, |cx| cx.debug_bounds("ask-source-11-0").is_some());
        click(cx, "ask-source-11-0");
    }
}
#[gpui::test]
fn keep_selection_and_draft_until_explicitly_cleared(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        empty(f);
        f.silence(ASK)
    });
    r.start(cx);
    let selection = r.panel(cx, |p, _| p.chip.clone().unwrap().selection);
    assert!(matches!(
        selection,
        AskSelection::Proposal { revision: 1.., .. }
    ));
    r.type_question(cx);
    key(cx, PERIOD, false);
    assert!(!r.shell.read_with(cx, |s, _| s.ask_open()));
    key(cx, PERIOD, false);
    wait(cx, |cx| r.panel(cx, |p, cx| p.blocked(cx).is_none()));
    assert!(r.panel(cx, |p, _| p.chip.as_ref().unwrap().selection == selection));
    click(cx, "ask-clear");
    click(cx, "ask-submit");
    wait(cx, |_| !r.requests(ASK).is_empty());
    let a = &r.requests(ASK)[0].params;
    assert_eq!(
        a["turn"],
        json!({"turn":"question","text":"What changed?","selection":{"selection":"none"}})
    );
    assert!(a.get("expected_session").is_none());
}

fn check_shortcuts(r: &Rig, cx: &mut VisualTestContext) {
    cx.simulate_keystrokes(SEARCH);
    assert!(cx.debug_bounds("palette").is_some());
    cx.simulate_keystrokes("escape");
    assert!(cx.debug_bounds("palette").is_none());
    key(cx, PERIOD, false);
    assert!(!r.shell.read_with(cx, |s, _| s.ask_open()));
    key(cx, PERIOD, false);
    assert!(r.shell.read_with(cx, |s, _| s.ask_open()));
}

#[gpui::test]
fn clearing_search_context_keeps_the_editable_draft_and_shortcuts(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, empty);
    cx.simulate_resize(size(px(1024.), px(680.)));
    let inbox = r.shell.read_with(cx, |s, _| s.inbox.clone());
    let list = inbox.read_with(cx, |i, _| i.list_focus());
    cx.update(|w, cx| list.focus(w, cx));
    wait(cx, |cx| {
        r.shell.read_with(cx, |s, cx| s.ask_context(cx).is_some())
    });
    cx.simulate_keystrokes(SEARCH);
    assert!(cx.debug_bounds("palette").is_some());
    cx.simulate_input("PAY-42");
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_millis(200));
    wait(cx, |cx| cx.debug_bounds("palette-row-0").is_some());
    click(cx, "palette-ask");
    assert!(cx.debug_bounds("ask-clear").is_some());
    click(cx, "ask-clear");
    assert!(cx.debug_bounds("ask-clear").is_none());
    let input = r.panel(cx, |p, cx| p.input.focus_handle(cx));
    assert!(cx.update(|w, _| input.is_focused(w)));
    cx.simulate_keystrokes("end");
    cx.simulate_input("?");
    check_shortcuts(&r, cx);
    assert!(r.panel(cx, |p, cx| p.chip.is_none()
        && p.input.read(cx).value() == "PAY-42?"));
    assert!(r.requests(ASK).is_empty());
}

#[gpui::test]
fn keyboard_removal_returns_to_the_composer(cx: &mut TestAppContext) {
    // Without a receipt the control before the input is Clear context.
    // The deferral tests exercise both a visible Undo and a late arrival.
    let (r, cx) = rig(cx, |f| {
        empty(f);
        f.answer_with(
            "proposals.suggestion_deferral",
            Response::ok(0, &json!({})).unwrap(),
        );
    });
    r.start(cx);
    r.type_question(cx);
    assert!(cx.debug_bounds("ask-clear").is_some());
    assert!(cx.debug_bounds("defer-undo").is_none());
    key(cx, "shift-tab", false);
    key(cx, "enter", false);
    assert!(cx.debug_bounds("ask-clear").is_none());
    let input = r.panel(cx, |p, cx| p.input.focus_handle(cx));
    assert!(cx.update(|w, _| input.is_focused(w)));
    key(cx, PERIOD, false);
    assert!(!r.shell.read_with(cx, |s, _| s.ask_open()));
    assert!(r.requests(ASK).is_empty());
    assert!(r.requests("proposals.undo_defer").is_empty());
}

#[gpui::test]
fn unavailable_keeps_the_question_without_naming_a_bridge(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        empty(f);
        f.answer_with(
            ASK,
            Response::error(0, ApiError::new(ApiErrorCode::Unavailable, "private")),
        );
    });
    r.start(cx);
    r.type_question(cx);
    click(cx, "ask-clear");
    click(cx, "ask-submit");
    wait(cx, |cx| r.panel(cx, |p, _| p.error.is_some()));
    assert_eq!(
        r.panel(cx, |p, _| p.error),
        Some("Ask is unavailable right now.")
    );
    assert!(r.panel(cx, |p, cx| p.pending.is_none()
        && p.input.read(cx).value() == "What changed?"));
    key(cx, "enter", true);
    check_shortcuts(&r, cx);
    let calls = r.requests(ASK);
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].params["turn"]["selection"],
        json!({"selection":"none"})
    );
}

#[gpui::test]
fn send_retains_panel_keys_and_a_late_receipt_leaves_search_alone(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        session(f, "idle");
        f.silence(ASK);
    });
    r.start(cx);
    r.type_question(cx);
    click(cx, "ask-submit");
    wait(cx, |_| r.requests(ASK).len() == 1);
    key(cx, "enter", true);
    assert!(cx.update(|w, _| w.context_stack().iter().any(|c| c.contains("AskPanel"))));
    cx.simulate_keystrokes(SEARCH);
    assert!(cx.debug_bounds("palette").is_some());
    let focus = cx.update(|w, cx| w.focused(cx).unwrap());
    let call = &r.requests(ASK)[0];
    r.send(json!({"id":call.id,"result":{"session":ID,"entry":entry(12,"you","What changed?")}}));
    wait(cx, |cx| r.panel(cx, |p, _| p.pending.is_none()));
    assert!(cx.update(|w, _| focus.is_focused(w)));
    cx.simulate_keystrokes("escape");
    key(cx, PERIOD, false);
    assert!(!r.shell.read_with(cx, |s, _| s.ask_open()));
    assert_eq!(r.requests(ASK).len(), 1);
}

#[gpui::test]
fn late_refusal_preserves_focus_outside_the_docked_panel(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        empty(f);
        f.silence(ASK);
    });
    r.start(cx);
    r.type_question(cx);
    key(cx, "enter", false);
    wait(cx, |_| r.requests(ASK).len() == 1);
    let list = r.shell.read_with(cx, |s, cx| s.inbox.read(cx).list_focus());
    cx.update(|w, cx| list.focus(w, cx));
    r.send(json!(Response::error(
        r.requests(ASK)[0].id,
        ApiError::new(ApiErrorCode::Unavailable, "private")
    )));
    wait(cx, |cx| r.panel(cx, |p, _| p.error.is_some()));
    assert!(cx.update(|w, _| list.is_focused(w)));
    assert!(r.panel(cx, |p, cx| p.input.read(cx).value() == "What changed?"));
    assert_eq!(r.requests(ASK).len(), 1);
}

#[gpui::test]
fn unavailable_after_loss_keeps_shortcuts_and_the_exact_frozen_turn(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        session(f, "idle");
        f.silence(ASK);
    });
    lose_question(&r, cx);
    let original = r.requests(ASK)[0].params.clone();
    r.fake.answer_with(
        ASK,
        Response::error(0, ApiError::new(ApiErrorCode::Unavailable, "private")),
    );
    cx.executor().advance_clock(Duration::from_secs(2));
    wait(cx, |cx| r.panel(cx, |p, cx| p.read.current(cx).is_some()));
    check_shortcuts(&r, cx);
    wait(cx, |cx| r.panel(cx, |p, cx| p.read.current(cx).is_some()));
    assert_eq!(r.requests(ASK).len(), 1);
    click(cx, "ask-submit");
    wait(cx, |cx| r.panel(cx, |p, _| p.error.is_some() && !p.sending));
    assert_eq!(
        r.panel(cx, |p, _| p.error),
        Some("Ask is unavailable right now. Delivery is still uncertain.")
    );
    key(cx, "enter", true);
    check_shortcuts(&r, cx);
    assert!(cx.debug_bounds("ask-discard").is_some());
    assert_eq!(r.panel(cx, |p, _| json!(p.pending)), original);
    assert!(r.panel(cx, |p, cx| p.input.read(cx).value() == "What changed?"));
    let calls = r.requests(ASK);
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[1].params, original);
}
#[gpui::test]
fn only_an_explicit_turn_uses_the_exact_revision_and_session(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        session(f, "idle");
        f.silence(ASK)
    });
    r.start(cx);
    let expected = r
        .shell
        .read_with(cx, |s, cx| s.ask_context(cx).unwrap().selection);
    r.type_question(cx);
    key(cx, "enter", true);
    assert!(!r.panel(cx, |p, _| p.sending));
    key(cx, "enter", false);
    wait(cx, |_| !r.requests(ASK).is_empty());
    click(cx, "ask-submit");
    let calls = r.requests(ASK);
    assert_eq!(calls.len(), 1);
    let req: Ask = serde_json::from_value(calls[0].params.clone()).unwrap();
    assert_eq!(req.expected_session.unwrap().as_str(), ID);
    assert_eq!(
        req.turn,
        AskTurn::Question {
            text: "What changed?".into(),
            selection: expected
        }
    );
    assert!(r.requests("agents.message").is_empty());
}
#[gpui::test]
fn unavailable_and_read_only_do_not_send(cx: &mut TestAppContext) {
    for legacy in [true, false] {
        let (r, cx) = rig(cx, |f| {
            if legacy {
                f.answer_with(
                    LOOKUP,
                    Response::error(0, ApiError::new(ApiErrorCode::UnknownMethod, "old")),
                )
            } else {
                empty(f);
                f.set_hello(
                    Response::ok(
                        1,
                        &json!({"daemon_version":"0.9.0","api_version":1,"capabilities":["read"]}),
                    )
                    .unwrap(),
                )
            }
        });
        click(cx, "ask-toggle");
        wait(cx, |cx| {
            r.panel(cx, |p, _| p.read.discovered || p.read.error.is_some())
        });
        r.type_question(cx);
        key(cx, "enter", false);
        click(cx, "ask-submit");
        assert!(!r.panel(cx, |p, _| p.sending));
        assert!(r.requests(ASK).is_empty());
    }
}
#[gpui::test]
fn old_page_overlaps_stream_without_replacing_it(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        session(f, "working");
        f.silence("agents.transcript")
    });
    r.start(cx);
    click(cx, "ask-older");
    wait(cx, |_| !r.requests("agents.transcript").is_empty());
    let q = &r.requests("agents.transcript")[0];
    assert_eq!(
        q.params,
        json!({"session":ID,"before":"older-page","limit":50})
    );
    r.send(json!({"topic":TOPIC,"seq":11,"data":{"change":"entry","entry":entry(11,"words","Newest")}}));
    r.send(json!({"id":q.id,"result":{"entries":[entry(11,"words","Stale"),entry(8,"words","First")]}}));
    wait(cx, |cx| r.panel(cx, |p, _| !p.read.paging));
    r.panel(cx, |p, cx| {
        let e = &p.read.current(cx).unwrap().entries;
        assert_eq!(e.iter().map(|e| e.n).collect::<Vec<_>>(), [8, 9, 11]);
        assert!(matches!(&e[2].what,EntryWhat::Words{text} if text=="Newest"));
    });
    citation(
        &r.fake,
        json!({"citation":"workstream","id":"ws_01JFW000000000000000CHK231"}),
    );
    r.send(json!({"topic":TOPIC,"seq":12,"data":{"change":"head","session":head("idle")}}));
    wait(cx, |cx| cx.debug_bounds("ask-source-11-0").is_some());
}
fn event() -> Value {
    serde_json::from_str::<Value>(include_str!(
        "../../../../fixtures/local_api/methods/events.get.json"
    ))
    .unwrap()["response"]["result"]
        .take()
}
fn with_event(f: &FakeDaemon) {
    session(f, "idle");
    citation(
        f,
        json!({"citation":"event","bridge":"slack","id":event()["event"]["id"],"revision":1}),
    );
}
#[gpui::test]
fn open_only_the_exact_event_and_never_a_raw_link(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        with_event(f);
        let mut data = event();
        data["event"]["text"] = json!("abc\u{202e}test");
        f.answer_with("events.get", Response::ok(0, &data).unwrap())
    });
    r.source(cx);
    wait(cx, |cx| cx.debug_bounds("ask-event").is_some());
    let calls = r.requests("events.get");
    assert_eq!(
        calls[0].params,
        json!({"bridge":"slack","id":event()["event"]["id"],"revision":1})
    );
    r.panel(cx, |p, _| {
        let text = p.evidence.as_ref().unwrap();
        assert!(text.contains("abc") && !text.contains('\u{202e}') && !text.contains("https://"))
    });
    click(cx, "ask-back");
    assert!(r.requests(ASK).is_empty());
}

#[gpui::test]
fn disconnected_first_turn_can_only_retry_the_original_question(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        empty(f);
        f.silence(ASK)
    });
    lose_question(&r, cx);
    session(&r.fake, "idle");
    cx.executor().advance_clock(Duration::from_secs(2));
    wait(cx, |cx| r.panel(cx, |p, cx| p.read.current(cx).is_some()));
    key(cx, "enter", true);
    assert_eq!(r.requests(ASK).len(), 1);
    let (visit, key) = r.panel(cx, |p, _| {
        (p.visit, p.pending.as_ref().unwrap().key.clone())
    });
    click(cx, "ask-submit");
    wait(cx, |_| r.requests(ASK).len() == 2);
    assert!(cx.debug_bounds("ask-discard").is_none());
    // A handler captured before the retry cannot discard a receipt in flight.
    r.shell
        .update_in(cx, |s, w, cx| s.ask_discard(visit, &key, w, cx));
    assert!(r.panel(cx, |p, _| p.sending && p.pending.is_some()));
    let calls = r.requests(ASK);
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].params, calls[1].params);
    r.send(
        json!({"id":calls[1].id,"result":{"session":ID,"entry":entry(9,"you","What changed?")}}),
    );
    wait(cx, |cx| r.panel(cx, |p, _| p.pending.is_none()));
    assert!(r.panel(cx, |p, cx| p.input.read(cx).value().is_empty()));
}
#[gpui::test]
fn a_refusal_keeps_text_a_foreign_receipt_never_clears_it(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        session(f, "idle");
        f.answer_with(
            ASK,
            Response::error(0, ApiError::new(ApiErrorCode::Conflict, "private")),
        )
    });
    r.start(cx);
    r.type_question(cx);
    click(cx, "ask-submit");
    wait(cx, |cx| {
        r.panel(cx, |p, _| p.error.is_some() && p.pending.is_none())
    });
    r.fake.answer_with(
        ASK,
        Response::ok(
            0,
            &json!({"session":ID,"entry":entry(12,"you","Another question")}),
        )
        .unwrap(),
    );
    click(cx, "ask-submit");
    wait(cx, |cx| {
        r.panel(cx, |p, _| !p.sending && p.pending.is_some())
    });
    let calls = r.requests(ASK);
    assert_eq!(calls.len(), 2);
    assert_ne!(calls[0].params["key"], calls[1].params["key"]);
    assert_eq!(
        r.panel(cx, |p, cx| p.input.read(cx).value().to_string()),
        "What changed?"
    );
}
#[gpui::test]
fn event_mismatch_deletion_or_refusal_never_shows_a_body(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, with_event);
    r.start(cx);
    wait(cx, |cx| cx.debug_bounds("ask-source-11-0").is_some());
    for change in ["bridge", "id", "revision", "deleted", "error"] {
        let mut data = event();
        match change {
            "bridge" => data["bridge"] = json!("gitlab"),
            "id" => data["event"]["id"] = json!("slack:msg:other"),
            "revision" => data["revision"] = json!(2),
            "deleted" => data["event"]["deleted"] = json!(true),
            _ => {}
        }
        r.fake.answer_with(
            "events.get",
            if change == "error" {
                Response::error(0, ApiError::new(ApiErrorCode::NotFound, "private"))
            } else {
                Response::ok(0, &data).unwrap()
            },
        );
        click(cx, "ask-source-11-0");
        wait(cx, |cx| r.panel(cx, |p, _| p.error.is_some()));
        assert!(r.panel(cx, |p, _| p.evidence.is_none()));
    }
    assert_eq!(r.requests("events.get").len(), 5);
}
#[gpui::test]
fn no_late_navigation_and_no_unverified_link_after_a_replacement(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        with_event(f);
        f.silence("events.get")
    });
    r.source(cx);
    wait(cx, |_| !r.requests("events.get").is_empty());
    r.fake.silence(DETAILS);
    r.send(json!({"topic":TOPIC,"seq":11,"data":{"change":"entry","entry":entry(12,"you","Follow-up")}}));
    r.send(json!({"topic":TOPIC,"seq":12,"data":{"change":"entry","entry":entry(11,"words","Replacement")}}));
    wait(cx, |cx| {
        cx.update(|_, cx| {
            Store::global(cx)
                .unwrap()
                .read(cx)
                .client()
                .seq(&Topic::Agent(ID.parse().unwrap()))
                == Some(12)
        })
    });
    r.send(json!({"id":r.requests("events.get")[0].id,"result":event()}));
    wait(cx, |cx| r.panel(cx, |p, _| p.error.is_some()));
    assert!(r.panel(cx, |p, _| p.evidence.is_none()
        && p.citations(11).is_empty()));
}
#[gpui::test]
fn explicit_stop_for_the_working_assistant_never_sends_the_draft(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        session(f, "working");
        f.silence("agents.stop")
    });
    r.start(cx);
    r.type_question(cx);
    key(cx, "enter", false);
    assert!(r.requests("agents.stop").is_empty());
    click(cx, "ask-submit");
    click(cx, "ask-submit");
    wait(cx, |_| !r.requests("agents.stop").is_empty());
    let calls = r.requests("agents.stop");
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].params, json!({"session":ID}));
    assert!(r.requests(ASK).is_empty());
}
#[gpui::test]
fn a_stale_chip_cannot_send_and_a_busy_decision_cannot_be_interrupted(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, empty);
    r.start(cx);
    r.type_question(cx);
    let inbox = r.shell.read_with(cx, |s, _| s.inbox.clone());
    let next = "prop_01JFP000000000000000000001";
    inbox.update(cx, |i, cx| i.select(next.parse().unwrap(), cx));
    wait(cx, |cx| {
        inbox.read_with(cx, |i, cx| {
            i.card()
                .is_some_and(|c| c.read(cx).proposal().brief.id.as_str() == next)
        })
    });
    key(cx, "enter", false);
    click(cx, "ask-submit");
    assert!(r.requests(ASK).is_empty());
    click(cx, "ask-toggle");
    let card = inbox.read_with(cx, |i, _| i.card().unwrap().clone());
    card.update(cx, |c, cx| c.set_busy(true, cx));
    key(cx, PERIOD, false);
    assert!(!r.shell.read_with(cx, |s, _| s.ask_open()));
}
#[gpui::test]
fn workstream_citation_and_next_context_are_the_exact_returned_id(cx: &mut TestAppContext) {
    let id = "ws_01JFW0000000000000000PAY42";
    let (r, cx) = rig(cx, |f| {
        session(f, "idle");
        citation(f, json!({"citation":"workstream","id":id}))
    });
    r.source(cx);
    wait(cx, |cx| {
        r.shell.read_with(cx, |s, cx| {
            s.streams.as_ref().is_some_and(|v| v.read(cx).fresh(cx))
        })
    });
    assert!(!r.shell.read_with(cx, |s, _| s.ask_open()));
    click(cx, "ask-toggle");
    assert!(r.panel(cx,|p,_|matches!(&p.chip.as_ref().unwrap().selection,AskSelection::Workstream{id:w} if w.as_str()==id)));
    assert!(r.requests(ASK).is_empty());
}
#[gpui::test]
fn duplicate_details_fail_closed_and_older_lookups_are_inert(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        session(f, "idle");
        f.silence(LOOKUP)
    });
    click(cx, "ask-toggle");
    wait(cx, |_| !r.requests(LOOKUP).is_empty());
    click(cx, "ask-toggle");
    let a = json!({"detail":"answer","n":11,"question_n":9});
    details(&r.fake, json!([a, a]));
    r.fake.speak(LOOKUP);
    click(cx, "ask-toggle");
    wait(cx, |cx| r.panel(cx, |p, _| p.read.error.is_some()));
    r.send(json!({"id":r.requests(LOOKUP)[0].id,"result":{}}));
    r.send(json!({"topic":TOPIC,"seq":11,"data":{"change":"entry","entry":entry(12,"you","Follow-up")}}));
    wait(cx, |cx| {
        r.panel(cx, |p, cx| {
            p.read.current(cx).is_some_and(|s| s.entries.len() == 3)
        })
    });
    assert!(r.panel(cx, |p, cx| p.blocked(cx).is_some()
        && p.read.details.is_empty()));
}

#[gpui::test]
fn a_gap_disarms_submission_until_a_new_assistant_snapshot(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| session(f, "idle"));
    r.start(cx);
    r.type_question(cx);
    // Handlers take priority over silence. Hold the replacement snapshot.
    r.fake.handle("subscribe", |_| None);
    r.fake.silence("subscribe");
    r.send(json!({"topic":TOPIC,"seq":12,"data":{"change":"entry","entry":entry(12,"words","Missed")}}));
    wait(cx, |cx| r.panel(cx, |p, cx| p.read.current(cx).is_none()));
    key(cx, "enter", false);
    click(cx, "ask-submit");
    assert!(r.requests(ASK).is_empty());
    assert_eq!(
        r.panel(cx, |p, cx| p.input.read(cx).value().to_string()),
        "What changed?"
    );
}

#[gpui::test]
fn narrow_overlay_does_not_resize_inbox_and_restores_focus(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, empty);
    cx.simulate_resize(size(px(1024.), px(680.)));
    cx.run_until_parked();
    let old = cx.update(|w, cx| w.focused(cx));
    let before = cx.debug_bounds("inbox-title").unwrap();
    key(cx, PERIOD, false);
    assert_eq!(cx.debug_bounds("inbox-title").unwrap(), before);
    let panel = cx.debug_bounds("ask-panel").unwrap();
    assert_eq!(panel.size.width, px(360.));
    assert!(panel.contains(&cx.debug_bounds("ask-submit").unwrap().center()));
    key(cx, "escape", false);
    assert!(old.is_some() && cx.update(|w, cx| w.focused(cx) == old));
    cx.deactivate_window();
    key(cx, PERIOD, false);
    assert!(!r.shell.read_with(cx, |s, _| s.ask_open()));
}
#[gpui::test]
fn a_proposal_link_checks_the_revision_and_never_approves(cx: &mut TestAppContext) {
    let id = "prop_01JFP000000000000000000001";
    let (r, cx) = rig(cx, |f| {
        session(f, "idle");
        citation(f, json!({"citation":"proposal","id":id,"revision":2}))
    });
    r.source(cx);
    wait(cx, |cx| r.panel(cx, |p, _| p.error.is_some()));
    assert!(r.shell.read_with(cx, |s, _| s.ask_open()));
    click(cx, "ask-toggle");
    citation(&r.fake, json!({"citation":"proposal","id":id,"revision":1}));
    r.source(cx);
    wait(cx, |cx| {
        r.shell.read_with(cx, |s, cx| {
            !s.ask_open()
                && s.inbox
                    .read(cx)
                    .selected()
                    .is_some_and(|row| row.as_str() == id)
        })
    });
    assert!(r.requests("proposals.approve").is_empty() && r.requests(ASK).is_empty());
}
#[gpui::test]
fn the_first_receipt_subscribes_and_never_submits_a_second_time(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        session(f, "idle");
        empty(f);
        f.answer_with(
            ASK,
            Response::ok(0, &json!({"session":ID,"entry":entry(9,"you","Question")})).unwrap(),
        );
    });
    r.start(cx);
    cx.simulate_input("Question");
    key(cx, "enter", false);
    wait(cx, |cx| {
        r.panel(cx, |p, cx| {
            p.read.current(cx).is_some() && p.pending.is_none()
        })
    });
    key(cx, "enter", true);
    assert_eq!(r.requests(ASK).len(), 1);
    assert!(r.panel(cx, |p, cx| p.input.read(cx).value().is_empty()));
    assert_eq!(r.requests(LOOKUP).len(), 1);
}
#[gpui::test]
fn entering_agents_releases_the_slot_and_preserves_the_question(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| session(f, "idle"));
    r.start(cx);
    r.type_question(cx);
    r.shell.update_in(cx, |s, w, cx| s.go(Place::Agents, w, cx));
    cx.run_until_parked();
    key(cx, PERIOD, false);
    assert!(r.panel(cx, |p, cx| !p.open
        && p.read.session.is_none()
        && !p.input.read(cx).value().is_empty()));
    assert_eq!(r.requests(LOOKUP).len(), 1);
}

fn lose_question(r: &Rig, cx: &mut VisualTestContext) {
    r.start(cx);
    r.type_question(cx);
    key(cx, "enter", false);
    wait(cx, |_| r.requests(ASK).len() == 1);
    assert!(cx.debug_bounds("ask-discard").is_none());
    r.fake.hang_up();
    wait(cx, |cx| {
        r.panel(cx, |p, _| p.read.connection.is_none() && !p.sending)
    });
}

#[gpui::test]
fn a_refused_retry_can_be_left_after_reopening_without_resending(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        session(f, "idle");
        f.silence(ASK)
    });
    lose_question(&r, cx);
    r.fake.answer_with(
        ASK,
        Response::error(
            0,
            ApiError::new(ApiErrorCode::Conflict, "selection changed"),
        ),
    );
    cx.executor().advance_clock(Duration::from_secs(2));
    wait(cx, |cx| r.panel(cx, |p, cx| p.read.current(cx).is_some()));
    click(cx, "ask-submit");
    wait(cx, |cx| {
        r.requests(ASK).len() == 2 && r.panel(cx, |p, _| !p.sending)
    });
    assert_eq!(r.requests(ASK)[0].params, r.requests(ASK)[1].params);
    assert!(r.panel(cx, |p, _| p.error.is_some()));
    key(cx, PERIOD, false);
    key(cx, PERIOD, false);
    wait(cx, |cx| r.panel(cx, |p, cx| p.read.current(cx).is_some()));
    assert!(r.panel(cx, |p, cx| p.pending.is_some()
        && p.input.read(cx).value() == "What changed?"));
    assert_eq!(r.requests(ASK).len(), 2);
    click(cx, "ask-discard");
    assert!(r.panel(cx, |p, cx| p.pending.is_none()
        && p.input.read(cx).value().is_empty()));
    let input = r.panel(cx, |p, cx| p.input.focus_handle(cx));
    assert!(cx.update(|w, _| input.is_focused(w)));
    key(cx, "enter", true);
    key(cx, "enter", false);
    assert_eq!(r.requests(ASK).len(), 2);
    cx.simulate_input("A fresh question");
    assert!(r.panel(cx, |p, cx| p.input.read(cx).value() == "A fresh question"));
    key(cx, "enter", false);
    wait(cx, |_| r.requests(ASK).len() == 3);
    let calls = r.requests(ASK);
    assert_ne!(calls[0].params["key"], calls[2].params["key"]);
    assert_eq!(calls[2].params["turn"]["text"], "A fresh question");
}

#[gpui::test]
fn a_changed_session_allows_leaving_but_not_replaying_the_question(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        session(f, "idle");
        f.silence(ASK)
    });
    cx.simulate_resize(size(px(1024.), px(680.)));
    lose_question(&r, cx);
    empty(&r.fake);
    cx.executor().advance_clock(Duration::from_secs(2));
    wait(cx, |cx| {
        r.panel(cx, |p, _| p.read.discovered && p.read.session.is_none())
    });
    click(cx, "ask-submit");
    assert_eq!(r.requests(ASK).len(), 1);
    assert!(cx.debug_bounds("ask-discard").is_some());
    for _ in 0..50 {
        if cx.update(|w, _| w.context_stack().iter().any(|c| c.contains("AskDiscard"))) {
            break;
        }
        key(cx, "tab", false);
    }
    assert!(cx.update(|w, _| w.context_stack().iter().any(|c| c.contains("AskDiscard"))));
    key(cx, "enter", true);
    key(cx, "space", true);
    assert!(r.panel(cx, |p, cx| p.pending.is_some()
        && p.input.read(cx).value() == "What changed?"));
    key(cx, "enter", false);
    assert!(r.panel(cx, |p, cx| p.pending.is_none()
        && p.input.read(cx).value().is_empty()));
    assert_eq!(r.requests(ASK).len(), 1);
}

#[path = "deferrals/tests.rs"]
mod deferrals;
#[path = "walkthrough_tests.rs"]
mod walkthrough;
