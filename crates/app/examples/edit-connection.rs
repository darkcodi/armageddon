//! Edit connection with a fabricated registration. No credentials and no writes.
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
use serde_json::json;
use std::sync::Arc;

fn main() {
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
    let now = "2026-12-15T11:24:00Z";
    let mut bridge = json!({"id":"confluence","name":"Confluence","enabled":false,"coverage":{"fresh":0,"stale":0,"broken":0,"archived":0},
        "registered_at":"2026-12-01T00:00:00Z",
        "status":{"state":"stopped","since":"2026-12-15T09:00:00Z"},
        "mode":{"mode":"command","program":"~/bin/confluence-bridge","args":["--site","acme.atlassian.net"],
            "env":[{"name":"CONFLUENCE_USER","value":"zed@example.invalid"},{"name":"CONFLUENCE_TOKEN","secret":true}]}
    });
    if std::env::args().any(|arg| arg == "--incomplete") {
        bridge["enabled"] = json!(true);
        bridge["status"] = json!({"state":"blocked","since":now,
            "reason":"keyring_unavailable","keyring":"incomplete"});
    }
    fake.answer_with(
        "autonomy.get",
        Response::ok(0, &json!({"revision":"example","kinds":[],"overrides":[]})).unwrap(),
    );
    fake.answer_with("bridges.get", Response::ok(0, &bridge).unwrap());
    let refusal = if std::env::args().any(|arg| arg == "--missing") {
        ApiError::invalid_params(
            Some("mode.env[1].value".into()),
            "Check the connection details.",
        )
    } else {
        ApiError::new(ApiErrorCode::UnknownMethod, "fixture")
    };
    fake.answer_with("bridges.edit_connection", Response::error(0, refusal));
    fake.handle("subscribe", move |r| {
        if r.params["topic"] != "bridges" {
            return None;
        }
        Some((
            Response::ok(
                r.id,
                &json!({"topic":"bridges","seq":412,"snapshot":[bridge]}),
            )
            .ok()?,
            vec![],
        ))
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
            cx.set_global(armageddon::clock::Clock::Fixed(now.parse().unwrap()));
            cx.set_global(StoreHandle(store));
            let options = chrome::options("Settings", 1440., 900., (720., 600.), cx);
            cx.open_window(options, |window, cx| {
                let settings = cx.new(|cx| {
                    SettingsWindow::new(Page::Bridge("confluence".parse().unwrap()), window, cx)
                });
                window.focus(&settings.focus_handle(cx), cx);
                cx.new(|cx| Root::new(settings, window, cx))
            })
            .detach();
            cx.activate(true);
        });
}
