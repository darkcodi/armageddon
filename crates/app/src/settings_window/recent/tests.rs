use crate::api::fake::FakeDaemon;
use crate::settings_window::tests::{live, rooted_live, until};
use gpui::TestAppContext;
const READ: &str = "bridges.recent";
const CHECK: &str = "bridges.check_action";

#[gpui::test]
async fn opening_a_bridge_asks_for_its_first_page_without_checking(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
    let store = live(dir.path(), cx);
    until(&store, cx, |s| s.has_bridges_snapshot()).await;
    let (_view, cx) = rooted_live("gitlab", cx).await;
    assert!(cx.debug_bounds("bridge-recent").is_some());
    assert!(fake.wait_for(READ, 1));
    assert!(!fake.received().iter().any(|r| r.method == CHECK));
}

use super::*;
use crate::settings_window::tests::click;
use armageddon_proto::local_api::{ApiError, ApiErrorCode, wire::Response};
use gpui::{VisualTestContext, px, size};
use serde_json::{Value, json};

fn data() -> Value {
    let mut f: Value = serde_json::from_str(include_str!(
        "../../../../../fixtures/local_api/methods/bridges.recent.json"
    ))
    .unwrap();
    f["response"]["result"].take()
}
struct Open {
    _dir: tempfile::TempDir,
    fake: FakeDaemon,
    store: Entity<Store>,
    view: Entity<SettingsWindow>,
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
    let (view, cx) = rooted_live("gitlab", cx).await;
    cx.simulate_resize(size(px(1440.), px(2800.)));
    let o = Open {
        _dir: dir,
        fake,
        store,
        view,
    };
    o.done(cx).await;
    (o, cx)
}
impl Open {
    async fn done(&self, cx: &mut VisualTestContext) {
        until(&self.view, cx, |v| {
            !v.recent.busy && (v.recent.loaded || v.recent.note.is_some())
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
    fn nav(&self, page: Page, cx: &mut VisualTestContext) {
        cx.update(|w, cx| self.view.update(cx, |v, cx| v.show(page, w, cx)));
        cx.run_until_parked();
    }
    fn hold(&self, cx: &mut VisualTestContext) -> Value {
        self.fake.silence(READ);
        click(cx, "recent-Check");
        assert!(self.fake.wait_for(READ, 2));
        let id = self
            .fake
            .received()
            .into_iter()
            .filter(|r| r.method == READ)
            .nth(1)
            .unwrap()
            .id;
        self.fake.speak(READ);
        json!({"id":id,"result":data()})
    }
    async fn reconnect(&self, cx: &mut VisualTestContext) {
        self.fake.hang_up();
        until(&self.store, cx, |s| !s.client().live()).await;
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(1));
        until(&self.store, cx, |s| s.has_bridges_snapshot()).await;
        self.done(cx).await;
    }
}

#[gpui::test]
async fn only_the_visible_unknown_can_be_checked_and_only_once(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, |_| {}).await;
    assert_eq!(o.calls(READ), [json!({"bridge":"gitlab","limit":5})]);
    o.view.read_with(cx, |v, _| {
        let rows = &v.recent.rows;
        assert_eq!(
            rows.iter()
                .map(|r| (r.who, r.outcome.as_str()))
                .collect::<Vec<_>>(),
            [
                ("Reviewer", "180 ms"),
                ("Coder", "Rate-limited"),
                ("You", "Sent"),
                ("You", "Unknown"),
                ("You", "Failed")
            ]
        );
        assert_eq!(rows[0].what, "Read src/client.rs at a41c9e2");
        assert_eq!(rows.iter().filter(|r| r.unknown().is_some()).count(), 1);
        assert_eq!(rows.iter().filter(|r| r.receipt.is_some()).count(), 1);
    });
    let response = o.hold(cx);
    click(cx, "recent-Check");
    o.fake.send(format!("{response}\n").as_bytes()).unwrap();
    o.done(cx).await;
    assert_eq!(o.calls(READ).len(), 2);
    assert_eq!(
        o.calls(CHECK),
        [json!({"bridge":"gitlab","idempotency_key":"act_01JFK000000000000000000044"})]
    );
    assert!(cx.debug_bounds("recent-Check").is_none());
    o.view.read_with(cx, |v, _| {
        let row = &v.recent.rows[3];
        assert_eq!(row.outcome, "Sent");
        assert!(row.receipt.is_some());
    });
    for r in o.fake.received() {
        if r.method.starts_with("bridges.")
            || r.method.starts_with("proposals.")
            || r.method.starts_with("requests.")
        {
            assert!(
                matches!(
                    r.method.as_str(),
                    READ | CHECK | "bridges.settings_get" | "bridges.coverage" | "bridges.list"
                ),
                "{}",
                r.method
            );
        }
    }
}

#[gpui::test]
async fn opaque_pages_replace_the_rows_and_keep_the_server_tie_order(cx: &mut TestAppContext) {
    let mut first = data();
    first["next"] = json!("opaque-token");
    let (o, cx) = open(cx, |d| {
        d.answer_with(READ, Response::ok(0, &first).unwrap())
    })
    .await;
    let mut older = data();
    let items = older["items"].as_array_mut().unwrap();
    items.truncate(2);
    items[1]["at"] = items[0]["at"].clone();
    o.fake.answer_with(READ, Response::ok(0, &older).unwrap());
    click(cx, "recent-Older");
    o.done(cx).await;
    o.view.read_with(cx, |v, _| {
        assert_eq!(v.recent.rows.len(), 2);
        assert_eq!(v.recent.rows[0].who, "You");
        assert_eq!(v.recent.rows[1].who, "Reviewer");
    });
    cx.update(|_, cx| o.view.update(cx, |v, cx| v.sync_recent(true, cx)));
    assert!(!o.view.read_with(cx, |v, _| v.recent.busy));
    o.fake.answer_with(READ, Response::ok(0, &first).unwrap());
    click(cx, "recent-Newest");
    o.done(cx).await;
    let start = json!({"bridge":"gitlab","limit":5});
    assert_eq!(
        o.calls(READ),
        [
            start.clone(),
            json!({"bridge":"gitlab","before":"opaque-token","limit":5}),
            start
        ]
    );
    assert_eq!(o.view.read_with(cx, |v, _| v.recent.rows.len()), 5);
    assert!(o.calls(CHECK).is_empty());
}

#[gpui::test]
async fn a_new_outcome_or_another_proposal_on_preflight_cancels_check(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, |_| {}).await;
    let mut new = data();
    new["items"][0]["call"]["proposal"] = new["items"][3]["call"]["proposal"].clone();
    o.fake.answer_with(READ, Response::ok(0, &new).unwrap());
    click(cx, "recent-Check");
    o.done(cx).await;
    assert!(o.view.read_with(cx, |v, _| v.recent.note.is_some()));
    new["items"][0]["call"]["status"] = json!("rejected");
    o.fake.answer_with(READ, Response::ok(0, &new).unwrap());
    click(cx, "recent-Check");
    o.done(cx).await;
    assert_eq!(
        o.view
            .read_with(cx, |v, _| v.recent.rows[3].outcome.clone()),
        "Rejected"
    );
    assert!(cx.debug_bounds("recent-Check").is_none());
    assert!(o.calls(CHECK).is_empty());
}

#[gpui::test]
async fn preflight_is_inert_after_leaving_and_returning(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, |_| {}).await;
    let response = o.hold(cx);
    o.nav(Page::General, cx);
    o.fake.send(format!("{response}\n").as_bytes()).unwrap();
    o.nav(Page::Bridge("gitlab".parse().unwrap()), cx);
    o.done(cx).await;
    assert_eq!(o.calls(READ).len(), 3);
    assert!(o.calls(CHECK).is_empty());
}

#[gpui::test]
async fn a_replacement_with_the_same_id_discards_a_held_preflight(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, |_| {}).await;
    let response = o.hold(cx);
    let mut b = o.store.read_with(cx, |s, _| {
        s.bridges()
            .iter()
            .find(|b| b.id.as_str() == "gitlab")
            .unwrap()
            .clone()
    });
    b.registered_at = "2026-12-15T11:23:00Z".parse().unwrap();
    let push = json!({"topic":"bridges","seq":413,"data":{"change":"changed","bridge":b}});
    o.fake
        .send(format!("{push}\n{response}\n").as_bytes())
        .unwrap();
    o.done(cx).await;
    assert_eq!(o.calls(READ).len(), 3);
    assert!(o.calls(CHECK).is_empty());
}

#[gpui::test]
async fn losing_operate_cannot_replay_a_check_after_reconnect(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, |d| d.silence(CHECK)).await;
    click(cx, "recent-Check");
    until(&o.view, cx, |v| !v.recent.checking.is_empty()).await;
    assert!(o.fake.wait_for(CHECK, 1));
    o.fake.set_hello(
        Response::ok(
            0,
            &json!({"daemon_version":"test","api_version":1,"capabilities":["read"]}),
        )
        .unwrap(),
    );
    o.reconnect(cx).await;
    assert!(cx.debug_bounds("recent-Check").is_none());
    assert!(
        o.view
            .read_with(cx, |v, _| v.recent.rows[3].unknown().is_some())
    );
    assert_eq!(o.calls(CHECK).len(), 1);
}

#[gpui::test]
async fn refused_unknown_and_wrong_key_never_replace_the_outcome(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, |d| {
        d.answer_with(
            CHECK,
            Response::error(0, ApiError::new(ApiErrorCode::Unavailable, "private")),
        )
    })
    .await;
    for reply in [None, Some(3), Some(0)] {
        if let Some(i) = reply {
            o.fake
                .answer_with(CHECK, Response::ok(0, &data()["items"][i]).unwrap());
        }
        click(cx, "recent-Check");
        o.done(cx).await;
        o.view.read_with(cx, |v, _| {
            assert!(v.recent.rows[3].unknown().is_some());
            assert_eq!(
                v.recent.note.unwrap().contains("still unknown"),
                reply == Some(0)
            );
        });
    }
    assert_eq!(o.calls(CHECK).len(), 3);
}

#[gpui::test]
async fn held_keys_do_not_check_and_keyboard_works_at_minimum_width(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, |_| {}).await;
    cx.simulate_resize(size(px(720.), px(600.)));
    cx.run_until_parked();
    let focus = o.view.read_with(cx, |v, _| {
        v.recent.focus.borrow()[&format!("Receipt/{}", v.recent.rows[2].key.id())].clone()
    });
    cx.update(|w, cx| w.focus(&focus, cx));
    cx.run_until_parked();
    cx.simulate_keystrokes("tab");
    for key in ["enter", "space"] {
        let keystroke = gpui::Keystroke::parse(key).unwrap();
        cx.simulate_event(gpui::KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: true,
            prefer_character_input: false,
        });
        cx.simulate_event(gpui::KeyUpEvent { keystroke });
        cx.run_until_parked();
    }
    assert!(!o.view.read_with(cx, |v, _| v.recent.busy));
    assert_eq!(o.calls(READ).len(), 1);
    let check = cx.debug_bounds("recent-Check").unwrap();
    assert!(check.right() < px(720.) && check.left() > px(320.));
    assert!(
        check.bottom() < px(600.) && check.top() > px(0.),
        "{check:?}"
    );
    let keystroke = gpui::Keystroke::parse("enter").unwrap();
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke });
    cx.run_until_parked();
    o.done(cx).await;
    assert_eq!(o.calls(CHECK).len(), 1);
}

#[gpui::test]
async fn a_tick_preserves_the_form_focus_and_scroll(cx: &mut TestAppContext) {
    use gpui::Focusable as _;
    let (o, cx) = open(cx, |_| {}).await;
    cx.simulate_resize(size(px(720.), px(600.)));
    let input = o.view.read_with(cx, |v, cx| {
        let form = v
            .forms
            .get(&"gitlab".parse::<armageddon_proto::BridgeId>().unwrap())
            .unwrap()
            .read(cx);
        (0..10).find_map(|i| form.text_of(i)).unwrap().clone()
    });
    cx.update(|w, cx| {
        input.update(cx, |i, cx| i.set_value("unsaved", w, cx));
        w.focus(&input.focus_handle(cx), cx);
    });
    cx.run_until_parked();
    let offset = o.view.read_with(cx, |v, _| v.page_scroll.offset());
    let mut changed = data();
    changed["items"][0]["call"]["status"] = json!("pending");
    o.fake.answer_with(READ, Response::ok(0, &changed).unwrap());
    cx.update(|_, cx| o.view.update(cx, |v, cx| v.sync_recent(true, cx)));
    o.done(cx).await;
    o.view.read_with(cx, |v, _| {
        assert_eq!(v.page_scroll.offset(), offset);
        assert_eq!(v.recent.rows[3].outcome, "Pending");
    });
    cx.update(|w, cx| {
        assert!(input.focus_handle(cx).is_focused(w));
        assert_eq!(input.read(cx).value().as_ref(), "unsaved");
    });
    assert!(o.calls(CHECK).is_empty());
}

#[gpui::test]
async fn rows_keep_the_asker_and_skip_content_errors_and_unsafe_links(cx: &mut TestAppContext) {
    let mut page = data();
    let items = &mut page["items"];
    items[0]["by"] = json!({"by":"policy"});
    items[1]["by"] = json!({"by":"daemon"});
    items[1]["call"]["params"]["path"] = json!(format!("p\n\u{202e}{}", "界".repeat(500)));
    items[2]["call"]["params"]["ref"] = json!("armb_sensitive");
    items[3]["call"]["receipt"]["url"] = json!("file:///etc/passwd");
    items[4]["call"]["error"]["message"] = json!("private");
    let (o, cx) = open(cx, |d| d.answer_with(READ, Response::ok(0, &page).unwrap())).await;
    o.view.read_with(cx, |v, _| {
        let r = &v.recent.rows;
        assert_eq!(r[0].who, "Daemon");
        assert_eq!(r[3].who, "Autonomy");
        assert!(r[0].what.chars().count() <= 160 && !r[0].what.contains(['\n', '\u{202e}']));
        assert!(r[2].receipt.is_none());
        for secret in ["private", "armb_sensitive", "passwd", "64 matches"] {
            assert!(!format!("{r:?}").contains(secret));
        }
    });
}

#[gpui::test]
async fn the_pipeline_number_and_reply_are_visible_without_payload_text(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, |_| {}).await;
    o.view.read_with(cx, |v, _| {
        let rows = &v.recent.rows;
        assert_eq!(rows[1].what, "Pipeline status for pay/api#5520");
        assert_eq!(rows[1].detail, None);
        assert_eq!(rows[4].what, "Reply in pay/api!118");
    });
}

#[gpui::test]
async fn a_late_success_cannot_settle_a_reopened_page(cx: &mut TestAppContext) {
    let (o, cx) = open(cx, |d| d.silence(CHECK)).await;
    click(cx, "recent-Check");
    until(&o.view, cx, |v| !v.recent.checking.is_empty()).await;
    assert!(o.fake.wait_for(CHECK, 1));
    let id = o
        .fake
        .received()
        .into_iter()
        .find(|r| r.method == CHECK)
        .unwrap()
        .id;
    o.nav(Page::General, cx);
    o.nav(Page::Bridge("gitlab".parse().unwrap()), cx);
    o.done(cx).await;
    assert!(cx.debug_bounds("recent-Check").is_none());
    let mut result = data()["items"][0].take();
    result["call"]["status"] = json!("succeeded");
    let response = json!({"id":id,"result":result});
    o.fake.send(format!("{response}\n").as_bytes()).unwrap();
    until(&o.view, cx, |v| v.recent.checking.is_empty()).await;
    assert!(
        o.view
            .read_with(cx, |v, _| v.recent.rows[3].unknown().is_some())
    );
    assert_eq!(o.calls(CHECK).len(), 1);
}

#[gpui::test]
async fn full_dates_stay_on_one_line_on_both_pages(cx: &mut TestAppContext) {
    let mut first = data();
    for item in first["items"].as_array_mut().unwrap() {
        item["at"] = json!("2025-12-15T12:00:00Z");
    }
    let mut older = first["items"].as_array_mut().unwrap().pop().unwrap();
    older["at"] = json!("2025-12-14T12:00:00Z");
    first["next"] = json!("older");
    let (o, cx) = open(cx, |d| {
        d.answer_with(READ, Response::ok(0, &first).unwrap())
    })
    .await;
    let check_date = |cx: &mut VisualTestContext| {
        for (width, height) in [(1440., 900.), (720., 600.)] {
            cx.simulate_resize(size(px(width), px(height)));
            cx.run_until_parked();
            let date = cx.debug_bounds("recent-time-0").unwrap();
            assert_eq!(
                date.size.height,
                px(crate::ui::line_height(12.)),
                "{date:?}"
            );
            assert!(
                date.size.width >= px(80.) && date.right() <= px(width),
                "{date:?}"
            );
            if let Some(button) = cx.debug_bounds("recent-Check") {
                assert!(date.right() < button.left() || button.bottom() < date.top());
            }
        }
    };
    check_date(cx);
    o.fake
        .answer_with(READ, Response::ok(0, &json!({"items":[older]})).unwrap());
    click(cx, "recent-Older");
    o.done(cx).await;
    assert!(cx.debug_bounds("recent-Newest").is_some());
    check_date(cx);
}
