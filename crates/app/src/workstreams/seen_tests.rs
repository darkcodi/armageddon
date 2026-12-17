//! Mark only the arrivals presented by this page. A timestamp is never a cursor.
use super::*;

fn opened(cx: &mut TestAppContext, p: Value) -> (Rig, &mut VisualTestContext) {
    let (r, cx) = rig(cx, |f| f.answer_with(GET, Response::ok(0, &p).unwrap()));
    r.open(cx);
    r.ready(cx);
    (r, cx)
}

fn expected(page: &Value) -> Value {
    let rows: Vec<_> = page["since_looked"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["event"]["truncated"] != true)
        .map(|r| json!({"bridge":r["bridge"],"id":r["event"]["id"],"revision":r["revision"]}))
        .collect();
    json!({"id":PAY,"shown":rows})
}

#[gpui::test]
fn a_mark_names_every_displayed_revision_and_rereads_even_without_a_push(cx: &mut TestAppContext) {
    let mut p = golden();
    p["since_looked"][1]["revision"] = json!(7);
    let (r, cx) = opened(cx, p.clone());
    assert!(r.writes().is_empty());
    let mut next = p.clone();
    next["since_looked"] = json!([]);
    r.fake.answer_with(GET, Response::ok(0, &next).unwrap());
    click(cx, "ws-seen");
    r.ready(cx);
    assert_eq!(r.writes(), [MARK]);
    assert_eq!(r.requests(MARK)[0].params, expected(&p));
    assert_eq!(r.requests(GET).len(), 2);
    assert!(cx.debug_bounds("ws-seen").is_none());
}

#[gpui::test]
fn more_unseen_rows_and_partial_text_stay_unread(cx: &mut TestAppContext) {
    let mut p = golden();
    p["since_looked_more"] = json!(5);
    p["since_looked"][2]["event"]["truncated"] = json!(true);
    let (r, cx) = opened(cx, p.clone());
    click(cx, "ws-seen");
    r.ready(cx);
    let sample: Value = serde_json::from_str(include_str!(
        "../../../../fixtures/local_api/methods/workstreams.mark_shown.json"
    ))
    .unwrap();
    assert_eq!(r.writes(), [MARK]);
    assert_eq!(r.requests(MARK)[0].params, sample["request"]["params"]);
}

#[gpui::test]
fn the_next_batch_requires_its_own_press(cx: &mut TestAppContext) {
    let mut p = golden();
    let last = p["since_looked"].as_array_mut().unwrap().pop().unwrap();
    p["since_looked_more"] = json!(1);
    let (r, cx) = opened(cx, p.clone());
    let mut next = golden();
    next["since_looked"] = json!([last]);
    r.fake.answer_with(GET, Response::ok(0, &next).unwrap());
    click(cx, "ws-seen");
    r.ready(cx);
    assert_eq!(r.writes(), [MARK]);
    assert_eq!(r.requests(MARK)[0].params, expected(&p));
    click(cx, "ws-seen");
    r.ready(cx);
    assert_eq!(r.writes(), [MARK, MARK]);
    assert_eq!(r.requests(MARK)[1].params, expected(&next));
}

#[gpui::test]
fn an_edit_conflicts_and_a_new_arrival_requires_another_press(cx: &mut TestAppContext) {
    let (r, cx) = page(cx);
    let mut later = golden();
    later["since_looked"][0]["revision"] = json!(2);
    later["since_looked"][0]["event"]["text"] = json!("Edited");
    let mut arrival = later["since_looked"][1].clone();
    arrival["event"]["id"] = json!("gitlab:pipeline:pay/api#5532");
    later["since_looked"]
        .as_array_mut()
        .unwrap()
        .insert(0, arrival);
    r.fake.answer_with(GET, Response::ok(0, &later).unwrap());
    r.fake.answer_with(
        MARK,
        Response::error(0, ApiError::new(ApiErrorCode::Conflict, "diagnostic")),
    );
    click(cx, "ws-seen");
    r.ready(cx);
    assert_eq!(r.writes(), [MARK]);
    assert_eq!(r.requests(MARK)[0].params, expected(&golden()));
    assert_eq!(
        r.view(cx).read_with(cx, |v, _| v.issue.clone()).as_deref(),
        Some("Events changed. Review them before marking seen.")
    );
    assert_eq!(
        r.view(cx)
            .read_with(cx, |v, _| v.page.as_ref().unwrap().since_looked.len()),
        4
    );
    r.fake
        .answer_with(MARK, Response::ok(0, &json!({})).unwrap());
    click(cx, "ws-seen");
    r.ready(cx);
    assert_eq!(r.requests(MARK)[1].params, expected(&later));
}

#[gpui::test]
fn an_older_daemon_never_gets_the_legacy_call(cx: &mut TestAppContext) {
    let (r, cx) = page(cx);
    r.fake.answer_with(
        MARK,
        Response::error(0, ApiError::new(ApiErrorCode::UnknownMethod, "diagnostic")),
    );
    click(cx, "ws-seen");
    r.ready(cx);
    assert_eq!(r.writes(), [MARK]);
    assert_eq!(
        r.view(cx).read_with(cx, |v, _| v.issue.clone()).as_deref(),
        Some("Update the daemon to mark events seen.")
    );
}

#[gpui::test]
fn partial_bodies_alone_never_offer_a_mark(cx: &mut TestAppContext) {
    let mut p = golden();
    for row in p["since_looked"].as_array_mut().unwrap() {
        row["event"]["truncated"] = json!(true);
    }
    let (r, cx) = opened(cx, p);
    assert!(cx.debug_bounds("ws-seen").is_none());
    assert!(r.writes().is_empty());
}

#[gpui::test]
fn a_release_after_a_new_page_cannot_mark_its_replacement(cx: &mut TestAppContext) {
    let (r, cx) = page(cx);
    let point = cx.debug_bounds("ws-seen").unwrap().center();
    cx.simulate_mouse_down(point, gpui::MouseButton::Left, Default::default());
    let mut next = golden();
    next["since_looked"][0]["revision"] = json!(2);
    r.fake.answer_with(GET, Response::ok(0, &next).unwrap());
    r.changed(881);
    wait(cx, |_| r.requests(GET).len() == 2);
    r.ready(cx);
    cx.simulate_mouse_up(point, gpui::MouseButton::Left, Default::default());
    cx.run_until_parked();
    assert!(r.writes().is_empty());
    click(cx, "ws-seen");
    r.ready(cx);
    assert_eq!(r.requests(MARK)[0].params, expected(&next));
}

#[gpui::test]
fn an_account_push_retires_the_button_but_a_heartbeat_does_not(cx: &mut TestAppContext) {
    let (r, cx) = page(cx);
    let mut bridge = cx.update(|_, cx| {
        let store = Store::global(cx).unwrap();
        let row = store
            .read(cx)
            .bridges()
            .iter()
            .find(|b| b.id.as_str() == "slack")
            .unwrap();
        json!(row)
    });
    bridge["last_seen_at"] = json!("2026-12-15T11:24:00Z");
    r.send(json!({"topic":"bridges","seq":413,"data":{"change":"changed","bridge":bridge}}));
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
    assert_eq!(r.requests(GET).len(), 1);
    let point = cx.debug_bounds("ws-seen").unwrap().center();
    cx.simulate_mouse_down(point, gpui::MouseButton::Left, Default::default());
    bridge["hello"]["account"]["id"] = json!("A2");
    r.send(json!({"topic":"bridges","seq":414,"data":{"change":"changed","bridge":bridge}}));
    wait(cx, |_| r.requests(GET).len() == 2);
    r.ready(cx);
    cx.simulate_mouse_up(point, gpui::MouseButton::Left, Default::default());
    cx.run_until_parked();
    assert!(r.writes().is_empty());
    bridge["registered_at"] = json!("2026-12-15T11:24:10Z");
    r.send(json!({"topic":"bridges","seq":415,"data":{"change":"changed","bridge":bridge}}));
    wait(cx, |_| r.requests(GET).len() == 3);
    r.ready(cx);
    assert!(r.writes().is_empty());
}

#[gpui::test]
fn keyboard_mark_ignores_repeat_and_busy_until_the_late_answer(cx: &mut TestAppContext) {
    let (r, cx) = page(cx);
    r.fake.silence(MARK);
    cx.simulate_keystrokes("tab tab tab tab tab tab tab");
    let keystroke = gpui::Keystroke::parse("enter").unwrap();
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: true,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke });
    cx.run_until_parked();
    assert!(!r.view(cx).read_with(cx, |v, _| v.busy));
    assert!(r.writes().is_empty());
    enter(cx);
    assert!(r.fake.wait_for(MARK, 1));
    enter(cx);
    assert!(cx.debug_bounds("ws-seen").is_none());
    let mut newer = golden();
    newer["since_looked"][0]["revision"] = json!(3);
    r.fake.answer_with(GET, Response::ok(0, &newer).unwrap());
    r.changed(881);
    wait(cx, |_| r.requests(GET).len() == 2);
    r.answer(MARK, 0, json!({}));
    r.ready(cx);
    assert_eq!(r.writes(), [MARK]);
    assert_eq!(r.requests(MARK)[0].params, expected(&golden()));
    assert_eq!(r.requests(GET).len(), 3);
    assert_eq!(
        r.view(cx)
            .read_with(cx, |v, _| v.page.as_ref().unwrap().since_looked[0].revision),
        3
    );
}

#[gpui::test]
fn a_mark_never_uses_a_filter_result_or_a_later_timeline_page(cx: &mut TestAppContext) {
    let (r, cx) = page(cx);
    let timeline = "workstreams.timeline";
    r.fake.silence(timeline);
    let point = cx.debug_bounds("ws-seen").unwrap().center();
    cx.simulate_mouse_down(point, gpui::MouseButton::Left, Default::default());
    r.view(cx)
        .update(cx, |v, cx| v.timeline(TimelineFilter::Messages, false, cx));
    cx.run_until_parked();
    cx.simulate_mouse_up(point, gpui::MouseButton::Left, Default::default());
    cx.run_until_parked();
    assert!(!r.view(cx).read_with(cx, |v, _| v.busy));
    assert!(r.writes().is_empty());
    wait(cx, |_| !r.requests(timeline).is_empty());
    let row = golden()["timeline"][1].take();
    r.answer(timeline, 0, json!({"items":[row],"next":"older"}));
    wait(cx, |cx| cx.debug_bounds("ws-older").is_some());
    click(cx, "ws-older");
    wait(cx, |_| r.requests(timeline).len() == 2);
    r.answer(timeline, 1, json!({"items":[golden()["timeline"][2]]}));
    wait(cx, |cx| {
        r.view(cx).read_with(cx, |v, _| v.history.items.len() == 2)
    });
    click(cx, "ws-seen");
    r.ready(cx);
    assert_eq!(r.writes(), [MARK]);
    assert_eq!(r.requests(MARK)[0].params, expected(&golden()));
}

#[gpui::test]
fn failed_refresh_leaves_the_old_section_read_only(cx: &mut TestAppContext) {
    let (r, cx) = page(cx);
    r.fake.answer_with(
        GET,
        Response::error(0, ApiError::new(ApiErrorCode::Unavailable, "diagnostic")),
    );
    click(cx, "ws-seen");
    let v = r.view(cx);
    wait(cx, |cx| v.read_with(cx, |v, _| v.read_error.is_some()));
    assert!(cx.debug_bounds("ws-head").is_some());
    assert!(cx.debug_bounds("ws-seen").is_none());
    assert_eq!(r.writes(), [MARK]);
}

#[gpui::test]
fn duplicate_identities_and_zero_revisions_are_never_markable(cx: &mut TestAppContext) {
    let mut p = golden();
    p["since_looked"][1] = p["since_looked"][0].clone();
    p["since_looked"][1]["event"]["truncated"] = json!(true);
    let (r, cx) = opened(cx, p);
    assert!(cx.debug_bounds("ws-seen").is_none());
    let mut invalid = golden();
    invalid["since_looked"][2]["revision"] = json!(0);
    r.fake.answer_with(GET, Response::ok(0, &invalid).unwrap());
    r.changed(881);
    wait(cx, |_| r.requests(GET).len() == 2);
    r.ready(cx);
    assert!(cx.debug_bounds("ws-seen").is_none());
    assert!(r.writes().is_empty());
}

#[gpui::test]
fn an_old_filter_callback_cannot_mark_even_if_the_section_is_unchanged(cx: &mut TestAppContext) {
    let (r, cx) = page(cx);
    let v = r.view(cx);
    let (shown, serial) = v.read_with(cx, |v, cx| (v.displayed(cx).unwrap(), v.history.serial));
    click(cx, "ws-show-all");
    v.update(cx, |v, cx| v.mark_seen(&shown, serial, cx));
    assert!(!v.read_with(cx, |v, _| v.busy));
    assert!(r.writes().is_empty());
}

#[gpui::test]
fn the_old_revision_cannot_be_substituted_for_the_new_one(cx: &mut TestAppContext) {
    let (r, cx) = page(cx);
    let v = r.view(cx);
    let (shown, serial) = v.read_with(cx, |v, cx| (v.displayed(cx).unwrap(), v.history.serial));
    let mut next = golden();
    next["since_looked"][1]["revision"] = json!(2);
    r.fake.answer_with(GET, Response::ok(0, &next).unwrap());
    r.changed(881);
    wait(cx, |_| r.requests(GET).len() == 2);
    r.ready(cx);
    v.update(cx, |v, cx| v.mark_seen(&shown, serial, cx));
    assert!(!v.read_with(cx, |v, _| v.busy));
    assert!(r.writes().is_empty());
}

#[gpui::test]
fn an_account_change_during_the_read_discards_its_rows(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| f.silence(GET));
    r.open(cx);
    let mut bridge = cx.update(|_, cx| {
        let store = Store::global(cx).unwrap();
        let row = store
            .read(cx)
            .bridges()
            .iter()
            .find(|b| b.id.as_str() == "gitlab")
            .unwrap();
        json!(row)
    });
    bridge["hello"]["account"]["id"] = json!("Changed");
    r.send(json!({"topic":"bridges","seq":413,"data":{"change":"changed","bridge":bridge}}));
    r.answer(GET, 0, golden());
    wait(cx, |_| r.requests(GET).len() == 2);
    assert!(cx.debug_bounds("ws-seen").is_none());
    r.answer(GET, 1, golden());
    r.ready(cx);
    assert!(cx.debug_bounds("ws-seen").is_some());
    assert!(r.writes().is_empty());
}

#[gpui::test]
fn a_complete_tombstone_is_separate_from_a_partial_body(cx: &mut TestAppContext) {
    let mut p = golden();
    p["since_looked"][0]["event"]["truncated"] = json!(true);
    p["since_looked"][1]["event"]["deleted"] = json!(true);
    p["since_looked"][2]["event"]["truncated"] = json!(true);
    let (r, cx) = opened(cx, p.clone());
    cx.simulate_resize(size(px(1024.), px(680.)));
    let b = cx.debug_bounds("ws-seen").unwrap();
    assert!(b.right() <= px(1024.) && b.bottom() <= px(680.));
    click(cx, "ws-seen");
    r.ready(cx);
    assert_eq!(r.writes(), [MARK]);
    assert_eq!(r.requests(MARK)[0].params, expected(&p));
}

#[gpui::test]
fn a_new_arrival_is_never_acknowledged_by_the_earlier_press(cx: &mut TestAppContext) {
    let (r, cx) = page(cx);
    r.fake.silence(MARK);
    click(cx, "ws-seen");
    wait(cx, |_| !r.requests(MARK).is_empty());
    let mut next = golden();
    next["since_looked"] = json!([next["timeline"][6]["event"]]);
    r.fake.answer_with(GET, Response::ok(0, &next).unwrap());
    r.answer(MARK, 0, json!({}));
    r.ready(cx);
    assert_eq!(r.requests(MARK)[0].params, expected(&golden()));
    assert_eq!(r.writes(), [MARK]);
    assert!(cx.debug_bounds("ws-seen").is_some());
    assert_eq!(
        r.view(cx)
            .read_with(cx, |v, cx| json!(v.displayed(cx).unwrap())),
        expected(&next)
    );
}
