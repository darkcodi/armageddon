//! The edit field and the actual app client, on a private socket.
use super::*;
use more::click;
const SAVE: &str = "proposals.save_draft";
const EDIT: &str = "prop_01JFP000000000000000000002-edit";

fn grants(f: &FakeDaemon, caps: Value) {
    let mut answer = golden("methods/hello.json")["response"].take();
    answer["result"]["capabilities"] = caps;
    f.set_hello(serde_json::from_value(answer).unwrap());
}

fn pay(cx: &mut TestAppContext) -> (Rig, &mut VisualTestContext) {
    let (r, cx) = rig(id(1), |_| {}, |f| grants(f, json!(["read"])), cx);
    cx.simulate_resize(size(px(1024.), px(680.)));
    cx.simulate_keystrokes("g w");
    cx.simulate_keystrokes("j j enter");
    until(cx, &[], |cx| {
        cx.debug_bounds("ws-decision-prop_01JFP000000000000000000002")
            .is_some()
    });
    click(cx, "ws-decision-prop_01JFP000000000000000000002");
    until(cx, &[], |cx| cx.debug_bounds(EDIT).is_some());
    assert_eq!(selected(&r, cx), Some(id(2)));
    (r, cx)
}

#[gpui::test]
fn read_only_pay_key(cx: &mut TestAppContext) {
    let (r, cx) = pay(cx);
    cx.simulate_keystrokes("e");
    assert!(!r.card(cx).read_with(cx, |c, _| c.editing()));
    assert!(r.sent(SAVE).is_empty());
}

#[gpui::test]
fn read_only_pay_click(cx: &mut TestAppContext) {
    let (r, cx) = pay(cx);
    click(cx, EDIT);
    assert!(cx.debug_bounds("reply-editor").is_none());
    assert!(r.sent(SAVE).is_empty());
}

#[gpui::test]
fn operate_alone_can_save_the_ticket_comment(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(2), |_| {}, |f| grants(f, json!(["read", "operate"])), cx);
    click(cx, EDIT);
    cx.simulate_keystrokes("end");
    cx.simulate_input(" More");
    cx.simulate_keystrokes("escape");
    assert!(r.fake.wait_for(SAVE, 1));
    assert_eq!(
        r.sent(SAVE)[0].params,
        json!({"id":id(2),"base_revision":1,"payload":{"ticket":"jira:issue:PAY-42","to_status":"In Review","comment":"Fix in pay/api!123. More"}})
    );
    assert!(r.sent("proposals.edit_and_approve").is_empty());
}

#[gpui::test]
fn losing_the_connection_warns_before_leaving(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    type_reply(&r, cx);
    r.fake.hang_up();
    until(cx, &[], |cx| {
        cx.update(|_, cx| Store::global(cx).unwrap().read(cx).client().offline())
    });
    assert!(cx.debug_bounds("unsaved-edit").is_some());
    cx.simulate_keystrokes("escape");
    assert!(r.sent(SAVE).is_empty());
    assert!(r.card(cx).read_with(cx, |c, _| c.draft().is_none()));
}

fn reconnect(r: &Rig, caps: Value, cx: &mut VisualTestContext) {
    grants(&r.fake, caps);
    r.fake.hang_up();
    until(cx, &[], |cx| {
        cx.update(|_, cx| Store::global(cx).unwrap().read(cx).client().offline())
    });
    cx.executor().advance_clock(Duration::from_millis(250));
    until(cx, &[], |cx| {
        cx.update(|_, cx| {
            let store = Store::global(cx).unwrap();
            let s = store.read(cx);
            s.has_inbox_snapshot() && s.has_bridges_snapshot()
        })
    });
}

fn words(r: &Rig, cx: &mut VisualTestContext) -> String {
    r.card(cx).read_with(cx, |c, cx| {
        c.edited_payload(cx).unwrap()["text"]
            .as_str()
            .unwrap()
            .to_owned()
    })
}

#[gpui::test]
fn a_new_connection_needs_an_explicit_resume_even_if_it_can_save(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    type_reply(&r, cx);
    let expected = words(&r, cx);
    reconnect(&r, json!(["read", "operate", "decide"]), cx);
    assert_eq!(words(&r, cx), expected);
    assert!(cx.debug_bounds("unsaved-edit").is_some());
    assert!(r.card(cx).read_with(cx, |c, cx| c.approval(cx).is_none()));
    click(cx, "prop_01JFP000000000000000000001-edit");
    assert!(r.sent(SAVE).is_empty());
    cx.simulate_keystrokes("escape");
    r.after(SAVE, 1, cx);
    assert_eq!(r.sent(SAVE)[0].params["payload"]["text"], expected);
}

#[gpui::test]
fn no_replay_on_permission_loss_or_reconnect_and_cancel_discards_the_recovery(
    cx: &mut TestAppContext,
) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    type_reply(&r, cx);
    let expected = words(&r, cx);
    reconnect(&r, json!(["read"]), cx);
    cx.simulate_keystrokes("escape");
    assert!(!words(&r, cx).ends_with(KEPT));
    click_row(2, cx);
    shows(&r, 2, cx);
    assert!(cx.debug_bounds("unsaved-edit").is_none());
    click_row(1, cx);
    shows(&r, 1, cx);
    cx.simulate_keystrokes("e");
    assert!(!r.card(cx).read_with(cx, |c, _| c.editing()));
    reconnect(&r, json!(["read", "operate"]), cx);
    assert!(cx.debug_bounds("unsaved-edit").is_some());
    cx.simulate_keystrokes("e");
    assert_eq!(words(&r, cx), expected);
    click(cx, "cancel-edit");
    cx.simulate_keystrokes("e");
    assert!(!words(&r, cx).ends_with(KEPT));
    assert!(r.sent(SAVE).is_empty());
    assert!(r.sent("proposals.edit_and_approve").is_empty());
}

#[gpui::test]
fn a_late_refusal_belongs_to_the_original_card_only(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |f| f.silence(SAVE), cx);
    edit_and_leave(&r, cx);
    shows(&r, 2, cx);
    let seq = r.sent(SAVE)[0].id;
    let no = Response::error(seq, ApiError::new(ApiErrorCode::Forbidden, "diagnostic"));
    r.fake.send(&encode_line(&no).unwrap()).unwrap();
    until(cx, &[], |cx| saved(&r, cx));
    assert!(cx.debug_bounds("unsaved-edit").is_none());
    click_row(1, cx);
    shows(&r, 1, cx);
    assert!(cx.debug_bounds("unsaved-edit").is_some());
    assert!(!words(&r, cx).ends_with(KEPT));
    cx.simulate_keystrokes("e");
    assert!(words(&r, cx).ends_with(KEPT));
    assert_eq!(r.sent(SAVE).len(), 1);
}

#[gpui::test]
fn a_refusal_in_place_keeps_unsaved_words_out_of_approval(cx: &mut TestAppContext) {
    let drafts = Drafts::default();
    drafts.refuse.store(true, Ordering::SeqCst);
    let (r, cx) = rig(id(1), |_| {}, |f| drafts.serve(f), cx);
    type_reply(&r, cx);
    cx.simulate_keystrokes("escape");
    r.after(SAVE, 1, cx);
    assert!(cx.debug_bounds("unsaved-edit").is_some());
    assert!(!words(&r, cx).ends_with(KEPT));
    cx.simulate_keystrokes("a");
    r.after("proposals.approve", 1, cx);
    assert!(r.sent("proposals.edit_and_approve").is_empty());
}

#[gpui::test]
fn old_controls_cannot_edit_a_refreshed_row_or_cross_a_gap(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    let card = r.card(cx);
    let old = card.read_with(cx, |c, cx| c.edit_target(cx).unwrap());
    r.push_row(r.row(1, cx).unwrap(), cx);
    card.update_in(cx, |c, w, cx| c.begin_edit(old, w, cx));
    assert!(!card.read_with(cx, |c, _| c.editing()));
    r.fake.silence("subscribe");
    let row = r.row(1, cx).unwrap();
    r.fake
        .send(
            &encode_line(&json!({"topic":"inbox","seq":5140,"data":{"change":"row","row":row}}))
                .unwrap(),
        )
        .unwrap();
    until(cx, &[], |cx| {
        cx.update(|_, cx| !Store::global(cx).unwrap().read(cx).has_inbox_snapshot())
    });
    cx.simulate_keystrokes("e");
    assert!(!card.read_with(cx, |c, _| c.editing()));
}

#[gpui::test]
fn a_replacement_registration_cannot_take_the_previous_edit(cx: &mut TestAppContext) {
    changed_sender(cx, |b| b["registered_at"] = json!("2026-12-15T11:24:00Z"));
}

#[gpui::test]
fn same_account_id_on_another_system_is_a_different_sender(cx: &mut TestAppContext) {
    changed_sender(cx, |b| b["hello"]["system"] = json!("chat"));
}

#[gpui::test]
fn another_account_on_the_same_registration_cannot_take_the_edit(cx: &mut TestAppContext) {
    changed_sender(cx, |b| b["hello"]["account"]["id"] = json!("another"));
}

fn changed_sender(cx: &mut TestAppContext, change: impl FnOnce(&mut Value)) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    type_reply(&r, cx);
    let mut bridge = cx.update(|_, cx| {
        json!(
            Store::global(cx)
                .unwrap()
                .read(cx)
                .bridges()
                .iter()
                .find(|b| b.id.as_str() == "slack")
                .unwrap()
        )
    });
    change(&mut bridge);
    r.fake
        .send(
            &encode_line(
                &json!({"topic":"bridges","seq":413,"data":{"change":"changed","bridge":bridge}}),
            )
            .unwrap(),
        )
        .unwrap();
    until(cx, &[], |cx| {
        cx.update(|_, cx| {
            Store::global(cx)
                .unwrap()
                .read(cx)
                .client()
                .seq(&Topic::Bridges)
                == Some(413)
        })
    });
    assert!(cx.debug_bounds("unsaved-edit").is_some());
    cx.simulate_keystrokes("escape");
    click_row(2, cx);
    shows(&r, 2, cx);
    click_row(1, cx);
    shows(&r, 1, cx);
    cx.simulate_keystrokes("e");
    assert!(!words(&r, cx).ends_with(KEPT));
    assert!(r.sent(SAVE).is_empty());
}

#[gpui::test]
fn the_last_slot_stays_reserved_through_failure_until_cancel(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |f| f.silence(SAVE), cx);
    r.card(cx).read_with(cx, |c, _| c.fill_seven_other_slots());
    edit_and_leave(&r, cx);
    shows(&r, 2, cx);
    cx.simulate_keystrokes("e");
    assert!(!r.card(cx).read_with(cx, |c, _| c.editing()));
    assert!(cx.debug_bounds("recovery-full").is_some());
    let no = Response::error(
        r.sent(SAVE)[0].id,
        ApiError::new(ApiErrorCode::Forbidden, "fixture"),
    );
    r.fake.send(&encode_line(&no).unwrap()).unwrap();
    until(cx, &[], |cx| saved(&r, cx));
    click(cx, EDIT);
    assert!(!r.card(cx).read_with(cx, |c, _| c.editing()));
    click_row(1, cx);
    shows(&r, 1, cx);
    cx.simulate_keystrokes("e");
    assert!(words(&r, cx).ends_with(KEPT));
    click(cx, "cancel-edit");
    click_row(2, cx);
    shows(&r, 2, cx);
    cx.simulate_keystrokes("e");
    assert!(r.card(cx).read_with(cx, |c, _| c.editing()));
    assert_eq!(r.sent(SAVE).len(), 1);
}

#[gpui::test]
fn a_failed_save_can_be_reopened_from_pay_without_replaying(cx: &mut TestAppContext) {
    let drafts = Drafts::default();
    drafts.refuse.store(true, Ordering::SeqCst);
    let (r, cx) = rig(id(2), |_| {}, |f| drafts.serve(f), cx);
    cx.simulate_keystrokes("e end");
    cx.simulate_input(KEPT);
    cx.simulate_keystrokes("escape");
    r.after(SAVE, 1, cx);
    cx.simulate_keystrokes("g w");
    cx.simulate_keystrokes("j j enter");
    let decision = "ws-decision-prop_01JFP000000000000000000002";
    until(cx, &[], |cx| cx.debug_bounds(decision).is_some());
    click(cx, decision);
    assert!(
        r.shell
            .read_with(cx, |s, _| s.place() == crate::shell::Place::Inbox)
    );
    until(cx, &[], |cx| cx.debug_bounds("unsaved-edit").is_some());
    click(cx, EDIT);
    assert!(r.card(cx).read_with(cx, |c, cx| {
        c.edited_payload(cx).unwrap()["comment"]
            .as_str()
            .unwrap()
            .ends_with(KEPT)
    }));
    assert_eq!(r.sent(SAVE).len(), 1);
}

#[gpui::test]
fn a_revised_ticket_does_not_inherit_an_unsaved_comment(cx: &mut TestAppContext) {
    let revision = Arc::new(AtomicBool::new(false));
    let change = revision.clone();
    let (r, cx) = rig(
        id(2),
        move |p| {
            if p.brief.id == id(2)
                && change.load(Ordering::SeqCst)
                && let What::Action(a) = &mut p.brief.what
            {
                a.revision = 2;
            }
        },
        |f| {
            f.answer_with(
                SAVE,
                Response::error(0, ApiError::new(ApiErrorCode::Conflict, "fixture")),
            )
        },
        cx,
    );
    cx.simulate_keystrokes("e end");
    cx.simulate_input(KEPT);
    cx.simulate_keystrokes("escape");
    r.after(SAVE, 1, cx);
    assert!(cx.debug_bounds("unsaved-edit").is_some());
    revision.store(true, Ordering::SeqCst);
    let mut row = r.row(2, cx).unwrap();
    if let What::Action(a) = &mut row.what {
        a.revision = 2;
    }
    r.push_row(row, cx);
    until(cx, &[], |cx| {
        r.card(cx).read_with(cx, |c, _| c.revision() == 2)
    });
    assert!(cx.debug_bounds("unsaved-edit").is_none());
    cx.simulate_keystrokes("e");
    assert!(r.card(cx).read_with(cx, |c, cx| {
        c.editing()
            && !c.edited_payload(cx).unwrap()["comment"]
                .as_str()
                .unwrap()
                .ends_with(KEPT)
    }));
    assert_eq!(r.sent(SAVE).len(), 1);
}

#[gpui::test]
fn a_superseded_ticket_cannot_exhaust_all_window_edits(cx: &mut TestAppContext) {
    let revision = Arc::new(std::sync::atomic::AtomicU32::new(1));
    let change = revision.clone();
    let (r, cx) = rig(
        id(2),
        move |p| {
            if p.brief.id == id(2)
                && let What::Action(a) = &mut p.brief.what
            {
                a.revision = change.load(Ordering::SeqCst);
            }
        },
        |f| {
            f.answer_with(
                SAVE,
                Response::error(0, ApiError::new(ApiErrorCode::Conflict, "fixture")),
            )
        },
        cx,
    );
    for n in 1..=8 {
        click(cx, EDIT);
        assert!(r.card(cx).read_with(cx, |c, _| c.editing()));
        cx.simulate_keystrokes("end");
        cx.simulate_input(KEPT);
        cx.simulate_keystrokes("escape");
        r.after(SAVE, n, cx);
        until(cx, &[], |cx| cx.debug_bounds("unsaved-edit").is_some());
        let next = n as u32 + 1;
        revision.store(next, Ordering::SeqCst);
        let mut row = r.row(2, cx).unwrap();
        if let What::Action(a) = &mut row.what {
            a.revision = next;
        }
        r.push_row(row, cx);
        until(cx, &[], |cx| {
            r.card(cx).read_with(cx, |c, _| c.revision() == next)
        });
        assert!(cx.debug_bounds("unsaved-edit").is_none());
    }
    assert_eq!(r.sent(SAVE).len(), 8);
    click_row(1, cx);
    shows(&r, 1, cx);
    let blocked = cx.debug_bounds("recovery-full").is_some();
    cx.simulate_keystrokes("e");
    assert!(
        r.card(cx).read_with(cx, |c, _| c.editing()),
        "new row blocked with 8 unreachable revisions, full banner = {blocked}"
    );
}

fn failed_reply(cx: &mut TestAppContext) -> (Rig, &mut VisualTestContext) {
    let drafts = Drafts::default();
    drafts.refuse.store(true, Ordering::SeqCst);
    let (r, cx) = rig(id(1), |_| {}, |f| drafts.serve(f), cx);
    r.card(cx).read_with(cx, |c, _| c.fill_seven_other_slots());
    edit_and_leave(&r, cx);
    shows(&r, 2, cx);
    until(cx, &[], |cx| saved(&r, cx));
    assert!(cx.debug_bounds("recovery-full").is_some());
    (r, cx)
}

#[gpui::test]
fn a_withdrawal_frees_a_slot_even_off_the_selected_card(cx: &mut TestAppContext) {
    let (r, cx) = failed_reply(cx);
    let mut row = r.row(1, cx).unwrap();
    row.state = ProposalState::Withdrawn {
        bridge_change: None,
        at: "2026-12-15T23:28:00Z".parse().unwrap(),
    };
    row.needs_you = false;
    r.push(json!({"change":"removed","row":row}), cx);
    click(cx, EDIT);
    assert!(r.card(cx).read_with(cx, |c, _| c.editing()));
    assert_eq!(r.sent(SAVE).len(), 1);
}

#[gpui::test]
fn an_omission_then_a_gap_does_not_free_or_lose_a_recoverable_edit(cx: &mut TestAppContext) {
    let (r, cx) = failed_reply(cx);
    let row = r.row(1, cx).unwrap();
    r.push(json!({"change":"removed","row":row}), cx);
    assert!(r.row(1, cx).is_none());
    assert!(cx.debug_bounds("recovery-full").is_some());
    r.fake.silence("subscribe");
    r.fake
        .send(
            &encode_line(&json!({"topic":"inbox","seq":5140,"data":{"change":"row","row":row}}))
                .unwrap(),
        )
        .unwrap();
    until(cx, &[], |cx| {
        cx.update(|_, cx| !Store::global(cx).unwrap().read(cx).has_inbox_snapshot())
    });
    r.fake.speak("subscribe");
    reconnect(&r, json!(["read", "operate"]), cx);
    click_row(1, cx);
    shows(&r, 1, cx);
    cx.simulate_keystrokes("e");
    assert!(words(&r, cx).ends_with(KEPT));
    assert_eq!(r.sent(SAVE).len(), 1);
}

#[gpui::test]
fn superseding_a_save_keeps_its_slot_until_the_late_result(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |f| f.silence(SAVE), cx);
    r.card(cx).read_with(cx, |c, _| c.fill_seven_other_slots());
    edit_and_leave(&r, cx);
    shows(&r, 2, cx);
    let mut row = r.row(1, cx).unwrap();
    if let What::Action(a) = &mut row.what {
        a.revision = 2;
    }
    r.push_row(row, cx);
    assert!(cx.debug_bounds("recovery-full").is_some());
    let no = Response::error(
        r.sent(SAVE)[0].id,
        ApiError::new(ApiErrorCode::Conflict, "fixture"),
    );
    r.fake.send(&encode_line(&no).unwrap()).unwrap();
    until(cx, &[], |cx| saved(&r, cx));
    assert!(cx.debug_bounds("recovery-full").is_none());
    cx.simulate_keystrokes("e");
    assert!(r.card(cx).read_with(cx, |c, _| c.editing()));
    assert_eq!(r.sent(SAVE).len(), 1);
}

#[gpui::test]
fn a_restorable_disposition_keeps_the_edit_through_a_late_refusal(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |f| f.silence(SAVE), cx);
    type_reply(&r, cx);
    cx.simulate_keystrokes("escape");
    assert!(r.fake.wait_for(SAVE, 1));
    let pending = r.row(1, cx).unwrap();
    let mut row = pending.clone();
    row.state = ProposalState::Dismissed {
        at: "2026-12-15T23:28:00Z".parse().unwrap(),
    };
    row.needs_you = false;
    r.push(json!({"change":"removed","row":row}), cx);
    let no = Response::error(
        r.sent(SAVE)[0].id,
        ApiError::new(ApiErrorCode::Conflict, "fixture"),
    );
    r.fake.send(&encode_line(&no).unwrap()).unwrap();
    until(cx, &[], |cx| saved(&r, cx));
    r.push_row(pending, cx);
    cx.simulate_keystrokes("e");
    assert!(words(&r, cx).ends_with(KEPT));
    assert_eq!(r.sent(SAVE).len(), 1);
}

#[gpui::test]
fn a_countdown_replacing_the_payload_cannot_strand_an_inflight_slot(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |f| f.silence(SAVE), cx);
    r.card(cx).read_with(cx, |c, _| c.fill_seven_other_slots());
    type_reply(&r, cx);
    cx.simulate_keystrokes("escape");
    assert!(r.fake.wait_for(SAVE, 1));
    let mut row = r.row(1, cx).unwrap();
    row.state = r.row(5, cx).unwrap().state;
    if let ProposalState::CountingDown { approval, .. } = &mut row.state {
        approval.revision = 2;
    }
    if let What::Action(a) = &mut row.what {
        a.revision = 2;
    }
    r.push_row(row, cx);
    click_row(2, cx);
    shows(&r, 2, cx);
    assert!(cx.debug_bounds("recovery-full").is_some());
    let no = Response::error(
        r.sent(SAVE)[0].id,
        ApiError::new(ApiErrorCode::Conflict, "fixture"),
    );
    r.fake.send(&encode_line(&no).unwrap()).unwrap();
    until(cx, &[], |cx| saved(&r, cx));
    assert!(cx.debug_bounds("recovery-full").is_none());
}
