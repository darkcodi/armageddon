//! Isolated workstream frames. Select PAY-42 in the sidebar to see its Inbox.
//! The plus next to Workstreams opens New workstream. Its picker has PAY-57 on Jira.
//! --partial leaves one partial body and an omitted event, --conflict simulates an edit.
//! --board includes Home proposals, pins, Lead chat and a subagent transcript for PAY-42.
//! A move pushes the head at 11:30 or answers conflict with --refuse-move.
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
use serde_json::{Value, json};

// Use the same ids on the agent list, the individual session topics and agents.get.
// The generic agents.get example belongs to an unrelated investigation.
fn board_sessions() -> (Value, [Value; 2]) {
    let mut agents: Value = serde_json::from_str(include_str!(
        "../../../fixtures/local_api/topics/agents.json"
    ))
    .unwrap();
    let list = &mut agents["response"]["result"]["snapshot"];
    let mut drafter = list["earlier"][1].clone();
    let mut lead = list["current"][2].clone();
    lead["workstream"] = drafter["workstream"].clone();
    drafter["capability"] = json!("read_only");
    drafter["label"] = json!("Draft a reply about the rounding fix");
    drafter["parent_session"] = lead["id"].clone();
    list["current"][2] = lead.clone();
    list["earlier"][1] = drafter.clone();
    let inbox: Value = serde_json::from_str(include_str!(
        "../../../fixtures/local_api/topics/inbox.json"
    ))
    .unwrap();
    let proposal = &inbox["response"]["result"]["snapshot"]["rows"][2];
    // agents.get and agent topic snapshots deliver the newest entry first.
    let chat = json!({"head":lead, "entries":[
        {"n":4,"at":"2026-12-15T11:18:00Z","what":{"entry":"proposal_created","proposal":proposal}},
        {"n":3,"at":"2026-12-15T11:17:00Z","what":{"entry":"subagent_spawned","session":drafter["id"],"label":drafter["label"]}},
        {"n":2,"at":"2026-12-15T11:16:30Z","what":{"entry":"words","text":"### Rounding fix summary\n\nThe fix is in **pay/api!123** ([GitLab MR](https://gitlab.example.com/pay/api/-/merge_requests/123)). Dana asked for an update before Thursday’s release.\n\n- Switched `refund_minor_units` to *half-even* rounding\n- Added regression coverage for `0.005` boundaries\n\n| Check | Status |\n| --- | --- |\n| `cargo test -p billing` | Passed |\n| Approvals | 1 of 2 |\n\n```rust\nlet rounded = amount.round_ties_even();\n```"}},
        {"n":1,"at":"2026-12-15T11:16:00Z","what":{"entry":"you","text":"Which release has the **rounding** fix for `PAY-42`?"}}
    ]});
    let transcript = json!({"head":drafter,"entries":[
        {"n":2,"at":"2026-12-15T11:18:00Z","what":{"entry":"proposal_created","proposal":proposal}},
        {"n":1,"at":"2026-12-15T11:17:00Z","what":{"entry":"words","text":"I’ll check the merge request and Dana’s thread before drafting a reply."}}
    ]});
    (agents["response"]["result"].take(), [chat, transcript])
}

#[test]
fn board_transcripts_match_listed_sessions_and_workstream() {
    use armageddon_proto::local_api::agents::{AgentList, AgentSession};
    let (agents, sessions) = board_sessions();
    let list: AgentList = serde_json::from_value(agents["snapshot"].clone()).unwrap();
    for session in sessions {
        let session: AgentSession = serde_json::from_value(session).unwrap();
        assert!(
            list.current
                .iter()
                .chain(&list.earlier)
                .any(|s| s == &session.head)
        );
        assert_eq!(
            session.head.workstream.unwrap().id.as_str(),
            "ws_01JFW0000000000000000PAY42"
        );
        assert!(!session.entries.is_empty());
        assert!(session.entries.windows(2).all(|pair| pair[0].n > pair[1].n));
    }
}

fn main() {
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
    let mut board = Vec::new();
    if std::env::args().any(|a| a == "--board") {
        let (agents, sessions) = board_sessions();
        let mut topic: Value = serde_json::from_str(include_str!(
            "../../../fixtures/local_api/topics/workstreams.json"
        ))
        .unwrap();
        let next = topic["pushes"][0]["data"]["workstream"].take();
        let mut snapshot = topic["response"]["result"].take();
        snapshot["snapshot"]["workstreams"][2]["lead_session"] = sessions[0]["head"]["id"].clone();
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
        let details = sessions.clone();
        fake.handle("agents.get", move |r| {
            let session = details
                .iter()
                .find(|p| p["head"]["id"] == r.params["session"])?;
            Some((Response::ok(r.id, session).unwrap(), vec![]))
        });
        fake.handle("subscribe", move |r| {
            if let Some(id) = r.params["topic"].as_str()?.strip_prefix("agent:") {
                let session = sessions.iter().find(|p| p["head"]["id"] == id)?;
                let sub = json!({"topic":r.params["topic"],"seq":1,"snapshot":session});
                return Some((Response::ok(r.id, &sub).unwrap(), vec![]));
            }
            let data = match r.params["topic"].as_str()? {
                "agents" => &agents,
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
    if let Some(head) = board.iter().find(|h| h["id"] == page["head"]["id"]) {
        page["head"]["lead_session"] = head["lead_session"].clone();
    }
    if std::env::args().any(|a| a == "--partial") {
        page["since_looked"][0]["event"]["truncated"] = serde_json::json!(true);
        page["since_looked"][0]["event"]["text"] = serde_json::json!("@zzz can you look");
        page["since_looked_more"] = serde_json::json!(1);
    }
    let ws_titles: Vec<Value> = board
        .iter()
        .map(|h| json!({"id": h["id"], "title": h["title"]}))
        .collect();
    let initial_events: Vec<Value> = fixture["response"]["result"]["timeline"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|i| i["item"] == "event")
        .map(|i| {
            json!({
                "event": i["event"],
                "status": {
                    "status": "linked",
                    "workstreams": [{
                        "id": fixture["response"]["result"]["head"]["id"],
                        "title": fixture["response"]["result"]["head"]["title"],
                    }]
                },
                "why": "Linked to PAY-42",
            })
        })
        .collect();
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
    let noting = shared.clone();
    let note_seq = std::sync::atomic::AtomicU32::new(3);
    fake.handle("workstreams.note", move |r| {
        let text = r.params["text"].as_str()?.trim().to_owned();
        if text.is_empty() {
            return None;
        }
        let n = note_seq.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let note = json!({
            "id": format!("note_01JFN000000000000000000{n:03}"),
            "text": text,
            "by": {"by": "you"},
            "at": "2026-12-15T11:24:00Z"
        });
        let mut p = noting.lock().ok()?;
        if p["head"]["id"] == r.params["id"] {
            if let Some(arr) = p["notes"].as_array_mut() {
                arr.insert(0, note.clone());
            } else {
                p["notes"] = json!([note.clone()]);
            }
        }
        Some((Response::ok(r.id, &note).ok()?, vec![]))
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
    let event_rows = std::sync::Arc::new(std::sync::Mutex::new(initial_events));
    let event_rows_list = event_rows.clone();
    fake.handle("events.list", move |r| {
        let rows = event_rows_list.lock().ok()?;
        let bridge_f = r.params["bridge"].as_str();
        let ws_f = r.params["workstream_id"].as_str();
        let query_f = r.params["query"].as_str().map(str::to_lowercase);
        let items: Vec<Value> = rows
            .iter()
            .filter(|row| {
                if let Some(b) = bridge_f
                    && row["event"]["bridge"].as_str() != Some(b)
                {
                    return false;
                }
                if let Some(ws) = ws_f {
                    let linked = row["status"]["workstreams"]
                        .as_array()
                        .is_some_and(|arr| arr.iter().any(|w| w["id"].as_str() == Some(ws)));
                    if !linked {
                        return false;
                    }
                }
                if let Some(q) = &query_f
                    && !row["event"].to_string().to_lowercase().contains(q)
                {
                    return false;
                }
                true
            })
            .cloned()
            .collect();
        Some((Response::ok(r.id, &json!({"items": items})).ok()?, vec![]))
    });
    fake.handle("events.relink", move |r| {
        let mut rows = event_rows.lock().ok()?;
        let row = rows.iter_mut().find(|row| {
            row["event"]["bridge"] == r.params["bridge"]
                && row["event"]["event"]["id"] == r.params["event_id"]
        })?;
        let ids: Vec<String> = r.params["workstream_ids"]
            .as_array()?
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect();
        if ids.is_empty() {
            row["status"] = json!({"status": "discarded"});
            row["why"] = json!("Manually unlinked");
        } else {
            let linked: Vec<Value> = ids
                .iter()
                .map(|id| {
                    ws_titles
                        .iter()
                        .find(|w| w["id"].as_str() == Some(id.as_str()))
                        .cloned()
                        .unwrap_or_else(|| json!({"id": id, "title": id}))
                })
                .collect();
            row["status"] = json!({"status": "linked", "workstreams": linked});
            row["why"] = json!("Manually linked");
        }
        Some((Response::ok(r.id, &*row).ok()?, vec![]))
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
