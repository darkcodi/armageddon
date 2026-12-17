//! Real keyboard, pointer and daemon traffic through the shell.
use super::*;

pub(super) const TOGGLE: &str = if cfg!(target_os = "macos") {
    "cmd-\\"
} else {
    "ctrl-\\"
};

pub(super) fn click(cx: &mut VisualTestContext, name: &'static str) {
    let b = cx
        .debug_bounds(name)
        .unwrap_or_else(|| panic!("missing {name}"));
    cx.simulate_click(b.center(), Default::default());
    cx.run_until_parked();
}

pub(super) fn enter(cx: &mut VisualTestContext) {
    let keystroke = gpui::Keystroke::parse("enter").unwrap();
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke });
    cx.run_until_parked();
}

#[gpui::test]
fn one_card_keeps_the_editor_and_the_sidebar_preference(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    let original = r.card(cx);
    cx.simulate_keystrokes("e");
    cx.simulate_keystrokes(TOGGLE);
    assert!(cx.debug_bounds("inbox-rows").is_none());
    assert!(!cx.update(|w, cx| r.shell.read(cx).sidebar_visible(w)));
    cx.simulate_keystrokes("j k a");
    assert_eq!(original, r.card(cx));
    assert!(original.read_with(cx, |c, cx| {
        c.edited_payload(cx).unwrap()["text"]
            .as_str()
            .unwrap()
            .contains("jka")
    }));
    cx.simulate_keystrokes(TOGGLE);
    assert!(cx.debug_bounds("inbox-rows").is_some());
    assert!(cx.update(|w, cx| r.shell.read(cx).sidebar_visible(w)));
    assert!(r.sent("proposals.save_draft").is_empty());
    assert!(r.sent("proposals.approve").is_empty());
}

#[gpui::test]
fn triage_walks_the_same_cards_at_narrow_width(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    cx.simulate_resize(size(px(1024.), px(680.)));
    cx.simulate_keystrokes("j");
    let second = Some(id(2));
    assert_eq!(selected(&r, cx), second);
    cx.simulate_keystrokes("k");
    shows(&r, 1, cx);
    cx.simulate_keystrokes(TOGGLE);
    click(cx, "triage-next");
    assert_eq!(selected(&r, cx), second);
    cx.simulate_keystrokes("up");
    shows(&r, 1, cx);
    cx.simulate_keystrokes("enter j");
    assert_eq!(selected(&r, cx), second);
    cx.simulate_keystrokes("k");
    assert_eq!(selected(&r, cx), Some(id(1)));
}

#[gpui::test]
fn keyboard_opens_deferred_and_returns_to_needs_you(cx: &mut TestAppContext) {
    let state: ProposalState = serde_json::from_value(
        golden("methods/proposals.list.json")["response"]["result"]["rows"][0]["state"].clone(),
    )
    .unwrap();
    let (r, cx) = rig(
        id(1),
        move |p| {
            if p.brief.id == id(3) {
                p.brief.state = state.clone();
                p.brief.needs_you = false;
            }
        },
        |_| {},
        cx,
    );
    cx.simulate_keystrokes("shift-tab");
    enter(cx);
    assert!(cx.debug_bounds("filter-deferred").is_some());
    cx.simulate_keystrokes("tab tab");
    enter(cx);
    shows(&r, 3, cx);
    assert_eq!(
        r.sent("proposals.list")[0].params,
        json!({"filter":"deferred"})
    );
    cx.simulate_keystrokes("a e r x d");
    for action in ["approve", "reject", "dismiss", "defer", "restore"] {
        assert!(r.sent(&format!("proposals.{action}")).is_empty());
    }
    click(cx, "inbox-filter");
    click(cx, "filter-needs-you");
    shows(&r, 1, cx);
}

#[gpui::test]
fn holding_a_does_not_approve(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse("a").unwrap(),
        is_held: true,
        prefer_character_input: false,
    });
    cx.run_until_parked();
    assert!(!cx.update(|_, cx| r.card_busy(cx)));
    assert!(r.sent("proposals.approve").is_empty());
}

fn choose(cx: &mut VisualTestContext, name: &'static str) {
    click(cx, "inbox-filter");
    click(cx, name);
}

fn deferred(p: &mut Proposal) {
    p.brief.state = serde_json::from_value(
        golden("methods/proposals.list.json")["response"]["result"]["rows"][0]["state"].clone(),
    )
    .unwrap();
    p.brief.needs_you = false;
}

fn page(f: &FakeDaemon) {
    let mut all = cards().api.proposals;
    for p in &mut all {
        deferred(p);
    }
    f.handle("proposals.list", move |r| {
        let first = r.params["before"].is_null();
        let brief = &all
            .iter()
            .find(|p| p.brief.id == id(if first { 2 } else { 3 }))?
            .brief;
        let mut page = json!({"rows":[brief]});
        if first {
            page["next"] = json!("next-page");
        }
        Some((Response::ok(r.id, &page).ok()?, vec![]))
    });
}

#[gpui::test]
fn down_at_the_end_pages_once_and_a_new_snapshot_preserves_selection(cx: &mut TestAppContext) {
    let (r, cx) = rig(
        id(1),
        |p| {
            if p.brief.id != id(1) {
                deferred(p)
            }
        },
        page,
        cx,
    );
    choose(cx, "filter-deferred");
    shows(&r, 2, cx);
    cx.simulate_keystrokes("down");
    shows(&r, 3, cx);
    assert_eq!(
        r.sent("proposals.list")[1].params,
        json!({"filter":"deferred","before":"next-page"})
    );
    r.push_row(r.row(1, cx).unwrap(), cx);
    let v = r.inbox(cx);
    until(cx, &[], |cx| {
        r.sent("proposals.list").len() >= 4 && v.read_with(cx, |v, cx| v.filters.fresh(cx))
    });
    shows(&r, 3, cx);
    cx.simulate_keystrokes("k");
    shows(&r, 2, cx);
}

#[gpui::test]
fn filtered_and_one_card_views_leave_cancel_in_reach(cx: &mut TestAppContext) {
    let (r, cx) = rig(
        id(1),
        |_| {},
        |f| {
            f.answer_with(
                "proposals.list",
                Response::ok(0, &json!({"rows":[]})).unwrap(),
            )
        },
        cx,
    );
    choose(cx, "filter-hidden");
    cx.simulate_keystrokes(TOGGLE);
    click(cx, "row-cancel");
    until(cx, &[], |cx| {
        r.row(5, cx)
            .is_some_and(|r| r.state == ProposalState::Pending)
    });
    assert_eq!(
        r.sent("proposals.cancel_countdown")[0].params,
        json!({"id":id(5)})
    );
    assert_eq!(
        r.sent("proposals.list")[0].params,
        json!({"filter":"hidden"})
    );
    assert!(r.sent("proposals.approve").is_empty());
}

#[gpui::test]
fn leaving_an_edit_for_a_filter_saves_the_draft_once(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    type_reply(&r, cx);
    choose(cx, "filter-decided");
    assert!(r.fake.wait_for("proposals.save_draft", 1));
    let saves = r.sent("proposals.save_draft");
    assert_eq!(saves.len(), 1);
    assert_eq!(saves[0].params["id"], json!(id(1)));
    assert!(
        saves[0].params["payload"]["text"]
            .as_str()
            .unwrap()
            .ends_with(KEPT)
    );
    assert!(r.sent("proposals.edit_and_approve").is_empty());
}

#[gpui::test]
fn a_late_page_cannot_change_a_different_filter(cx: &mut TestAppContext) {
    let (r, cx) = rig(
        id(1),
        |_| {},
        |f| {
            f.silence("proposals.list");
            f.handle("proposals.list", |r| {
                if r.params["filter"] != "hidden" {
                    return None;
                }
                Some((Response::ok(r.id, &json!({"rows":[]})).ok()?, vec![]))
            });
        },
        cx,
    );
    choose(cx, "filter-deferred");
    assert!(r.fake.wait_for("proposals.list", 1));
    choose(cx, "filter-hidden");
    assert!(r.fake.wait_for("proposals.list", 2));
    let late = Response::ok(
        r.sent("proposals.list")[0].id,
        &golden("methods/proposals.list.json")["response"]["result"],
    )
    .unwrap();
    r.fake.send(&encode_line(&late).unwrap()).unwrap();
    r.push_row(r.row(1, cx).unwrap(), cx);
    assert_eq!(selected(&r, cx), None);
    assert!(r.inbox(cx).read_with(cx, |v, _| v.filters.rows.is_empty()));
}

#[gpui::test]
fn a_late_filtered_detail_cannot_replace_the_live_card(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, page, cx);
    let n = r.sent("proposals.get").len();
    r.hold.store(true, Ordering::SeqCst);
    r.fake.silence("proposals.get");
    choose(cx, "filter-deferred");
    until(cx, &[], |_| r.sent("proposals.get").len() > n);
    let held = r.sent("proposals.get")[n].id;
    r.hold.store(false, Ordering::SeqCst);
    r.fake.speak("proposals.get");
    choose(cx, "filter-needs-you");
    shows(&r, 1, cx);
    let mut p = cards()
        .api
        .proposals
        .into_iter()
        .find(|p| p.brief.id == id(2))
        .unwrap();
    deferred(&mut p);
    r.fake
        .send(&encode_line(&Response::ok(held, &p).unwrap()).unwrap())
        .unwrap();
    r.push_row(r.row(1, cx).unwrap(), cx);
    assert_eq!(
        r.card(cx)
            .read_with(cx, |c, _| c.proposal().brief.id.clone()),
        id(1)
    );
}

fn states() -> Vec<Proposal> {
    let f = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/app/card-states.json");
    crate::fixture::load(&f).unwrap().api.proposals
}

fn filtered(r: &Rig, cx: &mut VisualTestContext, p: Proposal, name: &'static str) {
    let expected = p.brief.clone();
    r.fake.answer_with(
        "proposals.list",
        Response::ok(0, &json!({"rows":[p.brief]})).unwrap(),
    );
    r.fake.handle("proposals.get", move |request| {
        Some((Response::ok(request.id, &p).ok()?, vec![]))
    });
    choose(cx, name);
    let v = r.inbox(cx);
    until(cx, &[Watched::Inbox(v.clone())], |cx| {
        v.read_with(cx, |v, cx| {
            v.shown_card()
                .is_some_and(|c| c.read(cx).proposal().brief.id == expected.id)
        })
    });
}

#[gpui::test]
fn a_dismissed_card_after_replacement_cannot_request_restore(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    let mut p = json!(states().remove(10));
    p["action"]["bridge_change"] = json!("removed");
    filtered(&r, cx, serde_json::from_value(p).unwrap(), "filter-decided");
    let card = r.card(cx);
    let line = card
        .read_with(cx, |c, cx| c.state_words(&jiff::tz::TimeZone::UTC, cx))
        .unwrap();
    assert!(line.contains("removed"), "{line}");
    card.update(cx, |_, cx| cx.emit(Act::Restore));
    cx.run_until_parked();
    assert!(r.sent("proposals.restore").is_empty());
}

#[gpui::test]
fn a_permanent_refusal_retires_the_open_restore_control(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    filtered(&r, cx, states().remove(10), "filter-decided");
    let card = r.card(cx);
    r.fake.answer_with(
        "proposals.restore",
        Response::error(
            0,
            serde_json::from_value(json!({
                "code":"conflict", "message":"diagnostic-canary", "bridge_change":"sender_changed"
            }))
            .unwrap(),
        ),
    );
    card.update(cx, |_, cx| cx.emit(Act::Restore));
    r.after("proposals.restore", 1, cx);
    let line = card
        .read_with(cx, |c, cx| c.state_words(&jiff::tz::TimeZone::UTC, cx))
        .unwrap();
    assert!(line.contains("sending account changed"), "{line}");
    assert!(!line.contains("diagnostic-canary"));
    card.update(cx, |_, cx| cx.emit(Act::Restore));
    cx.run_until_parked();
    assert_eq!(r.sent("proposals.restore").len(), 1);
}

#[gpui::test]
fn hidden_restore_shows_a_conflict_and_a_retry_refreshes_the_list(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    let mut p = states().remove(12);
    filtered(&r, cx, p.clone(), "filter-hidden");
    let card = r.card(cx);
    r.fake.answer_with(
        "proposals.restore",
        Response::error(
            0,
            serde_json::from_value(json!({
                "code":"conflict", "message":"diagnostic-canary", "bridge_change":"removing"
            }))
            .unwrap(),
        ),
    );
    card.update(cx, |_, cx| cx.emit(Act::Restore));
    r.after("proposals.restore", 1, cx);
    assert_eq!(
        card.read_with(cx, |c, _| c.refusal().map(str::to_owned)),
        Some("The bridge is being removed".to_owned())
    );
    assert_eq!(
        r.sent("proposals.restore")[0].params,
        json!({"id":p.brief.id})
    );
    p.brief.state = ProposalState::Pending;
    p.brief.needs_you = true;
    r.fake.answer_with(
        "proposals.list",
        Response::ok(0, &json!({"rows":[]})).unwrap(),
    );
    r.fake
        .answer_with("proposals.restore", Response::ok(0, &p.brief).unwrap());
    card.update(cx, |_, cx| cx.emit(Act::Restore));
    until(cx, &[], |cx| selected(&r, cx).is_none());
    assert!(r.rows(cx).contains(&p.brief));
    assert_eq!(r.sent("proposals.restore").len(), 2);
    assert_eq!(r.sent("proposals.list").len(), 2);
}

#[gpui::test]
fn decided_shows_the_approved_payload_and_never_the_draft(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    let mut p = states().remove(3);
    let d = p.action.as_mut().unwrap();
    let expected = d.payload.clone();
    let mut draft = expected.clone();
    draft["text"] = json!("Not sent");
    d.draft = Some(
        serde_json::from_value(
            json!({"base_revision":1,"payload":draft,"saved_at":"2026-12-15T11:24:00Z"}),
        )
        .unwrap(),
    );
    filtered(&r, cx, p, "filter-decided");
    assert_eq!(
        r.card(cx).read_with(cx, |c, _| c
            .proposal()
            .action
            .as_ref()
            .unwrap()
            .payload
            .clone()),
        expected
    );
    cx.simulate_keystrokes("a e r x");
    assert!(r.sent("proposals.approve").is_empty());
    assert!(r.sent("proposals.restore").is_empty());
}

#[gpui::test]
fn reconnect_reloads_and_an_old_card_cannot_restore(cx: &mut TestAppContext) {
    let (r, cx) = rig(
        id(1),
        |p| {
            if p.brief.id != id(1) {
                deferred(p)
            }
        },
        page,
        cx,
    );
    choose(cx, "filter-deferred");
    shows(&r, 2, cx);
    let v = r.inbox(cx);
    let old = r.card(cx);
    r.fake.hang_up();
    until(cx, &[], |cx| v.read_with(cx, |v, cx| !v.filters.fresh(cx)));
    old.update(cx, |_, cx| cx.emit(Act::Restore));
    cx.executor().advance_clock(Duration::from_millis(250));
    until(cx, &[Watched::Inbox(v.clone())], |cx| {
        v.read_with(cx, |v, _| v.shown_card().is_some_and(|c| c != old))
    });
    old.update(cx, |_, cx| cx.emit(Act::Restore));
    assert!(r.sent("proposals.restore").is_empty());
    assert_eq!(r.sent("proposals.list").len(), 2);
}

#[gpui::test]
fn a_refresh_during_restore_cannot_start_a_second_restore(cx: &mut TestAppContext) {
    let (r, cx) = rig(
        id(1),
        |p| {
            if p.brief.id != id(1) {
                deferred(p)
            }
        },
        page,
        cx,
    );
    r.fake.silence("proposals.restore");
    choose(cx, "filter-deferred");
    shows(&r, 2, cx);
    let old = r.card(cx);
    old.update(cx, |_, cx| cx.emit(Act::Restore));
    assert!(r.fake.wait_for("proposals.restore", 1));
    r.push_row(r.row(1, cx).unwrap(), cx);
    let v = r.inbox(cx);
    until(cx, &[Watched::Inbox(v.clone())], |cx| {
        v.read_with(cx, |v, _| v.shown_card().is_some_and(|c| c != old))
    });
    assert!(cx.update(|_, cx| r.card_busy(cx)));
    r.card(cx).update(cx, |_, cx| cx.emit(Act::Restore));
    let no = Response::error(
        r.sent("proposals.restore")[0].id,
        ApiError::new(ApiErrorCode::Conflict, "changed"),
    );
    r.fake.send(&encode_line(&no).unwrap()).unwrap();
    until(cx, &[], |cx| cx.update(|_, cx| !r.card_busy(cx)));
    assert_eq!(r.sent("proposals.restore").len(), 1);
    assert!(r.card(cx).read_with(cx, |c, _| c.refusal().is_none()));
}

#[gpui::test]
fn a_refused_page_is_retried_only_on_request(cx: &mut TestAppContext) {
    let (r, cx) = rig(
        id(1),
        |p| {
            if p.brief.id != id(1) {
                deferred(p)
            }
        },
        |f| {
            f.answer_with(
                "proposals.list",
                Response::error(0, ApiError::new(ApiErrorCode::Unavailable, "try later")),
            );
        },
        cx,
    );
    choose(cx, "filter-deferred");
    until(cx, &[], |cx| cx.debug_bounds("filter-page").is_some());
    assert_eq!(r.sent("proposals.list").len(), 1);
    page(&r.fake);
    click(cx, "filter-page");
    shows(&r, 2, cx);
    assert_eq!(r.sent("proposals.list").len(), 2);
}

#[gpui::test]
fn an_unverified_decided_card_is_unavailable(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    let mut p = states().remove(3);
    p.action.as_mut().unwrap().payload["text"] = json!("wrong");
    r.fake.answer_with(
        "proposals.list",
        Response::ok(0, &json!({"rows":[p.brief]})).unwrap(),
    );
    r.fake.handle("proposals.get", move |request| {
        Some((Response::ok(request.id, &p).ok()?, vec![]))
    });
    choose(cx, "filter-decided");
    let v = r.inbox(cx);
    until(cx, &[], |cx| v.read_with(cx, |v, _| v.failed.is_some()));
    assert!(v.read_with(cx, |v, _| v.shown_card().is_none()));
    cx.simulate_keystrokes("a");
    assert!(r.sent("proposals.approve").is_empty());
}

#[gpui::test]
fn escape_closes_the_inner_menu_before_leaving_the_card(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    cx.simulate_keystrokes(TOGGLE);
    cx.simulate_keystrokes("enter shift-d");
    let card = r.card(cx);
    assert!(card.read_with(cx, |c, _| c.menu_open()));
    cx.simulate_keystrokes("escape");
    assert!(card.read_with(cx, |c, _| c.menu_open()));
    cx.simulate_keystrokes("escape");
    assert!(!card.read_with(cx, |c, _| c.menu_open()));
    assert!(cx.update(|w, cx| card.focus_handle(cx).is_focused(w)));
    assert!(r.sent("proposals.defer").is_empty());
}

#[gpui::test]
fn a_hidden_sidebar_is_still_hidden_after_triage(cx: &mut TestAppContext) {
    let (r, cx) = rig(id(1), |_| {}, |_| {}, cx);
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-alt-s"
    } else {
        "ctrl-alt-s"
    });
    assert!(!cx.update(|w, cx| r.shell.read(cx).sidebar_visible(w)));
    cx.simulate_keystrokes(TOGGLE);
    cx.simulate_keystrokes(TOGGLE);
    assert!(cx.debug_bounds("inbox-rows").is_some());
    assert!(!cx.update(|w, cx| r.shell.read(cx).sidebar_visible(w)));
}
