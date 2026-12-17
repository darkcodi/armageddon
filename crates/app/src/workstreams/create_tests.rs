use super::*;

const CREATE: &str = "workstreams.create";
const SEARCH: &str = "search.query";
const TITLE: &str = "PAY-57 Refund webhook retries";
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
fn submit(cx: &mut VisualTestContext, held: bool) {
    key(
        cx,
        if cfg!(target_os = "macos") {
            "cmd-enter"
        } else {
            "ctrl-enter"
        },
        held,
    );
}
fn start(cx: &mut VisualTestContext) {
    // Pointer tests need the link button at its resting position even when
    // the search reply arrives during the entrance animation.
    cx.update(|_, cx| cx.set_reduce_motion(true));
    cx.update(|w, _| w.activate_window());
    cx.run_until_parked();
    cx.simulate_keystrokes("g w");
    key(cx, "n", false);
    assert!(cx.debug_bounds("new-title").is_some());
    cx.simulate_input(TITLE);
}
fn hits(revision: &str) -> Value {
    json!({"refs":[{"bridge":"jira","ref":"jira:issue:PAY-57","link_revision":revision,"matched":[]}]})
}
#[gpui::test]
fn keyboard_creates_exactly_once_and_opens_the_returned_id(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        f.silence(GET);
        f.answer_with(SEARCH, Response::ok(0, &hits("rev-57")).unwrap())
    });
    cx.simulate_resize(size(px(1024.), px(680.)));
    start(cx);
    key(cx, "tab", false);
    cx.simulate_input("Refund\nwebhook");
    key(cx, "tab", false);
    cx.simulate_input("PAY-57");
    cx.executor().advance_clock(Duration::from_millis(200));
    wait(cx, |cx| cx.debug_bounds("new-hit-0").is_some());
    key(cx, "tab", false);
    key(cx, "enter", false);
    assert!(cx.debug_bounds("new-remove-0").is_some());
    assert!(r.requests(CREATE).is_empty());
    submit(cx, true);
    assert!(r.requests(CREATE).is_empty());
    submit(cx, false);
    wait(cx, |_| !r.requests(GET).is_empty());
    let sent = r.requests(CREATE);
    assert_eq!(sent.len(), 1);
    let p = &sent[0].params;
    assert_eq!(p["key"].as_str().unwrap().len(), 32);
    assert_eq!(
        *p,
        json!({"key":p["key"],"title":TITLE,"goal":"Refund\nwebhook","priority":"normal","links":[{"bridge":"jira","ref":"jira:issue:PAY-57","revision":"rev-57"}]})
    );
    assert_eq!(
        r.requests(GET)[0].params["id"],
        "ws_01JFW0000000000000000PAY57"
    );
    assert!(cx.debug_bounds("ws-goal").is_none());
    let created: Value = serde_json::from_str(include_str!(
        "../../../../fixtures/local_api/methods/workstreams.create.json"
    ))
    .unwrap();
    r.answer(
        GET,
        0,
        json!({"head":created["response"]["result"], "goal":p["goal"]}),
    );
    r.ready(cx);
    assert!(cx.debug_bounds("ws-goal").unwrap().size.height >= px(32.));
    assert_eq!(r.requests(CREATE).len(), 1);
}
#[gpui::test]
fn a_plus_opens_an_empty_form_without_applying(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |_| {});
    cx.update(|w, _| w.activate_window());
    cx.run_until_parked();
    cx.simulate_keystrokes("g w");
    click(cx, "ws-new");
    submit(cx, false);
    assert!(cx.debug_bounds("new-error").is_some());
    key(cx, "escape", false);
    assert!(cx.debug_bounds("new-title").is_none());
    assert!(r.requests(CREATE).is_empty());
    assert!(r.requests(SEARCH).is_empty());
}

fn find(cx: &mut VisualTestContext, text: &str) {
    click(cx, "new-query");
    cx.simulate_input(text);
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_millis(200));
    cx.run_until_parked();
}

fn result(cx: &mut VisualTestContext) {
    wait(cx, |cx| cx.debug_bounds("new-hit-0").is_some());
}

fn refused(cx: &mut VisualTestContext) {
    wait(cx, |cx| cx.debug_bounds("new-error").is_some());
}

#[gpui::test]
fn a_dropped_reply_requires_an_explicit_exact_retry(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| f.silence(CREATE));
    start(cx);
    click(cx, "new-submit");
    wait(cx, |_| !r.requests(CREATE).is_empty());
    click(cx, "new-submit");
    submit(cx, false);
    assert_eq!(r.requests(CREATE).len(), 1);
    r.fake.hang_up();
    wait(cx, |cx| cx.update(|_, cx| version(cx).is_none()));
    r.fake.speak(CREATE);
    cx.executor().advance_clock(Duration::from_secs(2));
    wait(cx, |cx| cx.update(|_, cx| version(cx).is_some()));
    refused(cx);
    submit(cx, false);
    assert_eq!(r.requests(CREATE).len(), 1);
    click(cx, "new-submit");
    wait(cx, |_| r.requests(CREATE).len() >= 2);
    let sent = r.requests(CREATE);
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].params, sent[1].params);
    assert_eq!(sent[0].params["title"], TITLE);
}

#[gpui::test]
fn refusal_keeps_the_form_and_allows_a_changed_submission(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        f.answer_with(
            CREATE,
            Response::error(0, ApiError::new(ApiErrorCode::InvalidParams, "private")),
        )
    });
    start(cx);
    click(cx, "new-submit");
    refused(cx);
    click(cx, "new-goal");
    cx.simulate_input("New goal");
    click(cx, "new-submit");
    wait(cx, |_| r.requests(CREATE).len() == 2);
    let sent = r.requests(CREATE);
    assert_ne!(sent[0].params["key"], sent[1].params["key"]);
    assert_eq!(sent[1].params["title"], TITLE);
    assert_eq!(sent[1].params["goal"], "New goal");
}

#[gpui::test]
fn a_changed_revision_during_review_blocks_dispatch(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        f.answer_with(SEARCH, Response::ok(0, &hits("old")).unwrap())
    });
    start(cx);
    find(cx, "PAY-57");
    result(cx);
    click(cx, "new-hit-0");
    assert!(cx.debug_bounds("new-remove-0").is_some());
    assert!(cx.debug_bounds("new-error").is_none());
    r.fake
        .answer_with(SEARCH, Response::ok(0, &hits("new")).unwrap());
    click(cx, "new-submit");
    refused(cx);
    assert_eq!(r.requests(SEARCH).len(), 2);
    assert!(r.requests(CREATE).is_empty());
    click(cx, "new-remove-0");
    click(cx, "new-submit");
    wait(cx, |_| !r.requests(CREATE).is_empty());
    assert!(r.requests(CREATE)[0].params.get("links").is_none());
}

#[gpui::test]
fn only_the_chosen_local_ref_and_bridge_survive_paging(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        f.handle(SEARCH, |r| {
            let page = if r.params["before"].is_null() {
                json!({
                    "refs":[{"bridge":"jira","ref":"jira:issue:PAY-57","matched":[]}],
                    "next":"cursor-57"
                })
            } else {
                json!({"refs":[
                    {"bridge":"jira","ref":"jira:issue:PAY-57","link_revision":"jira-1","matched":[]},
                    {"bridge":"other","ref":"jira:issue:PAY-57","link_revision":"other-2","matched":[]}
                ]})
            };
            Some((Response::ok(r.id, &page).unwrap(), vec![]))
        })
    });
    start(cx);
    let url = "https://tickets.example.org/browse/PAY-57";
    find(cx, url);
    result(cx);
    click(cx, "new-hit-0");
    assert!(cx.debug_bounds("new-remove-0").is_none());
    click(cx, "new-more");
    wait(cx, |cx| cx.debug_bounds("new-hit-1").is_some());
    click(cx, "new-hit-1");
    assert!(cx.debug_bounds("new-remove-0").is_some());
    find(cx, url);
    result(cx);
    click(cx, "new-more");
    wait(cx, |cx| cx.debug_bounds("new-hit-1").is_some());
    click(cx, "new-hit-0");
    assert!(cx.debug_bounds("new-remove-1").is_none());
    submit(cx, false);
    assert!(r.requests(CREATE).is_empty());
    click(cx, "new-query");
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-a backspace"
    } else {
        "ctrl-a backspace"
    });
    submit(cx, false);
    wait(cx, |_| !r.requests(CREATE).is_empty());
    assert_eq!(
        r.requests(CREATE)[0].params["links"],
        json!([{"bridge":"other","ref":"jira:issue:PAY-57","revision":"other-2"}])
    );
    let reads = r.requests(SEARCH);
    assert_eq!(
        reads[0].params,
        json!({"section":"refs","text":url,"limit":3})
    );
    assert_eq!(reads.last().unwrap().params["before"], "cursor-57");
    assert!(r.writes().iter().all(|m| m == SEARCH || m == CREATE));
}

#[gpui::test]
fn superseded_query_cannot_supply_a_link(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| f.silence(SEARCH));
    start(cx);
    find(cx, "PAY-5");
    wait(cx, |_| !r.requests(SEARCH).is_empty());
    cx.simulate_input("7");
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_millis(200));
    wait(cx, |_| r.requests(SEARCH).len() == 2);
    r.answer(SEARCH, 1, hits("latest"));
    result(cx);
    r.answer(SEARCH, 0, hits("old"));
    r.changed(881);
    wait(cx, |cx| {
        cx.update(|_, cx| version(cx).unwrap().sequence == 881)
    });
    click(cx, "new-hit-0");
    r.fake
        .answer_with(SEARCH, Response::ok(0, &hits("latest")).unwrap());
    click(cx, "new-submit");
    wait(cx, |_| !r.requests(CREATE).is_empty());
    assert_eq!(
        r.requests(CREATE)[0].params["links"][0]["revision"],
        "latest"
    );
}

#[gpui::test]
fn bad_urls_and_long_titles_cannot_be_sent(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |_| {});
    start(cx);
    cx.simulate_input(&"x".repeat(201));
    submit(cx, false);
    refused(cx);
    find(cx, "https://user:password@example.invalid/path");
    submit(cx, false);
    assert!(r.requests(SEARCH).is_empty());
    assert!(r.requests(CREATE).is_empty());
}
#[gpui::test]
fn no_create_without_operate(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        f.set_hello(
            Response::ok(
                0,
                &json!({"daemon_version":"test","api_version":1,"capabilities":["read"]}),
            )
            .unwrap(),
        )
    });
    cx.update(|w, _| w.activate_window());
    cx.simulate_keystrokes("g w");
    key(cx, "n", false);
    assert!(cx.debug_bounds("ws-new").is_none());
    assert!(cx.debug_bounds("new-title").is_none());
    assert!(r.requests(CREATE).is_empty());
}

fn attempt_from_palette(r: &Rig, cx: &mut VisualTestContext) {
    cx.update(|w, cx| r.shell.update(cx, |s, cx| s.new_workstream(w, cx)));
    cx.run_until_parked();
}

fn palette(cx: &mut VisualTestContext) {
    cx.update(|w, _| w.activate_window());
    cx.run_until_parked();
    key(
        cx,
        if cfg!(target_os = "macos") {
            "cmd-k"
        } else {
            "ctrl-k"
        },
        false,
    );
    assert!(cx.debug_bounds("palette").is_some());
}

#[gpui::test]
fn new_workstream_from_search_opens_the_form_once_without_creating(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |_| {});
    palette(cx);
    key(cx, "n", false);
    assert!(cx.debug_bounds("new-title").is_none());
    assert!(cx.debug_bounds("palette").is_some());
    key(cx, "escape", false);
    palette(cx);
    assert!(cx.debug_bounds("palette-new").is_some());
    click(cx, "palette-new");
    wait(cx, |cx| cx.debug_bounds("new-title").is_some());
    assert!(cx.debug_bounds("palette").is_none());
    cx.simulate_input(TITLE);
    assert!(r.requests(CREATE).is_empty());
    submit(cx, false);
    wait(cx, |_| !r.requests(GET).is_empty());
    assert_eq!(r.requests(CREATE).len(), 1);
    assert_eq!(r.requests(CREATE)[0].params["title"], TITLE);
}

#[gpui::test]
fn a_shortcut_callback_cannot_open_a_workstream_over_search(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |_| {});
    palette(cx);
    attempt_from_palette(&r, cx);
    assert!(cx.debug_bounds("new-title").is_none());
    assert!(cx.debug_bounds("palette").is_some());
    assert!(r.requests(CREATE).is_empty());
}

#[gpui::test]
fn keys_and_palette_leave_an_editor_and_a_modal_alone(cx: &mut TestAppContext) {
    use gpui_component::WindowExt as _;
    let (r, cx) = page(cx);
    cx.update(|w, _| w.activate_window());
    cx.run_until_parked();
    key(cx, "n", true);
    assert!(cx.debug_bounds("new-title").is_none());
    cx.update(|w, cx| {
        w.open_dialog(cx, |d, _, _| d.child("Palette"));
    });
    cx.run_until_parked();
    attempt_from_palette(&r, cx);
    assert!(cx.debug_bounds("new-title").is_none());
    cx.update(|w, cx| w.close_dialog(cx));
    cx.run_until_parked();
    click(cx, "ws-menu");
    key(cx, "n", false);
    assert!(cx.debug_bounds("new-title").is_none());
    click(cx, "ws-note");
    cx.simulate_keystrokes("n o t e");
    attempt_from_palette(&r, cx);
    assert!(cx.debug_bounds("new-title").is_none());
    assert!(
        r.view(cx)
            .read_with(cx, |v, cx| v.form.as_ref().unwrap().input.read(cx).value()
                == "note")
    );
    assert!(r.requests(CREATE).is_empty());
}

#[gpui::test]
fn new_never_opens_above_the_agents_terminal_host(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |_| {});
    cx.update(|w, _| w.activate_window());
    cx.simulate_keystrokes("g a");
    assert!(r.shell.read_with(cx, |s, _| s.place() == Place::Agents));
    key(cx, "n", false);
    attempt_from_palette(&r, cx);
    assert!(cx.debug_bounds("new-title").is_none());
    assert!(r.requests(CREATE).is_empty());
}

#[gpui::test]
fn cancel_during_the_link_check_never_dispatches(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        f.answer_with(SEARCH, Response::ok(0, &hits("rev")).unwrap())
    });
    start(cx);
    find(cx, "PAY-57");
    result(cx);
    click(cx, "new-hit-0");
    r.fake.silence(SEARCH);
    submit(cx, false);
    wait(cx, |_| r.requests(SEARCH).len() == 2);
    key(cx, "escape", false);
    r.answer(SEARCH, 1, hits("rev"));
    r.changed(881);
    wait(cx, |cx| {
        cx.update(|_, cx| version(cx).unwrap().sequence == 881)
    });
    assert!(cx.update(|w, cx| !gpui_component::WindowExt::has_active_dialog(w, cx)));
    assert!(r.requests(CREATE).is_empty());
}

#[gpui::test]
fn a_replaced_source_invalidates_a_held_link_check(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        f.answer_with(SEARCH, Response::ok(0, &hits("rev")).unwrap())
    });
    start(cx);
    find(cx, "PAY-57");
    result(cx);
    click(cx, "new-hit-0");
    r.fake.silence(SEARCH);
    submit(cx, false);
    wait(cx, |_| r.requests(SEARCH).len() == 2);
    let mut b = cx.update(|_, cx| {
        Store::global(cx)
            .unwrap()
            .read(cx)
            .bridges()
            .iter()
            .find(|b| b.id.as_str() == "jira")
            .unwrap()
            .clone()
    });
    b.registered_at = "2026-12-15T11:23:00Z".parse().unwrap();
    r.send(json!({"topic":"bridges","seq":413,"data":{"change":"changed","bridge":b}}));
    wait(cx, |cx| {
        cx.update(|_, cx| {
            Store::global(cx)
                .unwrap()
                .read(cx)
                .client()
                .seq(&Topic::Bridges)
                == Some(413)
        })
    });
    r.answer(SEARCH, 1, hits("rev"));
    wait(cx, |cx| {
        cx.debug_bounds("new-error").is_some() || !r.requests(CREATE).is_empty()
    });
    assert!(r.requests(CREATE).is_empty());
}

#[gpui::test]
fn losing_permission_during_a_read_never_replays_it(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        f.answer_with(SEARCH, Response::ok(0, &hits("rev")).unwrap())
    });
    start(cx);
    find(cx, "PAY-57");
    result(cx);
    click(cx, "new-hit-0");
    r.fake.silence(SEARCH);
    submit(cx, false);
    wait(cx, |_| r.requests(SEARCH).len() == 2);
    r.fake.set_hello(
        Response::ok(
            0,
            &json!({"daemon_version":"test","api_version":1,"capabilities":["read"]}),
        )
        .unwrap(),
    );
    r.fake.hang_up();
    wait(cx, |cx| cx.update(|_, cx| version(cx).is_none()));
    cx.executor().advance_clock(Duration::from_secs(2));
    wait(cx, |cx| cx.update(|_, cx| version(cx).is_some()));
    submit(cx, false);
    assert!(cx.debug_bounds("new-error").is_some());
    assert!(cx.debug_bounds("new-remove-0").is_some());
    assert_eq!(r.requests(SEARCH).len(), 2);
    assert!(r.requests(CREATE).is_empty());
}

#[gpui::test]
fn the_palette_entry_requires_a_different_press_for_a_second_visit(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |_| {});
    cx.update(|w, _| w.activate_window());
    cx.run_until_parked();
    attempt_from_palette(&r, cx);
    assert!(cx.debug_bounds("new-title").is_some());
    key(cx, "n", false);
    attempt_from_palette(&r, cx);
    key(cx, "escape", false);
    assert!(cx.debug_bounds("new-title").is_none());
    assert!(r.requests(CREATE).is_empty());
}

#[gpui::test]
fn priority_and_long_goal_are_reviewed_before_creation(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |_| {});
    start(cx);
    key(cx, "tab", false);
    cx.simulate_input(&"z".repeat(501));
    submit(cx, false);
    refused(cx);
    assert!(r.requests(CREATE).is_empty());
    key(cx, "backspace", false);
    key(cx, "tab", false);
    key(cx, "tab", false);
    key(cx, "right", false);
    submit(cx, false);
    wait(cx, |_| !r.requests(CREATE).is_empty());
    let sent = r.requests(CREATE);
    assert_eq!(sent[0].params["priority"], "high");
    assert_eq!(sent[0].params["goal"], "z".repeat(500));
}
