use crate::api::fake::FakeDaemon;
use crate::settings_window::{
    Page as Nav,
    tests::{has_dialog, live, rooted, until},
};
use gpui::TestAppContext;

const GET: &str = "autonomy.get";
const LIST: &str = "bridges.list";
const APPLY: &str = "autonomy.apply";
const NORMAL: &str = "Ask is the default. Auto and Countdown can send without asking again.";
const REVIEW: &str = "The previous sender couldn’t be verified. Review each affected rule and apply the level you want to keep.";

#[gpui::test]
async fn legacy_reads_are_bracketed_and_never_offer_writes(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
    let store = live(dir.path(), cx);
    until(&store, cx, |s| s.has_bridges_snapshot()).await;
    let (view, cx) = rooted(Nav::Autonomy, cx);
    assert!(cx.debug_bounds("autonomy-page").is_some());
    let page = view.read_with(cx, |v, _| v.autonomy.clone()).unwrap();
    until(&page, cx, |p| p.snapshot.is_some() || p.error.is_some()).await;
    assert!(!fake.received().iter().any(|r| r.method == APPLY));
    let calls: Vec<_> = fake
        .received()
        .into_iter()
        .map(|r| r.method)
        .filter(|m| m.starts_with("autonomy.") || m == LIST)
        .collect();
    assert_eq!(calls, [GET, LIST, GET]);
    assert!(cx.debug_bounds("level-0").is_none());
}

use super::*;
use crate::settings_window::{SettingsWindow, tests::click};
use armageddon_proto::local_api::{ApiError, wire::Response};
use gpui::{VisualTestContext, px, size};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

fn data() -> Value {
    let mut fixture: Value = serde_json::from_str(include_str!(
        "../../../../../fixtures/local_api/methods/autonomy.get.json"
    ))
    .unwrap();
    let mut rules = fixture["response"]["result"].take();
    rules["revision"] = json!("old");
    rules
}

fn bridges() -> Value {
    let mut fixture: Value = serde_json::from_str(include_str!(
        "../../../../../fixtures/local_api/methods/bridges.list.json"
    ))
    .unwrap();
    fixture["response"]["result"].take()
}

fn declare(fake: &FakeDaemon, list: Value) {
    fake.answer_with(LIST, Response::ok(0, &list).unwrap());
    fake.handle("subscribe", move |r| {
        if r.params["topic"] != "bridges" {
            return None;
        }
        Some((
            Response::ok(
                r.id,
                &json!({"topic":"bridges","seq":412,"snapshot":list["bridges"]}),
            )
            .ok()?,
            vec![],
        ))
    });
}

struct Open {
    _dir: tempfile::TempDir,
    fake: FakeDaemon,
    page: Entity<Page>,
    view: Entity<SettingsWindow>,
    store: Entity<Store>,
    rules: Arc<Mutex<Value>>,
}
async fn open(
    cx: &mut TestAppContext,
    mut initial: Value,
    configure: impl FnOnce(&FakeDaemon),
) -> (Open, &mut VisualTestContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
    initial["revision"] = json!("old");
    let rules = Arc::new(Mutex::new(initial));
    let get = rules.clone();
    fake.handle(GET, move |r| {
        Some((Response::ok(r.id, &*get.lock().unwrap()).ok()?, vec![]))
    });
    fake.answer_with(
        APPLY,
        Response::error(0, ApiError::new(ApiErrorCode::Conflict, "conflict")),
    );
    configure(&fake);
    let store = live(dir.path(), cx);
    until(&store, cx, |s| {
        s.has_bridges_snapshot() && !s.bridges().is_empty()
    })
    .await;
    let (view, cx) = rooted(Nav::Autonomy, cx);
    let page = view.read_with(cx, |v, _| v.autonomy.clone()).unwrap();
    until(&page, cx, |p| p.snapshot.is_some() || p.error.is_some()).await;
    assert!(page.read_with(cx, |p, _| p.error.is_none()));
    cx.simulate_resize(size(px(1440.), px(1200.)));
    cx.run_until_parked();
    (
        Open {
            _dir: dir,
            fake,
            page,
            view,
            store,
            rules,
        },
        cx,
    )
}

impl Open {
    fn writes(&self) -> Vec<Value> {
        self.fake
            .received()
            .into_iter()
            .filter(|r| r.method.starts_with("autonomy.") && r.method != GET)
            .map(|r| {
                assert_eq!(r.method, APPLY);
                r.params
            })
            .collect()
    }
    async fn done(&self, cx: &mut VisualTestContext) {
        until(&self.page, cx, |p| p.pending == Pending::Idle).await;
        cx.run_until_parked();
    }
    fn nav(&self, page: Nav, cx: &mut VisualTestContext) {
        cx.update(|w, cx| self.view.update(cx, |v, cx| v.show(page, w, cx)));
        cx.run_until_parked();
    }
    fn seconds(&self, value: &str, cx: &mut VisualTestContext) {
        let input = self.page.read_with(cx, |p, _| p.input.clone().unwrap());
        cx.update(|w, cx| input.update(cx, |i, cx| i.set_value(value, w, cx)));
        cx.run_until_parked();
    }
}
fn auto(cx: &mut VisualTestContext) {
    click(cx, "level-0");
    click(cx, "choose-Auto");
    click(cx, "apply");
    assert!(cx.debug_bounds("dialog-body").is_some());
}

#[gpui::test]
async fn the_intro_explains_automatic_sending_before_and_after_confirming_auto(
    cx: &mut TestAppContext,
) {
    let (o, cx) = open(cx, data(), |_| {}).await;
    assert!(cx.debug_bounds(NORMAL).is_some());
    let rules = o.rules.clone();
    o.fake.handle(APPLY, move |r| {
        let mut a = rules.lock().unwrap();
        a["revision"] = json!("next");
        a["kinds"][0]["level"] = json!("auto");
        Some((Response::ok(r.id, &*a).ok()?, vec![]))
    });
    auto(cx);
    cx.simulate_keystrokes("tab enter");
    o.done(cx).await;
    let writes = o.writes();
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0]["change"]["level"], "auto");
    assert_eq!(writes[0]["change"]["confirmed"], true);
    assert_eq!(
        o.page
            .read_with(cx, |p, _| p.snapshot.as_ref().unwrap().rules.kinds[0].level),
        Level::Auto
    );
    assert!(cx.debug_bounds(NORMAL).is_some());
}

#[gpui::test]
async fn auto_cancel_first_then_exactly_one_confirmation(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, data(), |_| {}).await;
    auto(cx);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(cx.debug_bounds("dialog-body").is_none());
    click(cx, "apply");
    click(cx, "dialog-cancel");
    click(cx, "apply");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(o.writes().is_empty());
    click(cx, "apply");
    cx.simulate_keystrokes("tab enter");
    cx.run_until_parked();
    o.done(cx).await;
    assert_eq!(
        o.writes(),
        [
            json!({"revision":"old","change":{"op":"set","bridge":"slack","kind":"message.reply","level":"auto","confirmed":true}})
        ]
    );
    assert!(o.page.read_with(cx, |p, _| p.error == Some(CHANGED)));
    assert!(cx.debug_bounds("level-0").is_none());
    click(cx, "reload");
    o.done(cx).await;
    assert!(cx.debug_bounds("level-0").is_some());
    assert_eq!(o.writes().len(), 1);
}

#[gpui::test]
async fn removal_is_always_deliberate_but_only_auto_sets_confirmed(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, data(), |_| {}).await;
    for risk in [false, true] {
        click(cx, "remove-0");
        click(cx, "dialog-cancel");
        assert_eq!(o.writes().len(), usize::from(risk));
        click(cx, "remove-0");
        click(cx, "dialog-action");
        o.done(cx).await;
        let mut change =
            json!({"op":"remove","bridge":"slack","kind":"message.reply","scope":"channel:C0123"});
        if risk {
            change["confirmed"] = json!(true);
        }
        assert_eq!(
            o.writes().last(),
            Some(&json!({"revision":if risk{"new"}else{"old"},"change":change}))
        );
        {
            let mut a = o.rules.lock().unwrap();
            a["revision"] = json!("new");
            a["kinds"][0]["level"] = json!("auto");
        }
        click(cx, "reload");
        o.done(cx).await;
    }
}

#[gpui::test]
async fn add_only_a_declared_unused_scope_and_update_the_exact_override(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, data(), |_| {}).await;
    click(cx, "add-override");
    click(cx, "pick-0");
    click(cx, "pick-0");
    assert!(o.page.read_with(cx, |p, _| matches!(
        p.editor,
        Some(Editor::Level(_, Level::Ask))
    )));
    click(cx, "apply");
    o.done(cx).await;
    let first = json!({"revision":"old","change":{"op":"set","bridge":"slack","kind":"message.reply","scope":"channel:C0456","level":"ask"}});
    assert_eq!(o.writes(), std::slice::from_ref(&first));
    click(cx, "reload");
    o.done(cx).await;
    click(cx, "override-0");
    click(cx, "choose-Never");
    click(cx, "apply");
    o.done(cx).await;
    assert_eq!(
        o.writes(),
        [
            first,
            json!({"revision":"old","change":{"op":"set","bridge":"slack","kind":"message.reply","scope":"channel:C0123","level":"never"}})
        ]
    );
}

#[gpui::test]
async fn countdown_is_strict_and_a_success_reads_the_next_revision(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, data(), |_| {}).await;
    click(cx, "level-1");
    click(cx, "choose-Countdown");
    for bad in ["", "0", "-1", "+1", "1.0", "3601", " 12", "999999999999"] {
        o.seconds(bad, cx);
        assert!(cx.debug_bounds("apply").is_none(), "{bad}");
    }
    for good in ["1", "3600"] {
        o.seconds(good, cx);
        assert!(cx.debug_bounds("apply").is_some());
    }
    let rules = o.rules.clone();
    o.fake.handle(APPLY, move |r| {
        let mut a = rules.lock().unwrap();
        a["revision"] = json!("new");
        a["kinds"][1]["level"] = json!("countdown");
        a["kinds"][1]["seconds"] = json!(3600);
        Some((Response::ok(r.id, &*a).ok()?, vec![]))
    });
    click(cx, "apply");
    o.done(cx).await;
    assert_eq!(
        o.writes(),
        [
            json!({"revision":"old","change":{"op":"set","bridge":"slack","kind":"message.send","level":"countdown","seconds":3600}})
        ]
    );
    assert!(o.page.read_with(cx, |p, _| {
        p.snapshot
            .as_ref()
            .unwrap()
            .rules
            .revision
            .as_ref()
            .unwrap()
            .as_str()
            == "new"
    }));
}

#[gpui::test]
async fn no_decide_no_edits(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, data(), |d| {
        d.set_hello(
            Response::ok(
                0,
                &json!({"daemon_version":"test","api_version":1,"capabilities":["read","operate"]}),
            )
            .unwrap(),
        )
    })
    .await;
    for id in ["level-0", "remove-0", "add-override"] {
        assert!(cx.debug_bounds(id).is_none());
    }
    assert!(o.writes().is_empty());
}

#[gpui::test]
async fn a_missing_method_never_falls_back_or_rearms_on_the_same_socket(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, data(), |d| {
        d.answer_with(
            APPLY,
            Response::error(0, ApiError::new(ApiErrorCode::UnknownMethod, "old")),
        )
    })
    .await;
    auto(cx);
    click(cx, "dialog-action");
    o.done(cx).await;
    o.nav(Nav::General, cx);
    o.nav(Nav::Autonomy, cx);
    o.done(cx).await;
    assert_eq!(o.writes().len(), 1);
    assert!(cx.debug_bounds("level-0").is_none());
}

#[gpui::test]
async fn matching_facts_after_a_replacement_still_require_a_new_decision(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, data(), |_| {}).await;
    auto(cx);
    o.rules.lock().unwrap()["revision"] = json!("replacement");
    click(cx, "dialog-action");
    o.done(cx).await;
    assert!(o.writes().is_empty());
    assert!(cx.debug_bounds("reload").is_some());
    click(cx, "reload");
    o.done(cx).await;
    auto(cx);
    let mut list = bridges();
    list["bridges"][0]["hello"]["account"]["id"] = json!("different");
    o.fake.answer_with(LIST, Response::ok(0, &list).unwrap());
    click(cx, "dialog-action");
    o.done(cx).await;
    assert!(o.writes().is_empty());
}

#[gpui::test]
async fn live_label_change_closes_the_dialog_and_discards_the_editor(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, data(), |_| {}).await;
    auto(cx);
    assert!(has_dialog(cx));
    let mut b = bridges()["bridges"][0].take();
    b["hello"]["action_kinds"][0]["label"] = json!("New meaning");
    let mut list = bridges();
    list["bridges"][0] = b.clone();
    o.fake.answer_with(LIST, Response::ok(0, &list).unwrap());
    let push = json!({"topic":"bridges","seq":413,"data":{"change":"changed","bridge":b}});
    o.fake.send(format!("{push}\n").as_bytes()).unwrap();
    until(&o.page, cx, |p| !p.confirming).await;
    o.done(cx).await;
    // The closing frame can still have debug bounds after the socket update.
    assert!(!has_dialog(cx));
    o.page.read_with(cx, |p, _| {
        assert!(p.editor.is_none());
        let s = p.snapshot.as_ref().unwrap();
        assert_eq!(
            s.names(&Target::base(&s.rules.kinds[0])).title,
            "New meaning"
        );
    });
    assert!(o.writes().is_empty());
}

#[gpui::test]
async fn disconnect_while_saving_reports_uncertainty_and_does_not_repeat(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, data(), |d| d.silence(APPLY)).await;
    auto(cx);
    click(cx, "dialog-action");
    until(&o.page, cx, |p| p.pending == Pending::Write).await;
    assert!(o.fake.wait_for(APPLY, 1));
    assert!(cx.debug_bounds("apply").is_none());
    o.fake.hang_up();
    until(&o.store, cx, |s| !s.client().live()).await;
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    until(&o.store, cx, |s| s.has_bridges_snapshot()).await;
    o.done(cx).await;
    assert_eq!(o.writes().len(), 1);
    assert!(o.page.read_with(cx, |p, _| p.error == Some(UNKNOWN)));
    assert!(cx.debug_bounds("level-0").is_none());
}

#[gpui::test]
async fn held_preflight_is_inert_after_leaving_and_returning(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, data(), |_| {}).await;
    o.fake.handle(GET, |_| None);
    o.fake.silence(GET);
    auto(cx);
    click(cx, "dialog-action");
    assert!(o.fake.wait_for(GET, 3));
    let id = o
        .fake
        .received()
        .into_iter()
        .rev()
        .find(|r| r.method == GET)
        .unwrap()
        .id;
    o.nav(Nav::Attention, cx);
    o.fake.speak(GET);
    o.fake.answer_with(GET, Response::ok(0, &data()).unwrap());
    o.nav(Nav::Autonomy, cx);
    o.done(cx).await;
    let response = json!({"id":id,"result":data()});
    o.fake.send(format!("{response}\n").as_bytes()).unwrap();
    o.nav(Nav::General, cx);
    o.nav(Nav::Autonomy, cx);
    o.done(cx).await;
    assert!(o.writes().is_empty());
    assert!(cx.debug_bounds("dialog-body").is_none());
}

fn key(cx: &mut VisualTestContext, key: &'static str, held: bool) {
    let keystroke = gpui::Keystroke::parse(key).unwrap();
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: held,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke });
    cx.run_until_parked();
}
#[gpui::test]
async fn a_repeat_cannot_confirm_auto(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, data(), |_| {}).await;
    auto(cx);
    cx.simulate_keystrokes("tab");
    key(cx, "enter", true);
    key(cx, "space", true);
    assert!(cx.debug_bounds("dialog-body").is_some());
    assert!(o.writes().is_empty());
}

#[gpui::test]
async fn keyboard_selects_and_saves_at_minimum_width(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, data(), |_| {}).await;
    cx.simulate_resize(size(px(720.), px(600.)));
    o.nav(Nav::Autonomy, cx);
    cx.simulate_keystrokes("tab tab tab tab tab tab tab");
    key(cx, "enter", false);
    cx.simulate_keystrokes("tab tab tab tab");
    key(cx, "space", false);
    cx.simulate_keystrokes("tab tab");
    key(cx, "enter", true);
    assert!(cx.debug_bounds("apply").is_some());
    key(cx, "enter", false);
    o.done(cx).await;
    assert_eq!(
        o.writes(),
        [
            json!({"revision":"old","change":{"op":"set","bridge":"slack","kind":"message.reply","level":"never"}})
        ]
    );
}

#[gpui::test]
async fn duplicate_names_keep_ids_and_vendor_scopes_only_allow_removal(cx: &mut TestAppContext) {
    let mut b = bridges();
    b["bridges"][1]["name"] = json!("Slack");
    b["bridges"][0]["hello"]["action_kinds"][0]["label"] = json!("New\nlabel");
    b["bridges"][0]["hello"]["scopes"][1]["label"] = json!("#team-payments");
    b["bridges"][0]["hello"]["action_kinds"]
        .as_array_mut()
        .unwrap()
        .push(json!({"kind":"x.slack.custom","label":"Custom"}));
    let mut a = data();
    a["kinds"]
        .as_array_mut()
        .unwrap()
        .push(json!({"bridge":"slack","kind":"x.slack.custom","level":"ask"}));
    a["overrides"]
        .as_array_mut()
        .unwrap()
        .push(json!({"bridge":"slack","kind":"x.slack.custom","level":"never","scope":"dms"}));
    let (o, cx) = open(cx, a, |d| declare(d, b)).await;
    assert!(cx.debug_bounds("override-1").is_none());
    assert!(cx.debug_bounds("remove-1").is_some());
    o.page.read_with(cx, |p, _| {
        let s = p.snapshot.as_ref().unwrap();
        let vendor = Target::base(&s.rules.kinds[6]);
        assert!(s.unused(&vendor).next().is_none());
        let t = Target::scoped(&s.rules.overrides[0]);
        let names = s.names(&t);
        for part in [
            "slack",
            "message.reply",
            "channel:C0123",
            "U0ZZZ",
            "New\\u{a}label",
        ] {
            assert!(names.identity.contains(part));
        }
        assert!(names.subtitle.contains("channel:C0123"));
    });
}

fn bridge_rows() -> Vec<Bridge> {
    serde_json::from_value(bridges()["bridges"].take()).unwrap()
}

#[test]
fn bridge_list_order_is_not_registration_identity() {
    let rows = bridge_rows();
    let mut other = rows.clone();
    other.rotate_left(1);
    assert!(same_bridges(&rows, &other));
    other[1] = other[0].clone();
    assert!(!same_bridges(&rows, &other));
    assert!(!same_bridges(&other, &other));
}

#[test]
fn disabling_with_an_identical_hello_invalidates_a_choice_but_health_does_not() {
    let rows = bridge_rows();
    let mut other = rows.clone();
    other[0].coverage.fresh += 1;
    other[0].last_seen_at = None;
    other[0].status = other[1].status.clone();
    assert!(same_bridges(&rows, &other));
    other[0].enabled = !other[0].enabled;
    assert!(!same_bridges(&rows, &other));
}

#[gpui::test]
async fn refused_and_unexpected_results_never_replay_the_choice(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, data(), |_| {}).await;
    for (index, response) in [
        Response::error(0, ApiError::new(ApiErrorCode::InvalidParams, "refused")),
        Response::ok(0, &data()).unwrap(),
        Response::ok(0, &json!({})).unwrap(),
    ]
    .into_iter()
    .enumerate()
    {
        o.fake.answer_with(APPLY, response);
        click(cx, "level-0");
        click(cx, "choose-Never");
        click(cx, "apply");
        o.done(cx).await;
        assert!(
            o.page
                .read_with(cx, |p, _| p.error.is_some() && p.editor.is_none())
        );
        assert!(cx.debug_bounds("level-0").is_none());
        click(cx, "reload");
        o.done(cx).await;
        assert_eq!(o.writes().len(), index + 1);
    }
}

#[gpui::test]
async fn inconsistent_bracket_and_stale_scope_cannot_change_a_rule(cx: &mut TestAppContext) {
    let mut a = data();
    a["overrides"][0]["scope"] = json!("retired");
    let (o, cx) = open(cx, a, |_| {}).await;
    assert!(cx.debug_bounds("override-0").is_none());
    assert!(cx.debug_bounds("remove-0").is_some());
    let rules = o.rules.clone();
    o.fake.handle(LIST, move |_| {
        rules.lock().unwrap()["revision"] = json!("other");
        None
    });
    click(cx, "remove-0");
    click(cx, "dialog-action");
    o.done(cx).await;
    assert!(o.writes().is_empty());
    assert!(o.page.read_with(cx, |p, _| p.error == Some(CHANGED)));
}

#[gpui::test]
async fn a_scoped_auto_names_only_the_selected_scope(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, data(), |_| {}).await;
    click(cx, "override-0");
    click(cx, "choose-Auto");
    click(cx, "apply");
    click(cx, "dialog-action");
    o.done(cx).await;
    assert_eq!(
        o.writes(),
        [
            json!({"revision":"old","change":{"op":"set","scope":"channel:C0123","bridge":"slack","kind":"message.reply","level":"auto","confirmed":true}})
        ]
    );
}

fn upgrade() -> Value {
    let mut a = data();
    a["kinds"][0]["previous_level"] = json!({"level":"auto"});
    a["overrides"] = json!([
        {"bridge":"slack","kind":"message.reply","scope":"channel:C0456","level":"never"},
        {"bridge":"slack","kind":"message.reply","scope":"channel:C0123","level":"never",
        "previous_level":{"level":"countdown","seconds":137}}
    ]);
    a
}

#[gpui::test]
async fn apply_can_keep_ask_and_then_never_only_on_the_reviewed_rules(cx: &mut TestAppContext) {
    let mut list = bridges();
    list["bridges"][0]["hello"]["scopes"][1]["label"] = json!("#team-payments");
    let (o, cx) = open(cx, upgrade(), |d| declare(d, list)).await;
    assert!(cx.debug_bounds(REVIEW).is_some());
    assert!(cx.debug_bounds("history-level-0").is_some());
    assert!(cx.debug_bounds("history-override-1").is_some());
    assert!(cx.debug_bounds("history-override-0").is_none());
    click(cx, "override-0");
    assert!(cx.debug_bounds("apply").is_none());
    click(cx, "level-0");
    assert!(o.page.read_with(cx, |p, _| matches!(
        p.editor,
        Some(Editor::Level(_, Level::Ask))
    )));
    assert!(o.writes().is_empty());
    let rules = o.rules.clone();
    o.fake.handle(APPLY, move |r| {
        let mut a = rules.lock().unwrap();
        let (name, i, revision) = if r.params["change"]["scope"].is_null() {
            ("kinds", 0, "next")
        } else {
            ("overrides", 1, "last")
        };
        a[name][i].as_object_mut()?.remove("previous_level");
        a["revision"] = json!(revision);
        Some((Response::ok(r.id, &*a).ok()?, vec![]))
    });
    click(cx, "apply");
    o.done(cx).await;
    assert!(cx.debug_bounds("history-level-0").is_none());
    assert!(cx.debug_bounds("history-override-1").is_some());
    assert!(cx.debug_bounds(REVIEW).is_some());
    click(cx, "level-0");
    assert!(cx.debug_bounds("apply").is_none());
    click(cx, "override-1");
    assert!(o.page.read_with(cx, |p, _| matches!(
        p.editor,
        Some(Editor::Level(_, Level::Never))
    )));
    click(cx, "apply");
    o.done(cx).await;
    assert!(cx.debug_bounds("history-override-1").is_none());
    assert!(cx.debug_bounds(REVIEW).is_none());
    assert!(cx.debug_bounds(NORMAL).is_some());
    assert_eq!(
        o.writes(),
        [
            json!({"revision":"old","change":{"op":"set","bridge":"slack","kind":"message.reply","level":"ask"}}),
            json!({"revision":"next","change":{"op":"set","bridge":"slack","kind":"message.reply","scope":"channel:C0123","level":"never"}})
        ]
    );
}

#[gpui::test]
async fn previous_countdown_needs_an_explicit_choice_and_keeps_exact_seconds(
    cx: &mut TestAppContext,
) {
    let (o, cx) = open(cx, upgrade(), |_| {}).await;
    click(cx, "override-1");
    assert!(cx.debug_bounds("seconds").is_none());
    click(cx, "choose-Countdown");
    assert!(o.writes().is_empty());
    click(cx, "apply");
    o.done(cx).await;
    assert_eq!(
        o.writes(),
        [
            json!({"revision":"old","change":{"op":"set","bridge":"slack","kind":"message.reply","scope":"channel:C0123","level":"countdown","seconds":137}})
        ]
    );
    assert!(o.page.read_with(cx, |p, _| p.error == Some(CHANGED)));
    click(cx, "reload");
    o.done(cx).await;
    assert_eq!(o.writes().len(), 1);
}

#[gpui::test]
async fn previous_auto_requires_fresh_consent_and_never_repeats(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, upgrade(), |_| {}).await;
    auto(cx);
    key(cx, "enter", false);
    assert!(!has_dialog(cx));
    assert!(o.writes().is_empty());
    click(cx, "apply");
    cx.simulate_keystrokes("tab");
    key(cx, "enter", false);
    key(cx, "enter", true);
    o.done(cx).await;
    key(cx, "enter", true);
    assert_eq!(
        o.writes(),
        [
            json!({"revision":"old","change":{"op":"set","bridge":"slack","kind":"message.reply","level":"auto","confirmed":true}})
        ]
    );
}

#[gpui::test]
async fn changed_history_or_scope_label_invalidates_a_review(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, upgrade(), |_| {}).await;
    auto(cx);
    o.rules.lock().unwrap()["kinds"][0]["previous_level"] =
        json!({"level":"countdown","seconds":12});
    click(cx, "dialog-action");
    o.done(cx).await;
    assert!(o.writes().is_empty());
    click(cx, "reload");
    o.done(cx).await;
    click(cx, "override-1");
    let mut list = bridges();
    list["bridges"][0]["hello"]["scopes"][0]["label"] = json!("Changed");
    o.fake.answer_with(LIST, Response::ok(0, &list).unwrap());
    click(cx, "apply");
    o.done(cx).await;
    assert!(o.writes().is_empty());
    assert!(o.page.read_with(cx, |p, _| p.error == Some(CHANGED)));
}

#[gpui::test]
async fn clearing_history_for_another_scope_is_not_success(cx: &mut TestAppContext) {
    let mut initial = upgrade();
    initial["overrides"][0]["previous_level"] = json!({"level":"auto"});
    let (o, cx) = open(cx, initial, |_| {}).await;
    let mut result = upgrade();
    result["revision"] = json!("rotated");
    o.fake.answer_with(APPLY, Response::ok(0, &result).unwrap());
    click(cx, "override-1");
    click(cx, "apply");
    o.done(cx).await;
    assert!(o.page.read_with(cx, |p, _| p.error == Some(UNKNOWN)));
    assert_eq!(o.writes().len(), 1);
}

#[gpui::test]
async fn missing_sources_leave_history_visible_without_a_grant(cx: &mut TestAppContext) {
    let mut a = upgrade();
    a["kinds"] = json!([]);
    a["overrides"][1]["scope"] = json!("expired");
    let (o, cx) = open(cx, a, |_| {}).await;
    assert!(cx.debug_bounds("history-override-1").is_some());
    assert!(cx.debug_bounds("override-1").is_none());
    assert!(cx.debug_bounds("remove-1").is_none());
    assert!(o.writes().is_empty());
}

#[gpui::test]
async fn an_expired_scope_can_only_be_removed_and_history_does_not_authorize_auto(
    cx: &mut TestAppContext,
) {
    let mut a = upgrade();
    a["overrides"][1]["scope"] = json!("expired");
    let (o, cx) = open(cx, a, |_| {}).await;
    assert!(cx.debug_bounds("history-override-1").is_some());
    assert!(cx.debug_bounds("override-1").is_none());
    click(cx, "remove-1");
    assert!(o.writes().is_empty());
    click(cx, "dialog-action");
    o.done(cx).await;
    assert_eq!(
        o.writes(),
        [
            json!({"revision":"old","change":{"op":"remove","bridge":"slack","kind":"message.reply","scope":"expired"}})
        ]
    );
}

/// git.push, the daemon's own action, is listed for a bridge with a local fix project. It stands
/// with its bridge though no hello declares it, and offers only Ask and Never.
#[gpui::test]
async fn a_push_row_offers_only_ask_and_never(cx: &mut TestAppContext) {
    let mut rules = data();
    rules["kinds"] = json!([{"bridge":"gitlab","kind":"git.push","level":"ask"}]);
    rules["overrides"] = json!([]);
    let (o, cx) = open(cx, rules, |_| {}).await;
    let names = o.page.read_with(cx, |p, _| {
        let s = p.snapshot.as_ref().unwrap();
        let t = Target::base(&s.rules.kinds[0]);
        assert!(s.declared(&t));
        assert!(!s.can_apply(&t, Level::Auto));
        assert!(!s.can_apply(&t, Level::Countdown { seconds: 30 }));
        assert!(s.can_apply(&t, Level::Never));
        s.names(&t)
    });
    assert_eq!(names.title, "Push a fix");
    assert_eq!(names.subtitle, "GitLab");
    click(cx, "level-0");
    for (choice, shown) in [
        ("choose-Ask", true),
        ("choose-Never", true),
        ("choose-Countdown", false),
        ("choose-Auto", false),
    ] {
        assert_eq!(cx.debug_bounds(choice).is_some(), shown, "{choice}");
    }
    click(cx, "choose-Never");
    click(cx, "apply");
    o.done(cx).await;
    assert_eq!(
        o.writes(),
        [
            json!({"revision":"old","change":{"op":"set","bridge":"gitlab","kind":"git.push","level":"never"}})
        ]
    );
}
