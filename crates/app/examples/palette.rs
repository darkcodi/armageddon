//! Search and commands on a private socket. Type pay-42 for the palette frame.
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
use armageddon_proto::local_api::{
    search::{SearchHits, SearchQuery},
    wire::Response,
};
use gpui::AppContext as _;
use gpui_component::Root;

fn main() {
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
    fake.answer_with(
        "agents.assistant",
        Response::ok(0, &serde_json::json!({})).unwrap(),
    );
    fake.silence("agents.ask");
    let cards = armageddon::fixture::load(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/app/cards.json"),
    )
    .unwrap()
    .api
    .proposals;
    fake.handle("proposals.get", move |r| {
        let p = cards
            .iter()
            .find(|p| p.brief.id.as_str() == r.params["id"])?;
        Some((Response::ok(r.id, p).ok()?, vec![]))
    });
    let fixture: serde_json::Value = serde_json::from_str(include_str!(
        "../../../fixtures/local_api/methods/search.query.json"
    ))
    .unwrap();
    fake.handle("search.query", move |r| {
        let mut result = fixture["response"]["result"].clone();
        if let Some(section) = r.params["section"].as_str() {
            result.as_object_mut()?.retain(|k, _| k == section);
        }
        if r.params["text"] != "pay-42" {
            result = serde_json::json!({});
        }
        // Exercise the Events filters on the three supplied excerpts.
        let query: SearchQuery = serde_json::from_value(r.params.clone()).ok()?;
        let mut hits: SearchHits = serde_json::from_value(result).ok()?;
        hits.events.retain(|hit| {
            let at = hit.item.event.occurred_at;
            query
                .bridge
                .as_ref()
                .is_none_or(|id| id == &hit.item.bridge)
                && query.from.is_none_or(|from| at >= from)
                && query.to.is_none_or(|to| at < to)
        });
        Some((Response::ok(r.id, &hits).ok()?, vec![]))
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
            armageddon::app::windows_for_tests(cx);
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
