//! Settings frame harness with an isolated fake socket and an in-memory revision.
#![allow(clippy::unwrap_used)]

use armageddon::{
    api::{
        fake::FakeDaemon,
        store::{Config, Store, StoreHandle},
    },
    assets, chrome, keys, motion,
    settings_window::{self, Page, SettingsWindow},
    theme,
};
use armageddon_proto::local_api::wire::Response;
use gpui::{AppContext as _, Focusable as _};
use gpui_component::Root;
use serde_json::{Value, json};
use std::sync::Arc;

fn main() {
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
    let mut rules: Value = serde_json::from_str(include_str!(
        "../../../fixtures/local_api/methods/autonomy.apply.json"
    ))
    .unwrap();
    let mut rules = rules["response"]["result"].take();
    rules["revision"] = json!("sample");
    if std::env::args().any(|arg| arg == "--upgrade") {
        rules["kinds"][0]["previous_level"] = json!({"level":"auto"});
        let rule = &mut rules["overrides"][0];
        rule["level"] = json!("never");
        rule.as_object_mut().unwrap().remove("seconds");
        rule["previous_level"] = json!({"level":"countdown","seconds":137});
    }
    fake.answer_with("autonomy.get", Response::ok(0, &rules).unwrap());
    let mut list: Value = serde_json::from_str(include_str!(
        "../../../fixtures/local_api/methods/bridges.list.json"
    ))
    .unwrap();
    let mut list = list["response"]["result"].take();
    for b in list["bridges"].as_array_mut().unwrap() {
        let id = b["id"].clone();
        if let Some(kinds) = b["hello"]["action_kinds"].as_array_mut() {
            kinds.retain(|k| {
                rules["kinds"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|r| r["bridge"] == id && r["kind"] == k["kind"])
            });
            for k in kinds {
                match k["kind"].as_str() {
                    Some("message.send") => k["label"] = json!("Post a message"),
                    Some("change.comment") => k["label"] = json!("Comment on an MR"),
                    Some("ticket.transition") => k["label"] = json!("Move a ticket"),
                    _ => {}
                }
            }
        }
        if id == "jira" {
            b["hello"]["account"]["name"] = json!("zzz");
        }
    }
    fake.answer_with("bridges.list", Response::ok(0, &list).unwrap());
    fake.handle("subscribe", move |r| {
        if r.params["topic"] != "bridges" {
            return None;
        }
        Some((
            Response::ok(
                r.id,
                &json!({"topic":"bridges","seq":1,"snapshot":list["bridges"]}),
            )
            .ok()?,
            vec![],
        ))
    });
    fake.answer_with(
        "autonomy.apply",
        Response::error(
            0,
            armageddon_proto::local_api::ApiError::new(
                armageddon_proto::local_api::ApiErrorCode::Conflict,
                "Fixture only",
            ),
        ),
    );
    let config = Config {
        socket: Ok(fake.path().to_owned()),
        cache: None,
        backoff: vec![std::time::Duration::from_secs(1)],
        start_patience: std::time::Duration::from_secs(10),
        binary: None,
        starter: Arc::new(|| Err(std::io::Error::other("fixture"))),
    };
    gpui_platform::application()
        .with_assets(assets::Assets)
        .run(move |cx| {
            gpui_component::init(cx);
            assets::load_fonts(cx).unwrap();
            theme::init(cx).unwrap();
            keys::bind(cx);
            settings_window::actions(cx);
            motion::follow(cx);
            let store = cx.new(|cx| Store::live(config, cx));
            cx.set_global(StoreHandle(store));
            let options = chrome::options("Settings", 1440., 900., (720., 600.), cx);
            cx.open_window(options, |window, cx| {
                let settings = cx.new(|cx| SettingsWindow::new(Page::Autonomy, window, cx));
                window.focus(&settings.focus_handle(cx), cx);
                cx.new(|cx| Root::new(settings, window, cx))
            })
            .detach();
            cx.activate(true);
        });
}
