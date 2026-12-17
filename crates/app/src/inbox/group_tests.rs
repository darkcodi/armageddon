//! Group decisions through the actual Inbox and private socket.
use super::*;
use crate::inbox::group_fixtures::Many;
const METHOD: &str = "proposals.approve_workstream";
const DIAGNOSTIC: &str = "diagnostic-canary";
const PAY: &str = "review-ws_01JFW0000000000000000PAY42";

fn many() -> Many {
    Many::new(cards().api.proposals.clone())
}
fn setup(m: Many, cx: &mut TestAppContext) -> (Rig, &mut VisualTestContext) {
    let (r, cx) = live(|_| {}, |f| m.serve(f), Duration::from_millis(250), cx);
    let v = r.inbox(cx);
    until(cx, &[], |cx| r.row(1, cx).is_some());
    v.update(cx, |v, cx| v.select(id(1), cx));
    shows(&r, 1, cx);
    cx.update(|w, cx| w.focus(&v.read(cx).list_focus(), cx));
    (r, cx)
}
fn open(r: &Rig, cx: &mut VisualTestContext) {
    let view = r.inbox(cx);
    until(cx, &[Watched::Inbox(view)], |cx| {
        cx.debug_bounds(PAY).is_some()
    });
    more::click(cx, PAY);
}
fn wait_for(r: &Rig, cx: &mut VisualTestContext, name: &'static str) {
    let v = r.inbox(cx);
    until(cx, &[Watched::Inbox(v)], |cx| {
        cx.debug_bounds(name).is_some()
    });
}
fn no_send(r: &Rig) {
    for method in [
        METHOD,
        "proposals.approve",
        "proposals.approve_group",
        "proposals.edit_and_approve",
    ] {
        assert!(r.sent(method).is_empty(), "{method}");
    }
}

#[gpui::test]
fn one_strict_request_for_every_displayed_item(cx: &mut TestAppContext) {
    let m = many();
    let expected = m.method["request"]["params"].clone();
    let (r, cx) = setup(m, cx);
    open(&r, cx);
    wait_for(&r, cx, "approve-all");
    cx.simulate_keystrokes("a");
    assert!(cx.debug_bounds("channel-audience").is_none());
    no_send(&r);
    more::click(cx, "approve-all");
    let v = r.inbox(cx);
    until(cx, &[Watched::Inbox(v)], |cx| {
        [1, 2, 9]
            .iter()
            .all(|&n| r.row(n, cx).is_some_and(|b| !b.needs_you))
    });
    assert_eq!(r.sent(METHOD).len(), 1);
    assert_eq!(r.sent(METHOD)[0].params, expected);
    assert_eq!(r.sent("autonomy.get").len(), 4);
    assert_eq!(r.sent("bridges.get").len(), 6);
    assert!(r.sent("proposals.approve_group").is_empty());
}

#[gpui::test]
fn a_group_cannot_offer_an_action_from_a_prior_sender(cx: &mut TestAppContext) {
    let mut m = many();
    let p = m.details.last_mut().unwrap();
    let mut data = json!(&*p);
    data["action"]["bridge_change"] = json!("sender_changed");
    *p = serde_json::from_value(data).unwrap();
    let (r, cx) = setup(m, cx);
    open(&r, cx);
    let v = r.inbox(cx);
    until(cx, &[Watched::Inbox(v)], |cx| {
        cx.debug_bounds("review-error").is_some() || cx.debug_bounds("approve-all").is_some()
    });
    assert!(cx.debug_bounds("approve-all").is_none());
    no_send(&r);
}

#[gpui::test]
fn no_subset_when_one_member_has_a_saved_edit(cx: &mut TestAppContext) {
    let mut m = many();
    let p = m.details.last_mut().unwrap();
    p.action.as_mut().unwrap().draft = Some(
        serde_json::from_value(json!({
            "base_revision":1,"saved_at":p.brief.created_at,"payload":{"text":"private edit"}
        }))
        .unwrap(),
    );
    let (r, cx) = setup(m, cx);
    open(&r, cx);
    wait_for(&r, cx, "review-error");
    assert!(cx.debug_bounds("approve-all").is_none());
    cx.simulate_keystrokes("a");
    no_send(&r);
}

fn ready(cx: &mut TestAppContext) -> (Rig, &mut VisualTestContext) {
    let (r, cx) = setup(many(), cx);
    open(&r, cx);
    wait_for(&r, cx, "approve-all");
    (r, cx)
}

fn issue(r: &Rig, cx: &mut VisualTestContext) -> String {
    wait_for(r, cx, "review-error");
    let v = r.inbox(cx);
    until(cx, &[Watched::Inbox(v.clone())], |cx| {
        v.read_with(cx, |v, _| !v.groups.sending())
    });
    assert!(cx.debug_bounds("approve-all").is_none());
    v.read_with(cx, |v, cx| v.groups.error(cx).unwrap().to_owned())
}

#[gpui::test]
fn keyboard_only_at_minimum_width_ignores_repeat(cx: &mut TestAppContext) {
    let (r, cx) = setup(many(), cx);
    cx.simulate_resize(size(px(1024.), px(680.)));
    wait_for(&r, cx, PAY);
    cx.simulate_keystrokes("tab");
    more::enter(cx);
    wait_for(&r, cx, "approve-all");
    cx.simulate_keystrokes("tab");
    cx.run_until_parked();
    let b = cx.debug_bounds("approve-all").unwrap();
    assert!(b.right() <= px(1024.) && b.bottom() <= px(680.), "{b:?}");
    let keystroke = gpui::Keystroke::parse("enter").unwrap();
    r.fake.silence("autonomy.get");
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: true,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke });
    cx.run_until_parked();
    assert!(r.inbox(cx).read_with(cx, |v, _| v.groups.ready()));
    r.fake.speak("autonomy.get");
    assert_eq!(r.sent("autonomy.get").len(), 2);
    no_send(&r);
    more::enter(cx);
    until(cx, &[], |cx| r.row(9, cx).is_some_and(|b| !b.needs_you));
    assert_eq!(r.sent(METHOD).len(), 1);
}

#[gpui::test]
fn conflict_names_the_members_without_diagnostics_or_debug_states(cx: &mut TestAppContext) {
    let (r, cx) = ready(cx);
    let mut response = golden("errors/conflict.group.json")["response"].take();
    response["error"]["message"] = json!(DIAGNOSTIC);
    response["error"]["conflicts"][0]["state"] = json!("counting_down");
    response["error"]["conflicts"][1]["state"] = json!("not_sent");
    r.fake
        .answer_with(METHOD, serde_json::from_value(response).unwrap());
    more::click(cx, "approve-all");
    let text = issue(&r, cx);
    assert!(!text.contains(DIAGNOSTIC));
    assert_eq!(
        text,
        format!(
            "Nothing was approved. Review the changed decisions.\n{} · Counting down\n{} · Not sent",
            id(2),
            id(9)
        )
    );
    assert!(r.row(1, cx).unwrap().needs_you);
    assert_eq!(r.sent(METHOD).len(), 1);
}

#[gpui::test]
fn no_partial_result_even_when_the_first_row_is_valid(cx: &mut TestAppContext) {
    let (r, cx) = ready(cx);
    let mut rows = many().method["response"]["result"].take();
    rows["rows"].as_array_mut().unwrap().pop();
    r.fake.answer_with(METHOD, Response::ok(0, &rows).unwrap());
    let reads = r.sent("proposals.get").len();
    more::click(cx, "approve-all");
    assert!(issue(&r, cx).contains("Activity"));
    assert_eq!(r.sent("proposals.get").len(), reads + 6);
    for n in [1, 2, 9] {
        assert!(r.row(n, cx).unwrap().needs_you);
    }
    assert_eq!(r.sent(METHOD).len(), 1);
}

#[gpui::test]
fn a_new_member_invalidates_the_entire_review(cx: &mut TestAppContext) {
    let (r, cx) = ready(cx);
    let mut row = r.row(4, cx).unwrap();
    row.workstream = r.row(1, cx).unwrap().workstream;
    r.push_row(row, cx);
    assert!(issue(&r, cx).contains("changed"));
    no_send(&r);
}

#[gpui::test]
fn a_fresh_registration_is_required_again_at_confirmation(cx: &mut TestAppContext) {
    let (r, cx) = ready(cx);
    let mut changed = many();
    changed.bridges[1]["hello"]["account"]["name"] = "different".into();
    changed.serve(&r.fake);
    more::click(cx, "approve-all");
    assert!(issue(&r, cx).contains("changed"));
    no_send(&r);
}

#[gpui::test]
fn a_revision_change_inside_the_second_check_blocks_everything(cx: &mut TestAppContext) {
    let (r, cx) = ready(cx);
    let called = AtomicBool::new(false);
    r.fake.handle("autonomy.get", move |q| {
        if !called.swap(true, Ordering::SeqCst) {
            return None;
        }
        let mut auth = many().auth;
        auth["revision"] = "ar_01JFW000000000000000000002".into();
        Some((Response::ok(q.id, &auth).unwrap(), vec![]))
    });
    more::click(cx, "approve-all");
    assert!(issue(&r, cx).contains("changed"));
    no_send(&r);
}

#[gpui::test]
fn recompute_each_hash_before_approval(cx: &mut TestAppContext) {
    let (r, cx) = ready(cx);
    let mut changed = many();
    let d = changed.details.last_mut().unwrap().action.as_mut().unwrap();
    d.preconditions = Default::default();
    changed.serve(&r.fake);
    more::click(cx, "approve-all");
    assert!(issue(&r, cx).contains("verify"));
    no_send(&r);
}

#[gpui::test]
fn a_consistent_new_revision_still_isnt_the_one_reviewed(cx: &mut TestAppContext) {
    let (r, cx) = ready(cx);
    let mut auth = many().auth;
    auth["revision"] = "ar_01JFW000000000000000000002".into();
    r.fake
        .answer_with("autonomy.get", Response::ok(0, &auth).unwrap());
    more::click(cx, "approve-all");
    assert!(issue(&r, cx).contains("changed"));
    no_send(&r);
}

#[gpui::test]
fn a_late_check_cannot_approve_after_escape_and_reopening(cx: &mut TestAppContext) {
    let (r, cx) = ready(cx);
    r.fake.silence("autonomy.get");
    more::click(cx, "approve-all");
    until(cx, &[], |_| r.sent("autonomy.get").len() == 3);
    let held = r.sent("autonomy.get")[2].id;
    cx.simulate_keystrokes("escape");
    shows(&r, 1, cx);
    r.fake.speak("autonomy.get");
    open(&r, cx);
    wait_for(&r, cx, "approve-all");
    r.fake
        .send(&encode_line(&Response::ok(held, &many().auth).unwrap()).unwrap())
        .unwrap();
    r.push_row(r.row(4, cx).unwrap(), cx);
    assert_eq!(r.sent("autonomy.get").len(), 5);
    cx.run_until_parked();
    assert!(cx.debug_bounds("approve-all").is_some());
    no_send(&r);
}

#[gpui::test]
fn competing_clicks_and_late_reordered_success_keep_the_newer_push(cx: &mut TestAppContext) {
    let (r, cx) = ready(cx);
    r.fake.silence(METHOD);
    let b = cx.debug_bounds("approve-all").unwrap();
    for _ in 0..2 {
        cx.simulate_click(b.center(), Default::default());
    }
    until(cx, &[], |_| !r.sent(METHOD).is_empty());
    let req = r.sent(METHOD)[0].id;
    cx.simulate_keystrokes("escape a");
    let mut row = r.row(1, cx).unwrap();
    row.state = ProposalState::Withdrawn {
        bridge_change: None,
        at: row.created_at,
    };
    row.needs_you = false;
    r.push(json!({"change":"removed","row":row}), cx);
    let mut reply = many().method["response"]["result"].take();
    reply["rows"].as_array_mut().unwrap().reverse();
    r.fake
        .send(&encode_line(&Response::ok(req, &reply).unwrap()).unwrap())
        .unwrap();
    until(cx, &[], |cx| r.row(9, cx).is_some_and(|row| !row.needs_you));
    assert!(
        r.row(1, cx)
            .is_none_or(|row| matches!(row.state, ProposalState::Withdrawn { .. }))
    );
    assert_eq!(r.sent(METHOD).len(), 1);
    assert!(r.sent("proposals.approve").is_empty());
}

#[gpui::test]
fn losing_the_response_does_not_replay_on_reconnect(cx: &mut TestAppContext) {
    let (r, cx) = ready(cx);
    r.fake.silence(METHOD);
    more::click(cx, "approve-all");
    until(cx, &[], |_| !r.sent(METHOD).is_empty());
    r.fake.hang_up();
    assert!(issue(&r, cx).contains("Activity"));
    cx.executor().advance_clock(Duration::from_millis(250));
    wait_for(&r, cx, PAY);
    cx.simulate_keystrokes("a");
    assert_eq!(r.sent(METHOD).len(), 1);
    assert!(r.sent("proposals.approve").is_empty());
    assert!(cx.debug_bounds("approve-all").is_none());
}

#[gpui::test]
fn a_waiting_ask_prevents_approving_a_subset(cx: &mut TestAppContext) {
    let mut m = many();
    m.inbox["asks"][0]["workstream"] = m.inbox["rows"][1]["workstream"].clone();
    let (r, cx) = setup(m, cx);
    assert!(cx.debug_bounds(PAY).is_none());
    no_send(&r);
}

#[gpui::test]
fn read_only_never_offers_a_group(cx: &mut TestAppContext) {
    let (r, cx) = live(
        |_| {},
        |f| {
            many().serve(f);
            let mut hello = golden("methods/hello.json")["response"].take();
            hello["result"]["capabilities"] = json!(["read"]);
            f.set_hello(serde_json::from_value(hello).unwrap());
        },
        Duration::from_millis(250),
        cx,
    );
    until(cx, &[], |cx| r.row(1, cx).is_some());
    assert!(cx.debug_bounds(PAY).is_none());
    no_send(&r);
}

#[gpui::test]
fn the_channel_and_the_unbroken_body_match_the_hash(cx: &mut TestAppContext) {
    let mut m = many();
    m.broadcast();
    let expected = m.method["request"]["params"].clone();
    let (r, cx) = setup(m, cx);
    cx.simulate_resize(size(px(1024.), px(680.)));
    open(&r, cx);
    wait_for(&r, cx, "approve-all");
    r.inbox(cx).read_with(cx, |v, _| {
        let (title, account, payload) = v.groups.first();
        assert!(title.contains("thread and channel"));
        assert!(account.contains("U0ZZZ") && account.contains("@zzz"));
        assert_eq!(payload["in"], "slack:msg:C0123:1734259200.000100");
        assert!(payload["text"].as_str().unwrap().ends_with("Second line."));
    });
    cx.simulate_keystrokes("end");
    let audience = cx.debug_bounds("channel-audience").unwrap();
    assert!(audience.bottom() <= px(680.) && audience.top() > px(0.));
    cx.run_until_parked();
    let b = cx.debug_bounds("approve-all").unwrap();
    assert!(b.bottom() <= px(680.) && b.right() <= px(1024.), "{b:?}");
    more::click(cx, "approve-all");
    until(cx, &[], |_| !r.sent(METHOD).is_empty());
    assert_eq!(r.sent(METHOD)[0].params, expected);
}

#[gpui::test]
fn no_heading_during_an_edit_or_in_triage(cx: &mut TestAppContext) {
    let (r, cx) = setup(many(), cx);
    wait_for(&r, cx, PAY);
    cx.simulate_keystrokes("e");
    cx.simulate_input("a");
    cx.run_until_parked();
    assert!(cx.debug_bounds(PAY).is_none());
    cx.simulate_keystrokes(more::TOGGLE);
    assert!(cx.debug_bounds(PAY).is_none());
    assert!(r.card(cx).read_with(cx, |c, _| c.editing()));
    no_send(&r);
    assert!(r.sent("proposals.save_draft").is_empty());
}

#[gpui::test]
fn row_refresh_even_with_identical_words_retires_the_review(cx: &mut TestAppContext) {
    let (r, cx) = ready(cx);
    r.push_row(r.row(2, cx).unwrap(), cx);
    assert!(issue(&r, cx).contains("changed"));
    no_send(&r);
}

#[gpui::test]
fn approval_needs_a_complete_snapshot(cx: &mut TestAppContext) {
    let mut m = many();
    m.inbox["asks_more"] = 1.into();
    let (r, cx) = setup(m, cx);
    assert!(cx.debug_bounds(PAY).is_none());
    no_send(&r);
}

#[gpui::test]
fn disabled_bridge_is_not_a_participant(cx: &mut TestAppContext) {
    let mut m = many();
    m.bridges[2]["enabled"] = false.into();
    let (r, cx) = setup(m, cx);
    assert!(cx.debug_bounds(PAY).is_none());
    no_send(&r);
}

#[gpui::test]
fn a_refused_detail_read_uses_app_words_and_sends_nothing(cx: &mut TestAppContext) {
    let (r, cx) = ready(cx);
    r.fake.handle("proposals.get", |q| {
        Some((
            Response::error(q.id, ApiError::new(ApiErrorCode::Unavailable, DIAGNOSTIC)),
            vec![],
        ))
    });
    more::click(cx, "approve-all");
    let text = issue(&r, cx);
    assert!(!text.contains(DIAGNOSTIC));
    assert_eq!(text, "The bridge isn't answering");
    no_send(&r);
}

#[gpui::test]
fn a_refused_write_never_exposes_diagnostics_or_retries(cx: &mut TestAppContext) {
    let (r, cx) = ready(cx);
    r.fake.answer_with(
        METHOD,
        Response::error(0, ApiError::new(ApiErrorCode::Forbidden, DIAGNOSTIC)),
    );
    more::click(cx, "approve-all");
    let text = issue(&r, cx);
    assert!(!text.contains(DIAGNOSTIC));
    assert_eq!(
        text,
        "Nothing was approved. You don't have permission to approve these decisions."
    );
    cx.simulate_keystrokes("a enter");
    assert_eq!(r.sent(METHOD).len(), 1);
}

#[gpui::test]
fn an_uncertain_write_points_to_activity_without_diagnostics_or_replay(cx: &mut TestAppContext) {
    let (r, cx) = ready(cx);
    r.fake.answer_with(
        METHOD,
        Response::error(0, ApiError::new(ApiErrorCode::Internal, DIAGNOSTIC)),
    );
    more::click(cx, "approve-all");
    let text = issue(&r, cx);
    assert!(!text.contains(DIAGNOSTIC));
    assert!(text.contains("Check Activity") && !text.contains("Nothing was approved"));
    r.fake.hang_up();
    // The error arrived on a live socket. Wait for the separate disconnect
    // before moving the test clock past the reconnect timer.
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
    cx.executor().advance_clock(Duration::from_millis(250));
    wait_for(&r, cx, PAY);
    assert!(r.fake.connections() >= 2);
    assert_eq!(r.sent(METHOD).len(), 1);
}

#[gpui::test]
fn a_countdown_stays_cancellable_in_another_groups_review(cx: &mut TestAppContext) {
    let (r, cx) = ready(cx);
    let mut other = r.row(4, cx).unwrap();
    r.fake.answer_with(
        "proposals.cancel_countdown",
        Response::ok(0, &other).unwrap(),
    );
    other.state = serde_json::from_value(
        golden("topics/inbox.json")["response"]["result"]["snapshot"]["rows"][0]["state"].take(),
    )
    .unwrap();
    other.needs_you = false;
    r.push_row(other, cx);
    more::click(cx, "row-cancel");
    until(cx, &[], |cx| r.row(4, cx).is_some_and(|b| b.needs_you));
    assert!(cx.debug_bounds("approve-all").is_some());
    assert_eq!(
        r.sent("proposals.cancel_countdown")[0].params,
        json!({"id":id(4)})
    );
    no_send(&r);
}

#[gpui::test]
fn typing_an_answer_keeps_the_review_closed(cx: &mut TestAppContext) {
    let (r, cx) = setup(many(), cx);
    let ask = many().inbox["asks"][1].take();
    let row = RowId::Ask(
        serde_json::from_value(ask["session"].clone()).unwrap(),
        serde_json::from_value(ask["id"].clone()).unwrap(),
    );
    r.inbox(cx).update(cx, |v, cx| v.pick(row, cx));
    wait_for(&r, cx, "write-answer");
    more::click(cx, "write-answer");
    cx.simulate_input("a j k");
    cx.run_until_parked();
    assert!(cx.debug_bounds("ask-submit").is_some());
    assert!(cx.debug_bounds(PAY).is_none());
    no_send(&r);
    assert!(r.sent("agents.answer_question").is_empty());
}

#[gpui::test]
fn focus_explains_when_the_group_can_be_reviewed_again(cx: &mut TestAppContext) {
    let mut m = many();
    let mut summary = m.mixed_focus();
    let (r, cx) = setup(m, cx);
    open(&r, cx);
    wait_for(&r, cx, "approve-all");
    r.push(json!({"change":"summary","summary":summary}), cx);
    let message = "Focus is holding decisions in this group. Review the group when Focus ends.";
    assert_eq!(issue(&r, cx), message);
    more::click(cx, "held");
    assert_eq!(issue(&r, cx), message);
    assert!(cx.debug_bounds(PAY).is_none());
    assert_eq!(r.sent("autonomy.get").len(), 2);
    summary.as_object_mut().unwrap().remove("focus");
    r.push(json!({"change":"summary","summary":summary}), cx);
    assert!(!issue(&r, cx).contains("Focus"));
    open(&r, cx);
    wait_for(&r, cx, "approve-all");
    no_send(&r);
}

#[gpui::test]
fn a_held_member_cannot_join_even_after_revealing_the_rows(cx: &mut TestAppContext) {
    let (r, cx) = ready(cx);
    let mut summary = serde_json::to_value(cards().api.inbox.unwrap().summary).unwrap();
    summary["focus"] =
        json!({"started_at":"2026-12-15T11:23:00Z","until":"2026-12-15T15:56:00Z","held":54});
    r.push(json!({"change":"summary","summary":summary}), cx);
    more::click(cx, "held");
    assert!(cx.debug_bounds(PAY).is_none());
    assert!(cx.debug_bounds("approve-all").is_none());
    no_send(&r);
}

fn inline_group() -> Many {
    let mut m = many();
    m.inline();
    m
}

#[gpui::test]
fn inline_group_requires_the_same_code_at_confirmation(cx: &mut TestAppContext) {
    let (r, cx) = setup(inline_group(), cx);
    open(&r, cx);
    wait_for(&r, cx, "approve-all");
    assert!(cx.debug_bounds("inline-code").is_some());
    let mut m = inline_group();
    let p = m.details.iter_mut().find(|p| p.brief.id == id(9)).unwrap();
    let f = &mut p
        .action
        .as_mut()
        .unwrap()
        .context
        .diff
        .as_mut()
        .unwrap()
        .diff
        .files[0];
    f.diff = f.diff.replace("take()", "changed()");
    m.serve(&r.fake);
    cx.simulate_keystrokes("tab");
    more::enter(cx);
    wait_for(&r, cx, "review-error");
    no_send(&r);
}

#[gpui::test]
fn inline_group_never_approves_a_subset_when_the_mr_is_missing(cx: &mut TestAppContext) {
    let mut m = inline_group();
    m.details
        .iter_mut()
        .find(|p| p.brief.id == id(9))
        .unwrap()
        .action
        .as_mut()
        .unwrap()
        .context
        .objects
        .clear();
    let (r, cx) = setup(m, cx);
    open(&r, cx);
    assert!(issue(&r, cx).contains("destination"));
    no_send(&r);
}

#[gpui::test]
fn inline_group_sends_the_exact_three_hashes(cx: &mut TestAppContext) {
    let m = inline_group();
    let expected = m.method["request"]["params"].clone();
    let (r, cx) = setup(m, cx);
    cx.simulate_resize(size(px(1024.), px(680.)));
    open(&r, cx);
    wait_for(&r, cx, "approve-all");
    cx.simulate_keystrokes("tab");
    more::enter(cx);
    until(cx, &[], |_| !r.sent(METHOD).is_empty());
    assert_eq!(r.sent(METHOD)[0].params, expected);
}

/// A push waits for its own card: a workstream holding one has no group to review.
#[gpui::test]
fn a_push_is_never_approved_in_a_group(cx: &mut TestAppContext) {
    let mut m = many();
    m.inbox["rows"][3]["what"]["kind"] = json!("git.push");
    let (r, cx) = setup(m, cx);
    let ws: armageddon_proto::local_api::WorkstreamId =
        "ws_01JFW0000000000000000PAY42".parse().unwrap();
    let read = cx.update(|_, cx| {
        crate::inbox::list::group::refusal(Store::global(cx).unwrap().read(cx), &ws)
    });
    assert_eq!(read.as_deref(), Some(crate::inbox::list::group::PUSH_ALONE));
    assert!(cx.debug_bounds(PAY).is_none());
    no_send(&r);
}
