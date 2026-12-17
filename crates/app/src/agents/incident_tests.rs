//! A single alert investigation, independent of an interactive Investigator.
use super::*;

fn publish(f: &FakeDaemon, list: &AgentSession, page: &AgentSession, row: Option<&AskRow>) {
    let agents = fixtures::incident_list(list);
    let mut inbox = fixtures::read("topics/inbox.json")["response"]["result"].take();
    inbox["snapshot"]["asks"] = json!(row.into_iter().collect::<Vec<_>>());
    let topic = format!("agent:{}", page.head.id.as_str());
    let detail = json!({"topic":topic,"seq":9,"snapshot":page});
    f.handle("subscribe", move |r| {
        let value = match r.params["topic"].as_str()? {
            "agents" => &agents,
            "inbox" => &inbox,
            t if t == topic => &detail,
            _ => return None,
        };
        Some((Response::ok(r.id, value).ok()?, vec![]))
    });
    f.silence("agents.answer_permission");
}

#[gpui::test]
fn only_allow_once_or_deny_for_the_whole_search(cx: &mut TestAppContext) {
    let (p, row) = fixtures::incident();
    let (rig, cx) = open(cx, p.clone(), None, |f| publish(f, &p, &p, Some(&row)));
    assert!(cx.debug_bounds("permission-call").is_some());
    assert!(cx.debug_bounds("deny").is_some());
    assert!(cx.debug_bounds("permission-menu").is_none());
    assert!(cx.debug_bounds("open-live").is_none());
    click(cx, "allow-once");
    click(cx, "allow-once");
    rig.expect(
        "agents.answer_permission",
        json!({"ask":row.id,"choice":{"choice":"allow_once"}}),
    );
}

#[gpui::test]
fn list_restriction_beats_a_late_interactive_detail(cx: &mut TestAppContext) {
    let (mut p, _) = fixtures::incident();
    p.head.state = SessionState::Working { doing: None };
    let mut stale = p.clone();
    stale.head.automatic_incident = false;
    let (rig, cx) = open(cx, stale.clone(), None, |f| publish(f, &p, &stale, None));
    assert!(cx.debug_bounds("entry-1").is_some());
    assert!(cx.debug_bounds("agent-message").is_none());
    assert!(cx.debug_bounds("open-live").is_none());
    click(cx, "session-menu");
    click(cx, "agent-stop");
    rig.expect("agents.stop", json!({"session":p.head.id}));
}

#[gpui::test]
fn an_automatic_search_cannot_accept_a_broader_offer(cx: &mut TestAppContext) {
    let (p, _) = fixtures::incident();
    let (rig, cx) = open(cx, p.clone(), None, |f| publish(f, &p, &p, Some(&whole())));
    assert!(cx.debug_bounds("allow-once").is_none());
    assert!(cx.debug_bounds("permission-menu").is_none());
    assert!(rig.calls("agents.answer_permission").is_empty());
}

fn caps(f: &FakeDaemon, capabilities: &[&str]) {
    let mut hello = fixtures::read("methods/hello.json")["response"].take();
    hello["result"]["capabilities"] = json!(capabilities);
    f.set_hello(serde_json::from_value(hello).unwrap());
}

#[gpui::test]
fn narrow_keyboard_denies_only_this_search(cx: &mut TestAppContext) {
    let (p, row) = fixtures::incident();
    let (rig, cx) = list_for(cx, p.clone(), None, |f| {
        publish(f, &p, &p, Some(&row));
        caps(f, &["read", "decide"]);
    });
    tabs(cx, 11);
    activate(cx);
    wait(cx, |cx| cx.debug_bounds("allow-once").is_some());
    cx.simulate_resize(size(px(1024.), px(680.)));
    tabs(cx, 3);
    activate(cx);
    rig.expect(
        "agents.answer_permission",
        json!({"ask":row.id,"choice":{"choice":"deny"}}),
    );
    assert!(rig.calls("agents.open_live").is_empty());
}

#[gpui::test]
fn operate_can_stop_but_cannot_answer(cx: &mut TestAppContext) {
    let (p, row) = fixtures::incident();
    let (rig, cx) = open(cx, p.clone(), None, |f| {
        publish(f, &p, &p, Some(&row));
        caps(f, &["read", "operate"]);
    });
    click(cx, "allow-once");
    click(cx, "deny");
    click(cx, "session-menu");
    click(cx, "agent-stop");
    rig.expect("agents.stop", json!({"session":p.head.id}));
    assert!(rig.calls("agents.answer_permission").is_empty());
}

#[gpui::test]
fn inbox_and_session_cannot_answer_the_same_search_twice(cx: &mut TestAppContext) {
    let (p, row) = fixtures::incident();
    let (rig, cx) = list_for(cx, p.clone(), None, |f| publish(f, &p, &p, Some(&row)));
    cx.simulate_keystrokes("g i j");
    wait(cx, |cx| cx.debug_bounds("open-session").is_some());
    assert!(cx.debug_bounds("permission-menu").is_none());
    click(cx, "deny");
    click(cx, "open-session");
    wait(cx, |cx| cx.debug_bounds("entry-1").is_some());
    // The inbox's answer is still out: the session says so once its view has drawn it.
    wait(cx, |cx| cx.debug_bounds("ask-busy").is_some());
    click(cx, "allow-once");
    click(cx, "session-menu");
    click(cx, "agent-stop");
    rig.expect("agents.stop", json!({"session":p.head.id}));
    rig.expect(
        "agents.answer_permission",
        json!({"ask":row.id,"choice":{"choice":"deny"}}),
    );
}

#[gpui::test]
fn a_list_push_retires_a_held_permission_key(cx: &mut TestAppContext) {
    let (p, row) = fixtures::incident();
    let (rig, cx) = open(cx, p.clone(), None, |f| publish(f, &p, &p, Some(&row)));
    tabs(cx, 4);
    enter(cx, true);
    let mut changed = p.head.clone();
    changed.state = SessionState::Working { doing: None };
    rig.deliver(json!({"topic":"agents","seq":89,"data":{"change":"changed","session":changed}}));
    wait(cx, |cx| cx.debug_bounds("allow-once").is_none());
    enter(cx, false);
    cx.simulate_keystrokes("escape");
    assert!(rig.fake.wait_for("unsubscribe", 1));
    assert!(rig.calls("agents.answer_permission").is_empty());
}

#[gpui::test]
fn preview_alone_is_never_an_authority_even_after_a_late_waiting_reply(cx: &mut TestAppContext) {
    let (p, row) = fixtures::incident();
    let (rig, cx) = open(cx, p.clone(), None, |f| {
        publish(f, &p, &p, None);
        f.silence("agents.waiting");
    });
    rig.expect("agents.waiting", json!({"ask":row.id,"session":p.head.id}));
    assert!(cx.debug_bounds("allow-once").is_none());
    let mut changed = p.head.clone();
    changed.automatic_review = true;
    rig.deliver(json!({"topic":"agents","seq":89,"data":{"change":"changed","session":changed}}));
    wait(cx, |cx| {
        cx.update(|_, cx| session::get(&p.head.id, cx).unwrap().head.automatic_review)
    });
    rig.reply("agents.waiting", json!(row));
    let topic = format!("agent:{}", p.head.id.as_str());
    rig.deliver(json!({"topic":topic,"seq":10,"data":{"change":"head","session":p.head}}));
    rig.deliver(json!({"topic":topic,"seq":11,"data":{"change":"entry","entry":{"n":2,"at":row.asked_at,"what":{"entry":"words","text":"later"}}}}));
    wait(cx, |cx| cx.debug_bounds("entry-2").is_some());
    assert!(cx.debug_bounds("permission-call").is_none());
    assert!(cx.debug_bounds("agent-message").is_none());
    assert!(rig.calls("agents.answer_permission").is_empty());
}

#[gpui::test]
fn an_unbroken_query_longer_than_the_brief_is_shown_whole(cx: &mut TestAppContext) {
    use armageddon_proto::local_api::agents::asks::Call;
    let (mut p, mut row) = fixtures::incident();
    let AskWhat::Permission(perm) = &mut row.what else {
        panic!()
    };
    let Call::Bridge { params, .. } = &mut perm.call else {
        panic!()
    };
    let query = format!("index=checkout {} tail", "z".repeat(2500));
    *params = json!({"query":query,"limit":50,"scope":"saved:checkout-p95"}).to_string();
    assert!(ask::call_text(perm).contains(&query));
    let brief = AskBrief::of(&row);
    assert!(!json!(brief).to_string().contains(" tail"));
    p.head.state = SessionState::NeedsYou {
        ask: Box::new(brief),
    };
    let (rig, cx) = open(cx, p.clone(), Some(row.clone()), |f| {
        publish(f, &p, &p, None)
    });
    cx.simulate_resize(size(px(1024.), px(680.)));
    wait(cx, |cx| cx.debug_bounds("permission-call").is_some());
    let bounds = cx.debug_bounds("permission-call").unwrap();
    assert!(
        bounds.size.height > px(500.) && bounds.right() <= px(1024.),
        "{bounds:?}"
    );
    assert!(cx.debug_bounds("allow-once").unwrap().bottom() <= px(680.));
    click(cx, "allow-once");
    rig.expect(
        "agents.answer_permission",
        json!({"ask":row.id,"choice":{"choice":"allow_once"}}),
    );
}

#[gpui::test]
fn stale_menu_callbacks_cannot_grant_a_rule_or_send_words(cx: &mut TestAppContext) {
    let (p, row) = fixtures::incident();
    let (rig, cx) = open(cx, p.clone(), None, |f| publish(f, &p, &p, Some(&row)));
    cx.update(|_, cx| {
        let bar = cx.new(|_| ask::AskBar::new(row.clone()));
        bar.update(cx, |b, cx| {
            b.answer(
                Answer::Permission(PermissionChoice::DenyAndExplain {
                    words: "new task".into(),
                }),
                cx,
            );
        });
        let old = cx.new(|_| ask::AskBar::new(whole()));
        old.update(cx, |b, cx| {
            b.answer(Answer::Permission(PermissionChoice::AlwaysAllow), cx);
            b.answer(Answer::Permission(PermissionChoice::AllowOnce), cx);
        });
    });
    click(cx, "session-menu");
    click(cx, "agent-stop");
    rig.expect("agents.stop", json!({"session":p.head.id}));
    assert!(rig.calls("agents.answer_permission").is_empty());
}

#[gpui::test]
fn binding_an_interactive_investigator_retires_its_composer(cx: &mut TestAppContext) {
    let (mut p, _) = fixtures::incident();
    p.head.state = SessionState::Working { doing: None };
    p.head.automatic_incident = false;
    let (rig, cx) = open(cx, p.clone(), None, |f| publish(f, &p, &p, None));
    click(cx, "agent-message");
    cx.simulate_input("another search");
    p.head.automatic_incident = true;
    rig.deliver(json!({"topic":"agents","seq":89,"data":{"change":"changed","session":p.head}}));
    wait(cx, |cx| cx.debug_bounds("agent-message").is_none());
    cx.simulate_keystrokes("enter escape");
    assert!(rig.fake.wait_for("unsubscribe", 1));
    assert!(rig.calls("agents.message").is_empty());
}

#[test]
fn a_late_list_or_page_cannot_make_a_failed_search_retryable() {
    use armageddon_proto::local_api::agents::AgentPage;
    let (mut page, _) = fixtures::incident();
    page.head.automatic_incident = false;
    page.head.state = fixtures::reviewer(fixtures::Review::Failed, false)
        .head
        .state;
    let list: AgentList =
        serde_json::from_value(fixtures::incident_list(&page)["snapshot"].take()).unwrap();
    let mut sessions = data::Sessions::default();
    sessions.list_snapshot(Some(list.clone()));
    sessions.session_snapshot(Some(page.clone()));
    let mut bound = page.head.clone();
    bound.automatic_incident = true;
    sessions.earlier(AgentPage {
        sessions: vec![bound],
        next: None,
    });
    assert!(!retryable(&sessions.open.as_ref().unwrap().head));
    sessions.session_snapshot(None);
    sessions.list_snapshot(Some(list));
    sessions.session_snapshot(Some(page.clone()));
    assert!(sessions.heads(&page.head.id).all(|h| !retryable(h)));
    assert!(retryable(&page.head));
}

#[gpui::test]
fn missing_marker_keeps_the_interactive_investigator(cx: &mut TestAppContext) {
    let (mut p, _) = fixtures::incident();
    p.head.automatic_incident = false;
    p.head.state = SessionState::Idle;
    assert!(json!(p.head).get("automatic_incident").is_none());
    let (rig, cx) = open(cx, p.clone(), None, |f| publish(f, &p, &p, None));
    assert!(cx.debug_bounds("open-live").is_some());
    click(cx, "agent-message");
    cx.simulate_input("continue");
    cx.simulate_keystrokes("enter");
    rig.expect(
        "agents.message",
        json!({"session":p.head.id,"text":"continue"}),
    );
}

#[gpui::test]
fn no_replay_after_losing_the_answer_or_decide(cx: &mut TestAppContext) {
    let (p, row) = fixtures::incident();
    let (rig, cx) = open(cx, p.clone(), None, |f| publish(f, &p, &p, Some(&row)));
    click(cx, "allow-once");
    assert!(rig.fake.wait_for("agents.answer_permission", 1));
    caps(&rig.fake, &["read"]);
    rig.fake.hang_up();
    wait(cx, |cx| {
        cx.update(|_, cx| Store::global(cx).unwrap().read(cx).client().offline())
    });
    cx.executor().advance_clock(Duration::from_secs(1));
    wait(cx, |cx| {
        cx.update(|_, cx| ready(&p.head.id, Capability::Read, cx))
    });
    // The inbox snapshot carrying the ask resubscribes on its own after the
    // reconnect, so the controls can follow the session page.
    wait(cx, |cx| cx.debug_bounds("deny").is_some());
    click(cx, "deny");
    click(cx, "allow-once");
    click(cx, "session-menu");
    click(cx, "agent-stop");
    cx.simulate_keystrokes("escape escape");
    assert!(rig.fake.wait_for("unsubscribe", 1));
    assert!(rig.calls("agents.stop").is_empty());
    assert_eq!(rig.calls("agents.answer_permission").len(), 1);
}

#[gpui::test]
fn a_question_in_an_automatic_session_has_no_answer_controls(cx: &mut TestAppContext) {
    let (mut p, mut row) = fixtures::incident();
    row.what = fixtures::coder().1.what;
    p.head.state = SessionState::NeedsYou {
        ask: Box::new(AskBrief::of(&row)),
    };
    let (rig, cx) = open(cx, p.clone(), None, |f| publish(f, &p, &p, Some(&row)));
    for id in ["choice-1", "write-answer", "agent-message", "open-live"] {
        assert!(cx.debug_bounds(id).is_none(), "{id}");
    }
    assert!(rig.calls("agents.answer_question").is_empty());
}

#[gpui::test]
fn stale_binding_in_inbox_cannot_offer_a_rule(cx: &mut TestAppContext) {
    let (p, _) = fixtures::incident();
    let (rig, cx) = list_for(cx, p.clone(), None, |f| publish(f, &p, &p, Some(&whole())));
    cx.simulate_keystrokes("g i j");
    wait(cx, |cx| cx.debug_bounds("open-session").is_some());
    for id in ["permission-menu", "allow-once", "deny", "allow-always"] {
        assert!(cx.debug_bounds(id).is_none(), "{id}");
    }
    assert!(rig.calls("agents.answer_permission").is_empty());
}

#[test]
fn full_search_must_agree_with_every_loaded_head() {
    let (p, row) = fixtures::incident();
    assert!(!ask::exact_search(&row, std::iter::empty()));
    assert!(ask::exact_search(&row, [&p.head].into_iter()));
    let mut other = p.head.clone();
    other.workstream = fixtures::coder().0.head.workstream;
    assert!(!ask::exact_search(&row, [&p.head, &other].into_iter()));
    other = p.head.clone();
    other.role = armageddon_proto::local_api::proposals::AgentRole::Coder;
    assert!(!ask::exact_search(&row, [&other, &p.head].into_iter()));
    other = p.head.clone();
    other.automatic_review = true;
    assert!(!ask::exact_search(&row, [&other].into_iter()));
    let (mut page, mut changed) = fixtures::incident();
    let mut value = json!(changed);
    value["what"]["call"]["params"] =
        json!(r#"{"limit":50,"query":"another search","scope":"saved:checkout-p95"}"#);
    changed = serde_json::from_value(value).unwrap();
    assert!(!ask::exact_search(&changed, [&p.head].into_iter()));
    for (path, replacement) in [
        ("/what/tool/text", json!("Bash")),
        ("/what/tool/chars", json!(999)),
        ("/what/call/kind", json!("object")),
        ("/what/call/why/chars", json!(999)),
        ("/what/call/params", json!(r#"{"limit":50,"query":"trunca"#)),
        (
            "/what/call/params",
            json!(r#"{"limit":50,"query":"search","scope":null}"#),
        ),
        (
            "/what/call/params",
            json!(r#"{"limit":500,"query":"search","scope":"saved:x"}"#),
        ),
    ] {
        let mut value = json!(row);
        *value.pointer_mut(path).unwrap() = replacement;
        let bad: AskRow = serde_json::from_value(value).unwrap();
        page.head.state = SessionState::NeedsYou {
            ask: Box::new(AskBrief::of(&bad)),
        };
        assert!(!ask::exact_search(&bad, [&page.head].into_iter()), "{path}");
    }
}

#[gpui::test]
fn a_failed_investigation_has_no_generic_retry(cx: &mut TestAppContext) {
    let (mut page, _) = fixtures::incident();
    page.head.state = fixtures::reviewer(fixtures::Review::Failed, false)
        .head
        .state;
    let (rig, cx) = open(cx, page.clone(), None, |f| publish(f, &page, &page, None));
    for id in ["agent-message", "agent-retry", "session-menu", "open-live"] {
        assert!(cx.debug_bounds(id).is_none(), "{id}");
    }
    assert!(rig.calls("agents.retry").is_empty());
}

#[gpui::test]
fn an_ended_list_row_retires_stop_before_the_detail_catches_up(cx: &mut TestAppContext) {
    let (mut p, row) = fixtures::incident();
    let (rig, cx) = open(cx, p.clone(), None, |f| publish(f, &p, &p, Some(&row)));
    click(cx, "session-menu");
    assert!(cx.debug_bounds("agent-stop").is_some());
    p.head.state = SessionState::Stopped;
    p.head.running_since = None;
    p.head.ended_at = Some("2026-12-15T11:22:00Z".parse().unwrap());
    rig.deliver(json!({"topic":"agents","seq":89,"data":{"change":"changed","session":p.head}}));
    wait(cx, |cx| cx.debug_bounds("allow-once").is_none());
    assert!(cx.debug_bounds("agent-stop").is_none());
    assert!(cx.debug_bounds("session-menu").is_none());
    assert!(rig.calls("agents.stop").is_empty());
}
