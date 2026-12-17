//! Alert investigations on a private fixture socket.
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
use armageddon_proto::local_api::{ApiError, ApiErrorCode, Response};
use gpui::{AppContext as _, Focusable as _};
use gpui_component::Root;
use serde_json::{Value, json};
use std::sync::Arc;

fn main() {
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
    // The generic Settings and Recent examples belong to Slack and GitLab.
    let mut list = serde_json::from_str::<Value>(include_str!(
        "../../../fixtures/local_api/methods/bridges.list.json"
    ))
    .unwrap()["response"]["result"]
        .take();
    for b in list["bridges"].as_array_mut().unwrap() {
        if b["id"] == "splunk" {
            b["hello"]["has_settings"] = json!(false);
        }
    }
    fake.answer_with("bridges.list", Response::ok(0, &list).unwrap());
    fake.answer_with(
        "bridges.recent",
        Response::ok(0, &json!({"items":[]})).unwrap(),
    );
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
    let mut fixture: Value = serde_json::from_str(include_str!(
        "../../../fixtures/local_api/methods/agents.apply_incident_settings.json"
    ))
    .unwrap();
    let mut settings = fixture["response"]["result"].take();
    let mode = std::env::args().nth(1).unwrap_or_default();
    match mode.as_str() {
        "new" => {
            settings.as_object_mut().unwrap().remove("saved");
        }
        "ask" => settings["ask"] = json!(true),
        "long" => settings["saved"]["config"]["query"] = json!(format!("  {}  ", "x".repeat(4092))),
        "overflow" => {
            settings["source"] = json!("too_many_destinations");
            settings["channels"] = json!([]);
        }
        "unavailable" => {
            settings["source"] = json!("unavailable");
            settings["saved"]["problem"] = json!("source_unavailable");
        }
        "conflict" | "unknown" => fake.answer_with(
            "agents.apply_incident_settings",
            Response::error(
                0,
                ApiError::new(
                    if mode == "conflict" {
                        ApiErrorCode::Conflict
                    } else {
                        ApiErrorCode::Internal
                    },
                    "fixture",
                ),
            ),
        ),
        _ => {}
    }
    fake.answer_with(
        "agents.incident_settings",
        Response::ok(1, &settings).unwrap(),
    );
    if mode == "unsupported" {
        fake.answer_with(
            "agents.incident_settings",
            Response::error(0, ApiError::new(ApiErrorCode::UnknownMethod, "fixture")),
        );
    }
    if !matches!(mode.as_str(), "conflict" | "unknown") {
        fake.handle("agents.apply_incident_settings", move |r| {
            let mut after = settings.clone();
            after["revision"] = json!("incident_23");
            if r.params["change"]["op"] == "remove" {
                after.as_object_mut()?.remove("saved");
            } else {
                after["saved"] = json!({
                    "id":"inc_01JFP000000000000000000002",
                    "config":r.params["change"]["config"]
                });
            }
            Some((Response::ok(r.id, &after).ok()?, vec![]))
        });
    }
    let now = "2026-12-15T11:24:00Z";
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
            cx.set_global(armageddon::clock::Clock::Fixed(now.parse().unwrap()));
            cx.set_global(StoreHandle(store));
            let options = chrome::options("Settings", 1440., 900., (720., 600.), cx);
            cx.open_window(options, |window, cx| {
                let settings = cx.new(|cx| {
                    SettingsWindow::new(Page::Bridge("splunk".parse().unwrap()), window, cx)
                });
                window.focus(&settings.focus_handle(cx), cx);
                cx.new(|cx| Root::new(settings, window, cx))
            })
            .detach();
            cx.activate(true);
        });
}
