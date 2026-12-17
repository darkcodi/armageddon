use super::*;

fn setup(f: &FakeDaemon, page: &AgentSession, card: &Value, stream: &Value) {
    super::review::publish(f, page, page.clone());
    f.answer_with("workstreams.get", Response::ok(0, stream).unwrap());
    let p = card.clone();
    f.handle("proposals.get", move |r| {
        (r.params["id"] == p["brief"]["id"]).then(|| (Response::ok(r.id, &p).unwrap(), vec![]))
    });
}

fn only_reads(r: &Rig) {
    for req in r.fake.received() {
        assert!(
            matches!(
                req.method.as_str(),
                "hello"
                    | "subscribe"
                    | "unsubscribe"
                    | "agents.get"
                    | "proposals.get"
                    | "workstreams.get"
            ),
            "{}",
            req.method
        );
    }
}

#[gpui::test]
fn finding_and_provenance_round_trip(cx: &mut TestAppContext) {
    let (p, c, s) = fixtures::linked_review();
    let (r, cx) = open(cx, p.clone(), None, |f| setup(f, &p, &c, &s));
    cx.simulate_resize(size(px(1440.), px(1440.)));
    click(cx, "finding-3");
    assert!(r.fake.wait(|reqs| {
        reqs.iter()
            .any(|r| r.method == "proposals.get" && r.params["id"] == c["brief"]["id"])
    }));
    wait(cx, |cx| cx.debug_bounds("finding-3").is_none());
    assert!(
        cx.debug_bounds("inline-code").is_some(),
        "unavailable {:?}",
        cx.debug_bounds("inline-unavailable")
    );
    assert_eq!(
        r.calls("proposals.get").last().unwrap()["id"],
        c["brief"]["id"]
    );
    cx.simulate_keystrokes("space");
    click(cx, "view-session");
    assert!(r.fake.wait_for("agents.get", 2));
    wait(cx, |cx| cx.debug_bounds("finding-3").is_some());
    assert_eq!(r.calls("agents.get"), vec![json!({"session":p.head.id}); 2]);
    only_reads(&r);
}

#[gpui::test]
fn stream_and_finished_review_round_trip(cx: &mut TestAppContext) {
    let (p, c, s) = fixtures::linked_review();
    let (r, cx) = open(cx, p.clone(), None, |f| setup(f, &p, &c, &s));
    click(cx, "session-workstream");
    wait(cx, |cx| {
        cx.debug_bounds("ws-agent-ses_01JFN000000000000REVIEWER1")
            .is_some()
    });
    click(cx, "ws-agent-ses_01JFN000000000000REVIEWER1");
    wait(cx, |cx| cx.debug_bounds("finding-3").is_some());
    assert_eq!(r.calls("agents.get"), vec![json!({"session":p.head.id}); 2]);
    only_reads(&r);
}

fn selected(r: &Rig, cx: &mut VisualTestContext) -> Option<String> {
    r.shell.read_with(cx, |s, cx| {
        s.inbox().read(cx).selected().map(ToString::to_string)
    })
}

fn last(r: &Rig, method: &str) -> u64 {
    r.fake
        .received()
        .into_iter()
        .rev()
        .find(|req| req.method == method)
        .unwrap()
        .id
}

fn pressed(r: &Rig, cx: &mut VisualTestContext, card: &Value) -> u64 {
    r.fake.silence("proposals.get");
    click(cx, "finding-3");
    assert!(r.fake.wait(|reqs| {
        reqs.iter()
            .any(|r| r.method == "proposals.get" && r.params["id"] == card["brief"]["id"])
    }));
    last(r, "proposals.get")
}

#[gpui::test]
fn reversed_wire_order_and_overlapping_history_use_the_proposal_id(cx: &mut TestAppContext) {
    let (mut page, c, s) = fixtures::linked_review();
    let mut other = c.clone();
    other["brief"]["id"] = json!("prop_01JFP000000000000000000019");
    let mut later = json!(page.entries[0]);
    later["n"] = json!(4);
    later["what"]["call"]["proposal"] = other["brief"]["id"].clone();
    page.entries
        .insert(0, serde_json::from_value(later).unwrap());
    let (r, cx) = open(cx, page.clone(), None, |f| setup(f, &page, &other, &s));
    assert!(cx.debug_bounds("finding-4").is_none());
    r.deliver(json!({"topic":"inbox","seq":5121,"data":{"change":"row","row":other["brief"]}}));
    wait(cx, |cx| cx.debug_bounds("finding-4").is_some());
    cx.update(|_, cx| {
        Store::global(cx).unwrap().update(cx, |v, cx| {
            let mut overlap = page.entries[1].clone();
            overlap.n = 4;
            v.sessions_mut().older(
                armageddon_proto::local_api::agents::transcript::TranscriptPage {
                    entries: vec![overlap],
                    next: None,
                },
            );
            cx.notify();
        })
    });
    cx.simulate_resize(size(px(1024.), px(680.)));
    tabs(cx, 3);
    // Consecutive tool calls normally have no gap. Neither outline
    // should need any of its neighbour's space.
    let first = cx.debug_bounds("finding-3").unwrap();
    let next = cx.debug_bounds("finding-4").unwrap();
    assert!(next.top() - first.bottom() >= px(2. * crate::ui::RING_OUTSET));
    activate(cx);
    wait(cx, |cx| cx.debug_bounds("inline-code").is_some());
    assert_eq!(selected(&r, cx).unwrap(), other["brief"]["id"]);
    assert!(
        !r.calls("proposals.get")
            .iter()
            .any(|q| q["id"] == c["brief"]["id"])
    );
    only_reads(&r);
}

#[gpui::test]
fn replaced_entry_retires_a_held_key(cx: &mut TestAppContext) {
    let (page, c, s) = fixtures::linked_review();
    let (r, cx) = open(cx, page.clone(), None, |f| setup(f, &page, &c, &s));
    tabs(cx, 2);
    enter(cx, true);
    let mut old = json!(page.entries[0]);
    old["what"].as_object_mut().unwrap().remove("outcome");
    r.deliver(json!({"topic":format!("agent:{}",page.head.id),"seq":10,"data":{"change":"entry","entry":old}}));
    wait(cx, |cx| cx.debug_bounds("finding-3").is_none());
    enter(cx, false);
    assert!(cx.debug_bounds("entry-3").is_some());
    assert!(
        !r.calls("proposals.get")
            .iter()
            .any(|q| q["id"] == c["brief"]["id"])
    );
    only_reads(&r);
}

#[gpui::test]
fn held_enter_alone_never_follows_a_finding(cx: &mut TestAppContext) {
    let (page, c, s) = fixtures::linked_review();
    let (r, cx) = open(cx, page.clone(), None, |f| setup(f, &page, &c, &s));
    tabs(cx, 2);
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse("enter").unwrap(),
        is_held: true,
        prefer_character_input: false,
    });
    enter(cx, false);
    click(cx, "session-workstream");
    wait(cx, |cx| cx.debug_bounds("ws-head").is_some());
    assert!(
        !r.calls("proposals.get")
            .iter()
            .any(|q| q["id"] == c["brief"]["id"])
    );
    only_reads(&r);
}

#[gpui::test]
fn focus_holds_even_a_read_already_in_progress(cx: &mut TestAppContext) {
    let (p, c, s) = fixtures::linked_review();
    let (r, cx) = open(cx, p.clone(), None, |f| {
        super::review::publish(f, &p, p.clone());
        f.answer_with("workstreams.get", Response::ok(0, &s).unwrap());
    });
    let id = pressed(&r, cx, &c);
    let mut summary = fixtures::read("topics/inbox.json")["response"]["result"]["snapshot"].take();
    summary["focus"] =
        json!({"started_at":"2026-12-15T10:56:00Z","until":"2026-12-15T12:56:00Z","held":6});
    summary.as_object_mut().unwrap().remove("rows");
    summary.as_object_mut().unwrap().remove("asks");
    r.deliver(json!({"topic":"inbox","seq":5121,"data":{"change":"summary","summary":summary}}));
    wait(cx, |cx| cx.debug_bounds("finding-3").is_none());
    r.deliver(json!({"id":id,"result":c}));
    r.deliver(json!({"topic":format!("agent:{}",p.head.id),"seq":10,"data":{"change":"entry","entry":{"n":4,"at":"2026-12-15T11:25:00Z","what":{"entry":"words","text":"done"}}}}));
    wait(cx, |cx| cx.debug_bounds("entry-4").is_some());
    assert!(cx.debug_bounds("finding-3").is_none());
    only_reads(&r);
}

#[gpui::test]
fn a_typed_message_prevents_leaving_for_the_stream(cx: &mut TestAppContext) {
    let p = fixtures::reviewer(fixtures::Review::Done, false);
    let (r, cx) = open(cx, p.clone(), None, |f| {
        super::review::publish(f, &p, p.clone())
    });
    click(cx, "agent-message");
    cx.simulate_input("keep this");
    click(cx, "session-workstream");
    assert!(cx.debug_bounds("agent-message").is_some());
    assert!(r.calls("workstreams.get").is_empty());
    only_reads(&r);
}

#[gpui::test]
fn no_link_to_a_different_workstream(cx: &mut TestAppContext) {
    let (mut p, c, s) = fixtures::linked_review();
    p.head.workstream = fixtures::investigator().head.workstream;
    let (r, cx) = open(cx, p.clone(), None, |f| setup(f, &p, &c, &s));
    assert!(cx.debug_bounds("entry-3").is_some());
    assert!(cx.debug_bounds("finding-3").is_none());
    only_reads(&r);
}

fn settled(r: &Rig, cx: &mut VisualTestContext) {
    wait(cx, |cx| r.shell.read_with(cx, |s, _| !s.reading_link()));
}

#[gpui::test]
fn a_finding_requires_a_fresh_matching_packet(cx: &mut TestAppContext) {
    let (p, c, _) = fixtures::linked_review();
    let (r, cx) = open(cx, p.clone(), None, |f| {
        super::review::publish(f, &p, p.clone())
    });
    for (path, value) in [
        (
            "/action/packet/provenance/session",
            json!(fixtures::investigator().head.id),
        ),
        ("/action/packet/provenance/role", json!("coder")),
        ("/action/packet/provenance", json!({"by":"dev"})),
        ("/brief/id", json!("prop_01JFP000000000000000000012")),
        (
            "/brief/workstream",
            json!(fixtures::investigator().head.workstream),
        ),
        ("/brief/what/revision", json!(2)),
        ("/brief/needs_you", json!(false)),
    ] {
        let mut wrong = c.clone();
        *wrong.pointer_mut(path).unwrap() = value;
        r.fake
            .answer_with("proposals.get", Response::ok(0, &wrong).unwrap());
        let before = r.calls("proposals.get").len();
        click(cx, "finding-3");
        assert!(r.fake.wait_for("proposals.get", before + 1));
        settled(&r, cx);
        assert!(cx.debug_bounds("finding-3").is_some(), "{path}");
    }
    only_reads(&r);
}

#[gpui::test]
fn stale_selection_and_an_open_editor_retire_a_session_read(cx: &mut TestAppContext) {
    let (p, c, s) = fixtures::linked_review();
    let (r, cx) = open(cx, p.clone(), None, |f| setup(f, &p, &c, &s));
    cx.simulate_resize(size(px(1440.), px(1440.)));
    click(cx, "finding-3");
    wait(cx, |cx| cx.debug_bounds("inline-code").is_some());
    cx.simulate_keystrokes("space");
    r.fake.silence("agents.get");
    click(cx, "view-session");
    assert!(r.fake.wait_for("agents.get", 2));
    click(cx, "row-prop_01JFP000000000000000000001");
    let new = selected(&r, cx);
    assert_ne!(new.as_deref(), c["brief"]["id"].as_str());
    r.deliver(json!({"id":last(&r,"agents.get"),"result":p}));
    settled(&r, cx);
    assert_eq!(selected(&r, cx), new);
    click(cx, "row-prop_01JFP000000000000000000003");
    wait(cx, |cx| cx.debug_bounds("inline-code").is_some());
    if cx.debug_bounds("view-session").is_none() {
        cx.simulate_keystrokes("space");
    }
    click(cx, "view-session");
    assert!(r.fake.wait_for("agents.get", 3));
    cx.simulate_keystrokes("escape e");
    cx.simulate_input("keep");
    r.deliver(json!({"id":last(&r,"agents.get"),"result":p}));
    settled(&r, cx);
    assert!(r.shell.read_with(cx, |s, cx| {
        s.inbox().read(cx).card().unwrap().read(cx).editing()
    }));
    assert!(cx.debug_bounds("finding-3").is_none());
    only_reads(&r);
}

#[gpui::test]
fn a_dialog_blocks_arrival_of_the_finding(cx: &mut TestAppContext) {
    use gpui_component::WindowExt as _;
    let (p, c, _) = fixtures::linked_review();
    let (r, cx) = open(cx, p.clone(), None, |f| {
        super::review::publish(f, &p, p.clone())
    });
    let id = pressed(&r, cx, &c);
    cx.update(|w, cx| w.open_dialog(cx, |d, _, _| d.title("Confirm")));
    r.deliver(json!({"id":id,"result":c}));
    settled(&r, cx);
    assert!(cx.debug_bounds("finding-3").is_some());
    assert!(cx.update(|w, cx| w.has_active_dialog(cx)));
    only_reads(&r);
}

#[gpui::test]
fn a_note_blocks_arrival_of_the_session(cx: &mut TestAppContext) {
    let (p, c, s) = fixtures::linked_review();
    let (r, cx) = open(cx, p.clone(), None, |f| setup(f, &p, &c, &s));
    click(cx, "session-workstream");
    wait(cx, |cx| cx.debug_bounds("ws-head").is_some());
    r.fake.silence("agents.get");
    click(cx, "ws-agent-ses_01JFN000000000000REVIEWER1");
    assert!(r.fake.wait_for("agents.get", 2));
    click(cx, "ws-menu");
    click(cx, "ws-note");
    cx.simulate_input("retain this note");
    r.deliver(json!({"id":last(&r,"agents.get"),"result":p}));
    settled(&r, cx);
    assert!(
        r.shell
            .read_with(cx, |s, cx| s.streams().unwrap().read(cx).editing())
    );
    only_reads(&r);
}

#[gpui::test]
fn failed_and_unidentified_calls_have_no_target(cx: &mut TestAppContext) {
    let (mut page, c, s) = fixtures::linked_review();
    let mut failed = json!(page.entries[0]);
    failed["what"]["outcome"]["status"] = json!("error");
    page.entries[0] = serde_json::from_value(failed).unwrap();
    let (r, cx) = open(cx, page.clone(), None, |f| setup(f, &page, &c, &s));
    assert!(cx.debug_bounds("finding-3").is_none());
    let topic = format!("agent:{}", page.head.id);
    let mut missing = json!(fixtures::linked_review().0.entries[0]);
    missing["what"]["call"]
        .as_object_mut()
        .unwrap()
        .remove("proposal");
    r.deliver(json!({"topic":topic,"seq":10,"data":{"change":"entry","entry":missing}}));
    wait(cx, |cx| {
        cx.update(|_, cx| {
            Store::global(cx)
                .unwrap()
                .read(cx)
                .client()
                .seq(&Topic::Agent(page.head.id.clone()))
                == Some(10)
        })
    });
    assert!(cx.debug_bounds("finding-3").is_none());
    only_reads(&r);
}

#[gpui::test]
fn a_typed_answer_stays_with_its_question(cx: &mut TestAppContext) {
    let (r, cx) = question(cx);
    click(cx, "write-answer");
    cx.simulate_input("keep this");
    click(cx, "session-workstream");
    assert!(cx.debug_bounds("ask-submit").is_some());
    assert!(r.calls("workstreams.get").is_empty());
    assert!(r.calls("agents.answer_question").is_empty());
}

#[gpui::test]
fn disconnect_disables_links_and_reconnect_does_not_replay(cx: &mut TestAppContext) {
    let (p, c, _) = fixtures::linked_review();
    let (r, cx) = open(cx, p.clone(), None, |f| {
        super::review::publish(f, &p, p.clone())
    });
    pressed(&r, cx, &c);
    r.fake.hang_up();
    wait(cx, |cx| cx.debug_bounds("finding-3").is_none());
    assert!(cx.debug_bounds("session-workstream").is_none());
    cx.executor().advance_clock(Duration::from_secs(1));
    wait(cx, |cx| cx.debug_bounds("finding-3").is_some());
    assert_eq!(
        r.calls("proposals.get")
            .iter()
            .filter(|q| q["id"] == c["brief"]["id"])
            .count(),
        1
    );
    only_reads(&r);
}

#[gpui::test]
fn only_a_bound_reviewer_can_offer_its_finding(cx: &mut TestAppContext) {
    let (mut page, c, s) = fixtures::linked_review();
    page.head.automatic_review = false;
    let (r, cx) = open(cx, page.clone(), None, |f| setup(f, &page, &c, &s));
    assert!(cx.debug_bounds("entry-3").is_some());
    assert!(cx.debug_bounds("finding-3").is_none());
    assert!(cx.debug_bounds("agent-message").is_some());
    only_reads(&r);
}

#[gpui::test]
fn the_packet_can_open_a_session_omitted_from_loaded_history(cx: &mut TestAppContext) {
    let (p, c, s) = fixtures::linked_review();
    let (r, cx) = open(cx, p.clone(), None, |f| setup(f, &p, &c, &s));
    cx.simulate_resize(size(px(1440.), px(1440.)));
    click(cx, "finding-3");
    wait(cx, |cx| cx.debug_bounds("inline-code").is_some());
    cx.update(|_, cx| {
        Store::global(cx).unwrap().update(cx, |v, cx| {
            let data = v.sessions_mut();
            let mut list = data.list.clone().unwrap();
            list.earlier.clear();
            data.list_snapshot(Some(list));
            cx.notify();
        })
    });
    cx.simulate_keystrokes("space");
    for (field, value) in [
        ("id", json!(fixtures::investigator().head.id)),
        ("role", json!("investigator")),
        (
            "workstream",
            json!(fixtures::investigator().head.workstream),
        ),
        (
            "state",
            fixtures::read("objects/agent-states.json")[7].take(),
        ),
    ] {
        let mut wrong = json!(p);
        wrong["head"][field] = value;
        r.fake
            .answer_with("agents.get", Response::ok(0, &wrong).unwrap());
        let n = r.calls("agents.get").len();
        click(cx, "view-session");
        assert!(r.fake.wait_for("agents.get", n + 1));
        settled(&r, cx);
        assert!(cx.debug_bounds("view-session").is_some(), "{field}");
    }
    r.fake
        .answer_with("agents.get", Response::ok(0, &p).unwrap());
    click(cx, "view-session");
    wait(cx, |cx| cx.debug_bounds("finding-3").is_some());
    assert!(
        r.calls("agents.get")
            .iter()
            .all(|q| q["session"] == p.head.id.as_str())
    );
    only_reads(&r);
}

#[gpui::test]
fn keyboard_reaches_the_provenance_at_minimum_width(cx: &mut TestAppContext) {
    let (p, c, s) = fixtures::linked_review();
    let (r, cx) = open(cx, p.clone(), None, |f| setup(f, &p, &c, &s));
    cx.simulate_resize(size(px(1024.), px(680.)));
    tabs(cx, 2);
    activate(cx);
    wait(cx, |cx| cx.debug_bounds("inline-code").is_some());
    cx.simulate_keystrokes("space");
    assert!(cx.debug_bounds("view-session").unwrap().top() > px(680.));
    tabs(cx, 6);
    cx.run_until_parked();
    assert!(cx.debug_bounds("view-session").unwrap().bottom() <= px(680.));
    activate(cx);
    wait(cx, |cx| cx.debug_bounds("finding-3").is_some());
    only_reads(&r);
}

#[gpui::test]
fn a_late_read_cannot_follow_a_newer_row_or_a_newer_visit(cx: &mut TestAppContext) {
    let (p, c, _) = fixtures::linked_review();
    let (r, cx) = open(cx, p.clone(), None, |f| {
        super::review::publish(f, &p, p.clone())
    });
    let id = pressed(&r, cx, &c);
    let mut newer = c["brief"].clone();
    newer["what"]["revision"] = json!(2);
    r.deliver(json!({"topic":"inbox","seq":5121,"data":{"change":"row","row":newer}}));
    wait(cx, |cx| {
        cx.update(|_, cx| {
            Store::global(cx)
                .unwrap()
                .read(cx)
                .client()
                .seq(&Topic::Inbox)
                == Some(5121)
        })
    });
    r.deliver(json!({"id":id,"result":c}));
    settled(&r, cx);
    assert!(cx.debug_bounds("finding-3").is_some());
    let n = r.calls("proposals.get").len();
    click(cx, "finding-3");
    assert!(r.fake.wait_for("proposals.get", n + 1));
    let second = last(&r, "proposals.get");
    cx.simulate_keystrokes("escape");
    click(cx, selector(&p));
    wait(cx, |cx| cx.debug_bounds("finding-3").is_some());
    let mut fresh = c.clone();
    fresh["brief"] = newer;
    r.deliver(json!({"id":second,"result":fresh}));
    settled(&r, cx);
    assert!(cx.debug_bounds("finding-3").is_some());
    only_reads(&r);
}

#[gpui::test]
fn a_replaced_tool_result_cannot_open_the_old_card(cx: &mut TestAppContext) {
    let (p, c, _) = fixtures::linked_review();
    let (r, cx) = open(cx, p.clone(), None, |f| {
        super::review::publish(f, &p, p.clone())
    });
    let id = pressed(&r, cx, &c);
    let mut entry = json!(p.entries[0]);
    entry["what"]["call"]["proposal"] = json!("prop_01JFP000000000000000000019");
    r.deliver(json!({"topic":format!("agent:{}",p.head.id),"seq":10,"data":{"change":"entry","entry":entry}}));
    wait(cx, |cx| cx.debug_bounds("finding-3").is_none());
    r.deliver(json!({"id":id,"result":c}));
    settled(&r, cx);
    assert!(cx.debug_bounds("entry-3").is_some());
    only_reads(&r);
}

#[gpui::test]
fn the_loaded_review_row_cannot_follow_its_replacement(cx: &mut TestAppContext) {
    let (p, c, s) = fixtures::linked_review();
    let (r, cx) = open(cx, p.clone(), None, |f| setup(f, &p, &c, &s));
    click(cx, "session-workstream");
    let old = "ws-agent-ses_01JFN000000000000REVIEWER1";
    let new = "ws-agent-ses_01JFN000000000000REVIEWER2";
    wait(cx, |cx| cx.debug_bounds(old).is_some());
    r.fake.silence("agents.get");
    click(cx, old);
    assert!(r.fake.wait_for("agents.get", 2));
    let mut replacement = p.head.clone();
    replacement.id = "ses_01JFN000000000000REVIEWER2".parse().unwrap();
    cx.update(|_, cx| {
        Store::global(cx).unwrap().update(cx, |v, cx| {
            let data = v.sessions_mut();
            let mut list = data.list.clone().unwrap();
            list.earlier.insert(0, replacement);
            data.list_snapshot(Some(list));
            cx.notify();
        })
    });
    wait(cx, |cx| cx.debug_bounds(new).is_some());
    assert!(cx.debug_bounds(old).is_none());
    r.deliver(json!({"id":last(&r,"agents.get"),"result":p}));
    settled(&r, cx);
    assert!(cx.debug_bounds(new).is_some());
    assert_eq!(r.calls("agents.get"), vec![json!({"session":p.head.id}); 2]);
    only_reads(&r);
}

#[gpui::test]
fn a_read_that_finishes_in_the_background_cannot_take_the_window(cx: &mut TestAppContext) {
    let (p, c, _) = fixtures::linked_review();
    let (r, cx) = open(cx, p.clone(), None, |f| {
        super::review::publish(f, &p, p.clone())
    });
    let id = pressed(&r, cx, &c);
    cx.deactivate_window();
    r.deliver(json!({"id":id,"result":c}));
    settled(&r, cx);
    cx.update(|w, _| w.activate_window());
    cx.run_until_parked();
    assert!(cx.debug_bounds("finding-3").is_some());
    only_reads(&r);
}

#[gpui::test]
fn finding_focus_and_pointer_stay_inside_the_tool_row(cx: &mut TestAppContext) {
    let (p, c, s) = fixtures::linked_review();
    let (r, cx) = open(cx, p.clone(), None, |f| setup(f, &p, &c, &s));
    tabs(cx, 2);
    for (width, height) in [(1440., 900.), (1024., 680.)] {
        cx.simulate_resize(size(px(width), px(height)));
        cx.run_until_parked();
        let words = cx.debug_bounds("entry-2").unwrap();
        let row = cx.debug_bounds("entry-3").unwrap();
        let hit = cx.debug_bounds("finding-3").unwrap();
        let ring = hit.dilate(px(crate::ui::RING_OUTSET));
        assert!(ring.top() > words.bottom(), "{words:?} {ring:?}");
        assert!(
            ring.left() >= row.left() && ring.right() <= row.right(),
            "{row:?} {ring:?}"
        );
        assert!(ring.bottom() <= row.bottom(), "{row:?} {ring:?}");
        assert!(hit.size.height >= px(28.) && hit.size.width >= px(28.));
        cx.simulate_click(
            gpui::point(hit.center().x, words.bottom() + px(2.)),
            Default::default(),
        );
        cx.run_until_parked();
        assert!(cx.debug_bounds("finding-3").is_some());
        assert!(
            !r.calls("proposals.get")
                .iter()
                .any(|q| q["id"] == c["brief"]["id"])
        );
    }
    click(cx, "finding-3");
    wait(cx, |cx| cx.debug_bounds("inline-code").is_some());
    only_reads(&r);
}
