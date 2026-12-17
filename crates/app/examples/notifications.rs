//! A single fresh in-app notification on an isolated socket with the app fixtures.
#![allow(clippy::unwrap_used)]
use armageddon::{
    api::{
        fake::FakeDaemon,
        store::{Config, Store, StoreHandle},
    },
    assets, chrome,
    clock::Clock,
    keys, motion,
    shell::Shell,
    theme,
};
use armageddon_proto::local_api::wire::Response;
use gpui::AppContext as _;
use gpui_component::Root;

fn main() {
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
    use armageddon_proto::local_api::Topic;
    use serde_json::json;
    let load = |name: &str| {
        armageddon::fixture::load(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../fixtures/app")
                .join(name),
        )
        .unwrap()
        .api
        .proposals
    };

    let mut all = load("cards.json");
    let jira = all
        .iter()
        .find(|p| p.brief.id.as_str().ends_with("002"))
        .unwrap()
        .brief
        .id
        .clone();
    all.extend(load("card-states.json"));
    fake.handle("proposals.get", move |r| {
        let p = all.iter().find(|p| p.brief.id.as_str() == r.params["id"])?;
        Some((Response::ok(r.id, p).ok()?, vec![]))
    });
    let config = Config {
        socket: Ok(fake.path().to_owned()),
        cache: None,
        backoff: vec![std::time::Duration::from_secs(1)],
        start_patience: std::time::Duration::from_secs(10),
        binary: None,
        starter: std::sync::Arc::new(|| Err(std::io::Error::other("fixture"))),
    };
    gpui_platform::application()
        .with_assets(assets::Assets)
        .run(move |cx| {
            gpui_component::init(cx);
            assets::load_fonts(cx).unwrap();
            theme::init(cx).unwrap();
            keys::bind(cx);
            motion::follow(cx);
            let at = "2026-12-15T11:24:00Z";
            cx.set_global(Clock::Fixed(at.parse().unwrap()));
            let store = cx.new(|cx| Store::live(config, cx));
            cx.set_global(StoreHandle(store));
            armageddon::app::install_live(cx);
            armageddon::notifications::install_preview(cx);
            let fake = std::rc::Rc::new(fake);
            let sent = std::rc::Rc::new(std::cell::Cell::new(false));
            let send = move |shell: &Shell, cx: &mut gpui::App| {
                if !sent.get()
                    && cx.active_window().is_some()
                    && Store::global(cx).unwrap().read(cx).inbox().is_some()
                    && Store::global(cx)
                        .unwrap()
                        .read(cx)
                        .client()
                        .has_snapshot(&Topic::Notifications)
                {
                    shell
                        .inbox()
                        .update(cx, |list, cx| list.select(jira.clone(), cx));
                    let mut push: serde_json::Value =
                        serde_json::from_slice(&fake.goldens().pushes("notifications")[3]).unwrap();
                    push["seq"] = json!(62);
                    fake.send(&armageddon_proto::local_api::wire::encode_line(&push).unwrap())
                        .unwrap();
                    sent.set(true);
                }
            };
            let ready = send.clone();

            let (width, height) = if std::env::args().any(|a| a == "--narrow") {
                (1024., 680.)
            } else {
                (1440., 900.)
            };
            let options = chrome::options("Armageddon", width, height, (1024., 680.), cx);
            cx.open_window(options, move |window, cx| {
                let shell = cx.new(|cx| Shell::new(Default::default(), cx));
                window.focus(&shell.read(cx).first_focus(cx), cx);
                shell.update(cx, |s, cx| {
                    s.watch_focus(window, cx);
                    cx.observe(&Store::global(cx).unwrap(), move |s, _, cx| ready(s, cx))
                        .detach();
                    cx.observe_window_activation(window, move |s, _, cx| send(s, cx))
                        .detach()
                });
                cx.new(|cx| Root::new(shell, window, cx))
            })
            .detach();
            cx.activate(true);
        });
}
