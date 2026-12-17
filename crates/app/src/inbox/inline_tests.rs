//! Review a line on the real card over the private socket.
use super::*;

#[gpui::test]
fn inline_missing_diff_blocks_key_and_allows_a_fresh_read(cx: &mut TestAppContext) {
    let (r, cx) = rig(
        id(3),
        |p| p.action.as_mut().unwrap().context.diff = None,
        |_| {},
        cx,
    );
    let c = r.card(cx);
    assert!(c.read_with(cx, |c, cx| c.approval(cx).is_none()));
    cx.simulate_keystrokes("a");
    assert!(!c.read_with(cx, |c, _| c.busy()));
    assert!(r.sent("proposals.approve").is_empty());
    assert!(cx.debug_bounds("inline-unavailable").is_some());
    let fresh = cards().api.proposals[6].clone();
    r.fake.handle("proposals.get", move |req| {
        Some((Response::ok(req.id, &fresh).ok()?, vec![]))
    });
    cx.simulate_keystrokes("enter");
    let v = r.inbox(cx);
    until(cx, &[Watched::Inbox(v)], |cx| {
        cx.debug_bounds("inline-code").is_some()
    });
    assert!(r.card(cx).read_with(cx, |c, cx| c.approval(cx).is_some()));
}

#[gpui::test]
fn inline_wrong_head_never_approves_an_edit_or_raw(cx: &mut TestAppContext) {
    let (r, cx) = rig(
        id(3),
        |p| {
            if p.brief.id != id(3) {
                return;
            }
            let patch = &mut p
                .action
                .as_mut()
                .unwrap()
                .context
                .diff
                .as_mut()
                .unwrap()
                .diff;
            patch.head_sha = patch.base_sha.clone();
        },
        |_| {},
        cx,
    );
    let c = r.card(cx);
    c.update(cx, |c, cx| c.set_view(true, false, false, cx));
    assert!(cx.debug_bounds("raw").is_some());
    assert!(c.read_with(cx, |c, cx| c.approval(cx).is_none()));
    cx.simulate_keystrokes("e");
    assert!(c.read_with(cx, |c, _| c.editing()));
    assert!(c.read_with(cx, |c, cx| c.approval(cx).is_none()));
    assert!(cx.debug_bounds("inline-unavailable").is_some());
}

fn without_diff(p: &mut Proposal) {
    if p.brief.id == id(3) {
        p.action.as_mut().unwrap().context.diff = None;
    }
}

#[gpui::test]
fn inline_cancel_still_stops_a_countdown_without_code(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(3), without_diff, |_| {}, cx);
    let mut row = r.row(3, cx).unwrap();
    row.state = r.row(5, cx).unwrap().state;
    r.push_row(row, cx);
    cx.simulate_keystrokes("c");
    r.after("proposals.cancel_countdown", 1, cx);
    assert_eq!(
        r.sent("proposals.cancel_countdown")[0].params,
        json!({"id":id(3)})
    );
}

#[gpui::test]
fn inline_unknown_can_still_be_resolved_without_code(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(3), without_diff, |_| {}, cx);
    let mut row = r.row(3, cx).unwrap();
    row.state = serde_json::from_value(json!({
        "state": "unknown",
        "approval": {"by": "you", "at": "2026-12-15T11:20:00Z", "revision": 1,
                     "idempotency_key": "act_01JFK000000000000000000040",
                     "deadline": "2026-12-15T11:35:00Z"},
        "since": "2026-12-15T11:21:00Z"
    }))
    .unwrap();
    r.push_row(row, cx);
    r.card(cx)
        .update(cx, |_, cx| cx.emit(Act::AnswerUnknown(false)));
    r.after("proposals.answer_unknown", 1, cx);
    assert_eq!(
        r.sent("proposals.answer_unknown")[0].params,
        json!({"id":id(3),"posted":false})
    );
}

#[gpui::test]
fn inline_raw_and_edited_text_keep_the_exact_line_and_hash(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(3), |_| {}, |_| {}, cx);
    let c = r.card(cx);
    c.update(cx, |c, cx| c.set_view(true, false, false, cx));
    assert!(cx.debug_bounds("raw").is_some());
    assert!(cx.debug_bounds("inline-code").is_some());
    let mut p = cards().api.proposals[6].clone();
    type_reply(&r, cx);
    assert!(cx.debug_bounds("inline-code").is_some());
    let payload = c.read_with(cx, |c, cx| c.edited_payload(cx).unwrap());
    let base = &mut p.action.as_mut().unwrap().payload;
    base["text"] = payload["text"].clone();
    assert_eq!(*base, payload);
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-enter"
    } else {
        "ctrl-enter"
    });
    r.after("proposals.edit_and_approve", 1, cx);
    assert_eq!(
        r.sent("proposals.edit_and_approve")[0].params,
        json!({
            "id":id(3),"base_revision":1,"payload":payload,"payload_hash":p.payload_hash().unwrap().unwrap()
        })
    );
}

#[gpui::test]
fn inline_draft_cannot_change_the_position_or_drop_to_an_ordinary_comment(cx: &mut TestAppContext) {
    let (r, cx) = rig(
        id(3),
        |p| {
            if p.brief.id == id(3) {
                let d = p.action.as_mut().unwrap();
                let mut payload = d.payload.clone();
                payload["position"] = Value::Null;
                payload["text"] = json!("My draft");
                d.draft = Some(
                    serde_json::from_value(json!({
                        "payload":payload, "base_revision":1, "saved_at":"2026-12-15T11:20:00Z"
                    }))
                    .unwrap(),
                );
            }
        },
        |_| {},
        cx,
    );
    let c = r.card(cx);
    assert!(c.read_with(cx, |c, cx| c.approval(cx).is_none()
        && c.edited_payload(cx).unwrap()["text"] == "My draft"));
    cx.simulate_keystrokes("a");
    assert!(r.sent("proposals.edit_and_approve").is_empty());
}

#[gpui::test]
fn inline_stale_shows_the_prepared_code_without_approval(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(3), |_| {}, |_| {}, cx);
    let mut row = r.row(3, cx).unwrap();
    row.state = serde_json::from_value(
        json!({"state":"stale","since":"2026-12-15T11:21:00Z","changed":"gitlab:mr:pay/api!118"}),
    )
    .unwrap();
    r.push_row(row, cx);
    assert!(cx.debug_bounds("inline-code").is_some());
    assert!(r.card(cx).read_with(cx, |c, cx| c.approval(cx).is_none()));
    assert!(state_words(&r, cx).unwrap().contains("changed"));
}

#[gpui::test]
fn inline_changed_row_at_the_same_revision_cannot_approve(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(3), |_| {}, |_| {}, cx);
    let mut row = r.row(3, cx).unwrap();
    let What::Action(a) = &mut row.what else {
        panic!()
    };
    a.gist["position"]["side"] = json!("old");
    r.push_row(row, cx);
    cx.simulate_keystrokes("a");
    assert!(cx.debug_bounds("inline-unavailable").is_some());
    assert!(r.sent("proposals.approve").is_empty());
}

#[gpui::test]
fn inline_narrow_code_wraps_inertly_to_the_last_character(cx: &mut TestAppContext) {
    use crate::inbox::flow::probe;
    let (_r, cx) = rig(
        id(3),
        |p| {
            if p.brief.id == id(3) {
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
                f.diff = format!(
                    "@@ -117,0 +118 @@\n+**code**\u{202e}{}tail()",
                    "x".repeat(180)
                );
            }
        },
        |_| {},
        cx,
    );
    probe::take();
    cx.simulate_resize(size(px(1024.), px(680.)));
    cx.update(|w, _| w.refresh());
    cx.run_until_parked();
    let drawn = probe::take();
    let code = drawn
        .iter()
        .find(|row| row.text.contains("tail()"))
        .unwrap();
    assert!(code.text.starts_with("**code**\\u{202e}"));
    assert!(code.rows > 1);
    assert!(code.right <= code.bounds.right() + px(1.));
}

#[gpui::test]
fn inline_saved_text_is_reviewable_but_a_countdown_shows_the_committed_text(
    cx: &mut TestAppContext,
) {
    let (r, cx) = rig(
        id(3),
        |p| {
            if p.brief.id == id(3) {
                let d = p.action.as_mut().unwrap();
                let mut payload = d.payload.clone();
                payload["text"] = json!("My draft");
                d.draft = Some(
                    serde_json::from_value(json!({
                        "payload":payload, "base_revision":1, "saved_at":"2026-12-15T11:20:00Z"
                    }))
                    .unwrap(),
                );
            }
        },
        |_| {},
        cx,
    );
    let c = r.card(cx);
    assert!(cx.debug_bounds("inline-code").is_some());
    assert!(c.read_with(cx, |c, cx| matches!(c.approval(cx),
        Some(Approval::EditAndApprove(a)) if a.payload["text"] == "My draft")));
    let mut row = r.row(3, cx).unwrap();
    row.state = r.row(5, cx).unwrap().state;
    r.push_row(row, cx);
    assert_eq!(
        c.read_with(cx, |c, cx| c.edited_payload(cx).unwrap()),
        cards().api.proposals[6].action.as_ref().unwrap().payload
    );
    assert!(cx.debug_bounds("inline-code").is_some());
}
