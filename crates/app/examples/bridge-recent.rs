//! Bridge settings with Recent on a private fixture socket.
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
use armageddon_proto::local_api::Response;
use gpui::{AppContext as _, Focusable as _};
use gpui_component::Root;
use serde_json::{Value, json};
use std::sync::Arc;

fn main() {
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
    let now = if std::env::args().any(|arg| arg == "--older") {
        let mut fixture: Value = serde_json::from_str(include_str!(
            "../../../fixtures/local_api/methods/bridges.recent.json"
        ))
        .unwrap();
        let mut first = fixture["response"]["result"].take();
        let last = first["items"].as_array_mut().unwrap().pop().unwrap();
        first["next"] = json!("older");
        let older = json!({"items":[last]});
        fake.handle("bridges.recent", move |r| {
            let page = if r.params["before"] == "older" {
                &older
            } else {
                &first
            };
            Some((Response::ok(r.id, page).ok()?, vec![]))
        });
        "2026-12-20T11:24:00Z"
    } else {
        "2026-12-15T11:24:00Z"
    };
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
                    SettingsWindow::new(Page::Bridge("gitlab".parse().unwrap()), window, cx)
                });
                window.focus(&settings.focus_handle(cx), cx);
                cx.new(|cx| Root::new(settings, window, cx))
            })
            .detach();
            cx.activate(true);
        });
}
