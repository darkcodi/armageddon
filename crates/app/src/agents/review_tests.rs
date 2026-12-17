//! The same reviewer, with and without a single automatic assignment.
use super::*;

pub(super) fn publish(f: &FakeDaemon, row: &AgentSession, page: AgentSession) {
    let list = fixtures::review_list(row);
    let topic = format!("agent:{}", page.head.id.as_str());
    f.handle("subscribe", move |r| {
        let value = if r.params["topic"] == topic {
            json!({"topic":topic, "seq":9, "snapshot": page})
        } else if r.params["topic"] == "agents" {
            list.clone()
        } else {
            return None;
        };
        Some((Response::ok(r.id, &value).ok()?, vec![]))
    });
}

fn inspect_only(cx: &mut VisualTestContext) {
    assert!(cx.debug_bounds("entry-1").is_some());
    for id in [
        "agent-message",
        "agent-send",
        "open-live",
        "agent-retry",
        "retry-hand-back",
        "hand-back",
    ] {
        assert!(cx.debug_bounds(id).is_none(), "unexpected {id}");
    }
}

fn no_interaction(rig: &Rig) {
    for method in [
        "message",
        "retry",
        "open_live",
        "live_started",
        "hand_back",
        "answer_permission",
        "answer_question",
    ] {
        assert!(
            rig.calls(&format!("agents.{method}")).is_empty(),
            "{method}"
        );
    }
}

#[gpui::test]
fn automatic_review_opens_by_key_and_operate_stops_exactly_that_reader(cx: &mut TestAppContext) {
    let p = fixtures::reviewer(fixtures::Review::Working, true);
    let (rig, cx) = list_for(cx, p.clone(), None, |f| {
        publish(f, &p, p.clone());
        f.silence("agents.stop");
        let mut hello = fixtures::read("methods/hello.json")["response"].take();
        hello["result"]["capabilities"] = json!(["read", "operate"]);
        f.set_hello(serde_json::from_value(hello).unwrap());
    });
    tabs(cx, 12);
    rig.fake.handle("subscribe", |_| None);
    rig.fake.silence("subscribe");
    activate(cx);
    wait(cx, |cx| cx.debug_bounds("entry-1").is_some());
    rig.expect("agents.get", json!({"session":p.head.id}));
    // agents.get paints the transcript before the subscription makes
    // the workstream a tab stop. Exercise both frames in that order.
    assert!(cx.debug_bounds("session-workstream").is_none());
    let topic = format!("agent:{}", p.head.id.as_str());
    let subscription = || {
        rig.fake
            .received()
            .into_iter()
            .find(|r| r.method == "subscribe" && r.params["topic"] == topic)
    };
    wait(cx, |_| subscription().is_some());
    rig.deliver(json!({
        "id":subscription().unwrap().id,
        "result":{"topic":topic,"seq":9,"snapshot":p}
    }));
    wait(cx, |cx| cx.debug_bounds("session-workstream").is_some());
    cx.simulate_resize(size(px(1024.), px(680.)));
    inspect_only(cx);
    tabs(cx, 2);
    activate(cx);
    assert!(cx.debug_bounds("agent-stop").is_some());
    tabs(cx, 1);
    activate(cx);
    rig.expect("agents.stop", json!({"session":p.head.id}));
    no_interaction(&rig);
}

#[gpui::test]
fn automatic_review_cannot_retry_from_either_view(cx: &mut TestAppContext) {
    let p = fixtures::reviewer(fixtures::Review::Failed, true);
    let (rig, cx) = list_for(cx, p.clone(), None, |f| {
        publish(f, &p, p.clone());
        f.silence("agents.retry");
    });
    // The unbound Coder's Retry remains the only Retry in the list.
    tabs(cx, 17);
    activate(cx);
    rig.expect(
        "agents.retry",
        json!({"session":"ses_01JFN000000000000000CODER1"}),
    );
    click(cx, selector(&p));
    wait(cx, |cx| cx.debug_bounds("entry-1").is_some());
    inspect_only(cx);
    assert!(cx.debug_bounds("session-menu").is_none());
}

#[gpui::test]
fn automatic_review_list_restriction_beats_an_old_unbound_detail(cx: &mut TestAppContext) {
    let page = fixtures::reviewer(fixtures::Review::Done, false);
    let (rig, cx) = open(cx, page.clone(), None, |f| {
        publish(
            f,
            &fixtures::reviewer(fixtures::Review::Done, true),
            page.clone(),
        );
    });
    inspect_only(cx);
    assert!(cx.debug_bounds("entry-2").is_some());
    no_interaction(&rig);
}

#[gpui::test]
fn automatic_review_never_answers_a_contradictory_wait(cx: &mut TestAppContext) {
    let mut page = fixtures::investigator();
    page.head.automatic_review = true;
    let (rig, cx) = open(cx, page, None, |_| {});
    assert!(cx.debug_bounds("allow-once").is_none());
    assert!(rig.calls("agents.waiting").is_empty());
    no_interaction(&rig);
}

#[gpui::test]
fn historical_reviewer_can_retry_from_the_session(cx: &mut TestAppContext) {
    let page = fixtures::reviewer(fixtures::Review::Failed, false);
    let (rig, cx) = open(cx, page.clone(), None, |f| {
        publish(f, &page, page.clone());
        f.silence("agents.retry");
    });
    click(cx, "session-menu");
    click(cx, "agent-retry");
    rig.expect("agents.retry", json!({"session":page.head.id}));
}

#[gpui::test]
fn historical_reviewer_can_open_live(cx: &mut TestAppContext) {
    let page = fixtures::reviewer(fixtures::Review::Done, false);
    let (rig, cx) = open(cx, page.clone(), None, |_| {});
    tabs(cx, 2);
    activate(cx);
    rig.expect("agents.open_live", json!({"session":page.head.id}));
}

#[gpui::test]
fn historical_reviewer_can_receive_a_follow_up(cx: &mut TestAppContext) {
    let page = fixtures::reviewer(fixtures::Review::Done, false);
    let (rig, cx) = open(cx, page.clone(), None, |_| {});
    click(cx, "agent-message");
    cx.simulate_input("another pass");
    cx.simulate_keystrokes("enter");
    rig.expect(
        "agents.message",
        json!({"session":page.head.id,"text":"another pass"}),
    );
}

#[gpui::test]
fn queued_review_is_inspectable_but_read_alone_cannot_stop_it(cx: &mut TestAppContext) {
    let mut page = fixtures::reviewer(fixtures::Review::Working, true);
    page.head.state =
        serde_json::from_value(fixtures::read("objects/agent-states.json")[0].take()).unwrap();
    let (rig, cx) = open(cx, page.clone(), None, |f| {
        publish(f, &page, page.clone());
        let mut hello = fixtures::read("methods/hello.json")["response"].take();
        hello["result"]["capabilities"] = json!(["read"]);
        f.set_hello(serde_json::from_value(hello).unwrap());
    });
    inspect_only(cx);
    click(cx, "session-menu");
    click(cx, "agent-stop");
    cx.simulate_keystrokes("escape escape");
    assert!(rig.fake.wait_for("unsubscribe", 1));
    assert!(rig.calls("agents.stop").is_empty());
    no_interaction(&rig);
}

#[gpui::test]
fn list_push_retires_the_composer_before_enter(cx: &mut TestAppContext) {
    let page = fixtures::reviewer(fixtures::Review::Done, false);
    let (rig, cx) = open(cx, page, None, |_| {});
    click(cx, "agent-message");
    cx.simulate_input("a follow-up");
    let bound = fixtures::reviewer(fixtures::Review::Done, true);
    rig.deliver(
        json!({"topic":"agents","seq":89,"data":{"change":"changed","session":bound.head}}),
    );
    wait(cx, |cx| cx.debug_bounds("agent-message").is_none());
    inspect_only(cx);
    cx.simulate_keystrokes("enter escape");
    assert!(rig.fake.wait_for("unsubscribe", 1));
    no_interaction(&rig);
}

#[gpui::test]
fn a_held_retry_cannot_outlast_a_session_update(cx: &mut TestAppContext) {
    let mut page = fixtures::reviewer(fixtures::Review::Failed, false);
    let (rig, cx) = open(cx, page.clone(), None, |f| publish(f, &page, page.clone()));
    click(cx, "session-menu");
    assert!(cx.debug_bounds("agent-retry").is_some());
    tabs(cx, 1);
    enter(cx, true);
    page.head.automatic_review = true;
    rig.deliver(json!({"topic":format!("agent:{}",page.head.id.as_str()),"seq":10,"data":{"change":"head","session":page.head}}));
    wait(cx, |cx| cx.debug_bounds("agent-retry").is_none());
    enter(cx, false);
    inspect_only(cx);
    cx.simulate_keystrokes("escape");
    assert!(rig.fake.wait_for("unsubscribe", 1));
    no_interaction(&rig);
}

#[test]
fn an_overlapping_earlier_page_and_late_heads_cannot_restore_retry() {
    use armageddon_proto::local_api::agents::AgentPage;
    let page = fixtures::reviewer(fixtures::Review::Failed, false);
    let list: AgentList =
        serde_json::from_value(fixtures::review_list(&page)["snapshot"].take()).unwrap();
    let mut sessions = data::Sessions::default();
    sessions.list_snapshot(Some(list.clone()));
    sessions.session_snapshot(Some(page.clone()));
    sessions.earlier(AgentPage {
        sessions: vec![fixtures::reviewer(fixtures::Review::Failed, true).head],
        next: None,
    });
    assert!(sessions.open.as_ref().unwrap().head.automatic_review);
    sessions.change(AgentsChange::Changed {
        session: Box::new(page.head.clone()),
    });
    sessions.push(
        &page.head.id,
        SessionChange::Head {
            session: Box::new(page.head.clone()),
        },
    );
    sessions.session_snapshot(None);
    sessions.list_snapshot(Some(list));
    let rows = &sessions.list.unwrap().earlier;
    assert!(!retryable(&rows[0]));
    assert!(retryable(&rows[2]));
}

#[gpui::test]
fn the_same_binding_disables_an_inbox_answer_before_navigation(cx: &mut TestAppContext) {
    let page = fixtures::investigator();
    let (rig, cx) = list_for(cx, page.clone(), None, |f| {
        f.silence("agents.answer_permission")
    });
    let mut head = page.head;
    head.automatic_review = true;
    rig.deliver(json!({"topic":"agents","seq":89,"data":{"change":"changed","session":head}}));
    wait(cx, |cx| cx.update(|_, cx| restricted(&head.id, cx)));
    cx.simulate_keystrokes("g i j");
    wait(cx, |cx| cx.debug_bounds("open-session").is_some());
    assert!(cx.debug_bounds("allow-once").is_none());
    assert!(cx.debug_bounds("permission-menu").is_none());
    click(cx, "open-session");
    wait(cx, |cx| cx.debug_bounds("entry-1").is_some());
    rig.expect("agents.get", json!({"session":head.id}));
    inspect_only(cx);
    no_interaction(&rig);
}
