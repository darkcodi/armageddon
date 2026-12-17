//! Drive the real Shell and Inbox through the private socket.
use super::*;

const PERMISSION: &str = "agents.answer_permission";
const QUESTION: &str = "agents.answer_question";

fn permission() -> Value {
    golden("topics/inbox.json")["response"]["result"]["snapshot"]["asks"][0].take()
}

fn question() -> Value {
    golden("objects/asks.json")
        .as_array()
        .unwrap()
        .iter()
        .find(|row| {
            row["what"]["ask"] == "question"
                && row["state"]["state"] == "waiting"
                && row["id"].as_str().unwrap().ends_with("ROUNDING1")
        })
        .unwrap()
        .clone()
}

fn earlier_question() -> Value {
    let mut q = question();
    q["asked_at"] = json!("2026-12-15T11:20:00Z");
    q
}

fn removal(mut a: Value) -> Value {
    a["state"] = json!({"state":"withdrawn","at":"2026-12-15T11:27:00Z"});
    a["needs_you"] = json!(false);
    json!({"change":"ask_removed","ask":a})
}

fn focus(n: u32) -> Value {
    let mut summary = serde_json::to_value(cards().api.inbox.unwrap().summary).unwrap();
    summary["focus"] =
        json!({"started_at":"2026-12-15T11:23:00Z","until":"2026-12-15T15:56:00Z","held":n});
    json!({"change":"summary","summary":summary})
}

fn serve_asks(f: &FakeDaemon, asks: Vec<Value>) {
    f.handle("subscribe", move |r| {
        if r.params["topic"] != "inbox" {
            return None;
        }
        let mut result = golden("topics/inbox.json")["response"]["result"].take();
        let snapshot = &mut result["snapshot"];
        snapshot["rows"] = json!([]);
        snapshot["asks"] = json!(asks);
        snapshot["needs_you"] = json!(asks.len());
        snapshot["behind"] = json!([]);
        Some((Response::ok(r.id, &result).ok()?, vec![]))
    });
}

fn only(
    cx: &mut TestAppContext,
    asks: Vec<Value>,
    setup: impl FnOnce(&FakeDaemon),
) -> (Rig, &mut VisualTestContext) {
    let (rig, cx) = live(
        |_| {},
        |f| {
            serve_asks(f, asks);
            f.silence(PERMISSION);
            f.silence(QUESTION);
            setup(f);
        },
        Duration::from_millis(250),
        cx,
    );
    until(cx, &[], |cx| cx.debug_bounds("open-session").is_some());
    (rig, cx)
}

fn press(cx: &mut VisualTestContext, id: &'static str) {
    let b = cx
        .debug_bounds(id)
        .unwrap_or_else(|| panic!("missing {id}"));
    cx.simulate_click(b.center(), Default::default());
    cx.run_until_parked();
}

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

fn expect(rig: &Rig, method: &str, params: Value) {
    assert!(rig.fake.wait_for(method, 1));
    let sent = rig.sent(method);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].params, params);
    assert!(rig.sent("proposals.get").is_empty());
}

fn decide(cx: &mut TestAppContext, buttons: &[&'static str], choice: Value) {
    let ask = permission();
    let (rig, cx) = only(cx, vec![ask.clone()], |_| {});
    for &button in buttons {
        press(cx, button);
    }
    if let Some(text) = choice["words"].as_str() {
        cx.simulate_input(text);
        assert!(rig.sent(PERMISSION).is_empty());
        press(cx, "ask-submit");
    }
    assert!(cx.debug_bounds("ask-busy").is_some());
    expect(&rig, PERMISSION, json!({"ask":ask["id"],"choice":choice}));
}

#[gpui::test]
fn allow_once_is_never_a_rule(cx: &mut TestAppContext) {
    decide(
        cx,
        &["allow-once", "allow-once"],
        json!({"choice":"allow_once"}),
    );
}

#[gpui::test]
fn always_allow_is_a_separate_press(cx: &mut TestAppContext) {
    decide(
        cx,
        &["permission-menu", "allow-always"],
        json!({"choice":"always_allow"}),
    );
}

#[gpui::test]
fn deny_sends_no_explanation(cx: &mut TestAppContext) {
    decide(cx, &["deny"], json!({"choice":"deny"}));
}

#[gpui::test]
fn explain_sends_only_the_typed_words(cx: &mut TestAppContext) {
    decide(
        cx,
        &["permission-menu", "deny-explain"],
        json!({"choice":"deny_and_explain","words":"again j k r a x"}),
    );
}

#[gpui::test]
fn a_suggested_answer_by_keyboard(cx: &mut TestAppContext) {
    let q = question();
    let (rig, cx) = only(cx, vec![q.clone()], |_| {});
    cx.simulate_keystrokes("a e d shift-d r x c space");
    assert!(rig.sent(QUESTION).is_empty());
    cx.simulate_keystrokes("enter tab tab tab");
    enter(cx);
    assert!(cx.debug_bounds("ask-busy").is_some());
    expect(
        &rig,
        QUESTION,
        json!({"ask":q["id"],"answer":{"answer":"choice","index":1}}),
    );
}

#[gpui::test]
fn later_moves_locally_even_at_the_end(cx: &mut TestAppContext) {
    let (rig, cx) = only(cx, vec![earlier_question(), permission()], |_| {});
    cx.simulate_keystrokes("j");
    press(cx, "later");
    assert!(cx.debug_bounds("allow-once").is_some());
    cx.simulate_keystrokes("j");
    assert!(cx.debug_bounds("choice-0").is_some());
    assert!(rig.sent(QUESTION).is_empty());
}

#[gpui::test]
fn focus_keeps_an_answer_and_never_sends_it(cx: &mut TestAppContext) {
    let q = question();
    let (rig, cx) = only(cx, vec![q.clone(), permission()], |_| {});
    press(cx, "write-answer");
    cx.simulate_input("again j k a d e x c");
    rig.push(focus(2), cx);
    assert!(cx.debug_bounds("held").is_some());
    assert!(cx.debug_bounds("ask-submit").is_some());
    cx.simulate_input(" go");
    assert!(rig.sent(QUESTION).is_empty());
    press(cx, "ask-submit");
    expect(
        &rig,
        QUESTION,
        json!({"ask":q["id"],"answer":{"answer":"words","text":"again j k a d e x c go"}}),
    );
}

#[gpui::test]
fn held_until_revealed_then_behind_on_removal(cx: &mut TestAppContext) {
    let q = question();
    let (rig, cx) = only(cx, vec![q.clone()], |_| {});
    rig.push(focus(1), cx);
    assert!(cx.debug_bounds("open-session").is_none());
    let view = rig.inbox(cx);
    assert_eq!(view.read_with(cx, |v, cx| v.showing(cx)), Shows::List);
    press(cx, "held");
    assert!(cx.debug_bounds("choice-0").is_some());
    assert!(rig.sent(QUESTION).is_empty());
    press(cx, "write-answer");
    cx.simulate_input("again");
    rig.push(removal(q), cx);
    rig.push(
        json!({"change":"summary","summary":cards().api.inbox.unwrap().summary}),
        cx,
    );
    assert!(cx.debug_bounds("ask-submit").is_none());
    assert!(rig.sent(QUESTION).is_empty());
    assert!(rig.sent("proposals.save_draft").is_empty());
    assert_eq!(view.read_with(cx, |v, cx| v.showing(cx)), Shows::Behind);
}

#[gpui::test]
fn answer_before_removal_is_busy_until_the_push(cx: &mut TestAppContext) {
    let (rig, cx) = only(cx, vec![permission()], |f| {
        let response = golden("methods/agents.answer_permission.json")["response"].take();
        f.answer_with(PERMISSION, serde_json::from_value(response).unwrap());
    });
    press(cx, "deny");
    assert!(rig.fake.wait_for(PERMISSION, 1));
    rig.push(json!({"change":"ask","ask":permission()}), cx);
    assert!(cx.debug_bounds("ask-busy").is_some());
    rig.push(removal(permission()), cx);
    assert_eq!(
        rig.inbox(cx).read_with(cx, |i, cx| i.showing(cx)),
        Shows::Quiet
    );
}

#[gpui::test]
fn a_competing_answer_and_late_refusal_never_touch_the_next_ask(cx: &mut TestAppContext) {
    let (rig, cx) = only(cx, vec![earlier_question(), permission()], |_| {});
    press(cx, "deny");
    assert!(rig.fake.wait_for(PERMISSION, 1));
    let old = rig.sent(PERMISSION)[0].id;
    rig.push(removal(permission()), cx);
    rig.fake
        .send(
            &encode_line(&json!({"id":old,"error":{"code":"conflict","message":"late"}})).unwrap(),
        )
        .unwrap();
    rig.push(json!({"change":"ask","ask":question()}), cx);
    assert!(cx.debug_bounds("field-problem").is_none());
    assert!(cx.debug_bounds("ask-busy").is_none());
    press(cx, "choice-0");
    expect(
        &rig,
        QUESTION,
        json!({"ask":question()["id"],"answer":{"answer":"choice","index":0}}),
    );
}

#[gpui::test]
fn a_refused_permission_stays_on_its_card_and_can_be_retried(cx: &mut TestAppContext) {
    let (rig, cx) = only(cx, vec![permission()], |f| {
        f.answer_with(
            PERMISSION,
            serde_json::from_value(
                json!({"id":0,"error":{"code":"conflict","message":"too late"}}),
            )
            .unwrap(),
        );
    });
    press(cx, "deny");
    until(cx, &[], |cx| cx.debug_bounds("field-problem").is_some());
    assert!(cx.debug_bounds("ask-busy").is_none());
    press(cx, "allow-once");
    assert!(rig.fake.wait_for(PERMISSION, 2));
    assert_eq!(
        rig.sent(PERMISSION)[1].params["choice"]["choice"],
        "allow_once"
    );
}

#[gpui::test]
fn read_only_can_see_the_call_but_never_allow_it(cx: &mut TestAppContext) {
    let (rig, cx) = only(cx, vec![permission()], |f| {
        let mut hello = golden("methods/hello.json")["response"].take();
        hello["result"]["capabilities"] = json!(["read"]);
        f.set_hello(serde_json::from_value(hello).unwrap());
    });
    assert!(cx.debug_bounds("permission-call").is_some());
    press(cx, "allow-once");
    press(cx, "deny");
    assert!(cx.debug_bounds("ask-busy").is_none());
    assert!(rig.sent(PERMISSION).is_empty());
}

#[gpui::test]
fn open_the_same_session_without_answering_twice(cx: &mut TestAppContext) {
    let (rig, cx) = only(cx, vec![permission()], |_| {});
    press(cx, "allow-once");
    assert!(rig.fake.wait_for(PERMISSION, 1));
    press(cx, "open-session");
    until(cx, &[], |cx| {
        cx.debug_bounds("session-menu").is_some() && cx.debug_bounds("deny").is_some()
    });
    assert_eq!(
        rig.sent("agents.get")[0].params["session"],
        permission()["session"]
    );
    assert!(cx.debug_bounds("ask-busy").is_some());
    press(cx, "deny");
    cx.simulate_keystrokes("g i");
    until(cx, &[], |cx| cx.debug_bounds("open-session").is_some());
    press(cx, "deny");
    expect(
        &rig,
        PERMISSION,
        json!({"ask":permission()["id"],"choice":{"choice":"allow_once"}}),
    );
}

#[gpui::test]
fn a_gap_or_a_disconnect_disables_a_stale_bar(cx: &mut TestAppContext) {
    let (rig, cx) = only(cx, vec![permission()], |_| {});
    let view = rig.inbox(cx);
    let old = view.read_with(cx, |v, _| v.ask.clone().unwrap());
    rig.fake.handle("subscribe", |_| None);
    rig.fake.silence("subscribe");
    rig.fake
        .send(
            &encode_line(&json!({"topic":"inbox","seq":5122,"data":removal(permission())}))
                .unwrap(),
        )
        .unwrap();
    until(cx, &[], |cx| {
        cx.update(|_, cx| {
            !Store::global(cx)
                .unwrap()
                .read(cx)
                .client()
                .has_snapshot(&Topic::Inbox)
        })
    });
    press(cx, "allow-once");
    assert!(cx.debug_bounds("ask-busy").is_none());
    rig.fake.hang_up();
    until(cx, &[], |cx| {
        cx.update(|_, cx| Store::global(cx).unwrap().read(cx).client().offline())
    });
    press(cx, "deny");
    assert!(rig.sent(PERMISSION).is_empty());
    serve_asks(&rig.fake, vec![permission()]);
    rig.fake.speak("subscribe");
    cx.executor().advance_clock(Duration::from_millis(250));
    until(cx, &[], |cx| {
        view.read_with(cx, |v, _| v.ask.as_ref().is_some_and(|a| a != &old))
    });
    assert!(!view.read_with(cx, |v, cx| v.can_answer(
        old.entity_id(),
        old.read(cx).epoch().unwrap(),
        old.read(cx).row(),
        cx
    )));
    press(cx, "deny");
    expect(
        &rig,
        PERMISSION,
        json!({"ask":permission()["id"],"choice":{"choice":"deny"}}),
    );
}

#[gpui::test]
fn a_new_ask_and_focus_do_not_interrupt_a_proposal_edit(cx: &mut TestAppContext) {
    let (rig, cx) = rig(id(1), |_| {}, |_| {}, cx);
    cx.simulate_keystrokes("e end");
    cx.simulate_input("again");
    rig.push(json!({"change":"ask","ask":question()}), cx);
    rig.push(focus(8), cx);
    cx.simulate_keystrokes("j k g a");
    assert!(rig.card(cx).read_with(cx, |c, _| c.editing()));
    assert!(rig.sent("proposals.save_draft").is_empty());
    cx.simulate_keystrokes("escape");
    assert!(rig.fake.wait_for("proposals.save_draft", 1));
    assert!(
        rig.sent("proposals.save_draft")[0].params["payload"]["text"]
            .as_str()
            .unwrap()
            .ends_with("againjkga")
    );
}

#[gpui::test]
fn the_countdown_can_be_cancelled_beside_a_revealed_ask(cx: &mut TestAppContext) {
    let (rig, cx) = rig(id(5), |_| {}, |_| {}, cx);
    rig.push(focus(7), cx);
    press(cx, "held");
    cx.simulate_keystrokes("j");
    assert!(cx.debug_bounds("allow-once").is_some());
    press(cx, "row-cancel");
    until(cx, &[], |cx| {
        rig.row(5, cx)
            .is_some_and(|b| matches!(b.state, ProposalState::Pending))
    });
    assert_eq!(
        rig.sent("proposals.cancel_countdown")[0].params,
        json!({"id":id(5)})
    );
    assert!(cx.debug_bounds("allow-once").is_some());
    assert!(rig.sent(PERMISSION).is_empty());
}

#[gpui::test]
fn the_whole_command_wraps_and_its_buttons_are_reachable(cx: &mut TestAppContext) {
    let mut ask = permission();
    ask["what"] = json!({"ask":"permission","tool":{"text":"Bash","chars":4},"call":{"call":"bash","command":"x".repeat(6000),"reason":{"text":"why","chars":3},"blocked_path":{"text":"/a","chars":2}}});
    let (rig, cx) = only(cx, vec![ask], |_| {});
    cx.simulate_resize(size(px(1024.), px(680.)));
    cx.run_until_parked();
    let b = cx.debug_bounds("permission-call").unwrap();
    assert!(b.size.height > px(1000.) && b.right() <= px(1024.), "{b:?}");
    cx.simulate_event(gpui::ScrollEvent {
        position: gpui::point(px(700.), px(450.)),
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-6000.))),
        ..Default::default()
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("allow-once").unwrap().bottom() <= px(680.));
    press(cx, "allow-once");
    assert!(rig.fake.wait_for(PERMISSION, 1));
}

#[gpui::test]
fn a_replacement_never_inherits_the_previous_press(cx: &mut TestAppContext) {
    let q = question();
    let (rig, cx) = only(cx, vec![q.clone()], |_| {});
    let view = rig.inbox(cx);
    let old = view.read_with(cx, |i, _| i.ask.clone().unwrap());
    let keystroke = gpui::Keystroke::parse("enter").unwrap();
    cx.simulate_keystrokes("enter tab tab");
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    let mut new = q.clone();
    new["session"] = permission()["session"].take();
    rig.push(json!({"change":"ask","ask":new}), cx);
    rig.push(removal(q), cx);
    cx.simulate_event(gpui::KeyUpEvent { keystroke });
    cx.run_until_parked();
    assert!(!view.read_with(cx, |v, cx| v.can_answer(
        old.entity_id(),
        old.read(cx).epoch().unwrap(),
        old.read(cx).row(),
        cx
    )));
    assert!(cx.debug_bounds("choice-0").is_some());
    assert!(cx.debug_bounds("ask-busy").is_none());
    assert!(rig.sent(QUESTION).is_empty());
}

#[gpui::test]
fn an_incomplete_tool_is_never_approved(cx: &mut TestAppContext) {
    let mut p = permission();
    p["what"]["tool"]["chars"] = json!(201);
    let (rig, cx) = only(cx, vec![p], |_| {});
    assert!(cx.debug_bounds("field-problem").is_some());
    press(cx, "allow-once");
    press(cx, "permission-menu");
    press(cx, "allow-always");
    assert!(cx.debug_bounds("ask-busy").is_none());
    assert!(rig.sent(PERMISSION).is_empty());
    press(cx, "deny");
    expect(
        &rig,
        PERMISSION,
        json!({"ask":permission()["id"],"choice":{"choice":"deny"}}),
    );
}

#[gpui::test]
fn an_ended_ask_in_a_snapshot_or_push_has_no_controls(cx: &mut TestAppContext) {
    let ended = removal(permission())["ask"].take();
    let (rig, cx) = only(cx, vec![ended.clone(), question()], |_| {});
    rig.push(json!({"change":"ask","ask":ended}), cx);
    rig.push(removal(question()), cx);
    assert_eq!(
        rig.inbox(cx).read_with(cx, |i, cx| i.showing(cx)),
        Shows::Quiet
    );
    assert!(cx.debug_bounds("open-session").is_none());
}

#[gpui::test]
fn a_reveal_is_local_to_one_focus_and_keeps_the_daemons_count(cx: &mut TestAppContext) {
    let (rig, cx) = only(cx, vec![question()], |_| {});
    let mut start = focus(5);
    start["summary"]["needs_you"] = json!(5);
    rig.push(start.clone(), cx);
    press(cx, "held");
    assert!(cx.debug_bounds("choice-0").is_some());
    assert_eq!(
        cx.update(|_, cx| Store::global(cx)
            .unwrap()
            .read(cx)
            .inbox()
            .unwrap()
            .summary
            .needs_you),
        5
    );
    start["summary"]["focus"]["started_at"] = json!("2026-12-15T11:24:00Z");
    rig.push(start, cx);
    assert!(cx.debug_bounds("held").is_some());
    assert!(cx.debug_bounds("choice-0").is_none());
    assert!(rig.sent(QUESTION).is_empty());
}

#[gpui::test]
fn the_disk_cache_never_restores_a_waiting_call(cx: &mut TestAppContext) {
    use crate::api::cache;
    let (rig, cx) = only(cx, vec![permission()], |_| {});
    let bytes = cx.update(|_, cx| {
        let store = Store::global(cx).unwrap();
        cache::encode(store.read(cx).client().data(), Clock::current(cx)).unwrap()
    });
    let file = rig._dir.path().join(cache::FILE);
    cache::write(&file, &bytes).unwrap();
    assert!(cache::read(&file).unwrap().data.inbox.is_none());
    assert!(
        !String::from_utf8(bytes)
            .unwrap()
            .contains("mcp__armageddon__bridge_request")
    );
}

#[gpui::test]
fn triage_and_the_filter_menu_keep_a_typed_answer(cx: &mut TestAppContext) {
    let q = question();
    let (r, cx) = only(cx, vec![q.clone()], |_| {});
    press(cx, "write-answer");
    cx.simulate_input("one");
    cx.simulate_keystrokes(super::more::TOGGLE);
    cx.simulate_input(" two");
    press(cx, "inbox-filter");
    assert!(cx.debug_bounds("filter-hidden").is_none());
    cx.simulate_keystrokes("escape");
    assert!(cx.debug_bounds("ask-submit").is_some());
    assert!(r.sent(QUESTION).is_empty());
    press(cx, "ask-submit");
    expect(
        &r,
        QUESTION,
        json!({"ask":q["id"],"answer":{"answer":"words","text":"one two"}}),
    );
}

#[gpui::test]
fn triage_reveals_held_asks_locally_and_the_filter_still_opens_when_empty(cx: &mut TestAppContext) {
    let q = question();
    let (r, cx) = only(cx, vec![q.clone()], |_| {});
    r.push(focus(1), cx);
    cx.simulate_keystrokes(super::more::TOGGLE);
    assert!(cx.debug_bounds("write-answer").is_none());
    press(cx, "held");
    assert!(cx.debug_bounds("write-answer").is_some());
    r.push(removal(q), cx);
    r.push(focus(0), cx);
    assert!(cx.debug_bounds("inbox-empty").is_some());
    press(cx, "inbox-filter");
    press(cx, "filter-hidden");
    until(cx, &[], |_| !r.sent("proposals.list").is_empty());
    assert!(r.sent(QUESTION).is_empty());
}
#[gpui::test]
fn the_palette_keeps_a_typed_answer(cx: &mut TestAppContext) {
    let q = question();
    let (r, cx) = only(cx, vec![q.clone()], |_| {});
    press(cx, "write-answer");
    cx.simulate_input("one");
    press(cx, "search-tool");
    cx.simulate_keystrokes("down down");
    super::more::enter(cx);
    assert!(cx.debug_bounds("palette-message").is_some());
    cx.simulate_keystrokes("escape");
    cx.simulate_input(" two");
    assert!(cx.debug_bounds("ask-submit").is_some());
    assert!(r.sent(QUESTION).is_empty());
    press(cx, "ask-submit");
    expect(
        &r,
        QUESTION,
        json!({"ask":q["id"],"answer":{"answer":"words","text":"one two"}}),
    );
}
