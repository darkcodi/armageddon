//! The real Inbox, shell and Agents window on one private connection.
use super::*;
use crate::shell::Place;

const START: &str = "agents.investigate";

fn press(cx: &mut VisualTestContext, id: &'static str) {
    let bounds = cx
        .debug_bounds(id)
        .unwrap_or_else(|| panic!("missing {id}"));
    cx.simulate_click(bounds.center(), Default::default());
    cx.run_until_parked();
}

fn menu(cx: &mut VisualTestContext) {
    press(cx, "prop_01JFP000000000000000000001-more");
}

fn refused(f: &FakeDaemon) {
    f.answer_with(
        START,
        serde_json::from_value(json!({
            "id":0,"error":{"code":"conflict","message":"proposal changed"}
        }))
        .unwrap(),
    );
}

fn head() -> Value {
    golden("methods/agents.get.json")["response"]["result"]["head"].take()
}

fn reply(rig: &Rig, result: Value) {
    let request = &rig.sent(START)[0];
    rig.fake
        .send(&encode_line(&json!({"id":request.id,"result":result})).unwrap())
        .unwrap();
}

fn exact(rig: &Rig, n: u8) {
    let sent = rig.sent(START);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].params, json!({"on":{"on":"proposal","id":id(n)}}));
    for other in [
        "proposals.save_draft",
        "proposals.edit_and_approve",
        "proposals.approve",
    ] {
        assert!(rig.sent(other).is_empty());
    }
}

#[gpui::test]
fn click_opens_the_returned_session_and_uses_its_permission(cx: &mut TestAppContext) {
    let (rig, cx) = rig(
        id(1),
        |_| {},
        |f| {
            f.answer_with(START, Response::ok(0, &head()).unwrap());
            f.silence("agents.answer_permission");
        },
        cx,
    );
    cx.simulate_resize(size(px(1024.), px(680.)));
    menu(cx);
    assert!(rig.sent(START).is_empty());
    press(cx, "investigate");
    assert!(rig.fake.wait_for(START, 1));
    until(cx, &[], |cx| {
        cx.debug_bounds("allow-once").is_some() && cx.debug_bounds("session-menu").is_some()
    });
    exact(&rig, 1);
    assert_eq!(
        rig.sent("agents.get")[0].params,
        json!({"session":head()["id"]})
    );
    press(cx, "allow-once");
    assert!(rig.fake.wait_for("agents.answer_permission", 1));
    cx.simulate_keystrokes("g i");
    let ask = golden("topics/inbox.json")["response"]["result"]["snapshot"]["asks"][0].take();
    press(
        cx,
        format!(
            "row-{}-{}",
            ask["session"].as_str().unwrap(),
            ask["id"].as_str().unwrap()
        )
        .leak(),
    );
    assert!(cx.debug_bounds("ask-busy").is_some());
    press(cx, "deny");
    let sent = rig.sent("agents.answer_permission");
    assert_eq!(sent.len(), 1);
    assert_eq!(
        sent[0].params,
        json!({"ask":ask["id"],"choice":{"choice":"allow_once"}})
    );
    exact(&rig, 1);
}

#[gpui::test]
fn one_i_on_a_stale_action_uses_that_id_and_shows_the_refusal(cx: &mut TestAppContext) {
    let (rig, cx) = rig(id(2), |_| {}, refused, cx);
    let mut row = rig.row(2, cx).unwrap();
    row.state = serde_json::from_value(
        json!({"state":"stale","since":"2026-12-15T11:10:00Z","changed":"gitlab:mr:pay/api!118"}),
    )
    .unwrap();
    rig.push_row(row, cx);
    cx.simulate_keystrokes("i");
    assert!(rig.fake.wait_for(START, 1));
    finished(cx);
    exact(&rig, 2);
    assert_eq!(
        rig.card(cx)
            .read_with(cx, |c, _| c.refusal().map(str::to_owned))
            .as_deref(),
        Some("This decision changed. Review it again.")
    );
    assert!(rig.sent("agents.get").is_empty());
}

#[gpui::test]
fn go_inbox_repeats_and_editor_text_do_not_start_work(cx: &mut TestAppContext) {
    let (rig, cx) = rig(id(1), |_| {}, refused, cx);
    cx.simulate_keystrokes("g i");
    click_row(2, cx);
    shows(&rig, 2, cx);
    let keystroke = gpui::Keystroke::parse("i").unwrap();
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: true,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke });
    click_row(1, cx);
    shows(&rig, 1, cx);
    cx.simulate_keystrokes("e");
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-a"
    } else {
        "ctrl-a"
    });
    cx.simulate_keystrokes("i space g i");
    assert_eq!(
        rig.card(cx)
            .read_with(cx, |c, cx| c.edited_payload(cx).unwrap()["text"].clone()),
        "i gi"
    );
    assert!(rig.sent(START).is_empty());
    assert!(rig.sent("proposals.save_draft").is_empty());
}

#[gpui::test]
fn read_only_never_offers_or_starts_an_investigation(cx: &mut TestAppContext) {
    let (rig, cx) = rig(
        id(1),
        |_| {},
        |f| {
            let mut hello = golden("methods/hello.json")["response"].take();
            hello["result"]["capabilities"] = json!(["read"]);
            f.set_hello(serde_json::from_value(hello).unwrap());
        },
        cx,
    );
    menu(cx);
    assert!(cx.debug_bounds("investigate").is_none());
    cx.simulate_keystrokes("i");
    assert!(!rig.card(cx).read_with(cx, |c, _| c.busy()));
    assert!(rig.sent(START).is_empty());
}

fn finished(cx: &mut VisualTestContext) {
    until(cx, &[], |cx| {
        cx.update(|_, cx| Store::global(cx).unwrap().read(cx).investigating.is_none())
    });
    cx.run_until_parked();
}

fn starting(cx: &mut TestAppContext) -> (Rig, &mut VisualTestContext) {
    let (rig, cx) = rig(
        id(1),
        |p| draft_reply(p, false, true),
        |f| f.silence(START),
        cx,
    );
    cx.simulate_keystrokes("i");
    assert!(rig.fake.wait_for(START, 1));
    (rig, cx)
}

fn stays(rig: &Rig, n: u8, cx: &mut VisualTestContext) {
    finished(cx);
    assert_eq!(rig.shell.read_with(cx, |s, _| s.place()), Place::Inbox);
    assert_eq!(selected(rig, cx), Some(id(n)));
    assert!(rig.sent("agents.get").is_empty());
    exact(rig, 1);
}

#[gpui::test]
fn competing_presses_and_a_late_reply_never_take_the_new_selection(cx: &mut TestAppContext) {
    let (rig, cx) = starting(cx);
    assert_eq!(draft_text(&rig, cx).as_deref(), Some("As drafted"));
    cx.simulate_keystrokes("i");
    click_row(2, cx);
    shows(&rig, 2, cx);
    cx.simulate_keystrokes("i");
    reply(&rig, head());
    stays(&rig, 2, cx);
}

#[gpui::test]
fn leaving_and_returning_to_the_same_card_abandons_navigation(cx: &mut TestAppContext) {
    let (rig, cx) = starting(cx);
    cx.simulate_keystrokes("g p g i");
    reply(&rig, head());
    stays(&rig, 1, cx);
    assert_eq!(draft_text(&rig, cx).as_deref(), Some("As drafted"));
}

#[gpui::test]
fn an_edit_started_while_waiting_keeps_all_its_words(cx: &mut TestAppContext) {
    let (rig, cx) = starting(cx);
    cx.simulate_keystrokes("e");
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-a"
    } else {
        "ctrl-a"
    });
    cx.simulate_keystrokes("i space a g a i n");
    reply(&rig, head());
    stays(&rig, 1, cx);
    assert_eq!(
        rig.card(cx)
            .read_with(cx, |c, cx| c.edited_payload(cx).unwrap()["text"].clone()),
        "i again"
    );
}

#[gpui::test]
fn withdrawal_retires_both_the_shortcut_and_the_reply(cx: &mut TestAppContext) {
    let (rig, cx) = starting(cx);
    withdraw(&rig, 1, cx);
    reply(&rig, head());
    stays(&rig, 1, cx);
    cx.simulate_keystrokes("i");
    assert!(rig.row(1, cx).is_none());
    exact(&rig, 1);
}

#[gpui::test]
fn a_changed_row_invalidates_the_old_menu_and_an_outstanding_start(cx: &mut TestAppContext) {
    let (rig, cx) = rig(id(1), |_| {}, |f| f.silence(START), cx);
    let card = rig.card(cx);
    let version = card.read_with(cx, |c, cx| c.investigation(card.entity_id(), cx).unwrap());
    let row = rig.row(1, cx).unwrap();
    rig.push_row(row.clone(), cx);
    card.update(cx, |_, cx| cx.emit(Act::Investigate(version)));
    assert!(cx.update(|_, cx| Store::global(cx).unwrap().read(cx).investigating.is_none()));
    cx.simulate_keystrokes("i");
    assert!(rig.fake.wait_for(START, 1));
    rig.push_row(row, cx);
    reply(&rig, head());
    stays(&rig, 1, cx);
}

#[gpui::test]
fn a_lost_reply_is_said_and_never_replayed_on_reconnect(cx: &mut TestAppContext) {
    let (rig, cx) = starting(cx);
    rig.fake.hang_up();
    finished(cx);
    assert!(rig.card(cx).read_with(cx, |c, _| {
        c.refusal().is_some_and(|s| s.contains("Check Agents"))
    }));
    cx.simulate_keystrokes("i");
    cx.executor().advance_clock(Duration::from_millis(250));
    until(cx, &[], |cx| {
        cx.update(|_, cx| Store::global(cx).unwrap().read(cx).has_inbox_snapshot())
    });
    stays(&rig, 1, cx);
    assert!(rig.fake.connections() >= 2);
}

#[gpui::test]
fn no_launch_during_an_inbox_gap_or_with_an_old_menu_after_resubscribe(cx: &mut TestAppContext) {
    let (rig, cx) = rig(id(1), |_| {}, refused, cx);
    let card = rig.card(cx);
    let version = card.read_with(cx, |c, cx| c.investigation(card.entity_id(), cx).unwrap());
    rig.fake.silence("subscribe");
    let row = rig.row(1, cx).unwrap();
    rig.fake
        .send(
            &encode_line(&json!({"topic":"inbox","seq":5122,"data":{"change":"row","row":row}}))
                .unwrap(),
        )
        .unwrap();
    until(cx, &[], |cx| {
        cx.update(|_, cx| !Store::global(cx).unwrap().read(cx).has_inbox_snapshot())
    });
    menu(cx);
    assert!(cx.debug_bounds("investigate").is_none());
    cx.simulate_keystrokes("i");
    rig.fake.speak("subscribe");
    rig.fake.hang_up();
    until(cx, &[], |cx| {
        cx.update(|_, cx| Store::global(cx).unwrap().read(cx).client().offline())
    });
    cx.executor().advance_clock(Duration::from_millis(250));
    until(cx, &[], |cx| {
        cx.update(|_, cx| Store::global(cx).unwrap().read(cx).has_inbox_snapshot())
    });
    card.update(cx, |_, cx| cx.emit(Act::Investigate(version)));
    assert!(rig.sent(START).is_empty());
    assert!(cx.update(|_, cx| Store::global(cx).unwrap().read(cx).investigating.is_none()));
}

#[gpui::test]
fn a_countdown_a_suggestion_and_a_loading_card_cannot_launch(cx: &mut TestAppContext) {
    let (rig, cx) = rig(id(5), |_| {}, |f| f.silence(START), cx);
    cx.simulate_keystrokes("i");
    click_row(8, cx);
    shows(&rig, 8, cx);
    cx.simulate_keystrokes("i");
    // A held handler returns None, so suppress the fixture fallback too.
    rig.fake.silence("proposals.get");
    rig.hold.store(true, Ordering::SeqCst);
    let reads = rig.sent("proposals.get").len();
    click_row(1, cx);
    // Wait past the read on the same socket before testing the loading state.
    assert!(rig.fake.wait_for("proposals.get", reads + 1));
    rig.push_row(rig.row(8, cx).unwrap(), cx);
    assert_eq!(selected(&rig, cx), Some(id(1)));
    assert!(rig.inbox(cx).read_with(cx, |i, _| i.shown_card().is_none()));
    cx.simulate_keystrokes("i");
    assert!(cx.update(|_, cx| Store::global(cx).unwrap().read(cx).investigating.is_none()));
    assert!(rig.sent(START).is_empty());
}

#[gpui::test]
fn a_different_role_is_never_opened(cx: &mut TestAppContext) {
    let (rig, cx) = starting(cx);
    let mut wrong = head();
    wrong["role"] = json!("coder");
    reply(&rig, wrong);
    stays(&rig, 1, cx);
    assert!(rig.card(cx).read_with(cx, |c, _| c.refusal().is_some()));
}

#[gpui::test]
fn an_ask_before_the_reply_then_a_competing_answer_and_follow_up(cx: &mut TestAppContext) {
    let (rig, cx) = starting(cx);
    let ask = golden("topics/inbox.json")["response"]["result"]["snapshot"]["asks"][0].take();
    rig.push(json!({"change":"ask","ask":ask}), cx);
    reply(&rig, head());
    until(cx, &[], |cx| {
        cx.debug_bounds("deny").is_some() && cx.debug_bounds("session-menu").is_some()
    });
    let pushes = golden("topics/agent.json")["pushes"].take();
    for push in &pushes.as_array().unwrap()[..2] {
        rig.fake.send(&encode_line(push).unwrap()).unwrap();
    }
    until(cx, &[], |cx| cx.debug_bounds("agent-message").is_some());
    assert!(cx.debug_bounds("deny").is_none());
    assert!(rig.sent("agents.answer_permission").is_empty());
    press(cx, "agent-message");
    cx.simulate_keystrokes("i space g i");
    press(cx, "agent-send");
    assert!(rig.fake.wait_for("agents.message", 1));
    assert_eq!(
        rig.sent("agents.message")[0].params,
        json!({"session":head()["id"],"text":"i gi"})
    );
    exact(&rig, 1);
}

#[gpui::test]
fn an_old_menu_cannot_start_after_leaving_and_returning(cx: &mut TestAppContext) {
    let (rig, cx) = rig(id(1), |_| {}, |f| f.silence(START), cx);
    let card = rig.card(cx);
    let old = card.read_with(cx, |c, cx| c.investigation(card.entity_id(), cx).unwrap());
    cx.simulate_keystrokes("g p g i");
    assert_eq!(rig.card(cx), card);
    card.update(cx, |_, cx| cx.emit(Act::Investigate(old)));
    assert!(cx.update(|_, cx| Store::global(cx).unwrap().read(cx).investigating.is_none()));
    assert!(rig.sent(START).is_empty());
}

#[gpui::test]
fn tab_and_enter_on_the_menu_open_the_returned_id_even_before_its_push(cx: &mut TestAppContext) {
    // The start golden returns INVESTIGAT2. The agents list only has INVESTIGAT1.
    let (rig, cx) = rig(id(1), |_| {}, |f| f.silence("agents.get"), cx);
    menu(cx);
    // Walk me through comes before Investigate further.
    cx.simulate_keystrokes("tab tab");
    let keystroke = gpui::Keystroke::parse("enter").unwrap();
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke });
    until(cx, &[], |cx| {
        rig.shell.read_with(cx, |s, _| s.place()) == Place::Agents
    });
    assert!(rig.fake.wait_for("agents.get", 1));
    assert_eq!(
        rig.sent("agents.get")[0].params,
        json!({"session":golden("methods/agents.investigate.json")["response"]["result"]["id"]})
    );
    exact(&rig, 1);
}
