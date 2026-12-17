//! The local agents API on an isolated daemon. The library starts without a model.

#![allow(clippy::unwrap_used)]

mod common;

use armageddon_core::store::{MayPropose, SessionRecord};
use armageddon_proto::local_api::agents::transcript::EntryWhat;
use armageddon_proto::local_api::agents::{Held, SessionState};
use armageddon_proto::local_api::{AgentRole, ModelName, SessionId};
use common::api::{Harness, Options};
use common::golden;
use serde_json::{Value, json};

fn session(n: u32) -> SessionRecord {
    let at = jiff::Timestamp::now().into();
    SessionRecord {
        id: SessionId::try_from(format!("ses_01JFQ{n:021}").as_str()).unwrap(),
        role: AgentRole::Assistant,
        workstream: None,
        thread: None,
        proposes: MayPropose::Any,
        cwd: "/unused".into(),
        claude: format!("0193f000-0000-7000-8000-{n:012}"),
        model: ModelName::try_from("fake").unwrap(),
        state: SessionState::Queued {
            why: Held::AtOnce,
            since: at,
        },
        started_at: at,
        ended_at: None,
        ran_ms: 0,
        running_since: None,
        cost_micros: None,
        host: "{}".into(),
    }
}

fn params(method: &str) -> Value {
    golden::load(&format!("methods/{method}.json"))["request"]["params"].clone()
}

#[tokio::test]
async fn read_pages_and_errors_without_a_host() {
    let h = Harness::start(Options::default()).await;
    let mut c = h.client("armctl").await;
    assert_eq!(c.ok("agents.list", json!({})).await, json!({"sessions":[]}));
    let id = h
        .daemon()
        .store()
        .call(|s| {
            let mut r = session(1);
            let at = r.started_at;
            s.save_session(&r, at).unwrap();
            for n in 1..=55 {
                s.append_entry(
                    &r.id,
                    at,
                    &EntryWhat::Words {
                        text: n.to_string(),
                    },
                )
                .unwrap();
            }
            r.state = SessionState::Stopped;
            r.ended_at = Some(at);
            s.save_session(&r, at).unwrap();
            Ok(r.id)
        })
        .await
        .unwrap();
    let page = c.ok("agents.list", json!({})).await;
    let view = c.ok("agents.get", json!({"session":id})).await;
    assert_eq!(page["sessions"][0], view["head"]);
    assert_eq!(view["head"]["id"], id.as_str());
    assert_eq!(view["entries"][0]["n"], 55);
    assert_eq!(view["entries"].as_array().unwrap().len(), 50);
    let older = c
        .ok(
            "agents.transcript",
            json!({"session":id,"before":view["next"]}),
        )
        .await;
    assert_eq!(older["entries"][0]["n"], 5);
    assert_eq!(older["entries"][4]["n"], 1);
    for method in ["agents.list", "agents.transcript"] {
        let error = c.err(method, json!({"session":id,"before":"bad"})).await;
        assert_eq!(error["code"], "invalid_params");
        assert_eq!(error["path"], "before");
    }
    for method in ["agents.get", "agents.transcript"] {
        assert_eq!(
            c.err(method, json!({"session":session(2).id})).await["code"],
            "not_found"
        );
    }
    h.stop_now().await;
}

#[tokio::test]
async fn settings_survive_without_a_host_and_reject_stale_revisions() {
    let mut h = Harness::start(Options::default()).await;
    let mut c = h.app().await;
    let mut settings = c.ok("agents.settings_get", json!({})).await;
    settings["total"]["at_once"] = json!(7);
    let put = json!({"settings":settings});
    let saved = c.ok("agents.settings_put", put.clone()).await;
    assert_eq!(saved["total"]["at_once"], 7);
    assert_eq!(saved["revision"], 1);
    assert_eq!(c.err("agents.settings_put", put).await["code"], "conflict");
    let mut bad = json!({"settings":saved});
    bad["settings"]["total"]["at_once"] = json!(0);
    let err = c.err("agents.settings_put", bad).await;
    assert_eq!(err["code"], "invalid_params");
    assert_eq!(err["path"], "settings.total.at_once");
    h.restart().await;
    assert_eq!(
        h.app().await.ok("agents.settings_get", json!({})).await,
        saved
    );
    h.stop_now().await;
}

#[tokio::test]
async fn commands_require_a_host_and_only_the_app_can_answer_or_start() {
    let mut h = Harness::start(Options::default()).await;
    let mut app = h.app().await;
    let decide = [
        "agents.answer_permission",
        "agents.answer_question",
        "agents.message",
        "agents.retry",
        "agents.open_live",
        "agents.live_started",
        "agents.hand_back",
        "agents.investigate",
    ];
    for method in decide.into_iter().chain(["agents.stop"]) {
        let error = app.err(method, params(method)).await;
        assert_eq!(error["code"], "unavailable", "{method}");
        assert!(!error["message"].as_str().unwrap().is_empty());
    }
    h.set_app(Some("/nowhere/armageddon".into()));
    h.restart().await;
    let mut cli = h.client("armctl").await;
    for method in decide.into_iter().chain(["agents.settings_put"]) {
        let error = cli.err(method, params(method)).await;
        assert_eq!(error["code"], "forbidden", "{method}");
        assert_eq!(error["capability"], "decide");
    }
    assert_eq!(
        cli.err("agents.stop", params("agents.stop")).await["code"],
        "unavailable"
    );
    cli.ok("agents.settings_get", json!({})).await;
    h.stop_now().await;
}
