//! The visible controls and real key sequences on a private connection.
use super::more::{click, enter};
use super::*;

const FEEDBACK: &str = "proposals.feedback";
const DEFER: &str = "proposals.defer";
const MORE: &str = "prop_01JFP000000000000000000001-more";

fn held(cx: &mut VisualTestContext, key: &'static str) {
    let keystroke = gpui::Keystroke::parse(key).unwrap();
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: true,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke });
    cx.run_until_parked();
}

fn space(cx: &mut VisualTestContext) {
    let keystroke = gpui::Keystroke::parse("space").unwrap();
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke });
    cx.run_until_parked();
}

fn only_local(r: &Rig, allowed: &str) {
    for call in r.fake.received() {
        assert!(
            matches!(
                call.method.as_str(),
                "hello" | "subscribe" | "proposals.get"
            ) || call.method == allowed,
            "unexpected {}",
            call.method
        );
    }
}

#[gpui::test]
fn feedback_is_literal_and_only_saved_on_explicit_submit(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    click(cx, MORE);
    click(cx, "feedback");
    cx.simulate_keystrokes("g a space d r x i enter");
    cx.simulate_input(" *literal* 🦀 ");
    assert!(r.sent(FEEDBACK).is_empty());
    click(cx, "preference-submit");
    r.after(FEEDBACK, 1, cx);
    assert_eq!(
        r.sent(FEEDBACK)[0].params,
        json!({"id":id(1),"text":"ga drxi\n *literal* 🦀 "})
    );
    assert!(cx.debug_bounds("feedback-saved").is_some());
    only_local(&r, FEEDBACK);
}

#[gpui::test]
fn shift_d_on_a_suggestion_reaches_pick_without_dismissing(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(8), |_| {}, |_| {}, cx);
    cx.simulate_resize(size(px(1024.), px(680.)));
    cx.simulate_keystrokes("shift-d");
    click(cx, "pick-time");
    click(cx, "preference-cancel");
    only_local(&r, "");
}

#[gpui::test]
fn holding_d_never_defers_a_card(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    held(cx, "d");
    assert!(!cx.update(|_, cx| r.card_busy(cx)));
    only_local(&r, "");
}

#[gpui::test]
fn tab_to_pick_at_minimum_width_and_defer_tomorrow(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    cx.simulate_resize(size(px(1024.), px(680.)));
    cx.simulate_keystrokes("shift-d");
    for name in ["defer-hour", "pick-time", "feedback"] {
        let b = cx.debug_bounds(name).expect(name);
        assert!(
            b.left() >= px(0.) && b.bottom() <= px(680.) && b.right() <= px(1024.),
            "{b:?}"
        );
    }
    cx.simulate_keystrokes("tab tab tab tab");
    enter(cx);
    assert!(cx.debug_bounds("defer-date").is_some());
    cx.simulate_keystrokes("tab tab tab");
    held(cx, "enter");
    assert!(r.sent(DEFER).is_empty());
    enter(cx);
    r.after(DEFER, 1, cx);
    let at = crate::inbox::card::tomorrow_nine(cards().now, &TimeZone::system());
    assert_eq!(
        r.sent(DEFER)[0].params,
        json!({"id":id(1),"until":{"on":"time","at":armageddon_proto::Timestamp::from(at)}})
    );
    only_local(&r, DEFER);
}

fn context(cx: &mut VisualTestContext) {
    let p = cx.debug_bounds("not-now").unwrap().center();
    cx.simulate_mouse_down(p, gpui::MouseButton::Right, Default::default());
    cx.simulate_mouse_up(p, gpui::MouseButton::Right, Default::default());
    cx.run_until_parked();
}

#[gpui::test]
fn secondary_click_on_not_now_only_leaves_feedback(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(8), |_| {}, |_| {}, cx);
    context(cx);
    assert!(cx.debug_bounds("feedback").is_some());
    click(cx, "not-like-this");
    r.after(FEEDBACK, 1, cx);
    assert_eq!(
        r.sent(FEEDBACK)[0].params,
        json!({"id":id(8),"not_like_this":true})
    );
    only_local(&r, FEEDBACK);
}

#[gpui::test]
fn keyboard_context_menu_on_not_now_preserves_the_primary_action(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(8), |_| {}, |_| {}, cx);
    cx.simulate_keystrokes("enter tab shift-f10");
    assert!(cx.debug_bounds("not-like-this").is_some());
    cx.simulate_keystrokes("tab");
    enter(cx);
    assert!(cx.debug_bounds("feedback-text").is_some());
    cx.simulate_keystrokes("x escape");
    only_local(&r, "");
    click(cx, "not-now");
    r.after("proposals.dismiss", 1, cx);
    assert_eq!(r.sent("proposals.dismiss")[0].params, json!({"id":id(8)}));
    only_local(&r, "proposals.dismiss");
}

fn grants(f: &FakeDaemon, caps: Value) {
    let mut answer = golden("methods/hello.json")["response"].take();
    answer["result"]["capabilities"] = caps;
    f.set_hello(serde_json::from_value(answer).unwrap());
}

#[gpui::test]
fn read_cannot_defer_or_leave_feedback(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |f| grants(f, json!(["read"])), cx);
    cx.simulate_keystrokes("shift-d d");
    click(cx, MORE);
    for item in ["pick-time", "defer", "not-like-this", "feedback"] {
        assert!(cx.debug_bounds(item).is_none());
    }
    only_local(&r, "");
}

#[gpui::test]
fn operate_without_decide_gets_the_exact_two_thousand_characters(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |f| grants(f, json!(["read", "operate"])), cx);
    click(cx, MORE);
    click(cx, "feedback");
    cx.simulate_input("  ");
    click(cx, "preference-submit");
    assert!(cx.debug_bounds("preference-error").is_some());
    click(cx, "feedback-text");
    let paste = |cx: &mut VisualTestContext, n| {
        cx.update(|_, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string("🌱".repeat(n))));
        cx.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-v"
        } else {
            "ctrl-v"
        });
    };
    paste(cx, 1999);
    click(cx, "preference-submit");
    assert!(r.sent(FEEDBACK).is_empty());
    click(cx, "feedback-text");
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-a"
    } else {
        "ctrl-a"
    });
    paste(cx, 2000);
    click(cx, "preference-submit");
    r.after(FEEDBACK, 1, cx);
    assert_eq!(
        r.sent(FEEDBACK)[0].params,
        json!({"id":id(1),"text":"🌱".repeat(2000)})
    );
    only_local(&r, FEEDBACK);
}

#[gpui::test]
fn an_identical_push_retires_the_dialog(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    click(cx, MORE);
    click(cx, "feedback");
    cx.simulate_input("same text");
    let row = r.row(1, cx).unwrap();
    r.push_row(row, cx);
    click(cx, "preference-submit");
    assert!(cx.debug_bounds("preference-error").is_some());
    only_local(&r, "");
}

#[gpui::test]
fn a_withdrawal_while_picking_never_defers(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    click(cx, MORE);
    click(cx, "defer");
    click(cx, "pick-time");
    withdraw(&r, 1, cx);
    edit_picker(cx, "defer-time", "11:00");
    assert!(cx.debug_bounds("preference-error").is_some());
    click(cx, "preference-submit");
    assert!(cx.debug_bounds("preference-error").is_some());
    only_local(&r, "");
}

fn edit_picker(cx: &mut VisualTestContext, field: &'static str, value: &str) {
    click(cx, field);
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-a"
    } else {
        "ctrl-a"
    });
    cx.simulate_input(value);
    cx.simulate_keystrokes("tab");
}

fn correct_picker(cx: &mut TestAppContext, date: &str, time: &str, field: &'static str, fix: &str) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    cx.update(|_, cx| Card::set_picker_zone(TimeZone::get("America/Los_Angeles").unwrap(), cx));
    cx.simulate_keystrokes("shift-d");
    click(cx, "pick-time");
    edit_picker(cx, "defer-date", date);
    edit_picker(cx, "defer-time", time);
    click(cx, "preference-submit");
    assert!(cx.debug_bounds("preference-error").is_some());
    click(cx, field);
    cx.simulate_keystrokes("tab");
    assert!(cx.debug_bounds("preference-error").is_some());
    edit_picker(cx, field, fix);
    assert!(cx.debug_bounds("preference-error").is_none());
    only_local(&r, "");
    click(cx, "preference-submit");
    r.after(DEFER, 1, cx);
    let calls = r.sent(DEFER);
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].params,
        json!({"id":id(1),"until":{"on":"time","at":"2027-03-14T10:30:00Z"}})
    );
    only_local(&r, DEFER);
}

#[gpui::test]
fn correcting_a_skipped_hour_clears_the_warning_before_defer(cx: &mut TestAppContext) {
    correct_picker(cx, "2027-03-14", "02:30", "defer-time", "03:30");
}

#[gpui::test]
fn correcting_a_past_date_clears_the_warning_before_defer(cx: &mut TestAppContext) {
    correct_picker(cx, "2026-03-14", "03:30", "defer-date", "2027-03-14");
}

#[gpui::test]
fn editing_the_time_keeps_a_refusal_or_uncertain_outcome(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    cx.simulate_keystrokes("shift-d");
    click(cx, "pick-time");
    for (n, code, time) in [
        (1, ApiErrorCode::Forbidden, "11:00"),
        (2, ApiErrorCode::Internal, "12:00"),
    ] {
        r.fake
            .answer_with(DEFER, Response::error(0, ApiError::new(code, "canary")));
        click(cx, "preference-submit");
        r.after(DEFER, n, cx);
        assert!(cx.debug_bounds("preference-error").is_some());
        edit_picker(cx, "defer-time", time);
        assert!(cx.debug_bounds("preference-error").is_some());
        assert_eq!(r.sent(DEFER).len(), n);
    }
    click(cx, "preference-submit");
    assert!(!cx.update(|_, cx| r.card_busy(cx)));
    assert_eq!(r.sent(DEFER).len(), 2);
    only_local(&r, DEFER);
}

#[gpui::test]
fn the_time_must_still_be_in_the_future_at_submission(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    cx.simulate_keystrokes("shift-d");
    click(cx, "pick-time");
    cx.update(|_, cx| cx.set_global(Clock::Fixed("2027-01-01T00:00:00Z".parse().unwrap())));
    click(cx, "preference-submit");
    assert!(cx.debug_bounds("preference-error").is_some());
    only_local(&r, "");
}

#[gpui::test]
fn the_hour_starts_when_pressed_not_when_rendered(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    cx.simulate_keystrokes("shift-d");
    cx.update(|_, cx| cx.set_global(Clock::Fixed("2027-01-01T00:00:00Z".parse().unwrap())));
    click(cx, "defer-hour");
    r.after(DEFER, 1, cx);
    assert_eq!(
        r.sent(DEFER)[0].params,
        json!({"id":id(1),"until":{"on":"time","at":"2027-01-01T01:00:00Z"}})
    );
}

#[gpui::test]
fn a_refusal_keeps_the_words_for_a_deliberate_resubmission(cx: &mut TestAppContext) {
    let (r, cx) = rig(
        id(1),
        |_| {},
        |f| {
            f.answer_with(
                FEEDBACK,
                Response::error(0, ApiError::new(ApiErrorCode::Forbidden, "canary")),
            )
        },
        cx,
    );
    click(cx, MORE);
    click(cx, "feedback");
    cx.simulate_input("keep me");
    click(cx, "preference-submit");
    r.after(FEEDBACK, 1, cx);
    assert!(cx.debug_bounds("preference-error").is_some());
    r.fake.speak(FEEDBACK);
    click(cx, "preference-submit");
    r.after(FEEDBACK, 2, cx);
    assert_eq!(
        r.sent(FEEDBACK)[1].params,
        json!({"id":id(1),"text":"keep me"})
    );
    only_local(&r, FEEDBACK);
}

#[gpui::test]
fn a_lost_answer_cannot_be_replayed_even_after_reconnection(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |f| f.silence(FEEDBACK), cx);
    click(cx, MORE);
    click(cx, "feedback");
    cx.simulate_input("once");
    click(cx, "preference-submit");
    assert!(r.fake.wait_for(FEEDBACK, 1));
    click(cx, "preference-submit");
    r.fake.hang_up();
    until(cx, &[], |cx| cx.debug_bounds("preference-error").is_some());
    r.fake.speak(FEEDBACK);
    cx.executor().advance_clock(Duration::from_secs(2));
    until(cx, &[], |cx| {
        cx.update(|_, cx| Store::global(cx).unwrap().read(cx).has_inbox_snapshot())
    });
    click(cx, "preference-submit");
    assert_eq!(r.sent(FEEDBACK).len(), 1);
    only_local(&r, FEEDBACK);
}

#[gpui::test]
fn context_key_and_space_do_not_open_details_or_dismiss(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(8), |_| {}, |_| {}, cx);
    cx.simulate_keystrokes("enter tab menu");
    assert!(cx.debug_bounds("feedback").is_some());
    cx.simulate_keystrokes("tab");
    space(cx);
    assert!(cx.debug_bounds("feedback-text").is_some());
    assert!(!r.card(cx).read_with(cx, |c, _| c.details_open()));
    only_local(&r, "");
}

#[gpui::test]
fn a_one_click_disconnect_has_an_uncertain_outcome(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |f| f.silence(FEEDBACK), cx);
    click(cx, MORE);
    click(cx, "not-like-this");
    assert!(r.fake.wait_for(FEEDBACK, 1));
    r.fake.hang_up();
    r.after(FEEDBACK, 1, cx);
    assert_eq!(
        r.card(cx)
            .read_with(cx, |c, _| c.refusal().map(str::to_owned))
            .as_deref(),
        Some("Couldn’t confirm whether feedback was saved.")
    );
    assert_eq!(r.sent(FEEDBACK).len(), 1);
}

#[gpui::test]
fn a_pick_names_the_requested_day_hour_and_minute(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    cx.simulate_keystrokes("shift-d");
    click(cx, "pick-time");
    let all = if cfg!(target_os = "macos") {
        "cmd-a"
    } else {
        "ctrl-a"
    };
    cx.simulate_keystrokes(all);
    cx.simulate_input("2027-10-01");
    cx.simulate_keystrokes("tab");
    cx.simulate_keystrokes(all);
    cx.simulate_input("18:52");
    cx.simulate_keystrokes("enter");
    assert!(r.sent(DEFER).is_empty());
    click(cx, "preference-submit");
    r.after(DEFER, 1, cx);
    let at = TimeZone::system()
        .to_ambiguous_timestamp(jiff::civil::date(2027, 10, 1).at(18, 52, 0, 0))
        .unambiguous()
        .unwrap();
    assert_eq!(
        r.sent(DEFER)[0].params,
        json!({"id":id(1),"until":{"on":"time","at":armageddon_proto::Timestamp::from(at)}})
    );
}

#[gpui::test]
fn the_menu_never_takes_an_active_edit(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    cx.simulate_keystrokes("e");
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-a"
    } else {
        "ctrl-a"
    });
    cx.simulate_keystrokes("shift-d d r x g a");
    assert!(cx.debug_bounds("pick-time").is_none());
    assert!(r.card(cx).read_with(cx, |c, cx| {
        c.edited_payload(cx).unwrap()["text"]
            .as_str()
            .unwrap()
            .ends_with("drxga")
    }));
    only_local(&r, "");
}

#[gpui::test]
fn old_card_submission_cannot_follow_a_new_selection(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    click(cx, MORE);
    click(cx, "feedback");
    cx.simulate_input("for the first one");
    r.inbox(cx).update(cx, |i, cx| i.select(id(2), cx));
    shows(&r, 2, cx);
    click(cx, "preference-submit");
    assert_eq!(selected(&r, cx), Some(id(2)));
    only_local(&r, "");
}

#[gpui::test]
fn held_enter_does_not_choose_the_one_click_action(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(8), |_| {}, |_| {}, cx);
    cx.simulate_keystrokes("enter tab shift-f10");
    held(cx, "enter");
    assert!(cx.debug_bounds("feedback").is_some());
    only_local(&r, "");
    enter(cx);
    r.after(FEEDBACK, 1, cx);
    assert_eq!(r.sent(FEEDBACK).len(), 1);
}

#[gpui::test]
fn a_reply_after_withdrawal_does_not_confirm_on_a_new_card(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |f| f.silence(FEEDBACK), cx);
    click(cx, MORE);
    click(cx, "not-like-this");
    assert!(r.fake.wait_for(FEEDBACK, 1));
    withdraw(&r, 1, cx);
    r.fake
        .send(&encode_line(&Response::ok(r.sent(FEEDBACK)[0].id, &json!({})).unwrap()).unwrap())
        .unwrap();
    r.after(FEEDBACK, 1, cx);
    assert!(cx.debug_bounds("feedback-saved").is_none());
    only_local(&r, FEEDBACK);
}

#[gpui::test]
fn uncertain_on_the_same_socket_keeps_the_words_without_a_retry(cx: &mut TestAppContext) {
    let (r, cx) = rig(
        id(1),
        |_| {},
        |f| {
            f.answer_with(
                FEEDBACK,
                Response::error(0, ApiError::new(ApiErrorCode::Internal, "canary")),
            )
        },
        cx,
    );
    click(cx, MORE);
    click(cx, "feedback");
    cx.simulate_input("just once");
    click(cx, "preference-submit");
    r.after(FEEDBACK, 1, cx);
    assert!(cx.debug_bounds("preference-error").is_some());
    assert!(cx.debug_bounds("feedback-text").is_some());
    click(cx, "preference-submit");
    assert!(!cx.update(|_, cx| r.card_busy(cx)));
    assert_eq!(r.sent(FEEDBACK).len(), 1);
    only_local(&r, FEEDBACK);
}

#[gpui::test]
fn shift_d_is_available_again_after_leaving_the_editor(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    cx.simulate_keystrokes("e escape shift-d");
    assert!(cx.debug_bounds("pick-time").is_some());
    only_local(&r, "");
}

#[gpui::test]
fn changing_focus_while_writing_retires_the_submit_button(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    click(cx, MORE);
    click(cx, "feedback");
    cx.simulate_input("keep this here");
    let mut change = json!({"change":"summary","summary": cards().api.inbox.unwrap().summary});
    change["summary"]["focus"] =
        json!({"started_at":"2026-12-15T10:56:00Z","until":"2026-12-15T12:56:00Z","held":6});
    r.push(change, cx);
    click(cx, "preference-submit");
    assert!(cx.debug_bounds("preference-error").is_some());
    assert!(cx.debug_bounds("feedback-text").is_some());
    only_local(&r, "");
}

#[gpui::test]
fn escape_from_pick_returns_to_defer_and_space_reopens_it(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    cx.simulate_keystrokes("shift-d escape");
    assert!(cx.debug_bounds("pick-time").is_none());
    space(cx);
    assert!(cx.debug_bounds("pick-time").is_some());
    only_local(&r, "");
}

#[gpui::test]
fn the_defer_menu_does_not_approve_the_card_underneath(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    cx.simulate_keystrokes("shift-d a");
    assert!(cx.debug_bounds("pick-time").is_some());
    assert!(!cx.update(|_, cx| r.card_busy(cx)));
    only_local(&r, "");
}

#[gpui::test]
fn a_competing_decision_blocks_a_pending_pick(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    cx.simulate_keystrokes("shift-d");
    click(cx, "pick-time");
    r.inbox(cx).update(cx, |i, _| {
        i.groups.deciding.insert(id(1));
    });
    click(cx, "preference-submit");
    assert!(!cx.update(|_, cx| r.card_busy(cx)));
    only_local(&r, "");
}

/// The menu item with the focus on the shown card.
fn on_item(r: &Rig, cx: &mut VisualTestContext) -> Option<&'static str> {
    let card = r.inbox(cx).read_with(cx, |v, _| v.shown_card()).unwrap();
    cx.update(|w, cx| card.read(cx).menu_focused(w))
}

#[gpui::test]
fn the_menus_take_arrows_home_and_end_each_over_its_own_items(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    click(cx, MORE);
    assert_eq!(on_item(&r, cx), Some("show-raw"));
    // ↓ walks the drawn items in their order, and round from the last.
    let mut order = vec!["show-raw"];
    for _ in 0..12 {
        cx.simulate_keystrokes("down");
        let at = on_item(&r, cx).unwrap();
        if at == "show-raw" {
            break;
        }
        order.push(at);
    }
    let drawn: Vec<&str> = order
        .iter()
        .copied()
        .filter(|id| cx.debug_bounds(id).is_some())
        .collect();
    assert_eq!(order, drawn);
    assert_eq!(order.first(), Some(&"show-raw"));
    assert_eq!(order.last(), Some(&"feedback"));
    assert!(
        order.contains(&"defer") && order.contains(&"dismiss"),
        "{order:?}"
    );
    for (key, at) in [
        ("up", "feedback"),
        ("home", "show-raw"),
        ("end", "feedback"),
    ] {
        cx.simulate_keystrokes(key);
        assert_eq!(on_item(&r, cx), Some(at), "after {key}");
    }
    // Defer's panel: its own round, from For 1 hour to Pick a time.
    while on_item(&r, cx) != Some("defer") {
        cx.simulate_keystrokes("up");
    }
    enter(cx);
    assert_eq!(on_item(&r, cx), Some("defer-hour"));
    cx.simulate_keystrokes("up");
    assert_eq!(on_item(&r, cx), Some("pick-time"));
    cx.simulate_keystrokes("down");
    assert_eq!(on_item(&r, cx), Some("defer-hour"));
    cx.simulate_keystrokes("down");
    assert_eq!(on_item(&r, cx), Some("defer-tomorrow"));
    cx.simulate_keystrokes("end");
    assert_eq!(on_item(&r, cx), Some("pick-time"));
    only_local(&r, "");
}

#[gpui::test]
fn in_triage_the_arrows_stay_in_an_open_menu(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    cx.simulate_resize(size(px(1024.), px(680.)));
    cx.simulate_keystrokes(super::more::TOGGLE);
    click(cx, MORE);
    assert_eq!(on_item(&r, cx), Some("show-raw"));
    cx.simulate_keystrokes("down");
    assert_ne!(on_item(&r, cx), Some("show-raw"));
    assert!(on_item(&r, cx).is_some());
    assert_eq!(super::selected(&r, cx), Some(id(1)), "the card stays");
    only_local(&r, "");
}

#[gpui::test]
fn the_filter_menu_takes_home_and_end_too(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    click(cx, "inbox-filter");
    let v = r.inbox(cx);
    let at = |cx: &mut VisualTestContext| {
        let options = v.read_with(cx, |v, _| v.filters.options.clone());
        cx.update(|w, _| options.iter().position(|h| h.is_focused(w)))
    };
    cx.simulate_keystrokes("down");
    let from = at(cx).unwrap();
    for (key, to) in [("end", 3), ("down", 0), ("up", 3), ("home", 0), ("up", 3)] {
        cx.simulate_keystrokes(key);
        assert_eq!(at(cx), Some(to), "after {key} (from {from})");
    }
    assert!(cx.debug_bounds("filter-decided").is_some(), "still open");
    only_local(&r, "");
}
