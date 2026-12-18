//! Isolated Activity frames. G V, J J J selects the posted reply.
//! With --move, --unguarded or --not-sent, G V opens the PAY-42 attempt.
#![allow(clippy::unwrap_used)]
#[path = "../src/activity/fixtures.rs"]
mod fixtures;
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
    let (initial, p) = match std::env::args().nth(1).as_deref() {
        Some("--move") => fixtures::transition(true, true),
        Some("--unguarded") => fixtures::transition(false, true),
        Some("--not-sent") => fixtures::transition(true, false),
        Some("--unknown-push") => fixtures::unknown_push("Permission denied (publickey)"),
        Some("--unknown-push-long") => {
            let long: String = format!(
                "Permission denied (publickey): {}",
                "remote rejected pack ".repeat(10)
            )
            .chars()
            .take(armageddon_proto::local_api::bounds::MAX_LABEL_CHARS)
            .collect();
            fixtures::unknown_push(&long)
        }
        _ => (fixtures::page(), fixtures::posted()),
    };
    let snapshot = serde_json::json!({"topic":"activity","seq":3300,"snapshot":initial});
    fake.handle("subscribe", move |r| {
        (r.params["topic"] == "activity").then(|| (Response::ok(r.id, &snapshot).unwrap(), vec![]))
    });
    fake.handle("proposals.get", move |r| {
        if r.params["id"] != p.brief.id.as_str() {
            return None;
        }
        Some((Response::ok(r.id, &p).ok()?, vec![]))
    });
    fake.handle("activity.list", move |r| {
        let mut page = initial.clone();
        page.next = None;
        page.items.retain(|row| {
            use armageddon_proto::local_api::activity::Happened;
            if !r.params["before"].is_null() {
                return false;
            }
            match r.params["filter"].as_str() {
                None | Some("all") => true,
                Some("as_you" | "agents") => matches!(row.item, Happened::Action { .. }),
                Some("bridges") => matches!(row.item, Happened::Source { .. }),
                _ => false,
            }
        });
        Some((Response::ok(r.id, &page).ok()?, vec![]))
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
            let options = chrome::options("Armageddon", 1440., 900., (1024., 680.), cx);
            cx.open_window(options, |window, cx| {
                let shell = cx.new(|cx| Shell::new(Default::default(), cx));
                window.focus(&shell.read(cx).first_focus(cx), cx);
                shell.update(cx, |s, cx| s.watch_focus(window, cx));
                cx.new(|cx| Root::new(shell, window, cx))
            })
            .detach();
            cx.activate(true);
        });
}
