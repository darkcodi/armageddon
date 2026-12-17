//! A private Ask conversation. Pass --working to show the in-progress turn.
//! With --uncertain, sending a question produces no confirmed receipt.
//! With --unavailable, the assistant refuses a question without starting a turn.
//! Use --walkthrough with the pay/api review selected.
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
use armageddon_proto::local_api::wire::{ApiError, ApiErrorCode, Response};
use gpui::AppContext as _;
use gpui_component::Root;
use serde_json::json;
use std::sync::Arc;

fn main() {
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
    let now = "2026-12-15T11:24:00Z".parse().unwrap();
    let working = std::env::args().any(|a| a == "--working");
    if let Some(code) = std::env::args().find_map(|arg| match arg.as_str() {
        "--uncertain" => Some(ApiErrorCode::Internal),
        "--unavailable" => Some(ApiErrorCode::Unavailable),
        _ => None,
    }) {
        fake.answer_with(
            "agents.ask",
            Response::error(0, ApiError::new(code, "fixture")),
        );
    }
    let session = "ses_01JFN00000000000ASSISTANT1";
    let topic = format!("agent:{session}");
    let walk = std::env::args().any(|a| a == "--walkthrough");
    let mut steps = Vec::new();
    let entries = if walk {
        use armageddon_proto::local_api::agents::assistant::{StepKind, WalkthroughStep};
        let mut answer = String::new();
        for (kind,body) in StepKind::REVIEW.into_iter().zip([
            "It adds a retry budget to PaymentClient::charge. Each failed call spends a token, and a background task refills 10 tokens a second.",
            "Previously a fixed cap stopped each charge. Now a charge retries while it can get another token.",
            "A slow charge can keep retrying when refills outpace its failures.",
            "The retry test runs with a single thread. It never refills the budget during a charge.",
            "A per-charge cap would bound the retries even under concurrent refills.",
        ]) {
            let start=answer.chars().count();
            answer.push_str(body);
            steps.push(WalkthroughStep{kind,start,end:answer.chars().count()});
            answer.push('\n');
        }
        json!([
            {"n":2,"at":now,"what":{"entry":"words","text":answer}},
            {"n":1,"at":now,"what":{"entry":"you","text":"Walk me through"}}
        ])
    } else if working {
        json!([
        {"n":5,"at":now,"what":{"entry":"words","text":"tests/retry.rs covers the budget with one thread only. Nothing refills the budget while a charge is retrying, so the case in your comment isn’t tested"}},
        {"n":4,"at":now,"what":{"entry":"tool","call":{"tool":"events_search","query":"pay/api!118"}}},
        {"n":3,"at":now,"what":{"entry":"tool","call":{"tool":"grep","pattern":"max_retries"},"outcome":{"status":"ok"}}},
        {"n":2,"at":now,"what":{"entry":"tool","call":{"tool":"read","path":"tests/retry.rs"},"outcome":{"status":"ok"}}},
        {"n":1,"at":now,"what":{"entry":"you","text":"Is the retry cap tested anywhere?"}}])
    } else {
        json!([
        {"n":4,"at":now,"what":{"entry":"words","text":"Dana’s reply is ready to review. The checkout issue is still waiting on your decision."}},
        {"n":3,"at":now,"what":{"entry":"you","text":"Which should I look at first?"}},
        {"n":2,"at":now,"what":{"entry":"words","text":"Two people are waiting on you."}},
        {"n":1,"at":now,"what":{"entry":"you","text":"What am I blocking?"}}])
    };
    let state = if working { "working" } else { "idle" };
    let snapshot = json!({"head":{"id":session,"role":"assistant","model":"claude-opus-5-5","state":{"state":state},"started_at":now,"ran_ms":0},"entries":entries});
    fake.answer_with(
        "agents.assistant",
        Response::ok(0, &json!({"session":session})).unwrap(),
    );
    let details = if walk {
        json!([{"detail":"walkthrough","n":1,"proposal":"prop_01JFP000000000000000000003","revision":1},
               {"detail":"answer","n":2,"question_n":1,"steps":steps}])
    } else if working {
        json!([])
    } else {
        json!([{"detail":"answer","n":2,"question_n":1,"citations":[{"citation":"proposal","id":"prop_01JFP000000000000000000001","revision":1},{"citation":"workstream","id":"ws_01JFW000000000000000CHK231"}]}])
    };
    fake.answer_with(
        "agents.ask_details",
        Response::ok(0, &json!({"session":session,"details":details})).unwrap(),
    );
    fake.handle("subscribe", move |r| {
        (r.params["topic"] == topic).then(|| {
            (
                Response::ok(r.id, &json!({"topic":topic,"seq":9,"snapshot":snapshot})).unwrap(),
                vec![],
            )
        })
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
    suggestions(&fake);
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
            let options = chrome::options("Armageddon", 1440., 900., (1024., 680.), cx);
            cx.open_window(options, |window, cx| {
                let shell = cx.new(|cx| Shell::new(Default::default(), cx));
                window.focus(&shell.read(cx).first_focus(cx), cx);
                shell.update(cx, |s, cx| {
                    s.watch_focus(window, cx);
                });
                cx.new(|cx| Root::new(shell, window, cx))
            })
            .detach();
            cx.activate(true);
        });
}

// This local operation shares neither questions nor messages with the fixture assistant.
fn suggestions(fake: &FakeDaemon) {
    use armageddon_proto::local_api::wire::{ApiError, ApiErrorCode};
    let lost_apply = std::env::args().any(|a| a == "--lost-apply");
    let lost_undo = std::env::args().any(|a| a == "--lost-undo");
    let until = "2026-12-21T17:00:00Z";
    let id = "def_01JFP000000000000000000001";
    let items = json!([
        {"id":"prop_01JFP000000000000000000006","suggestion":{"suggestion":"workstream.start","title":"PAY-57 Webhook retries","state":"next"},"held":false},
        {"id":"prop_01JFP000000000000000000007","suggestion":{"suggestion":"bridge.setup","bridge":"jira"},"held":true},
        {"id":"prop_01JFP000000000000000000008","suggestion":{"suggestion":"rule.add","name":"Hide daily CI summaries","dismissed":3,"since":"2026-12-11T17:00:00Z"},"held":true}
    ]);
    let preview = json!({"revision":"set_42","until":until,"items":items,"too_many":false});
    fake.answer_with(
        "proposals.preview_defer_suggestions",
        Response::ok(0, &preview).unwrap(),
    );
    let active =
        json!({"id":id,"at":"2026-12-15T11:24:00Z","until":until,"items":items,"status":"active"});
    let stored = Arc::new(std::sync::Mutex::new(None::<serde_json::Value>));
    let state = stored.clone();
    let conflict = std::env::args().any(|arg| arg == "--conflict");
    fake.handle("proposals.defer_suggestions", move |r| {
        if lost_apply {
            return Some((
                Response::error(r.id, ApiError::new(ApiErrorCode::Internal, "fixture")),
                vec![],
            ));
        }
        if conflict || r.params["revision"] != "set_42" || r.params["until"] != until {
            return Some((
                Response::error(r.id, ApiError::new(ApiErrorCode::Conflict, "revision")),
                vec![],
            ));
        }
        *state.lock().ok()? = Some(active.clone());
        Some((Response::ok(r.id, &active).ok()?, vec![]))
    });
    let state = stored.clone();
    fake.handle("proposals.undo_defer", move |r| {
        let mut lock = state.lock().ok()?;
        let receipt = lock.as_mut()?;
        if r.params["id"] != id {
            return None;
        }
        if lost_undo {
            *lock = None;
            return Some((
                Response::error(r.id, ApiError::new(ApiErrorCode::Internal, "fixture")),
                vec![],
            ));
        }
        receipt["status"] = json!("undone");
        Some((Response::ok(r.id, receipt).ok()?, vec![]))
    });
    fake.handle("proposals.suggestion_deferral", move |r| {
        let receipt = stored.lock().ok()?;
        let result = match &*receipt {
            Some(value) if r.params == json!({}) || r.params == json!({"id":id}) => {
                json!({"receipt":value})
            }
            _ => json!({}),
        };
        Some((Response::ok(r.id, &result).ok()?, vec![]))
    });
}
