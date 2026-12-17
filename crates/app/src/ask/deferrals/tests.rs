use super::*;

const COMMAND: &str = "Defer the suggestions until Monday";
const PREVIEW: &str = "proposals.preview_defer_suggestions";
const APPLY: &str = "proposals.defer_suggestions";
const UNDO: &str = "proposals.undo_defer";
const READ: &str = "proposals.suggestion_deferral";
const GROUP: &str = "def_01JFP000000000000000000001";
const UNTIL: &str = "2026-12-21T17:00:00Z";
fn items() -> Value {
    json!([
        {"id":"prop_01JFP000000000000000000006","suggestion":{"suggestion":"workstream.start","title":"PAY-57 **Webhook**","state":"next"},"held":false},
        {"id":"prop_01JFP000000000000000000007","suggestion":{"suggestion":"bridge.setup","bridge":"jira"},"held":true},
        {"id":"prop_01JFP000000000000000000008","suggestion":{"suggestion":"rule.add","name":"Hide \u{202e}these?","dismissed":3,"since":"2026-12-11T17:00:00Z"},"held":true}
    ])
}
fn preview() -> Value {
    json!({"revision":"set_42","until":UNTIL,"items":items(),"too_many":false})
}
fn receipt(status: &str) -> Value {
    json!({"id":GROUP,"at":"2026-12-15T11:24:00Z","until":UNTIL,"items":items(),"status":status})
}
fn local(f: &FakeDaemon) {
    empty(f);
    f.answer_with(READ, Response::ok(0, &json!({})).unwrap());
    f.answer_with(PREVIEW, Response::ok(0, &preview()).unwrap());
    f.answer_with(APPLY, Response::ok(0, &receipt("active")).unwrap());
    f.answer_with(UNDO, Response::ok(0, &receipt("undone")).unwrap());
}
fn role(f: &FakeDaemon, caps: Value) {
    f.set_hello(
        Response::ok(
            1,
            &json!({"daemon_version":"0.9.0","api_version":1,"capabilities":caps}),
        )
        .unwrap(),
    );
}
fn compose(cx: &mut VisualTestContext) {
    click(cx, "ask-toggle");
    cx.simulate_input(COMMAND);
    cx.run_until_parked();
}
fn review(cx: &mut VisualTestContext) {
    compose(cx);
    key(cx, "enter", false);
    wait(cx, |cx| cx.debug_bounds("defer-confirm").is_some());
}
fn no_side_effects(r: &Rig) {
    for req in r.fake.received() {
        assert!(
            matches!(
                req.method.as_str(),
                "hello"
                    | "subscribe"
                    | "unsubscribe"
                    | "proposals.get"
                    | LOOKUP
                    | DETAILS
                    | PREVIEW
                    | READ
                    | APPLY
                    | UNDO
            ),
            "unexpected {}",
            req.method
        );
    }
}
#[gpui::test]
fn first_command_with_only_operate_reviews_the_whole_set(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        local(f);
        role(f, json!(["read", "operate"]));
        f.answer_with(
            LOOKUP,
            Response::error(
                0,
                ApiError::new(ApiErrorCode::UnknownMethod, "no assistant"),
            ),
        );
    });
    cx.simulate_resize(size(px(1024.), px(680.)));
    compose(cx);
    key(cx, "enter", true);
    assert!(r.requests(PREVIEW).is_empty());
    key(cx, "enter", false);
    wait(cx, |cx| cx.debug_bounds("defer-confirm").is_some());
    for id in [
        "defer-item-0",
        "defer-held-1",
        "defer-held-2",
        "defer-until",
    ] {
        assert!(cx.debug_bounds(id).is_some(), "{id}");
    }
    assert_eq!(r.requests(PREVIEW).len(), 1);
    assert!(r.requests(APPLY).is_empty());
    click(cx, "defer-confirm");
    wait(cx, |cx| cx.debug_bounds("defer-undo").is_some());
    let sent = r.requests(APPLY);
    assert_eq!(sent.len(), 1);
    let k = &sent[0].params["key"];
    assert_eq!(k.as_str().unwrap().len(), 32);
    assert_eq!(
        sent[0].params,
        json!({"revision":"set_42","until":UNTIL,"key":k})
    );
    click(cx, "defer-undo");
    wait(cx, |cx| cx.debug_bounds("defer-undone").is_some());
    assert_eq!(r.requests(UNDO).len(), 1);
    assert_eq!(r.requests(UNDO)[0].params, json!({"id":GROUP}));
    no_side_effects(&r);
}
#[gpui::test]
fn the_command_never_falls_through_to_an_agent_without_operate(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        local(f);
        role(f, json!(["read", "decide"]));
    });
    r.start(cx);
    cx.simulate_input(COMMAND);
    key(cx, "enter", false);
    click(cx, "ask-submit");
    assert!(cx.debug_bounds("defer-denied").is_some());
    assert!(r.requests(PREVIEW).is_empty() && r.requests(APPLY).is_empty());
    assert!(r.requests(ASK).is_empty());
}
#[gpui::test]
fn cancel_returns_the_exact_words_and_never_writes(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, local);
    review(cx);
    key(cx, "escape", false);
    assert!(cx.debug_bounds("ask-panel").is_some());
    assert!(cx.debug_bounds("defer-confirm").is_none());
    assert_eq!(
        r.panel(cx, |p, cx| p.input.read(cx).value().to_string()),
        COMMAND
    );
    click(cx, "ask-submit");
    wait(cx, |cx| cx.debug_bounds("defer-confirm").is_some());
    click(cx, "defer-cancel");
    assert_eq!(r.requests(PREVIEW).len(), 2);
    assert!(r.requests(APPLY).is_empty());
    no_side_effects(&r);
}

fn known(f: &FakeDaemon, status: &str) {
    f.answer_with(
        READ,
        Response::ok(0, &json!({"receipt":receipt(status)})).unwrap(),
    );
}
fn apply(cx: &mut VisualTestContext) {
    review(cx);
    click(cx, "defer-confirm");
}

#[gpui::test]
fn a_lost_apply_is_read_by_its_original_key_only(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        local(f);
        f.silence(APPLY)
    });
    apply(cx);
    wait(cx, |_| r.requests(APPLY).len() == 1);
    let key_value = r.requests(APPLY)[0].params["key"].clone();
    assert!(cx.debug_bounds("defer-busy").is_some());
    cx.simulate_input("My next question");
    key(cx, "enter", false);
    assert!(r.requests(ASK).is_empty());
    r.fake.hang_up();
    wait(cx, |cx| {
        r.panel(cx, |p, _| p.read.connection.is_none()) && cx.debug_bounds("defer-notice").is_some()
    });
    cx.executor().advance_clock(Duration::from_secs(2));
    wait(cx, |cx| {
        cx.debug_bounds("defer-check").is_some() && r.requests(READ).len() >= 2
    });
    assert!(cx.debug_bounds("defer-undo").is_none());
    known(&r.fake, "active");
    click(cx, "defer-check");
    wait(cx, |cx| cx.debug_bounds("defer-undo").is_some());
    let reads = r.requests(READ);
    assert_eq!(reads.len(), 3);
    assert_eq!(reads[0].params, json!({}));
    for req in reads.iter().skip(1) {
        assert_eq!(req.params, json!({"key":key_value}));
    }
    assert_eq!(r.requests(APPLY).len(), 1);
    assert_eq!(
        r.panel(cx, |p, cx| p.input.read(cx).value().to_string()),
        "My next question"
    );
    no_side_effects(&r);
}

#[gpui::test]
fn an_uncertain_undo_reads_only_the_id_and_never_replays(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        local(f);
        known(f, "active");
        f.answer_with(
            UNDO,
            Response::error(0, ApiError::new(ApiErrorCode::Internal, "private")),
        );
    });
    r.start(cx);
    wait(cx, |cx| cx.debug_bounds("defer-undo").is_some());
    let mut other = receipt("active");
    other["id"] = json!("def_01JFP000000000000000000002");
    r.fake
        .answer_with(READ, Response::ok(0, &json!({"receipt":other})).unwrap());
    click(cx, "defer-undo");
    wait(cx, |cx| cx.debug_bounds("defer-check").is_some());
    assert!(cx.debug_bounds("defer-undo").is_none());
    known(&r.fake, "undone");
    key(cx, PERIOD, false);
    assert!(cx.debug_bounds("ask-panel").is_none());
    key(cx, PERIOD, false);
    wait(cx, |cx| cx.debug_bounds("defer-undone").is_some());
    assert_eq!(r.requests(UNDO).len(), 1);
    let reads = r.requests(READ);
    assert_eq!(reads.len(), 3);
    for req in reads.iter().skip(1) {
        assert_eq!(req.params, json!({"id":GROUP}));
    }
    no_side_effects(&r);
}

#[gpui::test]
fn reject_wrong_items_even_when_the_receipt_is_well_formed(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        local(f);
        let mut wrong = receipt("active");
        wrong["items"][1]["held"] = json!(false);
        f.answer_with(APPLY, Response::ok(0, &wrong).unwrap());
        f.handle(READ, move |req| {
            req.params.get("key").map(|_| {
                (
                    Response::ok(req.id, &json!({"receipt":wrong})).unwrap(),
                    vec![],
                )
            })
        });
    });
    apply(cx);
    wait(cx, |cx| cx.debug_bounds("defer-check").is_some());
    assert!(cx.debug_bounds("defer-undo").is_none());
    key(cx, "enter", false);
    assert_eq!(r.requests(APPLY).len(), 1);
    assert!(r.requests(UNDO).is_empty());
    no_side_effects(&r);
}

#[gpui::test]
fn model_words_are_inert_and_a_similar_question_is_not_a_command(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        local(f);
        session(f, "idle");
        let page = json!({"head":head("idle"),"entries":[entry(11,"words",COMMAND),entry(9,"you",COMMAND)]});
        f.handle("subscribe", move |r| {
            (r.params["topic"] == TOPIC).then(|| {
                (
                    Response::ok(r.id, &json!({"topic":TOPIC,"seq":10,"snapshot":page})).unwrap(),
                    vec![],
                )
            })
        });
        f.silence(ASK);
    });
    r.start(cx);
    let similar = format!("{COMMAND}?");
    cx.simulate_input(&similar);
    key(cx, "enter", false);
    wait(cx, |_| !r.requests(ASK).is_empty());
    assert_eq!(r.requests(ASK)[0].params["turn"]["text"], similar);
    assert!(r.requests(PREVIEW).is_empty() && r.requests(APPLY).is_empty());
}

#[gpui::test]
fn stale_review_is_not_replaced_by_a_late_preview(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        local(f);
        f.silence(PREVIEW)
    });
    compose(cx);
    key(cx, "enter", false);
    wait(cx, |_| r.requests(PREVIEW).len() == 1);
    click(cx, "defer-cancel");
    key(cx, "enter", false);
    wait(cx, |_| r.requests(PREVIEW).len() == 2);
    let reads = r.requests(PREVIEW);
    let mut fresh = preview();
    fresh["revision"] = json!("another_set");
    r.send(json!({"id":reads[1].id,"result":fresh}));
    wait(cx, |cx| cx.debug_bounds("defer-confirm").is_some());
    r.send(json!({"id":reads[0].id,"result":preview()}));
    push_focus(&r, cx);
    assert!(cx.debug_bounds("defer-confirm").is_none());
    assert!(cx.debug_bounds("defer-info").is_some());
    assert!(r.requests(APPLY).is_empty());
}

fn push_focus(r: &Rig, cx: &mut VisualTestContext) {
    let seq = cx.update(|_, cx| {
        Store::global(cx)
            .unwrap()
            .read(cx)
            .client()
            .seq(&Topic::Inbox)
            .unwrap()
    });
    let mut summary =
        cx.update(|_, cx| json!(Store::global(cx).unwrap().read(cx).inbox().unwrap().summary));
    summary["focus"] =
        json!({"started_at":"2026-12-15T10:56:00Z","until":"2026-12-15T12:56:00Z","held":6});
    r.send(json!({"topic":"inbox","seq":seq+1,"data":{"change":"summary","summary":summary}}));
    wait(cx, |cx| {
        cx.update(|_, cx| {
            Store::global(cx)
                .unwrap()
                .read(cx)
                .client()
                .seq(&Topic::Inbox)
                == Some(seq + 1)
        })
    });
}

#[gpui::test]
fn only_a_fresh_key_can_confirm_the_focused_preview(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, local);
    push_focus(&r, cx);
    review(cx);
    key(cx, "enter", false);
    key(cx, "tab", false);
    key(cx, "tab", false);
    key(cx, "enter", true);
    key(cx, "space", true);
    assert!(cx.debug_bounds("defer-held-2").is_some());
    assert!(r.requests(APPLY).is_empty());
    key(cx, "enter", false);
    wait(cx, |cx| cx.debug_bounds("defer-undo").is_some());
    assert_eq!(r.requests(APPLY).len(), 1);
    no_side_effects(&r);
}

#[gpui::test]
fn a_refusal_does_not_automatically_request_or_apply_a_new_set(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        local(f);
        f.answer_with(
            APPLY,
            Response::error(0, ApiError::new(ApiErrorCode::Conflict, "secret")),
        );
    });
    apply(cx);
    wait(cx, |cx| cx.debug_bounds("defer-notice").is_some());
    click(cx, "defer-check");
    assert!(cx.debug_bounds("defer-notice").is_none());
    assert!(cx.debug_bounds("defer-undo").is_none());
    assert_eq!(r.requests(PREVIEW).len(), 1);
    assert_eq!(r.requests(APPLY).len(), 1);
    no_side_effects(&r);
}

#[gpui::test]
fn no_partial_or_empty_preview_is_actionable(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, local);
    compose(cx);
    let mut missing = preview();
    missing["items"] = json!([]);
    let mut overflow = missing.clone();
    overflow["too_many"] = json!(true);
    let mut duplicate = preview();
    duplicate["items"][1] = duplicate["items"][0].clone();
    let mut partial = preview();
    partial["too_many"] = json!(true);
    let mut too_late = preview();
    too_late["until"] = json!("2026-12-15T11:24:00Z");
    let mut too_long = preview();
    too_long["items"] = many(51);
    for case in [missing, overflow, duplicate, partial, too_late, too_long] {
        r.fake.answer_with(PREVIEW, Response::ok(0, &case).unwrap());
        key(cx, "enter", false);
        wait(cx, |cx| cx.debug_bounds("defer-info").is_some());
        assert!(cx.debug_bounds("defer-info").is_some());
        assert!(cx.debug_bounds("defer-confirm").is_none());
        key(cx, "escape", false);
    }
    assert!(r.requests(APPLY).is_empty());
    no_side_effects(&r);
}

fn many(count: usize) -> Value {
    Value::Array((0..count).map(|i|json!({
        "id":format!("prop_01JFP{i:021}"),
        "held":true,
        "suggestion":{"suggestion":"workstream.start","title":"x".repeat(180),"state":"next"}
    })).collect())
}

#[gpui::test]
fn the_fiftieth_held_item_is_reachable_by_keyboard_at_minimum_width(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        local(f);
        let mut v = preview();
        v["items"] = many(50);
        f.answer_with(PREVIEW, Response::ok(0, &v).unwrap());
    });
    cx.simulate_resize(size(px(1024.), px(680.)));
    review(cx);
    key(cx, "end", false);
    let last = cx.debug_bounds("defer-held-49").unwrap();
    let confirm = cx.debug_bounds("defer-confirm").unwrap();
    assert!(
        last.top() > px(0.) && last.bottom() <= confirm.top(),
        "{last:?}, {confirm:?}"
    );
    assert!(last.right() <= px(1024.));
    key(cx, "home", false);
    assert!(cx.debug_bounds("defer-item-0").unwrap().top() > px(0.));
    key(cx, "escape", false);
    assert!(r.requests(APPLY).is_empty());
}

#[gpui::test]
fn deadline_is_rechecked_at_both_presses(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, local);
    review(cx);
    cx.update(|_, cx| cx.set_global(Clock::Fixed(UNTIL.parse().unwrap())));
    click(cx, "defer-confirm");
    assert!(r.requests(APPLY).is_empty());
    key(cx, "escape", false);
    cx.update(|_, cx| cx.set_global(Clock::Fixed("2026-12-15T11:24:00Z".parse().unwrap())));
    key(cx, "enter", false);
    wait(cx, |cx| cx.debug_bounds("defer-confirm").is_some());
    click(cx, "defer-confirm");
    wait(cx, |cx| cx.debug_bounds("defer-undo").is_some());
    cx.update(|_, cx| cx.set_global(Clock::Fixed(UNTIL.parse().unwrap())));
    click(cx, "defer-undo");
    assert!(r.requests(UNDO).is_empty());
}

#[gpui::test]
fn a_durable_receipt_becomes_changed_and_cannot_be_undone(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        local(f);
        known(f, "active");
    });
    r.start(cx);
    wait(cx, |cx| cx.debug_bounds("defer-undo").is_some());
    r.type_question(cx);
    known(&r.fake, "changed");
    push_focus(&r, cx);
    wait(cx, |cx| cx.debug_bounds("defer-changed").is_some());
    assert_eq!(r.requests(READ).last().unwrap().params, json!({"id":GROUP}));
    assert!(cx.debug_bounds("defer-undo").is_none());
    assert_eq!(
        r.panel(cx, |p, cx| p.input.read(cx).value().to_string()),
        "What changed?"
    );
    assert!(r.requests(UNDO).is_empty());
    no_side_effects(&r);
}

#[gpui::test]
fn a_second_preview_owns_its_revision_even_if_the_first_arrives_late(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        local(f);
        f.silence(PREVIEW)
    });
    compose(cx);
    key(cx, "enter", false);
    wait(cx, |_| r.requests(PREVIEW).len() == 1);
    key(cx, "escape", false);
    key(cx, "enter", false);
    wait(cx, |_| r.requests(PREVIEW).len() == 2);
    let reads = r.requests(PREVIEW);
    let mut fresh = preview();
    fresh["revision"] = json!("another_set");
    r.send(json!({"id":reads[0].id,"result":preview()}));
    r.send(json!({"id":reads[1].id,"result":fresh}));
    wait(cx, |cx| cx.debug_bounds("defer-confirm").is_some());
    click(cx, "defer-confirm");
    wait(cx, |cx| cx.debug_bounds("defer-undo").is_some());
    assert_eq!(r.requests(APPLY)[0].params["revision"], "another_set");
}

#[gpui::test]
fn unsupported_preview_stays_local(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        local(f);
        f.answer_with(
            PREVIEW,
            Response::error(0, ApiError::new(ApiErrorCode::UnknownMethod, "diagnostic")),
        )
    });
    compose(cx);
    key(cx, "enter", false);
    wait(cx, |cx| cx.debug_bounds("defer-info").is_some());
    assert!(cx.debug_bounds("defer-confirm").is_none());
    assert!(r.requests(APPLY).is_empty());
    no_side_effects(&r);
}

#[gpui::test]
fn no_preview_or_stop_while_an_assistant_turn_is_working(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        local(f);
        session(f, "working");
    });
    r.start(cx);
    cx.simulate_input(COMMAND);
    key(cx, "enter", false);
    click(cx, "ask-submit");
    assert!(cx.debug_bounds("defer-denied").is_some());
    assert!(r.requests(PREVIEW).is_empty());
    no_side_effects(&r);
}

#[gpui::test]
fn the_previous_question_takes_priority_over_a_durable_receipt(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        local(f);
        known(f, "active");
        f.silence(ASK)
    });
    lose_question(&r, cx);
    cx.executor().advance_clock(Duration::from_secs(2));
    wait(cx, |cx| r.panel(cx, |p, _| p.read.discovered));
    assert!(cx.debug_bounds("defer-undo").is_none());
    assert!(cx.debug_bounds("ask-frozen").is_some());
    assert!(r.requests(UNDO).is_empty());
    assert_eq!(r.requests(ASK).len(), 1);
}

#[gpui::test]
fn undo_preserves_an_unsubmitted_question_and_cannot_repeat(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        local(f);
        known(f, "active");
        f.silence(UNDO)
    });
    r.start(cx);
    wait(cx, |cx| cx.debug_bounds("defer-undo").is_some());
    r.type_question(cx);
    click(cx, "defer-undo");
    wait(cx, |_| r.requests(UNDO).len() == 1);
    key(cx, "enter", true);
    key(cx, "enter", false);
    assert!(cx.debug_bounds("defer-undo").is_none());
    r.send(json!({"id":r.requests(UNDO)[0].id,"result":receipt("expired")}));
    wait(cx, |cx| cx.debug_bounds("defer-expired").is_some());
    assert_eq!(
        r.panel(cx, |p, cx| p.input.read(cx).value().to_string()),
        "What changed?"
    );
    assert_eq!(r.requests(UNDO).len(), 1);
    no_side_effects(&r);
}

#[gpui::test]
fn a_gap_retires_the_preview_and_never_submits_on_reconnect(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, local);
    review(cx);
    assert!(
        r.shell
            .update_in(cx, |s, w, cx| s.prefill_ask("different".into(), w, cx))
            .is_err()
    );
    r.fake.hang_up();
    wait(cx, |cx| r.panel(cx, |p, _| p.read.connection.is_none()));
    role(&r.fake, json!(["read", "decide"]));
    cx.executor().advance_clock(Duration::from_secs(2));
    wait(cx, |cx| r.panel(cx, |p, _| p.read.discovered));
    assert_eq!(
        r.panel(cx, |p, cx| p.input.read(cx).value().to_string()),
        COMMAND
    );
    assert!(cx.debug_bounds("defer-confirm").is_none());
    assert!(cx.debug_bounds("defer-denied").is_some());
    click(cx, "ask-submit");
    assert_eq!(r.requests(PREVIEW).len(), 1);
    assert_eq!(r.requests(READ).len(), 1);
    assert!(r.requests(APPLY).is_empty());
    no_side_effects(&r);
}

#[gpui::test]
fn a_late_apply_after_close_is_verified_by_id_without_losing_new_words(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        local(f);
        f.silence(APPLY)
    });
    apply(cx);
    wait(cx, |_| r.requests(APPLY).len() == 1);
    assert!(
        r.shell
            .update_in(cx, |s, w, cx| s.prefill_ask("different".into(), w, cx))
            .is_err()
    );
    cx.simulate_input("next");
    key(cx, PERIOD, false);
    assert!(cx.debug_bounds("ask-panel").is_none());
    known(&r.fake, "changed");
    r.send(json!({"id":r.requests(APPLY)[0].id,"result":receipt("active")}));
    key(cx, PERIOD, false);
    wait(cx, |cx| cx.debug_bounds("defer-changed").is_some());
    assert_eq!(r.requests(READ).last().unwrap().params, json!({"id":GROUP}));
    assert_eq!(
        r.panel(cx, |p, cx| p.input.read(cx).value().to_string()),
        "next"
    );
    assert_eq!(r.requests(APPLY).len(), 1);
    assert!(cx.debug_bounds("defer-undo").is_none());
    no_side_effects(&r);
}

#[gpui::test]
fn an_absent_receipt_after_a_lost_apply_does_not_lock_out_ask(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        local(f);
        f.silence(APPLY);
    });
    apply(cx);
    wait(cx, |_| r.requests(APPLY).len() == 1);
    cx.simulate_input("Next question");
    r.fake.hang_up();
    wait(cx, |cx| r.panel(cx, |p, _| p.read.connection.is_none()));
    cx.executor().advance_clock(Duration::from_secs(2));
    wait(cx, |cx| {
        cx.debug_bounds("defer-check").is_some() && r.requests(READ).len() >= 2
    });
    click(cx, "defer-check");
    wait(cx, |cx| {
        cx.debug_bounds("defer-check").is_some() && r.requests(READ).len() >= 3
    });
    key(cx, PERIOD, false);
    key(cx, PERIOD, false);
    wait(cx, |cx| {
        cx.debug_bounds("defer-check").is_some() && r.panel(cx, |p, _| p.read.discovered)
    });
    assert_eq!(r.requests(APPLY).len(), 1);
    assert!(r.requests(ASK).is_empty());
    assert_eq!(
        r.panel(cx, |p, cx| p.input.read(cx).value().to_string()),
        "Next question"
    );
    assert!(r.panel(cx, |p, cx| p.blocked(cx).is_none()));
    assert!(cx.debug_bounds("defer-leave").is_some());
    session(&r.fake, "idle");
    send_next(&r, cx);
    known(&r.fake, "active");
    click(cx, "defer-check");
    wait(cx, |cx| cx.debug_bounds("defer-undo").is_some());
    for req in r.requests(READ).iter().skip(1) {
        assert_eq!(
            req.params,
            json!({"key":r.requests(APPLY)[0].params["key"]})
        );
    }
    assert_eq!(r.requests(APPLY).len(), 1);
    assert!(r.requests(UNDO).is_empty());
}

// A genuine new question may finish while recovery is still unresolved.
fn send_next(r: &Rig, cx: &mut VisualTestContext) {
    r.fake.answer_with(
        ASK,
        Response::ok(
            0,
            &json!({"session":ID,"entry":entry(9,"you","Next question")}),
        )
        .unwrap(),
    );
    key(cx, "enter", true);
    assert!(r.requests(ASK).is_empty());
    assert_eq!(
        r.panel(cx, |p, cx| p.input.read(cx).value().to_string()),
        "Next question"
    );
    key(cx, "enter", false);
    wait(cx, |cx| {
        r.panel(cx, |p, cx| {
            p.pending.is_none()
                && p.read.current(cx).is_some()
                && p.input.read(cx).value().is_empty()
        })
    });
    assert_eq!(r.requests(ASK).len(), 1);
    assert_eq!(r.requests(ASK)[0].params["turn"]["text"], "Next question");
}

#[gpui::test]
fn lost_operate_keeps_exact_checks_and_a_fresh_question_after_either_write(
    cx: &mut TestAppContext,
) {
    for method in [APPLY, UNDO] {
        let (r, cx) = rig(cx, |f| {
            local(f);
            session(f, "idle");
            f.silence(method);
            if method == UNDO {
                known(f, "active");
            }
        });
        if method == APPLY {
            apply(cx);
        } else {
            r.start(cx);
            wait(cx, |cx| cx.debug_bounds("defer-undo").is_some());
            click(cx, "defer-undo");
        }
        wait(cx, |_| r.requests(method).len() == 1);
        cx.simulate_input("Next question");
        key(cx, "enter", false);
        assert!(r.requests(ASK).is_empty());
        r.fake.hang_up();
        wait(cx, |cx| r.panel(cx, |p, _| p.read.connection.is_none()));
        role(&r.fake, json!(["read", "decide"]));
        r.fake.answer_with(
            READ,
            Response::error(0, ApiError::new(ApiErrorCode::UnknownMethod, "internal")),
        );
        cx.executor().advance_clock(Duration::from_secs(2));
        wait(cx, |cx| {
            cx.debug_bounds("defer-check").is_some()
                && r.panel(cx, |p, cx| p.read.current(cx).is_some())
        });
        click(cx, "defer-check");
        wait(cx, |cx| {
            r.requests(READ).len() >= 3 && cx.debug_bounds("defer-check").is_some()
        });
        send_next(&r, cx);
        known(&r.fake, "active");
        click(cx, "defer-check");
        wait(cx, |cx| cx.debug_bounds("defer-receipt").is_some());
        assert!(cx.debug_bounds("defer-undo").is_none());
        assert_eq!(r.requests(method).len(), 1);
        let selector = if method == APPLY {
            json!({"key":r.requests(APPLY)[0].params["key"]})
        } else {
            json!({"id":GROUP})
        };
        for req in r.requests(READ).iter().skip(1) {
            assert_eq!(req.params, selector)
        }
    }
}

#[gpui::test]
fn a_partial_undo_receipt_during_the_next_turn_is_never_substituted(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        local(f);
        session(f, "idle");
        known(f, "active");
        f.answer_with(
            UNDO,
            Response::error(0, ApiError::new(ApiErrorCode::Internal, "diagnostic")),
        );
    });
    r.start(cx);
    wait(cx, |cx| cx.debug_bounds("defer-undo").is_some());
    r.fake
        .answer_with(READ, Response::ok(0, &json!({})).unwrap());
    click(cx, "defer-undo");
    wait(cx, |cx| cx.debug_bounds("defer-check").is_some());
    r.fake.silence(READ);
    click(cx, "defer-check");
    wait(cx, |_| r.requests(READ).len() == 3);
    cx.simulate_input("Next question");
    r.fake.silence(ASK);
    key(cx, "enter", false);
    wait(cx, |_| r.requests(ASK).len() == 1);
    let mut partial = receipt("undone");
    partial["items"].as_array_mut().unwrap().pop();
    r.send(json!({"id":r.requests(READ)[2].id,"result":{"receipt":partial}}));
    r.send(json!({"id":r.requests(ASK)[0].id,"result":{"session":ID,"entry":entry(9,"you","Next question")}}));
    wait(cx, |cx| cx.debug_bounds("defer-check").is_some());
    assert!(cx.debug_bounds("defer-undone").is_none());
    assert!(cx.debug_bounds("defer-undo").is_none());
    known(&r.fake, "undone");
    click(cx, "defer-check");
    wait(cx, |cx| cx.debug_bounds("defer-undone").is_some());
    for req in r.requests(READ).iter().skip(1) {
        assert_eq!(req.params, json!({"id":GROUP}));
    }
    assert_eq!(r.requests(UNDO).len(), 1);
    assert_eq!(r.requests(ASK).len(), 1);
}

#[gpui::test]
fn only_explicit_dismissal_releases_the_next_deferral_and_retires_a_late_check(
    cx: &mut TestAppContext,
) {
    let (r, cx) = rig(cx, |f| {
        local(f);
        f.answer_with(
            APPLY,
            Response::error(0, ApiError::new(ApiErrorCode::Internal, "diagnostic")),
        );
    });
    apply(cx);
    wait(cx, |cx| cx.debug_bounds("defer-check").is_some());
    cx.simulate_input(COMMAND);
    key(cx, "enter", false);
    click(cx, "ask-submit");
    assert!(cx.debug_bounds("defer-denied").is_some());
    assert_eq!(r.requests(PREVIEW).len(), 1);
    r.fake.silence(READ);
    click(cx, "defer-check");
    wait(cx, |_| r.requests(READ).len() == 3);
    click(cx, "defer-leave");
    assert!(cx.debug_bounds("defer-notice").is_none());
    key(cx, "enter", true);
    assert_eq!(r.requests(PREVIEW).len(), 1);
    key(cx, PERIOD, false);
    key(cx, PERIOD, false);
    wait(cx, |cx| r.panel(cx, |p, _| p.read.discovered));
    r.send(json!({"id":r.requests(READ)[2].id,"result":{"receipt":receipt("active")}}));
    key(cx, "enter", false);
    wait(cx, |cx| cx.debug_bounds("defer-confirm").is_some());
    key(cx, "escape", false);
    assert!(cx.debug_bounds("defer-undo").is_none());
    assert_eq!(r.requests(PREVIEW).len(), 2);
    assert_eq!(r.requests(READ).len(), 3);
    assert_eq!(r.requests(APPLY).len(), 1);
    no_side_effects(&r);
}

#[gpui::test]
fn a_walkthrough_cannot_restore_cleared_context_during_a_deferral(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        local(f);
        f.silence(APPLY);
    });
    super::walkthrough::review(&r, cx);
    apply(cx);
    wait(cx, |_| r.requests(APPLY).len() == 1);
    click(cx, "ask-clear");
    assert!(r.panel(cx, |p, _| p.chip.is_none()));
    super::walkthrough::review(&r, cx);
    key(cx, "w", false);
    assert!(r.panel(cx, |p, _| p.chip.is_none() && p.walk.is_none()));
    assert!(r.requests(ASK).is_empty());
    r.send(json!({"id":r.requests(APPLY)[0].id,"result":receipt("active")}));
    wait(cx, |cx| cx.debug_bounds("defer-undo").is_some());
    assert!(r.panel(cx, |p, _| p.chip.is_none()));
    no_side_effects(&r);
}

#[gpui::test]
fn clearing_context_by_keyboard_passes_the_visible_undo_button(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        local(f);
        known(f, "active");
    });
    r.start(cx);
    r.type_question(cx);
    wait(cx, |cx| cx.debug_bounds("defer-undo").is_some());
    key(cx, "shift-tab", false); // Undo, just above the input.
    key(cx, "shift-tab", false); // Clear context.
    clear_without_undo(&r, cx);
}

#[gpui::test]
fn a_late_receipt_keeps_focus_on_clear_context(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        local(f);
        f.silence(READ);
    });
    r.start(cx);
    r.type_question(cx);
    wait(cx, |_| !r.requests(READ).is_empty());
    assert!(cx.debug_bounds("defer-undo").is_none());
    key(cx, "shift-tab", false);
    r.send(json!({"id":r.requests(READ)[0].id,"result":{"receipt":receipt("active")}}));
    wait(cx, |cx| cx.debug_bounds("defer-undo").is_some());
    clear_without_undo(&r, cx);
}

fn clear_without_undo(r: &Rig, cx: &mut VisualTestContext) {
    assert!(cx.debug_bounds("ask-clear").is_some());
    key(cx, "enter", false);
    assert!(cx.debug_bounds("ask-clear").is_none());
    assert!(cx.debug_bounds("defer-undo").is_some());
    let input = r.panel(cx, |p, cx| {
        assert!(p.chip.is_none());
        assert_eq!(p.input.read(cx).value(), "What changed?");
        p.input.focus_handle(cx)
    });
    assert!(cx.update(|w, _| input.is_focused(w)));
    assert!(r.requests(UNDO).is_empty());
    assert!(r.requests(APPLY).is_empty());
    no_side_effects(r);
}
