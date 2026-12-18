//! The shell tool, Inbox projection and actual client on a private socket.
use super::*;
use more::{click, enter};

const KEY: &str = if cfg!(target_os = "macos") {
    "cmd-shift-f"
} else {
    "ctrl-shift-f"
};
const START: &str = "focus.start";
const STOP: &str = "focus.stop";

fn summary() -> Value {
    json!({"change":"summary","summary": cards().api.inbox.unwrap().summary})
}

fn active() -> Value {
    let mut change = summary();
    change["summary"]["focus"] =
        json!({"started_at":"2026-12-15T10:56:00Z","until":"2026-12-15T12:56:00Z","held":6});
    change
}

#[gpui::test]
fn keyboard_starts_the_default_and_can_end_it(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(4), |_| {}, |_| {}, cx);
    cx.simulate_keystrokes(KEY);
    assert!(cx.debug_bounds("focus-default").is_some());
    enter(cx);
    until(cx, &[], |_| !r.sent(START).is_empty());
    assert_eq!(r.sent(START)[0].params, json!({}));
    r.push(active(), cx);
    assert!(cx.debug_bounds("1 h 32 min").is_some());
    assert!(cx.debug_bounds("held").is_some());
    assert!(cx.debug_bounds("row-cancel").is_some());
    cx.simulate_keystrokes(KEY);
    enter(cx);
    until(cx, &[], |_| !r.sent(STOP).is_empty());
    assert_eq!(r.sent(STOP)[0].params, json!({}));
    r.push(summary(), cx);
    assert!(cx.debug_bounds("held").is_none());
    assert_eq!(r.sent(START).len(), 1);
    assert_eq!(r.sent(STOP).len(), 1);
}

#[gpui::test]
fn exception_is_the_live_flag_even_if_the_revision_never_changes(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(4), |_| {}, |_| {}, cx);
    assert!(cx.debug_bounds("focus-exception").is_none());
    r.push(active(), cx);
    assert!(cx.debug_bounds("focus-exception").is_some());
    click(cx, "held");
    let mut row = r.row(4, cx).unwrap();
    row.breaks_through = None;
    r.push_row(row.clone(), cx);
    assert!(cx.debug_bounds("focus-exception").is_none());
    for rule in [
        json!({"rule":"direct_message","from":{"name":"sam","id":"A"}}),
        json!({"rule":"promise_due","due":"2026-12-15"}),
    ] {
        row.breaks_through = Some(serde_json::from_value(rule).unwrap());
        r.push_row(row.clone(), cx);
        assert!(cx.debug_bounds("focus-exception").is_some());
    }
    r.push(summary(), cx);
    assert!(cx.debug_bounds("focus-exception").is_none());
}

#[gpui::test]
fn starting_focus_during_an_edit_keeps_only_that_edit_and_exceptions(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    let card = r.card(cx);
    cx.simulate_keystrokes("e end g i");
    r.push(active(), cx);
    assert!(cx.debug_bounds("held").is_some());
    cx.simulate_keystrokes("g a");
    assert!(card.read_with(cx, |c, cx| {
        c.edited_payload(cx).unwrap()["text"]
            .as_str()
            .unwrap()
            .ends_with("giga")
    }));
    assert!(r.sent("proposals.save_draft").is_empty());
    cx.simulate_keystrokes("escape");
    assert!(r.fake.wait_for("proposals.save_draft", 1));
    assert_ne!(
        r.inbox(cx).read_with(cx, |v, _| v.selected().cloned()),
        Some(id(1))
    );
}

fn capabilities(f: &FakeDaemon, allowed: Value) {
    let mut answer = golden("methods/hello.json")["response"].take();
    answer["result"]["capabilities"] = allowed;
    f.set_hello(serde_json::from_value(answer).unwrap());
}

#[gpui::test]
fn only_operate_can_end_without_replacing(cx: &mut TestAppContext) {
    let (r, cx) = rig(
        id(4),
        |_| {},
        |f| capabilities(f, json!(["read", "operate"])),
        cx,
    );
    cx.simulate_keystrokes(KEY);
    assert!(cx.debug_bounds("focus-menu").is_none());
    r.push(active(), cx);
    click(cx, "focus-tool");
    assert!(cx.debug_bounds("focus-default").is_none());
    click(cx, "focus-stop");
    assert!(r.fake.wait_for(STOP, 1));
    assert!(r.sent(START).is_empty());
}

#[gpui::test]
fn explicit_restart_uses_minutes_even_without_operate(cx: &mut TestAppContext) {
    let (r, cx) = rig(
        id(4),
        |_| {},
        |f| capabilities(f, json!(["read", "decide"])),
        cx,
    );
    r.push(active(), cx);
    cx.simulate_keystrokes(KEY);
    assert!(cx.debug_bounds("focus-stop").is_none());
    click(cx, "focus-120");
    assert!(r.fake.wait_for(START, 1));
    assert_eq!(r.sent(START)[0].params, json!({"minutes":120}));
    assert!(r.sent(STOP).is_empty());
}

#[gpui::test]
fn repeat_duplicate_and_late_reply_do_not_replace_focus(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(4), |_| {}, |f| f.silence(START), cx);
    r.push(active(), cx);
    cx.simulate_keystrokes(KEY);
    cx.simulate_keystrokes("tab down");
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse("enter").unwrap(),
        is_held: true,
        prefer_character_input: false,
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("focus-30").is_some());
    enter(cx);
    enter(cx);
    assert!(r.fake.wait_for(START, 1));
    assert_eq!(r.sent(START)[0].params, json!({"minutes":30}));
    let mut new = active();
    new["summary"]["focus"]["until"] = json!("2026-12-15T11:54:00Z");
    r.push(new, cx);
    assert!(cx.debug_bounds("focus-menu").is_none());
    cx.simulate_keystrokes(KEY);
    r.fake
        .send(
            &encode_line(&Response::error(
                r.sent(START)[0].id,
                ApiError::new(ApiErrorCode::Forbidden, "diagnostic"),
            ))
            .unwrap(),
        )
        .unwrap();
    r.push_row(r.row(4, cx).unwrap(), cx);
    assert!(cx.debug_bounds("30 min").is_some());
    assert!(cx.debug_bounds("focus-error").is_none());
    assert!(cx.debug_bounds("focus-stop").is_some());
    assert_eq!(r.sent(START).len(), 1);
    assert!(r.sent(STOP).is_empty());
}

#[gpui::test]
fn refusal_stays_in_the_menu_and_escape_restores_navigation(cx: &mut TestAppContext) {
    let (r, cx) = rig(
        id(4),
        |_| {},
        |f| {
            f.answer_with(
                START,
                Response::error(0, ApiError::new(ApiErrorCode::Forbidden, "diagnostic")),
            )
        },
        cx,
    );
    cx.simulate_keystrokes(KEY);
    click(cx, "focus-60");
    until(cx, &[], |cx| cx.debug_bounds("focus-error").is_some());
    assert_eq!(r.sent(START)[0].params, json!({"minutes":60}));
    cx.simulate_keystrokes("escape");
    assert!(cx.debug_bounds("focus-menu").is_none());
    assert!(cx.update(|w, cx| r.shell.read(cx).first_focus(cx).is_focused(w)));
    assert_eq!(r.sent(START).len(), 1);
}

#[gpui::test]
fn disconnect_cancels_the_menu_and_never_replays(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(4), |_| {}, |f| f.silence(START), cx);
    cx.simulate_keystrokes(KEY);
    enter(cx);
    assert!(r.fake.wait_for(START, 1));
    r.fake.hang_up();
    until(cx, &[], |cx| {
        cx.update(|_, cx| {
            Store::global(cx)
                .unwrap()
                .read(cx)
                .client()
                .connection()
                .is_none()
        })
    });
    assert!(cx.debug_bounds("focus-menu").is_none());
    cx.simulate_keystrokes(KEY);
    assert!(cx.debug_bounds("focus-menu").is_none());
    cx.executor().advance_clock(Duration::from_millis(250));
    until(cx, &[], |cx| {
        cx.update(|_, cx| Store::global(cx).unwrap().read(cx).has_inbox_snapshot())
    });
    cx.simulate_keystrokes(KEY);
    assert!(cx.debug_bounds("focus-default").is_some());
    assert_eq!(r.sent(START).len(), 1);
}

#[gpui::test]
fn expiry_waits_for_the_summary_without_writing(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(4), |_| {}, |_| {}, cx);
    r.push(active(), cx);
    for (at, label) in [("12:55:50", "1 min"), ("12:56:01", "Checking…")] {
        cx.update(|_, cx| {
            cx.set_global(Clock::Fixed(format!("2026-12-15T{at}Z").parse().unwrap()))
        });
        cx.executor().advance_clock(Duration::from_secs(60));
        cx.run_until_parked();
        assert!(cx.debug_bounds(label).is_some(), "{label}");
        assert!(cx.debug_bounds("held").is_some());
    }
    r.push(summary(), cx);
    assert!(cx.debug_bounds("held").is_none());
    assert!(r.sent(STOP).is_empty());
}

#[gpui::test]
fn editor_keeps_the_shortcut_and_outside_click_dismisses_only_the_menu(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    cx.simulate_keystrokes("e end");
    cx.simulate_keystrokes(KEY);
    assert!(cx.debug_bounds("focus-menu").is_none());
    click(cx, "focus-tool");
    assert!(cx.debug_bounds("focus-menu").is_some());
    cx.simulate_click(gpui::point(px(300.), px(300.)), Default::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("focus-menu").is_none());
    cx.simulate_keystrokes("g a");
    assert!(r.card(cx).read_with(cx, |c, cx| {
        c.edited_payload(cx).unwrap()["text"]
            .as_str()
            .unwrap()
            .ends_with("ga")
    }));
    assert!(r.sent(START).is_empty());
}

#[gpui::test]
fn focus_does_not_open_on_top_of_a_dialog(cx: &mut TestAppContext) {
    use gpui_component::WindowExt as _;
    let (r, cx) = rig(id(4), |_| {}, |_| {}, cx);
    cx.update(|w, cx| w.open_dialog(cx, |d, _, _| d.title("Confirm")));
    cx.simulate_keystrokes(KEY);
    assert!(cx.debug_bounds("focus-menu").is_none());
    assert!(r.sent(START).is_empty());
}

#[gpui::test]
fn a_reply_alone_does_not_install_a_focus_period(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(4), |_| {}, |f| f.silence(START), cx);
    cx.simulate_keystrokes(KEY);
    enter(cx);
    assert!(r.fake.wait_for(START, 1));
    r.fake
        .send(
            &encode_line(
                &Response::ok(r.sent(START)[0].id, &active()["summary"]["focus"]).unwrap(),
            )
            .unwrap(),
        )
        .unwrap();
    r.push_row(r.row(4, cx).unwrap(), cx);
    assert!(cx.debug_bounds("focus-pending").is_some());
    assert!(cx.debug_bounds("held").is_none());
    cx.simulate_keystrokes("escape");
    cx.simulate_keystrokes(KEY);
    enter(cx);
    assert_eq!(r.sent(START).len(), 1);
    r.push(active(), cx);
    assert!(cx.debug_bounds("focus-menu").is_none());
    assert!(cx.debug_bounds("held").is_some());
}

#[gpui::test]
fn only_one_alert_and_held_rows_match_the_focus_frame(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(4), |_| {}, |_| {}, cx);
    let mut gone = r.row(5, cx).unwrap();
    gone.state = ProposalState::Pending;
    r.push_row(gone, cx);
    r.push(active(), cx);
    let view = r.inbox(cx);
    let rows = view.read_with(cx, |v, cx| {
        v.entries(Store::global(cx).unwrap().read(cx).inbox().unwrap())
    });
    assert!(matches!(&rows[..],[Entry::Row(RowId::Proposal(p)), Entry::Held(6,_)] if p == &id(4)));
    assert!(
        cx.debug_bounds("Urgent · alert firing for 22 min")
            .is_some()
    );
    let point = cx.debug_bounds("held").unwrap().center();
    cx.simulate_mouse_down(point, gpui::MouseButton::Left, Default::default());
    let mut replaced = active();
    replaced["summary"]["focus"]["until"] = json!("2026-12-15T13:00:00Z");
    r.push(replaced, cx);
    cx.simulate_mouse_up(point, gpui::MouseButton::Left, Default::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("held").is_some());
    click(cx, "held");
    assert!(cx.debug_bounds("held").is_none());
}

#[gpui::test]
fn window_deactivation_dismisses_the_menu_without_starting(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(4), |_| {}, |_| {}, cx);
    cx.update(|w, _| w.activate_window());
    cx.simulate_keystrokes(KEY);
    assert!(cx.debug_bounds("focus-menu").is_some());
    cx.deactivate_window();
    cx.run_until_parked();
    assert!(cx.debug_bounds("focus-menu").is_none());
    assert!(r.sent(START).is_empty());
}

#[gpui::test]
fn triage_can_cancel_the_countdown_with_focus_and_the_timer(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(4), |_| {}, |_| {}, cx);
    cx.simulate_resize(size(px(1024.), px(680.)));
    cx.simulate_keystrokes(more::TOGGLE);
    r.push(active(), cx);
    let nav = cx.debug_bounds("triage-next").unwrap();
    let tool = cx.debug_bounds("focus-tool").unwrap();
    assert!(nav.right() < tool.left());
    click(cx, "row-cancel");
    assert!(r.fake.wait_for("proposals.cancel_countdown", 1));
    assert_eq!(
        r.sent("proposals.cancel_countdown")[0].params,
        json!({"id":id(5)})
    );
    assert!(r.sent(STOP).is_empty());
}

#[gpui::test]
fn the_menu_takes_home_and_end(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(4), |_| {}, |_| {}, cx);
    cx.simulate_keystrokes(KEY);
    assert!(cx.debug_bounds("focus-default").is_some());
    // End: the last, 2 h.
    cx.simulate_keystrokes("down end");
    enter(cx);
    until(cx, &[], |_| !r.sent(START).is_empty());
    assert_eq!(r.sent(START)[0].params, json!({"minutes":120}));
    r.push(active(), cx);
    // Home: the first, End focus.
    cx.simulate_keystrokes(KEY);
    assert!(cx.debug_bounds("focus-stop").is_some());
    cx.simulate_keystrokes("down down home");
    enter(cx);
    until(cx, &[], |_| !r.sent(STOP).is_empty());
    assert_eq!(r.sent(START).len(), 1);
}
