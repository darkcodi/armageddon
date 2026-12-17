//! Agents frame harness. Run on a private screen. G A shows the list, the
//! investigator opens the permission and the coder opens the question.
//! Use `--review-links` for the completed session, finding and workstream.
//! Use `--review-working`, `--review-done`, `--review-failed` or `--historical` for !118.
//! Use `--incident`, `--incident-working`, `--incident-done` or `--incident-failed` for an automatic search.
//! Use `--question` for the question frame's later clock. For the Inbox use
//! `--inbox-question`, `--held` or `--offline` and J to open a waiting ask.
#![allow(clippy::unwrap_used)]
#[path = "../src/agents/fixtures.rs"]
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
use serde_json::json;

fn main() {
    if std::env::args().any(|arg| arg == "--fixture-terminal") {
        return fixture_terminal();
    }
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
    let (coder, ask) = fixtures::coder();
    let incident = std::env::args().find(|a| {
        matches!(
            a.as_str(),
            "--incident" | "--incident-working" | "--incident-done" | "--incident-failed"
        )
    });
    let mut inbox = fixtures::read("topics/inbox.json")["response"]["result"].take();
    let mut agent_list = None;
    let agent = if let Some(mode) = incident {
        let (mut page, search) = fixtures::incident();
        if mode == "--incident" {
            inbox["snapshot"]["asks"] = json!([search]);
        } else {
            inbox["snapshot"]["asks"] = json!([]);
            let state = if mode == "--incident-working" {
                json!({"state":"working"})
            } else {
                page.head.ended_at = Some("2026-12-15T11:22:00Z".parse().unwrap());
                page.head.running_since = None;
                if mode == "--incident-done" {
                    json!({"state":"done"})
                } else {
                    json!({"state":"failed","why":{"failure":"error","text":"The search was unavailable"},"retry":true})
                }
            };
            page.head.state = serde_json::from_value(state).unwrap();
        }
        agent_list = Some(fixtures::incident_list(&page));
        page
    } else {
        fixtures::investigator()
    };
    if std::env::args().any(|arg| arg == "--investigate-refused") {
        fake.answer_with(
            "agents.investigate",
            serde_json::from_value(
                json!({"id":0,"error":{"code":"conflict","message":"the proposal has changed"}}),
            )
            .unwrap(),
        );
    } else if std::env::args().any(|arg| arg == "--investigate-wait") {
        fake.silence("agents.investigate");
    } else {
        fake.answer_with("agents.investigate", Response::ok(0, &agent.head).unwrap());
    }
    let earlier = fixtures::read("topics/agents.json")["response"]["result"]["snapshot"].take();
    let other = earlier["current"]
        .as_array()
        .unwrap()
        .iter()
        .chain(earlier["earlier"].as_array().unwrap())
        .cloned()
        .collect::<Vec<_>>();
    let review = std::env::args().find_map(|arg| match arg.as_str() {
        "--review-links" => {
            let (page, card, stream) = fixtures::linked_review();
            fake.answer_with("workstreams.get", Response::ok(0, &stream).unwrap());
            fake.handle("proposals.get", move |r| {
                (r.params["id"] == card["brief"]["id"])
                    .then(|| (Response::ok(r.id, &card).unwrap(), vec![]))
            });
            Some(page)
        }
        "--review-working" => Some(fixtures::reviewer(fixtures::Review::Working, true)),
        "--review-done" => Some(fixtures::reviewer(fixtures::Review::Done, true)),
        "--review-failed" => Some(fixtures::reviewer(fixtures::Review::Failed, true)),
        "--historical" => Some(fixtures::reviewer(fixtures::Review::Failed, false)),
        _ => None,
    });
    let agent_list = agent_list.or_else(|| review.as_ref().map(fixtures::review_list));
    let session = move |id: &str| {
        if let Some(page) = review.as_ref().filter(|p| p.head.id.as_str() == id) {
            return json!(page);
        }
        if id == agent.head.id.as_str() {
            return json!(agent);
        }
        if id == coder.head.id.as_str() {
            return json!(coder);
        }
        json!({"head":other.iter().find(|s|s["id"]==id)})
    };
    // Open live runs only this fixture child in a private directory.
    let live = fixtures::read("methods/agents.open_live.json")["response"]["result"]["live"].take();
    let offer = json!({"live":live, "program":std::env::current_exe().unwrap(),
        "args":["--fixture-terminal"], "cwd":dir.path(), "env":[]});
    fake.answer_with("agents.open_live", Response::ok(0, &offer).unwrap());
    fake.answer_with("agents.live_started", Response::ok(0, &json!({})).unwrap());
    let back = session.clone();
    fake.handle("agents.hand_back", move |r| {
        Some((
            Response::ok(r.id, &back(r.params["session"].as_str()?)["head"]).ok()?,
            vec![],
        ))
    });
    let get = session.clone();
    fake.handle("agents.get", move |r| {
        Some((
            Response::ok(r.id, &get(r.params["session"].as_str()?)).ok()?,
            vec![],
        ))
    });
    if std::env::args().any(|a| a == "--inbox-question") {
        inbox["snapshot"]["asks"] = json!([ask]);
    }
    if std::env::args().any(|a| a == "--held") {
        inbox["snapshot"]["focus"] =
            json!({"started_at":"2026-12-15T11:23:00Z","until":"2026-12-15T12:24:00Z","held":7});
    }
    fake.handle("subscribe", move |r| {
        let topic = r.params["topic"].as_str()?;
        if topic == "agents" {
            return Some((Response::ok(r.id, agent_list.as_ref()?).ok()?, vec![]));
        }
        if topic == "inbox" {
            return Some((Response::ok(r.id, &inbox).ok()?, vec![]));
        }
        let id = topic.strip_prefix("agent:")?;
        Some((
            Response::ok(r.id, &json!({"topic":topic,"seq":1,"snapshot":session(id)})).ok()?,
            vec![],
        ))
    });
    fake.answer_with("agents.waiting", Response::ok(0, &ask).unwrap());
    let config = Config {
        socket: Ok(fake.path().to_owned()),
        cache: None,
        backoff: vec![std::time::Duration::from_secs(1)],
        start_patience: std::time::Duration::from_secs(10),
        binary: None,
        starter: std::sync::Arc::new(|| Err(std::io::Error::other("fixture"))),
    };
    if std::env::args().any(|a| a == "--offline") {
        std::thread::spawn(move || {
            if fake.wait_for("proposals.get", 1) {
                fake.hang_up();
            }
        });
    }
    gpui_platform::application()
        .with_assets(assets::Assets)
        .run(move |cx| {
            gpui_component::init(cx);
            assets::load_fonts(cx).unwrap();
            theme::init(cx).unwrap();
            keys::bind(cx);
            motion::follow(cx);
            let at = if std::env::args().any(|a| a == "--question" || a == "--inbox-question") {
                "2026-12-15T11:26:30Z"
            } else {
                "2026-12-15T11:24:00Z"
            };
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

/// The agent-live frame's text through the real PTY. No command is run.
fn fixture_terminal() {
    use std::io::Write as _;
    print!("\x1b[2mcoder · ~/src/pay/api · fix/minor-units\x1b[0m\n\n\x1b[94m›\x1b[0m cargo test -p billing\n\
\x1b[2m   Compiling billing v0.14.0 (~/src/pay/api/billing)
    Finished test profile [unoptimized + debuginfo] target(s) in 4.81s
     Running unittests src/lib.rs\x1b[0m

running 42 tests
test invoice::tests::total_matches ... \x1b[92mok\x1b[0m
test proration::tests::test_full_month ... \x1b[92mok\x1b[0m
test proration::tests::test_partial_month ... \x1b[92mok\x1b[0m
test proration::tests::test_proration ... \x1b[91mFAILED\x1b[0m

failures:

---- proration::tests::test_proration stdout ----
thread 'proration::tests::test_proration' panicked at src/billing/proration.rs:112:9:
assertion `left == right` failed
  left: 9999
 right: 10000

test result: \x1b[91mFAILED\x1b[0m. 41 passed; 1 failed; 0 ignored; finished in 0.04s

\x1b[94m›\x1b[0m \x1b[2mPaused by Armageddon: you're driving\x1b[0m

\x1b[92m$\x1b[0m cargo test -p billing proration -- --nocapture");
    let _ = std::io::stdout().flush();
    let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
}
