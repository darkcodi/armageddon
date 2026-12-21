//! Settings → Appearance or General (frames `settings-appearance`, `settings-general`) on an
//! isolated fake socket: `--page appearance` (the default) or `--page general`. Status puts the
//! data folder under this run's home, as the daemon's default does, so it shows as `~/…`.
//!
//! The appearance file is the debug build's own: set `ARMAGEDDON_DEV_CONFIG` to a folder of
//! the run's, never the person's.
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
use std::sync::Arc;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let page = match args
        .iter()
        .position(|a| a == "--page")
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
    {
        Some(name) => Page::from_words(name).unwrap_or(Page::Appearance),
        _ => Page::Appearance,
    };
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
    let golden: serde_json::Value = serde_json::from_str(include_str!(
        "../../../fixtures/local_api/methods/status.json"
    ))
    .unwrap();
    let mut status = golden["response"]["result"].clone();
    if let Some(home) = std::env::var_os("HOME") {
        let data = std::path::Path::new(&home).join(".local/share/armageddon");
        status["data_dir"] = data.to_string_lossy().into_owned().into();
    }
    fake.handle("status", move |r| {
        Some((Response::ok(r.id, &status).ok()?, vec![]))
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
            cx.open_window(options, move |window, cx| {
                theme::follow_system(window, cx);
                let settings = cx.new(|cx| SettingsWindow::new(page.clone(), window, cx));
                window.focus(&settings.focus_handle(cx), cx);
                cx.new(|cx| Root::new(settings, window, cx))
            })
            .detach();
            cx.activate(true);
        });
}
