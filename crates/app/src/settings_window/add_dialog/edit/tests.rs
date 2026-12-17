use super::*;
use crate::{
    api::fake::FakeDaemon,
    settings_window::{
        secret_input::paste_tests,
        tests::{click, has_dialog, id, live, rooted, until},
    },
};
use armageddon_proto::local_api::{ApiError, wire::Response};
use gpui::{TestAppContext, VisualTestContext, size};
use serde_json::{Value, json};

const GET: &str = "autonomy.get";
const READ: &str = "bridges.get";
const WRITE: &str = "bridges.edit_connection";
struct Open {
    fake: FakeDaemon,
    _dir: tempfile::TempDir,
    store: Entity<Store>,
    view: Entity<SettingsWindow>,
    bridge: Value,
}

fn revision(r: &str) -> Value {
    json!({"revision":r,"kinds":[],"overrides":[]})
}

fn command() -> Value {
    json!({"mode":"command","program":"~/bin/test bridge  ","args":["--path","  a b ","","one\ntwo"],
    "cwd":"~/work space ","env":[{"name":"PUBLIC","value":"  a\tb\r\n "},{"name":"KEPT","secret":true},{"name":"OTHER","secret":true}]})
}
async fn setup(
    cx: &mut TestAppContext,
    mode: Value,
    configure: impl FnOnce(&FakeDaemon),
) -> (Open, &mut VisualTestContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
    let bridge = json!({
        "id":"acme", "name":"Acme", "enabled":false, "mode":mode,
        "coverage":{"fresh":0,"stale":0,"broken":0,"archived":0},
        "registered_at":"2026-12-16T12:00:00Z",
        "status":{"state":"stopped","since":"2026-12-16T12:00:00Z"}
    });
    assert!(serde_json::from_value::<Bridge>(bridge.clone()).is_ok());
    let row = bridge.clone();
    fake.handle("subscribe", move |r| {
        if r.params["topic"] != "bridges" {
            return None;
        }
        Some((
            Response::ok(r.id, &json!({"topic":"bridges","seq":412,"snapshot":[row]})).ok()?,
            vec![],
        ))
    });
    fake.answer_with(READ, Response::ok(0, &bridge).unwrap());
    fake.answer_with(GET, Response::ok(0, &revision("before")).unwrap());
    fake.answer_with(WRITE, Response::ok(0, &json!({})).unwrap());
    configure(&fake);
    let store = live(dir.path(), cx);
    until(&store, cx, |s| s.has_bridges_snapshot()).await;
    let (view, cx) = rooted(Page::Bridge(id("acme")), cx);
    cx.simulate_resize(size(px(1440.), px(1200.)));
    // The page's own reads (coverage, recent, review projects, investigation) are answered
    // over the fake's socket, and each can add a part above Connection: until they are in,
    // Edit… can move between a click's press and release.
    answered(cx);
    (
        Open {
            _dir: dir,
            view,
            store,
            fake,
            bridge,
        },
        cx,
    )
}

/// Waits until no call the app made waits for its answer, and what the answers changed is drawn.
fn answered(cx: &mut VisualTestContext) {
    let deadline = std::time::Instant::now() + Duration::from_secs(6);
    loop {
        cx.run_until_parked();
        let waiting = cx.update(|_, cx| Store::global(cx).unwrap().read(cx).client().waiting());
        if waiting == 0 {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{waiting} calls unanswered"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn enter(o: &Open, cx: &mut VisualTestContext) -> Entity<AddDialog> {
    click(cx, "edit-connection");
    o.view.read_with(cx, |v, _| {
        v.edit_connection.as_ref().unwrap().upgrade().unwrap()
    })
}

fn stage(d: &Entity<AddDialog>, s: Stage, cx: &mut VisualTestContext) {
    let (tx, rx) = flume::unbounded();
    let _watch = cx.update(|_, cx| {
        cx.observe(d, move |_, _| {
            let _ = tx.send(());
        })
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(6);
    loop {
        cx.run_until_parked();
        let current = d.read_with(cx, |d, _| d.edit.as_ref().unwrap().stage);
        if current == s {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "expected {s:?}, found {current:?}"
        );
        let _ = rx.recv_timeout(Duration::from_millis(20));
    }
}

fn ready(o: &Open, cx: &mut VisualTestContext) -> Entity<AddDialog> {
    let d = enter(o, cx);
    stage(&d, Stage::Ready, cx);
    assert!(cx.debug_bounds("add-mode").is_none());
    assert!(cx.debug_bounds("edit-warning").is_some());
    d
}

fn type_in(i: &Entity<InputState>, s: &str, cx: &mut VisualTestContext) {
    cx.update(|w, cx| {
        i.update(cx, |i, cx| {
            i.focus(w, cx);
            i.set_selected_range(0..i.value().len(), cx)
        })
    });
    cx.simulate_input(s);
    cx.run_until_parked();
}

fn rename(d: &Entity<AddDialog>, cx: &mut VisualTestContext) {
    type_in(&d.read_with(cx, |d, _| d.name.clone()), "New", cx);
}
impl Open {
    fn writes(&self) -> Vec<Value> {
        let calls = self.fake.received();
        assert!(!calls.iter().any(|r| matches!(
            r.method.as_str(),
            "bridges.update"
                | "bridges.register"
                | "bridges.remove"
                | "bridges.token"
                | "bridges.regenerate_token"
                | "bridges.test"
                | "bridges.settings_put"
        )));
        calls
            .into_iter()
            .filter(|r| r.method == WRITE)
            .map(|r| r.params)
            .collect()
    }
}

#[gpui::test]
async fn keyboard_save_keeps_each_exact_value_and_reloads(cx: &mut TestAppContext) {
    let (o, cx) = setup(cx, command(), |_| {}).await;
    let d = ready(&o, cx);
    cx.simulate_resize(size(px(720.), px(600.)));
    cx.run_until_parked();
    assert!(cx.debug_bounds("edit-save").unwrap().bottom() < px(600.));
    let select = if cfg!(target_os = "macos") {
        "cmd-a"
    } else {
        "ctrl-a"
    };
    cx.simulate_keystrokes(select);
    cx.simulate_input("New");
    let key = gpui::Keystroke::parse("enter").unwrap();
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: key.clone(),
        is_held: true,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke: key });
    cx.run_until_parked();
    assert!(o.writes().is_empty());
    assert!(d.read_with(cx, |d, _| d.add.fields().name == "New"
        && d.edit.as_ref().unwrap().stage == Stage::Ready));
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-s"
    } else {
        "ctrl-s"
    });
    stage(&d, Stage::Closed, cx);
    assert!(o.fake.wait_for(READ, 3));
    assert!(!has_dialog(cx));
    assert!(o.writes() == [json!({"revision":"before","id":"acme","name":"New","mode":command()})]);
    let calls: Vec<_> = o
        .fake
        .received()
        .into_iter()
        .map(|r| r.method)
        .filter(|m| matches!(m.as_str(), GET | READ | WRITE))
        .collect();
    assert_eq!(calls, [GET, READ, GET, GET, READ, GET, WRITE, READ]);
}

#[gpui::test]
async fn fixed_url_requires_loopback_and_never_touches_the_token(cx: &mut TestAppContext) {
    let (o, cx) = setup(
        cx,
        json!({"mode":"url","base_url":"http://127.0.0.1:5001"}),
        |_| {},
    )
    .await;
    let d = ready(&o, cx);
    let address = d.read_with(cx, |d, _| d.address.clone());
    type_in(&address, "http://outside.invalid", cx);
    click(cx, "edit-save");
    assert!(o.writes().is_empty());
    type_in(&address, "http://127.0.0.1:5002", cx);
    click(cx, "edit-save");
    stage(&d, Stage::Closed, cx);
    assert!(
        o.writes()
            == [
                json!({"revision":"before","id":"acme","name":"Acme","mode":{"mode":"url","base_url":"http://127.0.0.1:5002"}})
            ]
    );
}

#[gpui::test]
async fn secret_rename_wipes_and_requires_fresh_input_after_a_row_is_removed(
    cx: &mut TestAppContext,
) {
    let (o, cx) = setup(cx, command(), |_| {}).await;
    let d = ready(&o, cx);
    click(cx, "add-env-remove-1");
    let (name, input) = d.read_with(cx, |d, _| (d.env[1].name.clone(), d.env[1].value.clone()));
    paste_tests::paste(&input, &paste_tests::sample(), cx);
    type_in(&name, "RENAMED", cx);
    assert!(cx.update(|_, cx| input.exact(cx).is_empty()));
    click(cx, "edit-save");
    assert!(o.writes().is_empty());
    assert!(cx.debug_bounds("edit-error").is_some());
    let value = paste_tests::sample();
    paste_tests::paste(&input, &value, cx);
    click(cx, "edit-save");
    stage(&d, Stage::Closed, cx);
    let sent = o.writes();
    assert_eq!(sent.len(), 1);
    let env = sent[0]["mode"]["env"].as_array().unwrap();
    assert_eq!(env.len(), 2);
    assert!(env[1] == json!({"name":"RENAMED","value":value,"secret":true}));
    assert!(cx.update(|_, cx| input.exact(cx).is_empty()));
}

#[gpui::test]
async fn legacy_and_unsupported_daemons_are_read_only(cx: &mut TestAppContext) {
    let (o, cx) = setup(cx, command(), |f| {
        f.answer_with(
            GET,
            Response::ok(0, &json!({"kinds":[],"overrides":[]})).unwrap(),
        )
    })
    .await;
    let d = enter(&o, cx);
    stage(&d, Stage::Blocked, cx);
    assert!(cx.debug_bounds("edit-save").is_none());
    click(cx, "edit-cancel");
    click(cx, "edit-connection");
    assert!(!has_dialog(cx));
    assert!(o.writes().is_empty());
}

#[gpui::test]
async fn a_stub_never_falls_back_or_rearms(cx: &mut TestAppContext) {
    let (o, cx) = setup(cx, command(), |f| {
        f.answer_with(
            WRITE,
            Response::error(0, ApiError::new(ApiErrorCode::UnknownMethod, "old")),
        )
    })
    .await;
    let d = ready(&o, cx);
    rename(&d, cx);
    click(cx, "edit-save");
    stage(&d, Stage::Blocked, cx);
    click(cx, "edit-cancel");
    click(cx, "edit-connection");
    assert!(!has_dialog(cx));
    assert_eq!(o.writes().len(), 1);
}

#[gpui::test]
async fn matching_public_registration_with_rotated_revision_cannot_save(cx: &mut TestAppContext) {
    let (o, cx) = setup(cx, command(), |_| {}).await;
    let d = ready(&o, cx);
    rename(&d, cx);
    o.fake
        .answer_with(GET, Response::ok(0, &revision("different")).unwrap());
    click(cx, "edit-save");
    stage(&d, Stage::Blocked, cx);
    assert!(o.writes().is_empty());
}

#[gpui::test]
async fn a_held_review_is_inert_after_replacement(cx: &mut TestAppContext) {
    let (o, cx) = setup(cx, command(), |f| f.silence(GET)).await;
    let d = enter(&o, cx);
    assert!(o.fake.wait_for(GET, 1));
    let mut b = o.bridge.clone();
    b["registered_at"] = json!("2026-12-16T13:00:00Z");
    let push = json!({"topic":"bridges","seq":413,"data":{"change":"changed","bridge":b}});
    o.fake.send(format!("{push}\n").as_bytes()).unwrap();
    stage(&d, Stage::Blocked, cx);
    let request = o
        .fake
        .received()
        .into_iter()
        .find(|r| r.method == GET)
        .unwrap();
    let response = json!({"id":request.id,"result":revision("before")});
    o.fake.send(format!("{response}\n").as_bytes()).unwrap();
    cx.run_until_parked();
    assert!(o.writes().is_empty());
    assert!(cx.debug_bounds("add-name").is_none());
}

#[gpui::test]
async fn permission_is_required_even_to_open(cx: &mut TestAppContext) {
    let (o, cx) = setup(cx, command(), |f| {
        f.set_hello(
            Response::ok(
                0,
                &json!({"daemon_version":"test","api_version":1,"capabilities":["read","operate"]}),
            )
            .unwrap(),
        )
    })
    .await;
    click(cx, "edit-connection");
    assert!(!has_dialog(cx));
    assert!(o.writes().is_empty());
}

#[gpui::test]
async fn a_lost_reply_never_replays(cx: &mut TestAppContext) {
    let (o, cx) = setup(cx, command(), |f| f.silence(WRITE)).await;
    let d = ready(&o, cx);
    rename(&d, cx);
    click(cx, "edit-save");
    stage(&d, Stage::Saving, cx);
    assert!(o.fake.wait_for(WRITE, 1));
    cx.simulate_keystrokes("enter enter");
    o.fake.hang_up();
    until(&o.store, cx, |s| !s.client().live()).await;
    stage(&d, Stage::Blocked, cx);
    cx.executor().advance_clock(Duration::from_secs(1));
    until(&o.store, cx, |s| s.has_bridges_snapshot()).await;
    assert_eq!(o.writes().len(), 1);
    assert!(cx.debug_bounds("edit-save").is_none());
}

#[gpui::test]
async fn cancel_while_checking_drops_the_queued_edit_and_its_secret(cx: &mut TestAppContext) {
    let (o, cx) = setup(cx, command(), |_| {}).await;
    let d = ready(&o, cx);
    let input = d.read_with(cx, |d, _| d.env[1].value.clone());
    paste_tests::paste(&input, &paste_tests::sample(), cx);
    o.fake.silence(GET);
    click(cx, "edit-save");
    stage(&d, Stage::Checking, cx);
    assert!(o.fake.wait_for(GET, 3));
    cx.simulate_keystrokes("escape");
    stage(&d, Stage::Closed, cx);
    let call = o
        .fake
        .received()
        .into_iter()
        .rev()
        .find(|r| r.method == GET)
        .unwrap();
    let answer = json!({"id":call.id,"result":revision("before")});
    o.fake.send(format!("{answer}\n").as_bytes()).unwrap();
    o.fake.speak(GET);
    let other = ready(&o, cx);
    assert!(
        d.read_with(cx, |d, cx| d.edit.as_ref().unwrap().pending.is_none()
            && input.exact(cx).is_empty())
    );
    assert!(other.read_with(cx, |d, cx| d.env[1].value.exact(cx).is_empty()));
    assert!(o.writes().is_empty());
}

#[gpui::test]
async fn secret_replacement_after_refusal_is_explicit_and_only_for_the_original_variable(
    cx: &mut TestAppContext,
) {
    let refusal = serde_json::from_value(json!({
        "id":0,"error":{"code":"invalid_params","message":"untrusted","problems":[{"path":"mode.env[1].value","message":"untrusted"}]}
    })).unwrap();
    refused_replacement(cx, refusal).await;
}

fn missing_value() -> Response {
    Response::error(
        0,
        ApiError::invalid_params(
            Some("mode.env[1].value".into()),
            "Check the connection details.",
        ),
    )
}

#[gpui::test]
async fn edit_error_with_one_path_erases_and_focuses_the_replacement(cx: &mut TestAppContext) {
    refused_replacement(cx, missing_value()).await;
}

async fn refused_replacement(cx: &mut TestAppContext, refusal: Response) {
    let (o, cx) = setup(cx, command(), |fake| fake.answer_with(WRITE, refusal)).await;
    let d = ready(&o, cx);
    rename(&d, cx);
    let input = d.read_with(cx, |d, _| d.env[1].value.clone());
    let value = paste_tests::sample();
    paste_tests::paste(&input, &value, cx);
    click(cx, "edit-save");
    until(&d, cx, |d| {
        d.edit.as_ref().is_some_and(|e| e.error.is_some())
    })
    .await;
    stage(&d, Stage::Ready, cx);
    assert!(d.read_with(cx, |d, cx| d.add.fields().name == "New"
        && input.exact(cx).is_empty()
        && d.has(Field::EnvValue(1))));
    assert!(cx.update(|w, cx| input.focus_handle(cx).is_focused(w)));
    paste_tests::no_history(&input, cx);
    click(cx, "edit-save");
    assert_eq!(o.writes().len(), 1);
    o.fake
        .answer_with(WRITE, Response::ok(0, &json!({})).unwrap());
    paste_tests::paste(&input, &value, cx);
    click(cx, "edit-save");
    stage(&d, Stage::Closed, cx);
    let mut mode = command();
    mode["env"][1]["value"] = json!(value);
    let sent = o.writes();
    assert_eq!(sent.len(), 2);
    assert!(
        sent.iter()
            .all(|p| p["mode"] == mode && p["revision"] == "before")
    );
}

#[gpui::test]
async fn a_missing_kept_value_requires_reentry_even_after_another_rename(cx: &mut TestAppContext) {
    let (o, cx) = setup(cx, command(), |fake| {
        fake.answer_with(WRITE, missing_value())
    })
    .await;
    let d = ready(&o, cx);
    rename(&d, cx);
    click(cx, "edit-save");
    until(&d, cx, |d| {
        d.edit.as_ref().is_some_and(|e| e.error.is_some())
    })
    .await;
    stage(&d, Stage::Ready, cx);
    assert_eq!(o.writes().len(), 1);
    assert!(o.writes()[0]["mode"] == command());
    let input = d.read_with(cx, |d, _| {
        assert!(d.env[1].kept_name.is_none());
        assert!(d.env[2].kept_name.is_some());
        assert!(d.has(Field::EnvValue(1)));
        d.env[1].value.clone()
    });
    assert!(cx.update(|w, cx| input.focus_handle(cx).is_focused(w)));
    o.fake
        .answer_with(WRITE, Response::ok(0, &json!({})).unwrap());
    type_in(&d.read_with(cx, |d, _| d.name.clone()), "Another name", cx);
    click(cx, "edit-save");
    stage(&d, Stage::Ready, cx);
    assert_eq!(o.writes().len(), 1);
    assert!(cx.update(|w, cx| input.focus_handle(cx).is_focused(w)));
    let value = paste_tests::sample();
    paste_tests::paste(&input, &value, cx);
    click(cx, "edit-save");
    stage(&d, Stage::Closed, cx);
    let sent = o.writes();
    assert_eq!(sent.len(), 2);
    let mut expected = command();
    expected["env"][1]["value"] = json!(value);
    assert!(sent[1]["mode"] == expected && sent[1]["name"] == "Another name");
}

#[gpui::test]
async fn only_paths_on_the_open_form_can_mark_or_focus_a_field(cx: &mut TestAppContext) {
    let refusal = serde_json::from_value(json!({"id":0,"error":{
    "code":"invalid_params","message":"untrusted","path":"untrusted","problems":[
        {"path":"mode.args[4]","message":"untrusted"},
        {"path":"mode.env[3].value","message":"untrusted"},
        {"path":"mode.base_url","message":"untrusted"},
        {"path":"mode.args[1]","message":"untrusted"},
        {"path":"mode.cwd","message":"untrusted"},
        {"path":"mode.program","message":"untrusted"}
    ]}}))
    .unwrap();
    let (o, cx) = setup(cx, command(), |fake| fake.answer_with(WRITE, refusal)).await;
    let d = ready(&o, cx);
    rename(&d, cx);
    click(cx, "edit-save");
    until(&d, cx, |d| {
        d.edit.as_ref().is_some_and(|e| e.error.is_some())
    })
    .await;
    stage(&d, Stage::Ready, cx);
    cx.update(|w, cx| {
        let d = d.read(cx);
        assert_eq!(
            d.add.problems,
            [Field::Arg(1), Field::Folder, Field::Program]
        );
        assert!(d.folder.focus_handle(cx).is_focused(w));
        assert!(
            !d.edit
                .as_ref()
                .unwrap()
                .error
                .unwrap()
                .contains("untrusted")
        );
    });
    assert_eq!(o.writes().len(), 1);
}

#[gpui::test]
async fn an_edit_conflict_requires_fresh_review(cx: &mut TestAppContext) {
    let (o, cx) = setup(cx, command(), |f| {
        f.answer_with(
            WRITE,
            Response::error(0, ApiError::new(ApiErrorCode::Conflict, "untrusted")),
        )
    })
    .await;
    let d = ready(&o, cx);
    rename(&d, cx);
    click(cx, "edit-save");
    stage(&d, Stage::Blocked, cx);
    assert!(d.read_with(cx, |d, _| d.edit.as_ref().unwrap().error == Some(CHANGED)));
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(o.writes().len(), 1);
}

#[gpui::test]
async fn removing_a_secret_leaves_the_other_name_kept_and_everything_else_intact(
    cx: &mut TestAppContext,
) {
    let (o, cx) = setup(cx, command(), |_| {}).await;
    let d = ready(&o, cx);
    click(cx, "add-env-remove-1");
    click(cx, "edit-save");
    stage(&d, Stage::Closed, cx);
    let mut mode = command();
    mode["env"].as_array_mut().unwrap().remove(1);
    assert!(o.writes() == [json!({"revision":"before","id":"acme","name":"Acme","mode":mode})]);
}

#[gpui::test]
async fn switching_pages_during_a_save_check_cancels_the_review(cx: &mut TestAppContext) {
    let (o, cx) = setup(cx, command(), |_| {}).await;
    let d = ready(&o, cx);
    rename(&d, cx);
    o.fake.silence(GET);
    click(cx, "edit-save");
    assert!(o.fake.wait_for(GET, 3));
    cx.update(|w, cx| o.view.update(cx, |v, cx| v.show(Page::Bridges, w, cx)));
    stage(&d, Stage::Closed, cx);
    assert!(!has_dialog(cx));
    assert!(o.writes().is_empty());
}

#[gpui::test]
async fn enter_in_a_field_does_not_restart_a_command(cx: &mut TestAppContext) {
    let (o, cx) = setup(cx, command(), |_| {}).await;
    let d = ready(&o, cx);
    rename(&d, cx);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(d.read_with(cx, |d, _| d.edit.as_ref().unwrap().stage == Stage::Ready));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(!has_dialog(cx));
    assert!(o.writes().is_empty());
}

#[gpui::test]
async fn a_replacement_at_reload_does_not_pass_for_the_saved_bridge(cx: &mut TestAppContext) {
    let (o, cx) = setup(cx, command(), |f| f.silence(WRITE)).await;
    let d = ready(&o, cx);
    rename(&d, cx);
    click(cx, "edit-save");
    stage(&d, Stage::Saving, cx);
    assert!(o.fake.wait_for(WRITE, 1));
    let mut other = o.bridge.clone();
    other["registered_at"] = json!("2026-12-16T13:00:00Z");
    o.fake.answer_with(READ, Response::ok(0, &other).unwrap());
    let request = o
        .fake
        .received()
        .into_iter()
        .find(|r| r.method == WRITE)
        .unwrap();
    let response = json!({"id":request.id,"result":{}});
    o.fake.send(format!("{response}\n").as_bytes()).unwrap();
    stage(&d, Stage::Blocked, cx);
    assert!(d.read_with(cx, |d, _| d.edit.as_ref().unwrap().error
        == Some(RELOAD_FAILED)));
    assert_eq!(o.writes().len(), 1);
}
