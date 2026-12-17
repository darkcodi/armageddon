//! Review projects on a private fixture socket.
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

// --unread shows a transient listing error on a disabled bridge. The next
// read supplies its existing mapping, so Disconnect can be checked too.
fn unread(fake: &FakeDaemon) {
    let mut fixture: Value = serde_json::from_str(include_str!(
        "../../../fixtures/local_api/methods/bridges.list.json"
    ))
    .unwrap();
    let mut list = fixture["response"]["result"].take();
    let b = list["bridges"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|b| b["id"] == "gitlab")
        .unwrap();
    b["enabled"] = json!(false);
    b["hello"] = Value::Null;
    b["status"] = json!({"state":"stopped","since":"2026-12-15T11:00:00Z"});
    fake.answer_with("bridges.list", Response::ok(0, &list).unwrap());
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
    let first = std::sync::atomic::AtomicBool::new(true);
    fake.handle("agents.review_projects", move |r| {
        first
            .swap(false, std::sync::atomic::Ordering::Relaxed)
            .then(|| {
                (
                    Response::error(r.id, ApiError::new(ApiErrorCode::Unavailable, "fixture")),
                    vec![],
                )
            })
    });
}

fn main() {
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
    let mut fixture: Value = serde_json::from_str(include_str!(
        "../../../fixtures/local_api/methods/agents.apply_review_project.json"
    ))
    .unwrap();
    fake.answer_with(
        "agents.review_projects",
        Response::ok(1, &fixture["response"]["result"].take()).unwrap(),
    );
    if std::env::args().any(|a| a == "--unread") {
        unread(&fake);
    }
    if std::env::args().any(|a| a == "--uncertain") {
        fake.answer_with(
            "agents.apply_review_project",
            Response::error(0, ApiError::new(ApiErrorCode::Internal, "fixture")),
        );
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
                    SettingsWindow::new(Page::Bridge("gitlab".parse().unwrap()), window, cx)
                });
                window.focus(&settings.focus_handle(cx), cx);
                cx.new(|cx| Root::new(settings, window, cx))
            })
            .detach();
            cx.activate(true);
        });
}
