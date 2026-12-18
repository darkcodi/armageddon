use super::*;
use gpui::{Modifiers, MouseButton, Point, point};

const MOVE: &str = "workstreams.move";
const BILLING: &str = "ws_01JFW000000000000000000BMN";
const BILLING_CARD: &str = "ws-ws_01JFW000000000000000000BMN";

fn billing_moved(state: &str, at: &str) -> Value {
    json!({"id":BILLING,"title":"Billing: move to minor units","state":state,"updated_at":at})
}

/// Inside a column, well below its cards.
fn lane(cx: &mut VisualTestContext, header: &'static str) -> Point<gpui::Pixels> {
    let b = cx
        .debug_bounds(header)
        .unwrap_or_else(|| panic!("missing {header}"));
    point(b.center().x, b.bottom() + px(240.))
}

fn lift(cx: &mut VisualTestContext, card: &'static str, to: Point<gpui::Pixels>) {
    let from = cx.debug_bounds(card).unwrap().center();
    cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        from + point(px(12.), px(12.)),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
}

fn release(cx: &mut VisualTestContext, at: Point<gpui::Pixels>) {
    cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
}

fn moves(r: &Rig) -> Vec<Value> {
    r.requests(MOVE).into_iter().map(|r| r.params).collect()
}

#[gpui::test]
fn a_drag_to_next_sends_one_guarded_move_and_opens_nothing(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| f.silence(MOVE));
    cx.simulate_keystrokes("g w");
    let next = lane(cx, "Next-0");
    lift(cx, BILLING_CARD, next);
    // As the frame: lifted from Doing, a slot at the end of Next.
    assert!(cx.debug_bounds(BILLING_CARD).is_none());
    assert!(cx.debug_bounds("Doing-0").is_some());
    let slot = cx.debug_bounds("ws-slot").unwrap();
    let header = cx.debug_bounds("Next-0").unwrap();
    assert!(slot.left() == header.left() - px(4.) || slot.left() <= header.left());
    assert!(slot.top() >= header.bottom());
    release(cx, next);
    wait(cx, |_| !r.requests(MOVE).is_empty());
    assert_eq!(
        moves(&r),
        [json!({"id":BILLING,"from":"doing","to":"next","updated_at":"2026-12-15T11:18:00Z"})]
    );
    assert!(cx.debug_bounds("ws-slot").is_none());
    // Shown in Next, inert, until the topic confirms it.
    let card = cx.debug_bounds(BILLING_CARD).unwrap();
    assert!(card.left() >= header.left() - px(8.));
    assert!(r.view(cx).read_with(cx, |v, _| v.id.is_none()));
    assert!(r.requests(GET).is_empty());
    assert_eq!(r.writes(), [MOVE]);
}

#[gpui::test]
fn drops_that_move_nothing_write_nothing(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |_| {});
    cx.simulate_keystrokes("g w");
    // Its own column, Needs you, and the fold.
    for target in ["Doing-1", "Needs you-3"] {
        let at = lane(cx, target);
        lift(cx, BILLING_CARD, at);
        assert!(cx.debug_bounds("ws-slot").is_none(), "{target}");
        release(cx, at);
        assert!(cx.debug_bounds(BILLING_CARD).is_some());
    }
    let fold = cx.debug_bounds("ws-include").unwrap().center();
    lift(cx, BILLING_CARD, fold);
    release(cx, fold);
    // A drag that ends off the columns leaves the card where it was.
    assert!(cx.debug_bounds(BILLING_CARD).is_some());
    assert!(cx.debug_bounds("Doing-1").is_some());
    // A card that needs you can't be lifted at all.
    let next = lane(cx, "Next-0");
    lift(cx, PAY_CARD, next);
    assert!(cx.debug_bounds("ws-slot").is_none());
    release(cx, next);
    assert!(r.requests(MOVE).is_empty());
    assert!(r.requests(GET).is_empty());
    assert!(r.writes().is_empty());
}

const PAY_CARD: &str = "ws-ws_01JFW0000000000000000PAY42";

#[gpui::test]
fn a_push_during_the_drag_cancels_the_drop(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |_| {});
    cx.simulate_keystrokes("g w");
    let next = lane(cx, "Next-0");
    lift(cx, BILLING_CARD, next);
    r.send(
        json!({"topic":"workstreams","seq":881,"data":{"change":"changed",
        "workstream":billing_moved("doing","2026-12-15T11:20:00Z")}}),
    );
    wait(cx, |cx| {
        cx.update(|_, cx| version(cx).unwrap().sequence == 881)
    });
    release(cx, next);
    assert!(r.requests(MOVE).is_empty());
    assert!(cx.debug_bounds(BILLING_CARD).is_some());
}

#[gpui::test]
fn a_refused_move_returns_the_card_and_never_retries(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| f.silence(MOVE));
    cx.simulate_keystrokes("g w");
    let doing = cx.debug_bounds(BILLING_CARD).unwrap();
    let next = lane(cx, "Next-0");
    lift(cx, BILLING_CARD, next);
    release(cx, next);
    wait(cx, |_| r.requests(MOVE).len() == 1);
    let request = &r.requests(MOVE)[0];
    r.send(json!({"id":request.id,"error":{"code":"conflict","message":"changed"}}));
    wait(cx, |cx| cx.debug_bounds("ws-move-notice").is_some());
    assert_eq!(cx.debug_bounds(BILLING_CARD).unwrap().left(), doing.left());
    // A later push doesn't hide why the card came back.
    r.changed(881);
    wait(cx, |cx| {
        cx.update(|_, cx| version(cx).unwrap().sequence == 881)
    });
    assert!(cx.debug_bounds("ws-move-notice").is_some());
    assert_eq!(r.requests(MOVE).len(), 1);
}

#[gpui::test]
fn an_older_daemon_turns_moves_off_for_the_visit(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| f.silence(MOVE));
    cx.simulate_keystrokes("g w");
    cx.simulate_keystrokes("j j j");
    let selected = r
        .view(cx)
        .read_with(cx, |v, _| v.board.selected.clone().unwrap());
    assert_eq!(selected.as_str(), BILLING);
    cx.simulate_keystrokes("shift-right");
    wait(cx, |_| r.requests(MOVE).len() == 1);
    let request = &r.requests(MOVE)[0];
    r.send(json!({"id":request.id,"error":{"code":"unknown_method","message":"no"}}));
    wait(cx, |cx| cx.debug_bounds("ws-move-notice").is_some());
    cx.simulate_keystrokes("shift-right");
    let next = lane(cx, "Next-0");
    lift(cx, BILLING_CARD, next);
    release(cx, next);
    assert_eq!(r.requests(MOVE).len(), 1);
}

#[gpui::test]
fn shift_arrows_move_the_selection_between_lanes_only(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |_| {});
    cx.simulate_keystrokes("g w j j j");
    // ⇧← from Doing has nowhere to go: Needs you isn't a lane.
    cx.simulate_keystrokes("shift-left");
    assert!(r.requests(MOVE).is_empty());
    cx.simulate_keystrokes("shift-right");
    wait(cx, |_| r.requests(MOVE).len() == 1);
    assert_eq!(
        moves(&r)[0],
        json!({"id":BILLING,"from":"doing","to":"waiting","updated_at":"2026-12-15T11:18:00Z"})
    );
    // The answer arrives; until the topic shows it, the card can't move again.
    cx.simulate_keystrokes("shift-right");
    assert_eq!(r.requests(MOVE).len(), 1);
    r.send(
        json!({"topic":"workstreams","seq":881,"data":{"change":"changed",
        "workstream":billing_moved("waiting","2026-12-15T11:30:00Z")}}),
    );
    wait(cx, |cx| {
        r.view(cx).read_with(cx, |v, _| {
            v.board.pending.is_none()
                && v.board
                    .rows
                    .iter()
                    .any(|h| h.id.as_str() == BILLING && h.state == WorkstreamState::Waiting)
        })
    });
    let selected = r
        .view(cx)
        .read_with(cx, |v, _| v.board.selected.clone().unwrap());
    assert_eq!(selected.as_str(), BILLING);
    // Moved last in Waiting, after OPS-7.
    let ops = cx.debug_bounds("ws-ws_01JFW000000000000000000PS7").unwrap();
    assert!(cx.debug_bounds(BILLING_CARD).unwrap().top() > ops.bottom());
    cx.simulate_keystrokes("shift-right");
    wait(cx, |_| r.requests(MOVE).len() == 2);
    assert_eq!(
        moves(&r)[1],
        json!({"id":BILLING,"from":"waiting","to":"next","updated_at":"2026-12-15T11:30:00Z"})
    );
    assert!(r.requests(GET).is_empty());
}

#[gpui::test]
fn a_held_shift_arrow_moves_once(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |_| {});
    cx.simulate_keystrokes("g w j j j");
    let keystroke = gpui::Keystroke::parse("shift-right").unwrap();
    for is_held in [true, true] {
        cx.simulate_event(gpui::KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held,
            prefer_character_input: false,
        });
    }
    cx.simulate_event(gpui::KeyUpEvent { keystroke });
    cx.run_until_parked();
    assert!(r.requests(MOVE).is_empty());
}

#[gpui::test]
fn offline_cards_do_not_move(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |_| {});
    cx.simulate_keystrokes("g w j j j");
    r.fake.hang_up();
    wait(cx, |cx| cx.update(|_, cx| version(cx).is_none()));
    cx.simulate_keystrokes("shift-right");
    let next = lane(cx, "Next-0");
    lift(cx, BILLING_CARD, next);
    assert!(cx.debug_bounds("ws-slot").is_none());
    release(cx, next);
    assert!(r.requests(MOVE).is_empty());
}

#[gpui::test]
fn read_only_cards_do_not_move(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        let mut hello: Value = serde_json::from_str(include_str!(
            "../../../../fixtures/local_api/methods/hello.json"
        ))
        .unwrap();
        hello["response"]["result"]["capabilities"] = json!(["read"]);
        f.set_hello(serde_json::from_value(hello["response"].take()).unwrap());
    });
    cx.simulate_keystrokes("g w j j j shift-right");
    let next = lane(cx, "Next-0");
    lift(cx, BILLING_CARD, next);
    assert!(cx.debug_bounds("ws-slot").is_none());
    release(cx, next);
    assert!(r.requests(MOVE).is_empty());
    assert!(r.writes().is_empty());
}

fn unrelated_push(r: &Rig, cx: &mut VisualTestContext, seq: u64) {
    r.send(
        json!({"topic":"workstreams","seq":seq,"data":{"change":"changed","workstream":
        {"id":"ws_01JFW000000000000000000PS7","title":"OPS-7 Rotate staging certificates",
         "state":"waiting","priority":"low","updated_at":"2026-12-15T11:21:00Z"}}}),
    );
    wait(cx, |cx| {
        cx.update(|_, cx| version(cx).unwrap().sequence == seq)
    });
}

#[gpui::test]
fn an_unrelated_push_during_the_drag_keeps_the_drop(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |_| {});
    cx.simulate_keystrokes("g w");
    let next = lane(cx, "Next-0");
    lift(cx, BILLING_CARD, next);
    unrelated_push(&r, cx, 881);
    release(cx, next);
    wait(cx, |_| r.requests(MOVE).len() == 1);
    assert_eq!(moves(&r)[0]["to"], "next");
}

#[gpui::test]
fn the_menu_offers_the_other_lanes_by_pointer(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |_| {});
    cx.simulate_keystrokes("g w");
    // Needs you has no menu.
    let pay = cx.debug_bounds(PAY_CARD).unwrap().center();
    cx.simulate_mouse_down(pay, MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(pay, MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    assert!(cx.debug_bounds("ws-move-next").is_none());
    let billing = cx.debug_bounds(BILLING_CARD).unwrap().center();
    cx.simulate_mouse_down(billing, MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(billing, MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    assert!(cx.debug_bounds("ws-move-doing").is_none());
    assert!(cx.debug_bounds("ws-move-waiting").is_some());
    unrelated_push(&r, cx, 881);
    click(cx, "ws-move-next");
    wait(cx, |_| r.requests(MOVE).len() == 1);
    assert_eq!(
        moves(&r)[0],
        json!({"id":BILLING,"from":"doing","to":"next","updated_at":"2026-12-15T11:18:00Z"})
    );
    assert!(cx.debug_bounds("ws-move-next").is_none());
    assert!(r.requests(GET).is_empty());
}

#[gpui::test]
fn the_menu_works_by_keyboard_and_closes_on_escape(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |_| {});
    cx.simulate_keystrokes("g w j j j shift-f10");
    assert!(cx.debug_bounds("ws-move-waiting").is_some());
    cx.simulate_keystrokes("escape");
    assert!(cx.debug_bounds("ws-move-waiting").is_none());
    // Focus is back on the board: J still walks it.
    cx.simulate_keystrokes("j");
    let selected = r
        .view(cx)
        .read_with(cx, |v, _| v.board.selected.clone().unwrap());
    assert_eq!(selected.as_str(), "ws_01JFW000000000000000000PS7");
    cx.simulate_keystrokes("k shift-f10 tab");
    enter(cx);
    wait(cx, |_| r.requests(MOVE).len() == 1);
    assert_eq!(moves(&r)[0]["to"], "next");
    assert!(r.requests(GET).is_empty());
}

#[gpui::test]
fn a_change_to_the_card_closes_its_menu(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |_| {});
    cx.simulate_keystrokes("g w j j j shift-f10");
    assert!(cx.debug_bounds("ws-move-next").is_some());
    r.send(
        json!({"topic":"workstreams","seq":881,"data":{"change":"changed",
        "workstream":billing_moved("doing","2026-12-15T11:20:00Z")}}),
    );
    wait(cx, |cx| cx.debug_bounds("ws-move-next").is_none());
    enter(cx);
    assert!(r.requests(MOVE).is_empty());
}

#[gpui::test]
fn a_pending_move_lands_last_even_when_older(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| f.silence(MOVE));
    // OPS-7, updated on 14 Dec, to Doing, where Billing was updated on 15 Dec.
    cx.simulate_keystrokes("g w j j j j");
    let selected = r
        .view(cx)
        .read_with(cx, |v, _| v.board.selected.clone().unwrap());
    assert_eq!(selected.as_str(), "ws_01JFW000000000000000000PS7");
    cx.simulate_keystrokes("shift-left");
    wait(cx, |_| r.requests(MOVE).len() == 1);
    let ops = cx.debug_bounds("ws-ws_01JFW000000000000000000PS7").unwrap();
    let billing = cx.debug_bounds(BILLING_CARD).unwrap();
    assert_eq!(ops.left(), billing.left());
    assert!(ops.top() > billing.bottom());
}

#[gpui::test]
fn done_and_archived_cards_do_not_move(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        f.answer_with(
            "workstreams.list",
            Response::ok(0, &json!({"workstreams":[
                {"id":"ws_01JFW0000000000000000PAY38","title":"PAY-38 Correct taxes","state":"done","updated_at":"2026-12-14T16:10:00Z"}
            ]}))
            .unwrap(),
        );
    });
    cx.simulate_keystrokes("g w");
    click(cx, "ws-include");
    let done = "ws-ws_01JFW0000000000000000PAY38";
    wait(cx, |cx| cx.debug_bounds(done).is_some());
    let doing = cx.debug_bounds("Doing-1").unwrap();
    let to = point(doing.center().x, doing.bottom() + px(120.));
    lift(cx, done, to);
    assert!(cx.debug_bounds("ws-slot").is_none());
    release(cx, to);
    let at = cx.debug_bounds(done).unwrap().center();
    cx.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(at, MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    assert!(cx.debug_bounds("ws-move-doing").is_none());
    cx.simulate_keystrokes("end shift-left");
    assert!(r.requests(MOVE).is_empty());
}

// A menu closed by anything else than Escape or a choice leaves the board
// working by keyboard, from any item that had focus.
#[gpui::test]
fn a_menu_closed_by_a_change_returns_focus_to_the_board(cx: &mut TestAppContext) {
    for keys in ["g w j j j shift-f10", "g w j j j shift-f10 tab"] {
        let (r, cx) = rig(cx, |_| {});
        cx.simulate_keystrokes(keys);
        assert!(cx.debug_bounds("ws-move-next").is_some());
        r.send(
            json!({"topic":"workstreams","seq":881,"data":{"change":"changed",
            "workstream":billing_moved("doing","2026-12-15T11:20:00Z")}}),
        );
        wait(cx, |cx| cx.debug_bounds("ws-move-next").is_none());
        cx.simulate_keystrokes("j");
        let selected = r
            .view(cx)
            .read_with(cx, |v, _| v.board.selected.clone().unwrap());
        assert_eq!(selected.as_str(), "ws_01JFW000000000000000000PS7", "{keys}");
    }
}

/// Which of the Move to menu's items has the focus.
fn menu_at(r: &Rig, cx: &mut VisualTestContext) -> Option<usize> {
    let items = r.view(cx).read_with(cx, |v, _| v.menu_items.clone());
    cx.update(|w, _| items.iter().position(|h| h.is_focused(w)))
}

#[gpui::test]
fn the_menu_takes_arrows_home_and_end(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |_| {});
    cx.simulate_keystrokes("g w j j j shift-f10");
    let selected = r.view(cx).read_with(cx, |v, _| v.board.selected.clone());
    assert_eq!(menu_at(&r, cx), Some(0));
    // ↓ and ↑ go round its two items; the board's selection stays.
    for (key, at) in [
        ("down", 1),
        ("down", 0),
        ("up", 1),
        ("up", 0),
        ("end", 1),
        ("home", 0),
    ] {
        cx.simulate_keystrokes(key);
        assert_eq!(menu_at(&r, cx), Some(at), "after {key}");
    }
    assert_eq!(
        r.view(cx).read_with(cx, |v, _| v.board.selected.clone()),
        selected
    );
    assert!(cx.debug_bounds("ws-move-next").is_some(), "still open");
    // A modified arrow isn't the menu's.
    cx.simulate_keystrokes("shift-down");
    assert_eq!(menu_at(&r, cx), Some(0));
    cx.simulate_keystrokes("end");
    enter(cx);
    wait(cx, |_| r.requests(MOVE).len() == 1);
    assert_eq!(moves(&r)[0]["to"], "next");
}
