//! Morning and evening sheets on a private socket. Run with --evening for the latter
//! or --conflict to leave a review open in Settings before following a gap.
#![allow(clippy::unwrap_used)]

use armageddon::{
    api::{
        fake::FakeDaemon,
        store::{Config, Store, StoreHandle},
    },
    assets, chrome, keys, motion,
    shell::Shell,
    theme,
};
use armageddon_proto::local_api::Response;
use gpui::AppContext as _;
use gpui_component::Root;
use serde_json::json;
use std::sync::Arc;

fn main() {
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
    let evening = std::env::args().any(|a| a == "--evening");
    let local = |hm: &str| {
        jiff::tz::TimeZone::system()
            .to_timestamp(format!("2026-12-15T{hm}:00").parse().unwrap())
            .unwrap()
    };
    let mut p = serde_json::from_str::<serde_json::Value>(include_str!(
        "../../../fixtures/local_api/methods/briefings.get.json"
    ))
    .unwrap()["response"]["result"]
        .take();
    let now = local(if evening { "17:30" } else { "08:45" });
    p["at"] = json!(now);
    if evening {
        p["kind"] = json!("end_of_day");
        p["since"] = json!(local("08:45"));
        let mut done = vec![];
        for (i, hm) in ["08:51", "08:56", "11:31", "14:02", "15:20", "16:50"]
            .into_iter()
            .enumerate()
        {
            let mut row = p["needs_you"]["rows"][i % 2]["proposal"].clone();
            row["id"] = json!(format!("prop_01JFP00000000000000000000{}", i + 1));
            row["needs_you"] = json!(false);
            row["state"] = json!({
                "state":"sent",
                "approval":{
                    "by":"you","at":local(hm),"revision":1,
                    "idempotency_key":format!("act_01JFK00000000000000000000{}",i+1),
                    "deadline":now
                },
                "at":local(hm),"confirmed":"bridge"
            });
            done.push(row);
        }
        p["done"] = json!({"rows":done});
        let mut second = p["waiting_on"]["rows"][0].clone();
        second["watch"]["watch"]["by"] = json!({"id":"sam","name":"Sam"});
        second["watch"]["created_at"] = json!(local("08:40"));
        second["workstream"] = p["changed"]["rows"][0]["workstream"].clone();
        p["waiting_on"]["rows"] = json!([second, p["waiting_on"]["rows"][0]]);
        for field in ["needs_you", "changed", "gaps", "new_events"] {
            p.as_object_mut().unwrap().remove(field);
        }
    } else {
        p["since"] = json!(
            local("18:10")
                .checked_sub(jiff::SignedDuration::from_hours(24))
                .unwrap()
        );
        p["needs_you"]["rows"][0]["proposal"]["cause"]["at"] = json!(p["since"]);
        p["gaps"]["rows"][0]["from"] = json!(local("02:10"));
        p["gaps"]["rows"][0]["to"] = json!(local("02:50"));
        for (i, hm) in ["02:14", "08:30"].into_iter().enumerate() {
            p["changed"]["rows"][i]["event"]["event"]["occurred_at"] = json!(local(hm));
        }
    }
    let due = json!({"kind":p["kind"],"at":now});
    fake.answer_with("briefings.get", Response::ok(0, &p).unwrap());
    fake.handle("subscribe", move |r| {
        if r.params["topic"] != "briefings" {
            return None;
        }
        Some((
            Response::ok(
                r.id,
                &json!({"topic":"briefings","seq":40,"snapshot":{"due":due}}),
            )
            .ok()?,
            vec![],
        ))
    });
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

            motion::follow(cx);
            let store = cx.new(|cx| Store::live(config, cx));
            cx.set_global(armageddon::clock::Clock::Fixed(now));
            cx.set_global(StoreHandle(store));
            armageddon::app::windows_for_tests(cx);
            if std::env::args().any(|a| a == "--conflict") {
                armageddon::app::open_settings(
                    Some(armageddon::settings_window::Page::Autonomy),
                    cx,
                );
            }
            let options = chrome::options("Armageddon", 1440., 900., (1024., 680.), cx);
            cx.open_window(options, |window, cx| {
                let shell = cx.new(|cx| Shell::new(Default::default(), cx));
                window.focus(&shell.read(cx).first_focus(cx), cx);
                shell.update(cx, |s, cx| {
                    s.watch_focus(window, cx);
                    s.watch_briefings(window, cx);
                });
                cx.new(|cx| Root::new(shell, window, cx))
            })
            .detach();
            cx.activate(true);
        });
}
