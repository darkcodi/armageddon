use super::*;

const PAY_CARD: &str = "ws-ws_01JFW0000000000000000PAY42";
const LIST: &str = "workstreams.list";

#[gpui::test]
fn four_columns_use_heads_without_fetching_cards(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |_| {});
    click(cx, "sidebar-row-4");
    for (width, height) in [(1440., 900.), (1024., 680.), (1440., 900.)] {
        cx.simulate_resize(size(px(width), px(height)));
        let columns = ["Needs you-3", "Doing-1", "Waiting-1", "Next-0"]
            .map(|name| cx.debug_bounds(name).unwrap());
        assert!(
            columns
                .windows(2)
                .all(|c| c[0].right() < c[1].left() && c[0].top() == c[1].top())
        );
        assert!(columns[3].right() <= px(width));
        let pay = cx.debug_bounds(PAY_CARD).unwrap();
        assert!(pay.left() < columns[1].left() && pay.top() >= columns[0].bottom());
        assert!(cx.debug_bounds("ws-include").unwrap().bottom() <= px(height));
    }
    assert!(r.requests(GET).is_empty() && r.requests(LIST).is_empty());
    click(cx, PAY_CARD);
    r.ready(cx);
    assert_eq!(r.requests(GET)[0].params, json!({"id":PAY}));
    assert!(r.writes().is_empty());
}

#[gpui::test]
fn keyboard_round_trip_remembers_the_chosen_id(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |_| {});
    cx.simulate_resize(size(px(1024.), px(680.)));
    cx.simulate_keystrokes("g w j enter");
    wait(cx, |_| !r.requests(GET).is_empty());
    assert_eq!(r.requests(GET)[0].params, json!({"id":PAY}));
    r.ready(cx);
    cx.simulate_keystrokes("escape enter");
    wait(cx, |_| r.requests(GET).len() == 2);
    assert_eq!(r.requests(GET)[1].params, json!({"id":PAY}));
    assert!(r.writes().is_empty());
}

#[gpui::test]
fn removing_the_selection_does_not_arm_a_neighbour(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |_| {});
    cx.simulate_keystrokes("g w");
    let id = r
        .view(cx)
        .read_with(cx, |v, _| v.board.selected.clone().unwrap());
    r.send(json!({"topic":"workstreams","seq":881,"data":{"change":"removed","id":id}}));
    wait(cx, |cx| {
        cx.update(|_, cx| version(cx).unwrap().sequence == 881)
    });
    cx.simulate_keystrokes("enter");
    assert!(r.view(cx).read_with(cx, |v, _| v.id.is_none()));
    assert!(r.requests(GET).is_empty());
}

const ARCHIVE: &str = "ws_01JFW0000000000000000PAY22";
const ARCHIVE_CARD: &str = "ws-ws_01JFW0000000000000000PAY22";
fn full() -> Value {
    json!({"workstreams":[
        {"id":ARCHIVE,"title":"PAY-42 Refund rounding","state":"archived","updated_at":"2026-12-12T14:10:00Z"},
        {"id":PAY,"title":"Wrong","state":"done","updated_at":"2026-12-14T11:20:00Z"}
    ],"more":7})
}

fn held(cx: &mut VisualTestContext) {
    let keystroke = gpui::Keystroke::parse("enter").unwrap();
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: true,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke });
    cx.run_until_parked();
}

#[gpui::test]
fn push_during_a_press_does_not_open_the_replacement(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |_| {});
    cx.simulate_keystrokes("g w j");
    let point = cx.debug_bounds(PAY_CARD).unwrap().center();
    cx.simulate_mouse_down(point, gpui::MouseButton::Left, Default::default());
    let mut h = golden()["head"].take();
    h["needs_you"] = json!(4);
    r.send(json!({"topic":"workstreams","seq":881,"data":{"change":"changed","workstream":h}}));
    wait(cx, |cx| {
        cx.debug_bounds(PAY_CARD).unwrap().bottom() < point.y
    });
    cx.simulate_mouse_up(point, gpui::MouseButton::Left, Default::default());
    held(cx);
    assert!(r.view(cx).read_with(cx, |v, _| v.id.is_none()));
    assert!(r.requests(GET).is_empty());
    enter(cx);
    r.ready(cx);
    assert_eq!(r.requests(GET)[0].params, json!({"id":PAY}));
}

#[gpui::test]
fn folding_while_reading_discards_the_reply_and_reorders_are_coalesced(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| f.silence(LIST));
    cx.simulate_keystrokes("g w");
    click(cx, "ws-include");
    wait(cx, |_| r.requests(LIST).len() == 1);
    click(cx, "ws-include");
    r.answer(LIST, 0, full());
    wait(cx, |cx| r.view(cx).read_with(cx, |v, cx| v.fresh(cx)));
    assert!(cx.debug_bounds(ARCHIVE_CARD).is_none());
    click(cx, "ws-include");
    wait(cx, |_| r.requests(LIST).len() == 2);
    r.changed(881);
    r.changed(882);
    wait(cx, |cx| {
        cx.update(|_, cx| version(cx).unwrap().sequence == 882)
    });
    r.answer(LIST, 1, full());
    wait(cx, |_| r.requests(LIST).len() == 3);
    assert!(cx.debug_bounds(ARCHIVE_CARD).is_none());
    r.answer(LIST, 2, full());
    wait(cx, |cx| cx.debug_bounds(ARCHIVE_CARD).is_some());
    assert!(cx.debug_bounds("ws-history-more-7").is_some());
    assert!(r.view(cx).read_with(cx, |v, _| v.board.rows.len() == 6));
    cx.simulate_keystrokes("end");
    click(cx, "ws-include");
    cx.simulate_keystrokes("enter");
    assert!(r.view(cx).read_with(cx, |v, _| v.id.is_none()));
    assert!(r.requests(GET).is_empty() && r.writes().is_empty());
}

#[gpui::test]
fn a_refresh_keeps_the_history_id_but_cannot_open_it_during_the_read(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        f.silence(LIST);
        f.silence(GET);
    });
    cx.simulate_keystrokes("g w");
    click(cx, "ws-include");
    wait(cx, |_| r.requests(LIST).len() == 1);
    r.answer(LIST, 0, full());
    wait(cx, |cx| cx.debug_bounds(ARCHIVE_CARD).is_some());
    cx.simulate_keystrokes("end");
    r.changed(881);
    wait(cx, |_| r.requests(LIST).len() == 2);
    assert!(cx.debug_bounds(ARCHIVE_CARD).is_none());
    enter(cx);
    assert!(r.view(cx).read_with(cx, |v, _| v.id.is_none()));
    r.answer(LIST, 1, full());
    wait(cx, |cx| cx.debug_bounds(ARCHIVE_CARD).is_some());
    assert!(r.view(cx).read_with(cx, |v, _| {
        v.board
            .selected
            .as_ref()
            .is_some_and(|id| id.as_str() == ARCHIVE)
    }));
    enter(cx);
    wait(cx, |_| !r.requests(GET).is_empty());
    assert_eq!(r.requests(GET)[0].params, json!({"id":ARCHIVE}));
}

#[gpui::test]
fn a_matching_title_in_history_opens_only_its_own_id(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        f.answer_with(LIST, Response::ok(0, &full()).unwrap());
        f.silence(GET);
    });
    cx.simulate_keystrokes("g w");
    click(cx, "ws-include");
    wait(cx, |cx| cx.debug_bounds(ARCHIVE_CARD).is_some());
    assert!(cx.debug_bounds(PAY_CARD).is_some());
    cx.simulate_keystrokes("end enter");
    wait(cx, |_| !r.requests(GET).is_empty());
    assert_eq!(r.requests(GET)[0].params, json!({"id":ARCHIVE}));
    assert!(r.writes().is_empty());
}

#[gpui::test]
fn offline_can_still_read_the_previous_page_without_another_request(cx: &mut TestAppContext) {
    let (r, cx) = page(cx);
    r.fake.hang_up();
    wait(cx, |cx| cx.update(|_, cx| version(cx).is_none()));
    cx.simulate_keystrokes("escape");
    assert!(cx.debug_bounds(PAY_CARD).is_some());
    assert!(cx.debug_bounds("ws-new").is_none());
    cx.simulate_keystrokes("home enter");
    assert!(cx.debug_bounds(PAY_CARD).is_some());
    click(cx, PAY_CARD);
    assert!(
        r.view(cx)
            .read_with(cx, |v, cx| v.page.as_ref().unwrap().head.id.as_str() == PAY
                && !v.can_change(cx))
    );
    assert_eq!(r.requests(GET).len(), 1);
    cx.simulate_keystrokes("escape");
    cx.executor().advance_clock(Duration::from_secs(1));
    wait(cx, |cx| r.view(cx).read_with(cx, |v, cx| v.fresh(cx)));
    assert!(cx.debug_bounds("ws-new").is_some());
    assert_eq!(r.requests(GET).len(), 1);
    assert!(r.writes().is_empty());
}

#[gpui::test]
fn read_only_navigates_between_columns_and_chapters(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        let mut hello: Value = serde_json::from_str(include_str!(
            "../../../../fixtures/local_api/methods/hello.json"
        ))
        .unwrap();
        hello["response"]["result"]["capabilities"] = json!(["read"]);
        f.set_hello(serde_json::from_value(hello["response"].take()).unwrap());
        f.silence(GET);
    });
    cx.simulate_keystrokes("g w n");
    assert!(cx.debug_bounds("ws-new").is_none() && cx.debug_bounds("new-title").is_none());
    cx.simulate_keystrokes("right right left enter");
    wait(cx, |_| !r.requests(GET).is_empty());
    assert_eq!(
        r.requests(GET)[0].params,
        json!({"id":"ws_01JFW000000000000000000BMN"})
    );
    cx.simulate_keystrokes("g i g w");
    r.answer(GET, 0, golden());
    cx.run_until_parked();
    assert!(r.view(cx).read_with(cx, |v, _| v.id.is_none()));
    assert!(r.writes().is_empty());
}

fn heads(fake: &FakeDaemon, rows: Vec<Value>, more: u32) {
    let result =
        json!({"topic":"workstreams","seq":880,"snapshot":{"workstreams":rows,"more":more}});
    fake.handle("subscribe", move |r| {
        (r.params["topic"] == "workstreams").then(|| (Response::ok(r.id, &result).unwrap(), vec![]))
    });
}

#[gpui::test]
fn end_never_targets_a_folded_row_in_a_snapshot(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        heads(
            f,
            vec![golden()["head"].take(), full()["workstreams"][0].take()],
            0,
        );
        f.silence(GET);
    });
    cx.simulate_keystrokes("g w end enter");
    wait(cx, |_| !r.requests(GET).is_empty());
    assert_eq!(r.requests(GET)[0].params, json!({"id":PAY}));
}

fn long_column(fake: &FakeDaemon) {
    let rows = (0..24)
        .map(|i| {
            json!({
                "id":format!("ws_{i:026}"),
                "title":if i%2 == 0 { "W".repeat(64) } else { "B".into() },
                "state":"next",
                "updated_at":"2026-12-15T11:24:00Z"
            })
        })
        .collect();
    heads(fake, rows, 19);
    fake.silence(GET);
}

#[gpui::test]
fn tab_reveals_the_fold_and_new_above_a_long_column(cx: &mut TestAppContext) {
    let (_r, cx) = rig(cx, long_column);
    cx.simulate_resize(size(px(1024.), px(680.)));
    cx.simulate_keystrokes("g w tab tab");
    let done = cx.debug_bounds("ws-include").unwrap();
    assert!(done.bottom() <= px(676.), "{done:?}");
    cx.simulate_keystrokes("shift-tab");
    let new = cx.debug_bounds("ws-new").unwrap();
    assert!(new.top() >= px(56.), "{new:?}");
}

#[gpui::test]
fn opening_history_by_key_on_a_long_board_keeps_the_fold_in_view(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |fake| {
        long_column(fake);
        fake.answer_with(LIST, Response::ok(0, &full()).unwrap());
    });
    cx.simulate_resize(size(px(1024.), px(680.)));
    cx.simulate_keystrokes("g w tab tab");
    enter(cx);
    wait(cx, |cx| {
        r.view(cx).read_with(cx, |v, _| v.board.rows.len() == 26)
    });
    let done = cx.debug_bounds("ws-include").unwrap();
    assert!(
        done.top() >= px(56.) && done.bottom() <= px(676.),
        "{done:?}"
    );
    cx.simulate_keystrokes("end enter");
    wait(cx, |_| !r.requests(GET).is_empty());
    assert_eq!(r.requests(GET)[0].params, json!({"id": ARCHIVE}));
}

#[gpui::test]
fn partial_board_tracks_measured_rows_in_a_long_column(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, long_column);
    cx.simulate_resize(size(px(1024.), px(680.)));
    cx.simulate_keystrokes("g w");
    assert!(cx.debug_bounds("ws-more-19").is_some());
    assert!(cx.debug_bounds("Next-24").is_some());
    let name = "ws-ws_00000000000000000000000000";
    let first = cx.debug_bounds(name).unwrap();
    assert!(
        first.size.height > px(62.) && first.right() <= px(984.),
        "{first:?}"
    );
    cx.simulate_keystrokes("end");
    let last = cx.debug_bounds("ws-ws_00000000000000000000000023").unwrap();
    assert!(
        last.top() >= px(56.) && last.bottom() <= px(676.),
        "{last:?}"
    );
    cx.simulate_keystrokes("home");
    let top = cx.debug_bounds(name).unwrap();
    assert!(top.top() >= px(56.) && top.bottom() <= px(676.), "{top:?}");
    assert!(r.requests(GET).is_empty() && r.requests(LIST).is_empty());
    cx.simulate_keystrokes("end enter");
    wait(cx, |_| !r.requests(GET).is_empty());
    assert_eq!(
        r.requests(GET)[0].params,
        json!({"id":"ws_00000000000000000000000023"})
    );
}

#[gpui::test]
fn tab_reaches_the_fold_and_a_held_key_does_not_toggle_it(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        f.answer_with(LIST, Response::ok(0, &full()).unwrap())
    });
    cx.simulate_resize(size(px(1024.), px(680.)));
    cx.simulate_keystrokes("g w tab tab");
    held(cx);
    assert!(r.requests(LIST).is_empty());
    enter(cx);
    wait(cx, |cx| cx.debug_bounds(ARCHIVE_CARD).is_some());
    assert!(r.requests(GET).is_empty() && r.writes().is_empty());
}

#[gpui::test]
fn a_head_needing_you_beats_even_done_and_a_fold_retires_the_click(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        heads(f, vec![], 0);
        let mut list = full();
        list["workstreams"][1]["needs_you"] = json!(2);
        f.answer_with(LIST, Response::ok(0, &list).unwrap());
    });
    cx.simulate_keystrokes("g w");
    assert!(cx.debug_bounds("Needs you-0").is_some());
    click(cx, "ws-include");
    wait(cx, |cx| cx.debug_bounds("Needs you-1").is_some());
    let before = r.view(cx).read_with(cx, |v, _| v.generation);
    click(cx, "ws-include");
    assert!(cx.debug_bounds(PAY_CARD).is_none());
    click(cx, "ws-include");
    wait(cx, |cx| cx.debug_bounds(PAY_CARD).is_some());
    r.view(cx).update(cx, |_v, cx| {
        cx.emit(Open::Card(PAY.parse().unwrap(), before))
    });
    cx.run_until_parked();
    assert!(r.view(cx).read_with(cx, |v, _| v.id.is_none()));
    assert!(r.requests(GET).is_empty());
}

/// Frame board: each card's one line and its agent's chip, from the topic's heads; no "Updated".
#[gpui::test]
fn cards_draw_their_line_and_agent_as_the_frame(cx: &mut TestAppContext) {
    let (_r, cx) = rig(cx, |_| {});
    cx.simulate_keystrokes("g w");
    for words in [
        "Investigator asks to run a search",
        "Coder is fixing test_proration",
        "Dana is waiting on your reply",
        "Sam asked 26 h ago",
        "Coder working",
        "Paused",
    ] {
        assert!(cx.debug_bounds(words).is_some(), "{words}");
    }
    for gone in ["Investigator paused", "Updated 11:15", "Updated 11:18"] {
        assert!(cx.debug_bounds(gone).is_none(), "{gone}");
    }
    // The Waiting card's line is under its title, in its card.
    let ops = cx.debug_bounds("ws-ws_01JFW000000000000000000PS7").unwrap();
    let wait_line = cx
        .debug_bounds("On Priya's reply since yesterday")
        .or_else(|| cx.debug_bounds("On Priya's reply since 14 Dec"))
        .unwrap();
    assert!(ops.contains(&wait_line.center()));
    // The foot's parts sit 12 apart: the chip's icon and its 6 follow.
    let checkout = "ws-ws_01JFW000000000000000CHK231-decisions";
    let decisions = cx.debug_bounds(checkout).unwrap();
    let paused = cx.debug_bounds("Paused").unwrap();
    assert_eq!(paused.left() - decisions.right(), px(12. + 14. + 6.));
}

/// A head with no line and no agent (an older daemon, or none holds) is its title alone.
#[gpui::test]
fn a_card_without_a_line_or_agent_is_its_title(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |_| {});
    cx.simulate_keystrokes("g w");
    assert!(cx.debug_bounds("Coder working").is_some());
    r.send(
        json!({"topic": "workstreams", "seq": 881, "data": {"change": "changed",
        "workstream": {"id": "ws_01JFW000000000000000000BMN",
            "title": "Billing: move to minor units", "state": "doing",
            "updated_at": "2026-12-15T11:20:00Z",
            "agent": {"role": "coder", "state": "idle"}}}}),
    );
    wait(cx, |cx| {
        cx.debug_bounds("Coder is fixing test_proration").is_none()
    });
    assert!(cx.debug_bounds("Coder working").is_none());
    assert!(cx.debug_bounds("Updated 11:20").is_none());
    let card = cx.debug_bounds("ws-ws_01JFW000000000000000000BMN").unwrap();
    // 12 + its one title line of 20 + 12.
    assert_eq!(card.size.height, px(44.));
}

/// The Done fold counts this week's, as pushed; a count from an ended week reads "Done".
#[gpui::test]
fn the_done_fold_says_this_weeks_count(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |_| {});
    cx.simulate_keystrokes("g w");
    // This week's Monday 00:00 in the machine's zone, as the daemon gives it.
    use jiff::ToSpan as _;
    let tz = jiff::tz::TimeZone::system();
    let now: jiff::Timestamp = "2026-12-15T11:24:00Z".parse().unwrap();
    let today = now.to_zoned_datetime(tz.clone()).date();
    let monday = tz
        .to_timestamp(
            today
                .checked_sub((today.weekday().to_monday_zero_offset() as i64).days())
                .unwrap()
                .at(0, 0, 0, 0),
        )
        .unwrap();
    let last = monday
        .checked_sub(jiff::SignedDuration::from_hours(7 * 24))
        .unwrap();
    r.send(
        json!({"topic": "workstreams", "seq": 881, "data": {"change": "done",
        "done": {"count": 3, "since": monday.to_string()}}}),
    );
    wait(cx, |cx| cx.debug_bounds("3 done this week").is_some());
    r.send(
        json!({"topic": "workstreams", "seq": 882, "data": {"change": "done",
        "done": {"count": 3, "since": last.to_string()}}}),
    );
    wait(cx, |cx| cx.debug_bounds("Done").is_some());
    assert!(cx.debug_bounds("3 done this week").is_none());
}
