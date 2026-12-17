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
use std::sync::{Arc, Mutex};

fn main() {
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
    let mut fixture: Value = serde_json::from_str(include_str!(
        "../../../fixtures/local_api/methods/attention.get.json"
    ))
    .unwrap();
    let settings = Arc::new(Mutex::new(fixture["response"]["result"].take()));
    let get = settings.clone();
    fake.handle("attention.get", move |r| {
        Some((Response::ok(r.id, &*get.lock().unwrap()).ok()?, vec![]))
    });
    fake.handle("attention.set", move |r| {
        let mut save = settings.lock().unwrap();
        *save = r.params["attention"].clone();
        save["revision"] = Value::from(save["revision"].as_u64()? + 1);
        Some((Response::ok(r.id, &*save).ok()?, vec![]))
    });
    fake.handle("search.query", |r| {
        let people = [("slack", "U0DANA"), ("slack", "U2"), ("jira", "U2")].map(|(bridge, id)| {
            json!({
                "bridge":bridge, "actor":{"id":id,"name":"dana","display_name":"Dana Kim"},
                "last_seen":"2026-12-15T11:18:00Z","matched":["Dana"]
            })
        });
        Some((Response::ok(r.id, &json!({"people":people})).ok()?, vec![]))
    });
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
                let settings = cx.new(|cx| SettingsWindow::new(Page::Attention, window, cx));
                window.focus(&settings.focus_handle(cx), cx);
                cx.new(|cx| Root::new(settings, window, cx))
            })
            .detach();
            cx.activate(true);
        });
}
