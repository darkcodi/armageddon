use crate::api::{fake::FakeDaemon, store::Store};
use crate::settings_window::{
    Page, SettingsWindow,
    tests::{click, live, rooted, until},
};
use armageddon_proto::local_api::{ApiError, ApiErrorCode, Response};
use gpui::{Entity, TestAppContext, VisualTestContext, px, size};
use serde_json::{Value, json};

const READ: &str = "agents.incident_settings";
const APPLY: &str = "agents.apply_incident_settings";

fn example() -> Value {
    serde_json::from_str(include_str!(
        "../../../../../fixtures/local_api/methods/agents.apply_incident_settings.json"
    ))
    .unwrap()
}
fn saved() -> Value {
    example()["response"]["result"].take()
}
struct Open {
    _dir: tempfile::TempDir,
    fake: FakeDaemon,
    view: Entity<SettingsWindow>,
    store: Entity<Store>,
}
async fn open(
    cx: &mut TestAppContext,
    setup: impl FnOnce(&FakeDaemon),
) -> (Open, &mut VisualTestContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
    setup(&fake);
    let store = live(dir.path(), cx);
    until(&store, cx, |s| s.has_bridges_snapshot()).await;
    let (view, cx) = rooted(Page::Bridge("splunk".parse().unwrap()), cx);
    cx.simulate_resize(size(px(1440.), px(2600.)));
    cx.run_until_parked();
    (
        Open {
            _dir: dir,
            fake,
            view,
            store,
        },
        cx,
    )
}
impl Open {
    async fn done(&self, cx: &mut VisualTestContext) {
        until(&self.view, cx, |v| {
            v.incident.pending == super::Pending::Idle
        })
        .await;
        cx.run_until_parked();
    }
    fn calls(&self, method: &str) -> Vec<Value> {
        self.fake
            .received()
            .into_iter()
            .filter(|r| r.method == method)
            .map(|r| r.params)
            .collect()
    }
}

#[gpui::test]
async fn review_is_explicit_and_cancel_is_first(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, |_| {}).await;
    assert!(cx.debug_bounds("incident-section").is_some());
    o.done(cx).await;
    assert_eq!(o.calls(READ).len(), 2);
    click(cx, "incident-add");
    assert!(cx.debug_bounds("incident-query").is_some());
    cx.simulate_keystrokes("escape");
    assert!(o.calls(APPLY).is_empty());
}

#[gpui::test]
async fn too_many_destinations_still_allows_exact_removal(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, |d| {
        let mut v = saved();
        v["source"] = json!("too_many_destinations");
        v["channels"] = json!([]);
        d.answer_with(READ, Response::ok(0, &v).unwrap());
    })
    .await;
    assert!(cx.debug_bounds("incident-section").is_some());
    o.done(cx).await;
    assert_eq!(o.calls(READ).len(), 2);
    assert!(cx.debug_bounds("incident-edit").is_none());
    click(cx, "incident-remove");
    o.done(cx).await;
    cx.simulate_keystrokes("enter");
    assert!(o.calls(APPLY).is_empty());
}

fn held(cx: &mut VisualTestContext, key: &'static str) {
    let keystroke = gpui::Keystroke::parse(key).unwrap();
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: true,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke });
    cx.run_until_parked();
}

fn loaded(fake: &FakeDaemon) {
    fake.answer_with(READ, Response::ok(0, &saved()).unwrap());
    let mut next = saved();
    next["revision"] = json!("rev_23");
    next["saved"]["id"] = json!("inc_01JFP000000000000000000002");
    fake.answer_with(APPLY, Response::ok(0, &next).unwrap());
}
fn empty() -> Value {
    let mut page = saved();
    page.as_object_mut().unwrap().remove("saved");
    page["revision"] = json!("incident_21");
    page
}
fn answer(d: &FakeDaemon, page: &Value) {
    d.answer_with(READ, Response::ok(0, page).unwrap())
}

impl Open {
    async fn review(&self, cx: &mut VisualTestContext) {
        self.done(cx).await;
        click(cx, "incident-edit");
        click(cx, "incident-review");
        self.done(cx).await;
        assert!(cx.debug_bounds("incident-confirm").is_some());
        assert!(self.calls(APPLY).is_empty());
    }

    fn query(&self, cx: &mut VisualTestContext) -> String {
        self.view.read_with(cx, |v, cx| {
            v.incident
                .editor
                .as_ref()
                .unwrap()
                .fields
                .as_ref()
                .unwrap()
                .query
                .read(cx)
                .value()
                .to_string()
        })
    }
    fn note(&self, cx: &mut VisualTestContext) -> Option<&'static str> {
        self.view.read_with(cx, |v, _| v.incident.note)
    }
}

#[gpui::test]
async fn explicit_choices_match_the_wire_fixture_exactly(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, |_| {}).await;
    o.done(cx).await;
    click(cx, "incident-add");
    click(cx, "incident-scope");
    click(cx, "incident-choice-0");
    click(cx, "incident-subject");
    cx.simulate_input("splunk:search:search/checkout-p95");
    click(cx, "incident-query");
    cx.simulate_input("private checkout fixture");
    click(cx, "incident-metric");
    cx.simulate_input("Checkout p95");
    click(cx, "incident-unit");
    click(cx, "incident-choice-0");
    click(cx, "incident-channel");
    click(cx, "incident-choice-2");
    click(cx, "incident-review");
    o.done(cx).await;
    assert!(cx.debug_bounds("incident-whole-query").is_some());
    assert!(o.calls(APPLY).is_empty());
    cx.simulate_keystrokes("tab");
    held(cx, "enter");
    held(cx, "space");
    assert!(
        o.view
            .read_with(cx, |v, _| v.incident.pending == super::Pending::Idle)
    );
    assert_eq!(o.calls(READ).len(), 4);
    cx.simulate_keystrokes("enter");
    o.done(cx).await;
    assert_eq!(o.calls(APPLY), [example()["request"]["params"].clone()]);
    assert_eq!(o.calls(READ).len(), 6);
    assert!(cx.debug_bounds("incident-edit").is_some());
    for method in [
        "agents.settings_put",
        "bridges.settings_put",
        "agents.investigate",
        "proposals.approve",
    ] {
        assert!(o.calls(method).is_empty());
    }
}

#[gpui::test]
async fn no_default_recipient_and_exact_whitespace(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, |_| {}).await;
    o.done(cx).await;
    click(cx, "incident-add");
    let query = "  index=\"café\"  | stats count  ";
    cx.simulate_keystrokes("enter enter tab");
    cx.simulate_input("splunk:search:Team/Independent");
    cx.simulate_keystrokes("tab");
    cx.simulate_input(query);
    cx.simulate_keystrokes("tab");
    cx.simulate_input("Latency");
    cx.simulate_keystrokes("tab enter tab enter tab tab tab enter");
    o.done(cx).await;
    assert_eq!(o.query(cx), query);
    assert!(cx.debug_bounds("incident-whole-query").is_some());
    click(cx, "incident-confirm");
    o.done(cx).await;
    let sent = o.calls(APPLY);
    let config = &sent[0]["change"]["config"];
    assert_eq!(
        config,
        &json!({"scope":"saved:checkout-p95","subject":"splunk:search:Team/Independent","query":query,"metric":"Latency","unit":"%"})
    );
    // The deliberately unrelated default success reply cannot confirm it.
    assert_eq!(o.note(cx), Some(super::UNKNOWN));
    assert!(cx.debug_bounds("incident-confirm").is_none());
}

#[gpui::test]
async fn replace_uses_exact_id_and_cancel_is_first_even_after_edit(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, loaded).await;
    o.review(cx).await;
    cx.simulate_keystrokes("enter");
    assert!(cx.debug_bounds("incident-confirm").is_none());
    o.review(cx).await;
    click(cx, "incident-back");
    assert_eq!(o.query(cx), "private checkout fixture");
    click(cx, "incident-review");
    o.done(cx).await;
    click(cx, "incident-confirm");
    o.done(cx).await;
    let mut expected = example()["request"]["params"].take();
    expected["revision"] = saved()["revision"].take();
    expected["change"]["replace"] = saved()["saved"]["id"].take();
    assert_eq!(o.calls(APPLY), [expected]);
    assert_eq!(o.note(cx), None);
}

#[gpui::test]
async fn ask_changed_before_review_or_save_disarms_and_keeps_words(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, loaded).await;
    o.done(cx).await;
    click(cx, "incident-edit");
    let mut changed = saved();
    changed["ask"] = json!(true);
    answer(&o.fake, &changed);
    click(cx, "incident-review");
    o.done(cx).await;
    assert_eq!(o.note(cx), Some(super::CHANGED));
    assert!(cx.debug_bounds("incident-confirm").is_none());
    answer(&o.fake, &saved());
    click(cx, "incident-reload");
    o.done(cx).await;
    click(cx, "incident-review");
    o.done(cx).await;
    answer(&o.fake, &changed);
    click(cx, "incident-confirm");
    o.done(cx).await;
    assert_eq!(o.note(cx), Some(super::CHANGED));
    assert_eq!(o.query(cx), "private checkout fixture");
    assert!(o.calls(APPLY).is_empty());
}

#[gpui::test]
async fn changed_choices_and_revision_fail_closed(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, loaded).await;
    o.review(cx).await;
    let mut page = saved();
    page["channels"].as_array_mut().unwrap().pop();
    answer(&o.fake, &page);
    click(cx, "incident-confirm");
    o.done(cx).await;
    assert_eq!(o.note(cx), Some(super::CHANGED));
    answer(&o.fake, &saved());
    click(cx, "incident-reload");
    o.done(cx).await;
    click(cx, "incident-review");
    o.done(cx).await;
    page = saved();
    page["revision"] = json!("new");
    answer(&o.fake, &page);
    click(cx, "incident-confirm");
    o.done(cx).await;
    assert_eq!(o.note(cx), Some(super::CHANGED));
    click(cx, "incident-reload");
    o.done(cx).await;
    assert!(cx.debug_bounds("incident-review").is_none());
    assert!(o.calls(APPLY).is_empty());
}

#[gpui::test]
async fn held_confirm_and_cancel_during_check_are_inert(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, loaded).await;
    o.review(cx).await;
    o.fake.silence(READ);
    click(cx, "incident-confirm");
    assert!(o.fake.wait_for(READ, 5));
    let request = o
        .fake
        .received()
        .into_iter()
        .filter(|r| r.method == READ)
        .nth(4)
        .unwrap();
    cx.simulate_keystrokes("escape");
    o.fake.speak(READ);
    o.fake
        .send(format!("{}\n", json!({"id":request.id,"result":saved()})).as_bytes())
        .unwrap();
    o.review(cx).await;
    assert_eq!(o.calls(READ).len(), 7);
}

#[gpui::test]
async fn sender_push_during_preflight_blocks_a_late_reply(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, loaded).await;
    o.review(cx).await;
    o.fake.silence(READ);
    click(cx, "incident-confirm");
    assert!(o.fake.wait_for(READ, 5));
    let request = o
        .fake
        .received()
        .into_iter()
        .filter(|r| r.method == READ)
        .nth(4)
        .unwrap();
    let mut slack = o.store.read_with(cx, |s, _| {
        s.bridges()
            .iter()
            .find(|b| b.id.as_str() == "slack")
            .unwrap()
            .clone()
    });
    slack.hello.as_mut().unwrap().account.as_mut().unwrap().id = "different".parse().unwrap();
    let push = json!({"topic":"bridges","seq":413,"data":{"change":"changed","bridge":slack}});
    let response = json!({"id":request.id,"result":saved()});
    o.fake
        .send(format!("{push}\n{response}\n").as_bytes())
        .unwrap();
    o.done(cx).await;
    assert_eq!(o.note(cx), Some(super::CHANGED));
    assert!(cx.debug_bounds("incident-confirm").is_none());
    assert!(o.calls(APPLY).is_empty());
}

fn read_only(fake: &FakeDaemon) {
    fake.set_hello(
        Response::ok(
            0,
            &json!({"daemon_version":"test","api_version":1,"capabilities":["read"]}),
        )
        .unwrap(),
    );
}

async fn reconnect(o: &Open, cx: &mut VisualTestContext) {
    o.fake.hang_up();
    until(&o.store, cx, |s| !s.client().live()).await;
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    until(&o.store, cx, |s| s.has_bridges_snapshot()).await;
    cx.run_until_parked();
}

#[gpui::test]
async fn read_does_not_expose_the_query_or_choices(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, read_only).await;
    o.done(cx).await;
    assert!(o.calls(READ).is_empty() && o.calls(APPLY).is_empty());
    assert!(cx.debug_bounds("incident-add").is_none());
    assert!(cx.debug_bounds("incident-query").is_none());
    assert!(cx.debug_bounds("incident-reload").is_none());
}

#[gpui::test]
async fn reconnect_without_decide_leaves_words_but_no_action(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, loaded).await;
    o.review(cx).await;
    read_only(&o.fake);
    reconnect(&o, cx).await;
    assert_eq!(o.calls(READ).len(), 4);
    assert_eq!(o.query(cx), "private checkout fixture");
    for id in ["incident-confirm", "incident-reload", "incident-policy"] {
        assert!(cx.debug_bounds(id).is_none(), "{id}");
    }
    assert!(o.calls(APPLY).is_empty());
}

#[gpui::test]
async fn lost_reply_requires_an_explicit_read_and_another_review(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, |d| {
        answer(d, &saved());
        d.silence(APPLY)
    })
    .await;
    o.review(cx).await;
    click(cx, "incident-confirm");
    until(&o.view, cx, |v| {
        v.incident.pending == super::Pending::Writing
    })
    .await;
    assert!(o.fake.wait_for(APPLY, 1));
    cx.simulate_keystrokes("escape enter");
    reconnect(&o, cx).await;
    assert_eq!(o.note(cx), Some(super::UNKNOWN));
    assert_eq!(o.query(cx), "private checkout fixture");
    assert_eq!(o.calls(READ).len(), 6);
    assert!(cx.debug_bounds("incident-confirm").is_none());
    click(cx, "incident-reload");
    o.done(cx).await;
    assert_eq!(o.calls(READ).len(), 8);
    assert!(cx.debug_bounds("incident-review").is_some());
    assert!(cx.debug_bounds("incident-confirm").is_none());
    assert_eq!(o.calls(APPLY).len(), 1);
}

#[gpui::test]
async fn an_older_daemon_never_falls_back(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, |d| {
        d.answer_with(
            READ,
            Response::error(
                0,
                ApiError::new(ApiErrorCode::UnknownMethod, "private diagnostic"),
            ),
        )
    })
    .await;
    o.done(cx).await;
    assert_eq!(o.note(cx), Some(super::UNSUPPORTED));
    assert!(cx.debug_bounds("incident-add").is_none());
    assert!(cx.debug_bounds("incident-reload").is_none());
    assert!(o.calls(APPLY).is_empty());
}

#[gpui::test]
async fn a_conflict_preserves_the_draft_and_retires_the_confirmation(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, |d| {
        answer(d, &saved());
        d.answer_with(
            APPLY,
            Response::error(
                0,
                ApiError::new(ApiErrorCode::Conflict, "private diagnostic"),
            ),
        );
    })
    .await;
    o.review(cx).await;
    click(cx, "incident-confirm");
    o.done(cx).await;
    assert_eq!(o.note(cx), Some(super::CHANGED));
    assert_eq!(o.query(cx), "private checkout fixture");
    assert!(cx.debug_bounds("incident-confirm").is_none());
    assert_eq!(o.calls(APPLY).len(), 1);
}

#[gpui::test]
async fn overflow_does_not_block_removal_or_allow_replacement(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, |d| {
        let mut page = saved();
        page["source"] = json!("too_many_destinations");
        page["channels"] = json!([]);
        answer(d, &page);
        let mut after = empty();
        after["source"] = page["source"].take();
        after["channels"] = json!([]);
        d.answer_with(APPLY, Response::ok(0, &after).unwrap());
    })
    .await;
    o.done(cx).await;
    click(cx, "incident-remove");
    o.done(cx).await;
    cx.simulate_keystrokes("tab enter");
    o.done(cx).await;
    assert_eq!(
        o.calls(APPLY),
        [
            json!({"bridge":"splunk","revision":"incident_22","change":{"op":"remove","id":saved()["saved"]["id"]}})
        ]
    );
    assert_eq!(o.note(cx), None);
    assert!(cx.debug_bounds("incident-add").is_none());
    assert!(cx.debug_bounds("incident-remove").is_none());
}

#[gpui::test]
async fn unavailable_source_cannot_remove_a_different_mapping(cx: &mut TestAppContext) {
    let mut page = saved();
    page["source"] = json!("unavailable");
    page["saved"]["problem"] = json!("source_unavailable");
    let (o, cx) = open(cx, |d| answer(d, &page)).await;
    o.done(cx).await;
    assert!(cx.debug_bounds("incident-edit").is_none());
    click(cx, "incident-remove");
    o.done(cx).await;
    page["saved"]["id"] = json!("inc_01JFP000000000000000000002");
    answer(&o.fake, &page);
    click(cx, "incident-confirm");
    o.done(cx).await;
    assert_eq!(o.note(cx), Some(super::CHANGED));
    assert!(o.calls(APPLY).is_empty());
}

#[gpui::test]
async fn the_sender_is_visible_in_the_ordinary_review_without_scrolling(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, loaded).await;
    o.review(cx).await;
    cx.simulate_resize(size(px(720.), px(600.)));
    cx.run_until_parked();
    assert_eq!(
        o.view.read_with(cx, |v, _| v
            .incident
            .editor
            .as_ref()
            .unwrap()
            .scroll
            .max_offset()
            .y),
        px(0.)
    );
    assert!(cx.debug_bounds("incident-confirm").unwrap().bottom() < px(600.));
}

#[gpui::test]
async fn the_entire_long_query_can_be_reviewed_at_minimum_width(cx: &mut TestAppContext) {
    let query = format!("  {}  ", "x".repeat(4092));
    let (o, cx) = open(cx, |d| {
        let mut page = saved();
        page["saved"]["config"]["query"] = json!(query);
        answer(d, &page);
    })
    .await;
    o.review(cx).await;
    cx.simulate_resize(size(px(720.), px(600.)));
    cx.run_until_parked();
    let whole = cx.debug_bounds("incident-whole-query").unwrap();
    assert!(whole.size.height > px(600.));
    cx.simulate_keystrokes("end");
    assert!(cx.debug_bounds("incident-whole-query").unwrap().bottom() < px(500.));
    assert!(cx.debug_bounds("incident-confirm").unwrap().bottom() < px(600.));
    click(cx, "incident-confirm");
    o.done(cx).await;
    assert_eq!(o.calls(APPLY)[0]["change"]["config"]["query"], query);
}

#[gpui::test]
async fn multiline_paste_and_navigation_never_submit_a_partial_search(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, loaded).await;
    o.done(cx).await;
    click(cx, "incident-edit");
    click(cx, "incident-query");
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("first\nsecond");
    o.view.update_in(cx, |v, w, cx| {
        v.save_page(w, cx);
        v.show(Page::General, w, cx);
        v.fill_in(&"slack".parse().unwrap(), w, cx);
        assert!(matches!(&v.page,Page::Bridge(id) if id.as_str()=="splunk"));
    });
    click(cx, "incident-review");
    o.done(cx).await;
    assert!(o.query(cx).contains("first\nsecond"));
    assert_eq!(o.calls(READ).len(), 2);
    assert!(cx.debug_bounds("incident-confirm").is_none());
    assert!(cx.debug_bounds("incident-note").is_some());
    assert!(o.calls(APPLY).is_empty());
}

fn declare(d: &FakeDaemon, edit: impl FnOnce(&mut Value)) {
    let mut fixture: Value = serde_json::from_str(include_str!(
        "../../../../../fixtures/local_api/methods/bridges.list.json"
    ))
    .unwrap();
    let mut list = fixture["response"]["result"].take();
    edit(
        list["bridges"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|b| b["id"] == "splunk")
            .unwrap(),
    );
    d.answer_with("bridges.list", Response::ok(0, &list).unwrap());
    d.handle("subscribe", move |r| {
        if r.params["topic"] != "bridges" {
            return None;
        }
        let reply = json!({"topic":"bridges","seq":412,"snapshot":list["bridges"]});
        Some((Response::ok(r.id, &reply).ok()?, vec![]))
    });
}

#[gpui::test]
async fn a_threshold_alert_is_also_a_supported_source(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, |d| {
        loaded(d);
        declare(d, |b| {
            b["hello"]["event_kinds"] = json!(["query.threshold_breached"])
        });
    })
    .await;
    o.review(cx).await;
}

#[gpui::test]
async fn lost_source_declarations_leave_the_exact_removal_path(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, |d| {
        let mut page = saved();
        page["source"] = json!("unsupported");
        page["saved"]["problem"] = json!("source_unavailable");
        page["scopes"] = json!([]);
        page["channels"] = json!([]);
        answer(d, &page);
        declare(d, |b| b["hello"]["system"] = json!("other"));
    })
    .await;
    o.done(cx).await;
    assert!(cx.debug_bounds("incident-edit").is_none());
    click(cx, "incident-remove");
    o.done(cx).await;
    assert!(cx.debug_bounds("incident-confirm").is_some());
    cx.simulate_keystrokes("enter");
    assert!(o.calls(APPLY).is_empty());
}

#[gpui::test]
async fn a_changed_sender_requires_a_new_choice(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, |d| {
        let mut page = saved();
        page["saved"]["problem"] = json!("sender_changed");
        page["saved"]["config"]["channel"]["account"] = json!("old");
        answer(d, &page);
    })
    .await;
    o.done(cx).await;
    click(cx, "incident-edit");
    click(cx, "incident-review");
    o.done(cx).await;
    assert!(cx.debug_bounds("incident-note").is_some());
    assert_eq!(o.calls(READ).len(), 2);
    click(cx, "incident-channel");
    click(cx, "incident-choice-2");
    click(cx, "incident-review");
    o.done(cx).await;
    assert!(cx.debug_bounds("incident-confirm").is_some());
    assert!(o.calls(APPLY).is_empty());
}

#[gpui::test]
async fn a_missing_scope_is_never_auto_mapped_to_the_remaining_one(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, |d| {
        let mut page = saved();
        page["saved"]["problem"] = json!("missing_scope");
        page["saved"]["config"]["scope"] = json!("retired");
        answer(d, &page);
    })
    .await;
    o.done(cx).await;
    click(cx, "incident-edit");
    click(cx, "incident-review");
    assert!(cx.debug_bounds("incident-note").is_some());
    assert_eq!(o.calls(READ).len(), 2);
    assert!(o.calls(APPLY).is_empty());
}

#[gpui::test]
async fn an_input_changed_during_preflight_retires_the_review(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, loaded).await;
    o.review(cx).await;
    let field = o.view.read_with(cx, |v, _| {
        v.incident
            .editor
            .as_ref()
            .unwrap()
            .fields
            .as_ref()
            .unwrap()
            .query
            .clone()
    });
    cx.update(|w, cx| field.update(cx, |f, cx| f.set_value("different", w, cx)));
    click(cx, "incident-confirm");
    o.done(cx).await;
    assert!(o.calls(APPLY).is_empty());
    assert_eq!(o.query(cx), "different");
}

#[gpui::test]
async fn a_policy_change_during_the_final_bridges_read_cancels_save(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, loaded).await;
    o.review(cx).await;
    let first = std::sync::atomic::AtomicBool::new(true);
    o.fake.handle(READ, move |r| {
        let mut page = saved();
        page["ask"] = json!(!first.swap(false, std::sync::atomic::Ordering::SeqCst));
        Some((Response::ok(r.id, &page).ok()?, vec![]))
    });
    cx.simulate_keystrokes("tab enter");
    o.done(cx).await;
    assert_eq!(o.note(cx), Some(super::CHANGED));
    assert!(o.calls(APPLY).is_empty());
}

#[gpui::test]
async fn choosing_on_another_page_keeps_the_literal_ref(cx: &mut TestAppContext) {
    let (o,cx)=open(cx,|d|{
        let mut page=saved();
        for i in 1..=5 {
            page["scopes"].as_array_mut().unwrap().push(json!(format!("saved:team-{i}")));
        }
        answer(d,&page);
        declare(d, |b| {
            for i in 1..=5 {
                b["hello"]["scopes"].as_array_mut().unwrap().push(json!({
                    "id": format!("saved:team-{i}"), "label": "Same label", "kind":"saved search","interval_seconds":300
                }));
            }
        });
    }).await;
    o.done(cx).await;
    click(cx, "incident-edit");
    cx.simulate_resize(size(px(720.), px(600.)));
    cx.simulate_keystrokes("enter");
    click(cx, "incident-next");
    assert!(cx.debug_bounds("incident-choice-0").is_none());
    cx.simulate_keystrokes("enter");
    click(cx, "incident-review");
    o.done(cx).await;
    click(cx, "incident-confirm");
    o.done(cx).await;
    let sent = o.calls(APPLY);
    let config = &sent[0]["change"]["config"];
    assert_eq!(config["scope"], "saved:team-5");
    assert_eq!(config["subject"], "splunk:search:search/checkout-p95");
}

#[gpui::test]
async fn at_minimum_width_actions_leave_room_for_the_sender(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, loaded).await;
    o.done(cx).await;
    cx.simulate_resize(size(px(720.), px(600.)));
    cx.run_until_parked();
    let edit = cx.debug_bounds("incident-edit").unwrap();
    let summary = cx.debug_bounds("incident-summary").unwrap();
    assert!(
        edit.top() > summary.bottom() && summary.size.width >= px(310.),
        "{edit:?} {summary:?}"
    );
    assert!(cx.debug_bounds("incident-remove").unwrap().right() < px(720.));
    assert!(o.calls(APPLY).is_empty());
}
