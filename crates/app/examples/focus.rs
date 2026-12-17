//! Focus on a private socket at the cards fixture’s time. Pass --refuse to decline End focus.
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
    let fixture = armageddon::fixture::load(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/app/cards.json"),
    )
    .unwrap()
    .api;
    let cards = fixture.proposals;
    let mut inbox = fixture.inbox.unwrap();
    inbox.rows.retain(|r| r.needs_you);
    inbox.asks.clear();
    inbox.summary.needs_you = 7;
    fake.handle("proposals.get", move |r| {
        let p = cards
            .iter()
            .find(|p| p.brief.id.as_str() == r.params["id"])?;
        Some((Response::ok(r.id, p).ok()?, vec![]))
    });
    use armageddon_proto::local_api::wire::encode_line;
    use serde_json::json;
    let ordinary = inbox.summary.clone();
    let active =
        json!({"started_at":"2026-12-15T10:56:00Z","until":"2026-12-15T12:56:00Z","held":6});
    inbox.summary.focus = Some(serde_json::from_value(active.clone()).unwrap());
    let summary = inbox.summary.clone();
    fake.handle("subscribe", move |r| {
        if r.params["topic"] != "inbox" {
            return None;
        }
        let result = json!({"topic":"inbox","seq":1,"snapshot":inbox});
        Some((Response::ok(r.id, &result).ok()?, vec![]))
    });
    let seq = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(2));
    for (method, change, reply) in [
        ("focus.stop", ordinary, json!({})),
        ("focus.start", summary, active),
    ] {
        let seq = seq.clone();
        fake.handle(method, move |r| {
            let next = seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let push =
                json!({"topic":"inbox","seq":next,"data":{"change":"summary","summary":change}});
            Some((
                Response::ok(r.id, &reply).ok()?,
                vec![encode_line(&push).ok()?],
            ))
        });
    }
    if std::env::args().any(|a| a == "--refuse") {
        use armageddon_proto::local_api::wire::{ApiError, ApiErrorCode};
        fake.handle("focus.stop", |r| {
            Some((
                Response::error(r.id, ApiError::new(ApiErrorCode::Forbidden, "fixture")),
                vec![],
            ))
        });
    }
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
