//! The isolated Workstreams frames. G W, J Enter opens PAY-42.
//! G W, N opens New workstream. Its picker has PAY-57 on Jira.
//! --partial leaves one partial body and an omitted event, --conflict simulates an edit.
//! --board includes PAY-57 in Next, a completed workstream and an archived one. There a move
//! answers and pushes the head at 11:30, or conflict with --refuse-move.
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
    let mut board = Vec::new();
    if std::env::args().any(|a| a == "--board") {
        use serde_json::{Value, json};
        let mut topic: Value = serde_json::from_str(include_str!(
            "../../../fixtures/local_api/topics/workstreams.json"
        ))
        .unwrap();
        let next = topic["pushes"][0]["data"]["workstream"].take();
        let mut snapshot = topic["response"]["result"].take();
        snapshot["snapshot"]["workstreams"]
            .as_array_mut()
            .unwrap()
            .push(next);
        let mut all = snapshot["snapshot"].clone();
        let cards = all["workstreams"].as_array_mut().unwrap();
        cards.push(json!({"id":"ws_01JFW0000000000000000PAY38","title":"PAY-38 Correct taxes","state":"done","updated_at":"2026-12-14T16:10:00Z"}));
        cards.push(json!({"id":"ws_01JFW0000000000000000PAY22","title":"PAY-22 Invoice rounding","state":"archived","updated_at":"2026-12-12T10:20:00Z"}));
        // Show both Home card sizes with event evidence, and the workstream-scoped pin grid.
        let mut home: Value =
            serde_json::from_str(include_str!("../../../fixtures/local_api/topics/home.json"))
                .unwrap();
        let mut pins: Value =
            serde_json::from_str(include_str!("../../../fixtures/local_api/topics/pins.json"))
                .unwrap();
        for pin in pins["response"]["result"]["snapshot"]["pins"]
            .as_array_mut()
            .unwrap()
        {
            pin["workstream_id"] = json!("ws_01JFW0000000000000000PAY42");
        }
        let search: Value = serde_json::from_str(include_str!(
            "../../../fixtures/local_api/methods/search.query.json"
        ))
        .unwrap();
        let hits = &search["response"]["result"]["events"];
        let mut proposal = home["pushes"][0]["data"]["proposal"].take();
        let proposals = home["response"]["result"]["snapshot"]["proposals"]
            .as_array_mut()
            .unwrap();
        proposals[0]["folders"] = json!(["/src/payments"]);
        proposals[0]["events"] = json!([hits[0]["item"], hits[1]["item"]]);
        proposal["events"] = json!([hits[2]["item"]]);
        proposals.push(proposal);
        fake.handle("subscribe", move |r| {
            let data = match r.params["topic"].as_str()? {
                "workstreams" => &snapshot,
                "home" => &home["response"]["result"],
                "pins" => &pins["response"]["result"],
                _ => return None,
            };
            Some((Response::ok(r.id, data).unwrap(), vec![]))
        });
        board = cards.clone();
        fake.answer_with("workstreams.list", Response::ok(0, &all).unwrap());
        // A move answers with the head at 11:30 and pushes it, as the daemon
        // would; --refuse-move answers conflict instead.
        let refuse = std::env::args().any(|a| a == "--refuse-move");
        let heads = std::sync::Mutex::new(all["workstreams"].clone());
        let seq = std::sync::atomic::AtomicU64::new(881);
        fake.handle("workstreams.move", move |r| {
            use armageddon_proto::local_api::{ApiError, ApiErrorCode, wire::encode_line};
            if refuse {
                let changed = ApiError::new(ApiErrorCode::Conflict, "the workstream changed");
                return Some((Response::error(r.id, changed), vec![]));
            }
            let mut heads = heads.lock().ok()?;
            let head = heads
                .as_array_mut()?
                .iter_mut()
                .find(|h| h["id"] == r.params["id"])?;
            head["state"] = r.params["to"].clone();
            head["updated_at"] = json!("2026-12-15T11:30:00Z");
            let n = seq.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let push = json!({"topic":"workstreams","seq":n,
                "data":{"change":"changed","workstream":head.clone()}});
            Some((
                Response::ok(r.id, &*head).ok()?,
                vec![encode_line(&push).ok()?],
            ))
        });
    }
    fake.handle("search.query", |r| {
        let hits = if r.params["section"] == "refs" && r.params["text"] == "PAY-57" {
            serde_json::json!({"refs":[{
                "bridge":"jira","ref":"jira:issue:PAY-57",
                "link_revision":"reviewed-PAY-57","matched":["PAY-57"]
            }]})
        } else {
            serde_json::json!({})
        };
        Some((Response::ok(r.id, &hits).ok()?, vec![]))
    });
    if std::env::args().any(|s| s == "--read-only" || s == "--operate") {
        let mut hello: serde_json::Value = serde_json::from_str(include_str!(
            "../../../fixtures/local_api/methods/hello.json"
        ))
        .unwrap();
        hello["response"]["result"]["capabilities"] = if std::env::args().any(|s| s == "--operate")
        {
            serde_json::json!(["read", "operate"])
        } else {
            serde_json::json!(["read"])
        };
        fake.set_hello(serde_json::from_value(hello["response"].take()).unwrap());
    }
    if std::env::args().any(|s| s == "--refuse-save") {
        use armageddon_proto::local_api::wire::{ApiError, ApiErrorCode};
        fake.handle("proposals.save_draft", |r| {
            Some((
                Response::error(r.id, ApiError::new(ApiErrorCode::Forbidden, "fixture")),
                Vec::new(),
            ))
        });
    }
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
        "../../../fixtures/local_api/methods/workstreams.get.json"
    ))
    .unwrap();
    let mut page = fixture["response"]["result"].clone();
    if std::env::args().any(|a| a == "--partial") {
        page["since_looked"][0]["event"]["truncated"] = serde_json::json!(true);
        page["since_looked"][0]["event"]["text"] = serde_json::json!("@zzz can you look");
        page["since_looked_more"] = serde_json::json!(1);
    }
    let shared = std::sync::Arc::new(std::sync::Mutex::new(page));
    let created = std::sync::Arc::new(std::sync::Mutex::new(serde_json::Value::Null));
    let writing = created.clone();
    fake.handle("workstreams.create", move |r| {
        let mut head = serde_json::from_str::<serde_json::Value>(include_str!(
            "../../../fixtures/local_api/methods/workstreams.create.json"
        ))
        .ok()?["response"]["result"]
            .take();
        head["title"] = r.params["title"].clone();
        head["priority"] = r.params["priority"].clone();
        let links = r.params["links"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|l| serde_json::json!({"bridge":l["bridge"],"ref":l["ref"],"label":l["ref"]}))
            .collect::<Vec<_>>();
        *writing.lock().ok()? =
            serde_json::json!({"head":head,"goal":r.params["goal"],"links":links});
        Some((Response::ok(r.id, &head).ok()?, vec![]))
    });
    let reading = shared.clone();
    fake.handle("workstreams.get", move |r| {
        let new = created.lock().ok()?;
        if new["head"]["id"] == r.params["id"] {
            return Some((Response::ok(r.id, &*new).ok()?, vec![]));
        }
        let p = reading.lock().ok()?;
        if p["head"]["id"] != r.params["id"] {
            let h = board.iter().find(|h| h["id"] == r.params["id"])?;
            return Some((
                Response::ok(r.id, &serde_json::json!({"head":h})).ok()?,
                vec![],
            ));
        }
        Some((Response::ok(r.id, &*p).ok()?, vec![]))
    });
    let omitted = fixture["response"]["result"]["timeline"][6]["event"].clone();
    let conflict = std::env::args().any(|a| a == "--conflict");
    fake.handle("workstreams.mark_shown", move |r| {
        use armageddon_proto::local_api::wire::{ApiError, ApiErrorCode};
        let mut p = shared.lock().ok()?;
        if conflict || p["head"]["id"] != r.params["id"] {
            return Some((
                Response::error(r.id, ApiError::new(ApiErrorCode::Conflict, "fixture")),
                vec![],
            ));
        }
        let shown = r.params["shown"].as_array()?;
        p["since_looked"].as_array_mut()?.retain(|e| {
            !shown.iter().any(|s| {
                s["bridge"] == e["bridge"]
                    && s["id"] == e["event"]["id"]
                    && s["revision"] == e["revision"]
            })
        });
        if p["since_looked_more"] == 1 {
            p["since_looked"].as_array_mut()?.push(omitted.clone());
            p["since_looked_more"] = serde_json::json!(0);
        }
        Some((Response::ok(r.id, &serde_json::json!({})).ok()?, vec![]))
    });
    fake.handle("workstreams.timeline", move |r| {
        if !r.params["before"].is_null() {
            return None;
        }
        let items = fixture["response"]["result"]["timeline"]
            .as_array()?
            .iter()
            .filter(|i| {
                let kind = i["event"]["event"]["kind"].as_str().unwrap_or_default();
                match r.params["filter"].as_str() {
                    Some("messages") => kind.starts_with("message."),
                    Some("pipelines") => {
                        kind.starts_with("pipeline.") || kind.starts_with("deployment.")
                    }
                    Some("as_you") => {
                        i["proposal"]["state"]["state"] == "sent"
                            || i["event"]["event"]["actor"]["is_me"] == true
                    }
                    Some("agents") => false,
                    _ => true,
                }
            })
            .collect::<Vec<_>>();
        let mut page = serde_json::json!({"items":items});
        if r.params["filter"].is_null() || r.params["filter"] == "messages" {
            page["next"] = serde_json::json!("tl-PAY42-0008");
        }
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
