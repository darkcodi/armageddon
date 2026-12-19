//! Shell keyboard and pointer interaction on the Inbox's private socket.
use super::*;
use more::{click, enter};

const SEARCH: &str = "search.query";
const OPEN: &str = if cfg!(target_os = "macos") {
    "cmd-k"
} else {
    "ctrl-k"
};

fn query(cx: &mut VisualTestContext, words: &str) {
    cx.simulate_keystrokes(OPEN);
    assert!(cx.debug_bounds("palette").is_some());
    type_into(cx, words);
}

fn type_into(cx: &mut VisualTestContext, words: &str) {
    cx.simulate_input(words);
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_millis(200));
    cx.run_until_parked();
}

#[gpui::test]
fn enter_opens_the_exact_workstream(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    query(cx, "pay-42");
    until(cx, &[], |cx| cx.debug_bounds("palette-row-0").is_some());
    assert_eq!(r.sent(SEARCH)[0].params, json!({"text":"pay-42"}));
    enter(cx);
    until(cx, &[], |_| !r.sent("workstreams.get").is_empty());
    assert_eq!(
        r.sent("workstreams.get")[0].params,
        json!({"id":"ws_01JFW0000000000000000PAY42"})
    );
    assert!(r.sent("workstreams.mark_shown").is_empty());
}

#[gpui::test]
fn query_words_never_start_focus(cx: &mut TestAppContext) {
    let (r, cx) = rig(
        id(1),
        |_| {},
        |d| d.answer_with(SEARCH, Response::ok(0, &json!({})).unwrap()),
        cx,
    );
    query(cx, "focus");
    until(cx, &[], |cx| cx.debug_bounds("palette-focus").is_some());
    assert!(r.sent("focus.start").is_empty());
    click(cx, "palette-focus");
    until(cx, &[], |_| !r.sent("focus.start").is_empty());
    assert_eq!(r.sent("focus.start")[0].params, json!({"minutes":120}));
}

#[gpui::test]
fn dismiss_restores_the_list_without_an_action(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    click(cx, "search-tool");
    cx.simulate_keystrokes("g a i e r x escape");
    assert!(cx.debug_bounds("palette").is_none());
    assert_eq!(
        r.shell.read_with(cx, |s, _| s.place()),
        crate::shell::Place::Inbox
    );
    let list = r.inbox(cx);
    assert!(cx.update(|w, cx| list.read(cx).list_focus().is_focused(w)));
    assert!(r.sent("agents.investigate").is_empty());
    assert!(r.sent("proposals.approve").is_empty());
}

fn hit(cx: &mut VisualTestContext) {
    until(cx, &[], |cx| cx.debug_bounds("palette-row-0").is_some());
}

#[gpui::test]
fn decision_routes_by_the_matching_brief(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(4), |_| {}, |_| {}, cx);
    query(cx, "pay-42");
    hit(cx);
    cx.simulate_keystrokes("down");
    enter(cx);
    until(cx, &[], |cx| {
        r.inbox(cx)
            .read_with(cx, |i, _| i.selected() == Some(&id(1)))
    });
    assert!(cx.debug_bounds("palette").is_none());
    assert!(r.sent("proposals.approve").is_empty());
}

#[gpui::test]
fn keyboard_filters_and_escape_stay_with_search(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    cx.simulate_resize(size(px(1024.), px(680.)));
    query(cx, "pay-42");
    hit(cx);
    cx.simulate_keystrokes("tab");
    enter(cx);
    assert!(cx.debug_bounds("palette-section").is_some());
    cx.executor().advance_clock(Duration::from_millis(200));
    until(cx, &[], |_| r.sent(SEARCH).len() == 2);
    assert_eq!(
        r.sent(SEARCH)[1].params,
        json!({"text":"pay-42","section":"workstreams"})
    );
    cx.simulate_keystrokes("escape");
    assert!(cx.debug_bounds("palette-results").is_some());
    cx.simulate_keystrokes("escape");
    assert!(cx.debug_bounds("palette").is_none());
}

#[gpui::test]
fn a_watch_only_prefills_the_verified_link(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    query(cx, "pay-42");
    hit(cx);
    click(cx, "palette-watch");
    until(cx, &[], |cx| cx.debug_bounds("ws-subject-0").is_some());
    assert_eq!(
        r.sent("workstreams.get")[0].params,
        json!({"id":"ws_01JFW0000000000000000PAY42"})
    );
    assert!(r.sent("workstreams.watch").is_empty());
}

#[gpui::test]
fn a_held_enter_never_opens_a_result(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    query(cx, "pay-42");
    hit(cx);
    let key = gpui::Keystroke::parse("enter").unwrap();
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: key.clone(),
        is_held: true,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke: key });
    cx.run_until_parked();
    assert!(cx.debug_bounds("palette-row-0").is_some());
    assert!(r.sent("workstreams.get").is_empty());
}

fn hits() -> Value {
    golden("methods/search.query.json")["response"]["result"].take()
}

fn settle(cx: &mut VisualTestContext) {
    cx.executor().advance_clock(Duration::from_millis(200));
    cx.run_until_parked();
}

#[gpui::test]
fn typing_and_late_replies_retire_the_old_destination(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    query(cx, "pay");
    hit(cx);
    r.fake.silence(SEARCH);
    type_into(cx, "-");
    until(cx, &[], |_| r.sent(SEARCH).len() == 2);
    enter(cx);
    assert!(cx.debug_bounds("palette-row-0").is_none());
    type_into(cx, "42");
    until(cx, &[], |_| r.sent(SEARCH).len() == 3);
    let requests = r.sent(SEARCH);
    for (i, h) in [(2, json!({"events":hits()["events"]})), (1, hits())] {
        r.fake
            .send(&encode_line(&Response::ok(requests[i].id, &h).unwrap()).unwrap())
            .unwrap();
    }
    // A later change over the same socket is a barrier for both answers.
    let mut row = cards().api.proposals[0].brief.clone();
    row.place = None;
    r.push_row(row, cx);
    hit(cx);
    enter(cx);
    assert!(cx.debug_bounds("palette-detail").is_some());
    assert!(r.sent("workstreams.get").is_empty());
}

#[gpui::test]
fn another_revision_is_only_a_search_result(cx: &mut TestAppContext) {
    let (r, cx) = rig(
        id(4),
        |_| {},
        |d| {
            let mut h = hits();
            h["decisions"][0]["item"]["what"]["revision"] = json!(41);
            d.answer_with(SEARCH, Response::ok(0, &h).unwrap());
        },
        cx,
    );
    query(cx, "pay-42");
    hit(cx);
    click(cx, "palette-row-1");
    assert!(cx.debug_bounds("palette-detail").is_some());
    assert_eq!(
        r.inbox(cx).read_with(cx, |i, _| i.selected().cloned()),
        Some(id(4))
    );
    assert!(r.sent("proposals.approve").is_empty());
}

#[gpui::test]
fn pages_keep_the_filters_and_skip_duplicate_ids(cx: &mut TestAppContext) {
    let (r, cx) = rig(
        id(1),
        |_| {},
        |d| {
            let h = hits();
            d.handle(SEARCH, move |req| {
                let mut data = h.clone();
                if req.params["section"] == "workstreams" {
                    if req.params["before"].is_null() {
                        data["next"] = json!("page-two");
                    } else {
                        let mut other = data["workstreams"][0].clone();
                        other["item"]["id"] = json!("ws_01JFW0000000000000000PAY43");
                        data["workstreams"].as_array_mut()?.push(other);
                    }
                }
                Some((Response::ok(req.id, &data).ok()?, vec![]))
            });
        },
        cx,
    );
    query(cx, "pay");
    hit(cx);
    for control in ["palette-results", "palette-bridge", "palette-date"] {
        click(cx, control);
        settle(cx);
        until(cx, &[], |cx| cx.debug_bounds("palette-more").is_some());
    }
    let mut q = r.sent(SEARCH).last().unwrap().params.clone();
    for field in ["bridge", "from", "to"] {
        assert!(q[field].is_string(), "{field} missing");
    }
    click(cx, "palette-more");
    until(cx, &[], |cx| cx.debug_bounds("palette-row-1").is_some());
    q["before"] = json!("page-two");
    assert_eq!(r.sent(SEARCH).last().unwrap().params, q);
    assert!(cx.debug_bounds("palette-row-2").is_none());
    enter(cx);
    until(cx, &[], |_| !r.sent("workstreams.get").is_empty());
    assert_eq!(
        r.sent("workstreams.get")[0].params["id"],
        "ws_01JFW0000000000000000PAY43"
    );
}

#[gpui::test]
fn the_editor_keeps_its_keys_and_the_palette_cannot_leave_it(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    cx.simulate_keystrokes("e end");
    cx.simulate_keystrokes(OPEN);
    assert!(cx.debug_bounds("palette").is_none());
    cx.simulate_keystrokes("end g a");
    click(cx, "search-tool");
    cx.simulate_keystrokes("down down");
    enter(cx);
    assert!(cx.debug_bounds("palette-message").is_some());
    cx.simulate_keystrokes("escape g i");
    assert!(r.card(cx).read_with(cx, |c, cx| {
        c.edited_payload(cx).unwrap()["text"]
            .as_str()
            .unwrap()
            .ends_with("gagi")
    }));
    assert!(r.sent("proposals.save_draft").is_empty());
}

#[gpui::test]
fn palette_waits_for_dialogs_and_focus_menu(cx: &mut TestAppContext) {
    use gpui_component::WindowExt as _;
    let (_r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    click(cx, "focus-tool");
    cx.simulate_keystrokes(OPEN);
    assert!(cx.debug_bounds("palette").is_none());
    cx.simulate_keystrokes("escape");
    cx.update(|w, cx| w.open_dialog(cx, |d, _, _| d.title("Confirm")));
    cx.simulate_keystrokes(OPEN);
    assert!(cx.debug_bounds("palette").is_none());
}

#[gpui::test]
fn go_to_activity_is_an_explicit_choice(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    cx.simulate_keystrokes(OPEN);
    enter(cx);
    assert!(cx.debug_bounds("palette").is_some());
    cx.simulate_keystrokes("down down down");
    enter(cx);
    assert_eq!(
        r.shell.read_with(cx, |s, _| s.place()),
        crate::shell::Place::Activity
    );
    assert!(r.sent(SEARCH).is_empty());
}

#[gpui::test]
fn add_bridge_does_not_replace_a_settings_review_opening_at_the_same_time(cx: &mut TestAppContext) {
    use crate::settings_window::Page;
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    let before = cx.update(|_, cx| {
        crate::app::windows_for_tests(cx);
        let before = cx.windows().len();
        crate::app::open_settings(Some(Page::Autonomy), cx);
        crate::app::add_bridge(cx);
        before
    });
    until(cx, &[], |cx| {
        cx.update(|_, cx| crate::app::settings_page(cx).is_some())
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        assert_eq!(crate::app::settings_page(cx), Some(Page::Autonomy));
        assert_eq!(cx.windows().len(), before + 1);
    });
    assert!(r.sent("bridges.register").is_empty());
}

#[gpui::test]
fn add_bridge_opens_settings_without_registering(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    cx.update(|_, cx| crate::app::windows_for_tests(cx));
    cx.simulate_keystrokes(OPEN);
    click(cx, "palette-add");
    until(cx, &[], |cx| {
        cx.update(|_, cx| crate::app::settings_page(cx).is_some())
    });
    assert!(!cx.update(|_, cx| crate::app::add_bridge(cx)));
    assert!(r.sent("bridges.register").is_empty());
}

#[gpui::test]
fn read_only_omits_commands_that_need_more(cx: &mut TestAppContext) {
    let (_r, cx) = rig(
        id(1),
        |_| {},
        |d| {
            let mut hello = golden("methods/hello.json")["response"].take();
            hello["result"]["capabilities"] = json!(["read"]);
            d.set_hello(serde_json::from_value(hello).unwrap());
        },
        cx,
    );
    cx.simulate_keystrokes(OPEN);
    assert!(cx.debug_bounds("palette-row-0").is_some());
    for tag in ["palette-add", "palette-focus", "palette-new"] {
        assert!(cx.debug_bounds(tag).is_none());
    }
    type_into(cx, "pay-42");
    hit(cx);
    assert!(cx.debug_bounds("palette-watch").is_none());
    assert!(cx.debug_bounds("palette-ask").is_none());
}

#[gpui::test]
fn disconnect_drops_results_and_keeps_local_go_to(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    query(cx, "pay-42");
    hit(cx);
    r.fake.hang_up();
    until(cx, &[], |cx| {
        cx.update(|_, cx| Store::global(cx).unwrap().read(cx).client().offline())
    });
    enter(cx);
    assert!(cx.debug_bounds("palette-row-0").is_none());
    assert!(cx.debug_bounds("palette-message").is_some());
    assert!(r.sent("workstreams.get").is_empty());
    cx.simulate_keystrokes("escape");
    cx.simulate_keystrokes(OPEN);
    assert!(cx.debug_bounds("palette-focus").is_none());
    assert!(cx.debug_bounds("palette-new").is_none());
    assert!(cx.debug_bounds("palette-row-0").is_some());
}

#[gpui::test]
fn too_long_never_goes_to_the_daemon(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    query(cx, &"é".repeat(201));
    assert!(cx.debug_bounds("palette-message").is_some());
    assert!(cx.debug_bounds("palette-ask").is_none());
    assert!(r.sent(SEARCH).is_empty());
}

const ASK: &str = if cfg!(target_os = "macos") {
    "cmd-enter"
} else {
    "ctrl-enter"
};

fn ask_rig(cx: &mut TestAppContext) -> (Rig, &mut VisualTestContext) {
    let (r, cx) = rig(
        id(1),
        |_| {},
        |d| {
            d.answer_with("agents.assistant", Response::ok(0, &json!({})).unwrap());
            d.silence("agents.ask");
        },
        cx,
    );
    cx.update(|w, _| w.activate_window());
    cx.run_until_parked();
    (r, cx)
}

fn ask_key(cx: &mut VisualTestContext, held: bool) {
    let keystroke = gpui::Keystroke::parse(ASK).unwrap();
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: held,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke });
    cx.run_until_parked();
}

fn reviewing(r: &Rig, cx: &mut VisualTestContext) {
    assert!(cx.debug_bounds("palette").is_none());
    assert!(cx.debug_bounds("ask-panel").is_some());
    until(cx, &[], |cx| cx.debug_bounds("ask-note").is_none());
    assert!(r.sent("agents.ask").is_empty());
    assert!(r.sent("workstreams.get").is_empty());
}

#[gpui::test]
fn palette_ask_shortcut_requires_another_press_to_send(cx: &mut TestAppContext) {
    let (r, cx) = ask_rig(cx);
    query(cx, " Où en est PAY-42 ? ");
    hit(cx);
    ask_key(cx, true);
    assert!(cx.debug_bounds("palette").is_some());
    assert!(r.sent("agents.assistant").is_empty());
    ask_key(cx, false);
    reviewing(&r, cx);
    ask_key(cx, true);
    assert!(r.sent("agents.ask").is_empty());
    assert!(cx.debug_bounds("ask-clear").is_some());
    enter(cx);
    assert!(r.fake.wait_for("agents.ask", 1));
    let sent = r.sent("agents.ask");
    assert_eq!(sent.len(), 1);
    let turn = &sent[0].params["turn"];
    assert_eq!(turn["text"], " Où en est PAY-42 ? ");
    assert_eq!(turn["selection"]["id"], id(1).as_str());
    assert_eq!(
        turn["selection"]["revision"],
        json!(r.row(1, cx).unwrap())["what"]["revision"]
    );
}

#[gpui::test]
fn palette_ask_footer_can_remove_context_and_edit_before_sending(cx: &mut TestAppContext) {
    let (r, cx) = ask_rig(cx);
    cx.simulate_resize(size(px(1024.), px(680.)));
    query(cx, "pay-42");
    hit(cx);
    click(cx, "palette-ask");
    reviewing(&r, cx);
    cx.simulate_input("?");
    click(cx, "ask-clear");
    click(cx, "ask-submit");
    assert!(r.fake.wait_for("agents.ask", 1));
    assert_eq!(
        r.sent("agents.ask")[0].params["turn"],
        json!({"turn":"question","text":"pay-42?", "selection":{"selection":"none"}})
    );
}

#[gpui::test]
fn palette_ask_leaves_an_unfinished_question_alone(cx: &mut TestAppContext) {
    let (r, cx) = ask_rig(cx);
    click(cx, "ask-toggle");
    reviewing(&r, cx);
    cx.simulate_input("Original question");
    cx.simulate_keystrokes("escape");
    assert!(cx.debug_bounds("ask-panel").is_none());
    query(cx, "pay-42");
    hit(cx);
    cx.simulate_keystrokes("tab tab");
    enter(cx);
    assert!(cx.debug_bounds("palette-message").is_some());
    assert!(cx.debug_bounds("palette").is_some());
    assert!(cx.debug_bounds("ask-panel").is_none());
    cx.simulate_keystrokes("escape");
    click(cx, "ask-toggle");
    reviewing(&r, cx);
    enter(cx);
    assert!(r.fake.wait_for("agents.ask", 1));
    assert_eq!(
        r.sent("agents.ask")[0].params["turn"]["text"],
        "Original question"
    );
}

#[gpui::test]
fn palette_ask_release_cannot_pick_up_a_new_query(cx: &mut TestAppContext) {
    let (r, cx) = ask_rig(cx);
    query(cx, "pay-42");
    hit(cx);
    let point = cx.debug_bounds("palette-ask").unwrap().center();
    cx.simulate_mouse_down(point, gpui::MouseButton::Left, Default::default());
    type_into(cx, "?");
    hit(cx);
    cx.simulate_mouse_up(point, gpui::MouseButton::Left, Default::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("palette").is_some());
    assert!(r.sent("agents.assistant").is_empty());
    click(cx, "palette-ask");
    reviewing(&r, cx);
}

#[gpui::test]
fn palette_ask_keeps_a_dropped_chip_and_never_overwrites_a_pending_turn(cx: &mut TestAppContext) {
    let (r, cx) = ask_rig(cx);
    click(cx, "ask-toggle");
    reviewing(&r, cx);
    click(cx, "ask-clear");
    click(cx, "search-tool");
    type_into(cx, "pay-42");
    hit(cx);
    cx.simulate_keystrokes("shift-tab");
    enter(cx);
    reviewing(&r, cx);
    assert!(cx.debug_bounds("ask-clear").is_none());
    enter(cx);
    assert!(r.fake.wait_for("agents.ask", 1));
    click(cx, "search-tool");
    type_into(cx, "something else");
    hit(cx);
    ask_key(cx, false);
    assert!(cx.debug_bounds("palette").is_some());
    assert!(cx.debug_bounds("palette-message").is_some());
    let calls = r.sent("agents.ask");
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].params["turn"],
        json!({"turn":"question","text":"pay-42","selection":{"selection":"none"}})
    );
}

#[gpui::test]
fn palette_ask_before_search_replies_needs_no_match(cx: &mut TestAppContext) {
    let (r, cx) = ask_rig(cx);
    r.fake.silence(SEARCH);
    query(cx, "What am I blocking?");
    assert!(r.fake.wait_for(SEARCH, 1));
    ask_key(cx, false);
    reviewing(&r, cx);
    r.fake
        .send(&encode_line(&Response::ok(r.sent(SEARCH)[0].id, &hits()).unwrap()).unwrap())
        .unwrap();
    enter(cx);
    assert!(r.fake.wait_for("agents.ask", 1));
    assert_eq!(
        r.sent("agents.ask")[0].params["turn"]["text"],
        "What am I blocking?"
    );
    assert!(r.sent("workstreams.get").is_empty());
}

#[gpui::test]
fn restart_requires_its_own_press_after_a_focus_change(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(4), |_| {}, |_| {}, cx);
    cx.simulate_keystrokes(OPEN);
    let point = cx.debug_bounds("palette-focus").unwrap().center();
    cx.simulate_mouse_down(point, gpui::MouseButton::Left, Default::default());
    let mut summary = serde_json::to_value(cards().api.inbox.unwrap().summary).unwrap();
    summary["focus"] =
        json!({"started_at":"2026-12-15T10:56:00Z","until":"2026-12-15T12:56:00Z","held":6});
    r.push(json!({"change":"summary","summary":summary}), cx);
    cx.simulate_mouse_up(point, gpui::MouseButton::Left, Default::default());
    cx.run_until_parked();
    assert!(r.sent("focus.start").is_empty());
    assert!(r.shell.read_with(cx, |s, _| {
        s.palette_labels()
            .contains(&"Restart focus for 2 h".to_owned())
    }));
    click(cx, "palette-focus");
    assert!(r.fake.wait_for("focus.start", 1));
    assert_eq!(r.sent("focus.start").len(), 1);
    assert_eq!(r.sent("focus.start")[0].params, json!({"minutes":120}));
}

#[gpui::test]
fn a_watch_cannot_cross_bridges(cx: &mut TestAppContext) {
    let (r, cx) = rig(
        id(1),
        |_| {},
        |d| {
            let mut page = golden("methods/workstreams.get.json")["response"]["result"].take();
            page["links"][0]["bridge"] = json!("other");
            d.answer_with("workstreams.get", Response::ok(0, &page).unwrap());
        },
        cx,
    );
    query(cx, "pay-42");
    hit(cx);
    click(cx, "palette-watch");
    until(cx, &[], |cx| cx.debug_bounds("ws-head").is_some());
    assert!(cx.debug_bounds("ws-subject-0").is_none());
    assert!(r.sent("workstreams.watch").is_empty());
}

#[gpui::test]
fn people_with_the_same_name_are_distinct_and_inert(cx: &mut TestAppContext) {
    let (r, cx) = rig(
        id(1),
        |_| {},
        |d| {
            let mut data = hits();
            data["people"] = json!(["a", "b"].map(|id| json!({
            "bridge":"slack","actor":{"name":"Dana\u{202e} Kim","id":id},
            "last_seen":"2026-12-15T11:00:00Z","matched":["Dana"]})));
            data["refs"][0]["link"] = json!("file:///local");
            d.answer_with(SEARCH, Response::ok(0, &data).unwrap());
        },
        cx,
    );
    query(cx, "Dana");
    hit(cx);
    let labels = r.shell.read_with(cx, |s, _| s.palette_labels());
    assert_eq!(
        labels
            .iter()
            .filter(|s| s.as_str() == r"Dana\u{202e} Kim")
            .count(),
        2
    );
    assert!(cx.debug_bounds("palette-web").is_none());
    click(cx, "palette-row-7");
    assert!(cx.debug_bounds("palette-detail").is_some());
    assert!(cx.debug_bounds("palette-source").is_none());
    enter(cx);
    assert!(r.sent("agents.investigate").is_empty());
}

#[gpui::test]
fn refusal_keeps_local_commands_without_auto_execution(cx: &mut TestAppContext) {
    let (r, cx) = rig(
        id(1),
        |_| {},
        |d| {
            d.answer_with(
                SEARCH,
                Response::error(0, ApiError::new(ApiErrorCode::Internal, "diagnostic only")),
            );
        },
        cx,
    );
    query(cx, "focus");
    until(cx, &[], |cx| cx.debug_bounds("palette-focus").is_some());
    assert!(cx.debug_bounds("palette-message").is_some());
    enter(cx);
    assert!(r.sent("focus.start").is_empty());
    assert!(cx.debug_bounds("palette").is_some());
}

#[gpui::test]
fn narrow_tab_reaches_the_search_button(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    cx.simulate_resize(size(px(1024.), px(680.)));
    // The card controls between the list and the tools depend on the proposal.
    let focused =
        |cx: &mut VisualTestContext| cx.update(|w, cx| r.shell.read(cx).search_focused(w));
    for _ in 0..24 {
        cx.simulate_keystrokes("tab");
        if focused(cx) {
            break;
        }
    }
    assert!(focused(cx));
    enter(cx);
    assert!(cx.debug_bounds("palette").is_some());
}

#[gpui::test]
fn opening_an_event_hit_shows_triage_inspector_and_run_navigates_to_agents(
    cx: &mut TestAppContext,
) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    query(cx, "pay-42");
    hit(cx);
    // Find the first event hit row in the search results.
    let event_index = r.shell.read_with(cx, |s, _| {
        s.palette_event_index()
            .expect("expected an event hit in golden search results")
    });
    let row_selector: &'static str = format!("palette-row-{event_index}").leak();
    click(cx, row_selector);
    until(cx, &[], |cx| {
        cx.debug_bounds("triage-audit-decision").is_some()
    });
    assert!(!r.sent("events.triage").is_empty());
    assert!(cx.debug_bounds("palette-detail").is_some());
    assert!(cx.debug_bounds("event-triage-inspector").is_some());
    assert!(cx.debug_bounds("triage-run-0").is_some());

    click(cx, "triage-run-0");
    until(cx, &[], |cx| {
        cx.debug_bounds("palette").is_none()
            && r.shell.read_with(cx, |s, _| s.place()) == crate::shell::Place::Agents
    });
}
