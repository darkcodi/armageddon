//! The order a request is refused in (M4-api-qa): its method (`unknown_method`), then its caller
//! (`forbidden`), and only then its params (`invalid_params`). Each table is read from proto's
//! `Method::ALL`, so a method added there is covered.

#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

mod common;

use armageddon_proto::local_api::{Capability, Method};
use armageddond::api::methods::serves;
use common::api::{Client, Harness, Options, url};
use common::fake::Fake;
use serde_json::{Value, json};

/// Params that fit no method.
fn nonsense() -> Value {
    json!({"id": 5, "nonsense": [1]})
}

/// `method`'s params in its golden, if it has one.
fn golden_params(method: Method) -> Option<Value> {
    let path = format!(
        "{}/../../fixtures/local_api/methods/{}.json",
        env!("CARGO_MANIFEST_DIR"),
        method.as_str()
    );
    let text = std::fs::read_to_string(path).ok()?;
    let golden: Value = serde_json::from_str(&text).unwrap();
    Some(golden["request"]["params"].clone())
}

/// `method` called with `params`, or with none (the request has no `params` at all).
async fn error(c: &mut Client, id: u64, method: Method, params: Option<&Value>) -> Value {
    let mut request = json!({"id": id, "method": method.as_str()});
    if let Some(params) = params {
        request["params"] = params.clone();
    }
    let mut line = serde_json::to_vec(&request).unwrap();
    line.push(b'\n');
    c.write(&line).await.unwrap();
    let answer = c.reply(id).await;
    match answer.get("error") {
        Some(error) => error.clone(),
        None => panic!("{} answered: {answer}", method.as_str()),
    }
}

/// Each way of sending `method`: no params, `{}`, nonsense, and its golden's params.
fn shapes(method: Method) -> Vec<Option<Value>> {
    let mut shapes = vec![None, Some(json!({})), Some(nonsense())];
    shapes.extend(golden_params(method).map(Some));
    shapes
}

#[tokio::test(flavor = "multi_thread")]
async fn a_method_not_served_is_unknown_whatever_its_params_and_whoever_asks() {
    let not_served: Vec<&str> = Method::ALL
        .iter()
        .filter(|m| !serves(**m, false))
        .map(|m| m.as_str())
        .collect();
    for (method, capability) in [
        (Method::WorkstreamsCreate, Capability::Operate),
        (Method::WorkstreamsUpdate, Capability::Operate),
        (Method::WorkstreamsDelete, Capability::Operate),
        (Method::WorkstreamsSetFolders, Capability::Decide),
        (Method::WorkstreamsToolsGet, Capability::Read),
        (Method::WorkstreamsToolsSet, Capability::Decide),
        (Method::ToolsSettingsGet, Capability::Read),
        (Method::ToolsSettingsPut, Capability::Decide),
        (Method::WorkstreamsMove, Capability::Operate),
        (Method::WorkstreamProposalsList, Capability::Read),
        (Method::WorkstreamProposalsApprove, Capability::Operate),
        (Method::WorkstreamProposalsMerge, Capability::Operate),
        (Method::WorkstreamProposalsDiscard, Capability::Operate),
        (Method::CommitmentsAdd, Capability::Operate),
        (Method::CommitmentsUpdate, Capability::Operate),
        (Method::CommitmentsDelete, Capability::Operate),
        (Method::EventsList, Capability::Read),
        (Method::EventsRelink, Capability::Operate),
        (Method::AgentsCompact, Capability::Operate),
        (Method::PinsList, Capability::Read),
        (Method::PinsUnpin, Capability::Operate),
        (Method::PinsPress, Capability::Decide),
        (Method::RulesList, Capability::Read),
        (Method::RulesHistory, Capability::Read),
        (Method::RulesAdd, Capability::Decide),
        (Method::RulesEdit, Capability::Decide),
        (Method::RulesSetEnabled, Capability::Decide),
        (Method::RulesRemove, Capability::Decide),
        (Method::RulesUndo, Capability::Decide),
        (Method::MemoriesHistory, Capability::Read),
        (Method::MemoriesAdd, Capability::Decide),
        (Method::MemoriesEdit, Capability::Decide),
        (Method::MemoriesRemove, Capability::Decide),
        (Method::MemoriesUndo, Capability::Decide),
        (Method::PlaybooksList, Capability::Read),
        (Method::PlaybooksGet, Capability::Read),
        (Method::PlaybooksCreate, Capability::Decide),
        (Method::PlaybooksUpdate, Capability::Decide),
        (Method::PlaybooksDelete, Capability::Decide),
    ] {
        assert_eq!(method.capability(), capability);
        assert!(serves(method, true) && serves(method, false));
    }
    assert_eq!(not_served, ["dev.propose"]);
    assert!(serves(Method::WorkstreamsCreate, false));
    assert_eq!(Method::WorkstreamsCreate.capability(), Capability::Operate);
    assert!(serves(Method::WorkstreamsMarkShown, false));
    assert_eq!(
        Method::WorkstreamsMarkShown.capability(),
        Capability::Operate
    );
    assert!(serves(Method::BridgesEditConnection, true));
    assert!(serves(Method::AutonomyApply, true));
    assert!(serves(Method::ProposalsApproveWorkstream, true));

    let mut h = Harness::start(Options::default()).await;
    let mut app = h.app().await;
    // The app's own connection: Decide.
    let mut id = 1_000;
    for method in Method::ALL.iter().filter(|m| !serves(**m, false)) {
        for params in shapes(*method) {
            id += 1;
            let e = error(&mut app, id, *method, params.as_ref()).await;
            assert_eq!(
                (
                    e["code"].as_str(),
                    e["message"].as_str().map(|m| m.contains(method.as_str()))
                ),
                (Some("unknown_method"), Some(true)),
                "{} {params:?}: {e}",
                method.as_str()
            );
        }
    }
    // A connection without Decide: the app is elsewhere.
    drop(app);
    h.set_app(Some("/nowhere/armageddon".into()));
    h.restart().await;
    let mut armctl = h.client("armctl").await;
    for method in Method::ALL.iter().filter(|m| !serves(**m, false)) {
        for params in shapes(*method) {
            id += 1;
            let e = error(&mut armctl, id, *method, params.as_ref()).await;
            assert_eq!(
                e["code"],
                "unknown_method",
                "{} {params:?}: {e}",
                method.as_str()
            );
        }
    }
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_decide_method_is_forbidden_before_its_params_are_read() {
    let mut h = Harness::start(Options::default()).await;
    // The app is elsewhere: no connection of this test may decide.
    h.set_app(Some("/nowhere/armageddon".into()));
    h.restart().await;
    let mut armctl = h.client("armctl").await;
    let decide: Vec<Method> = Method::ALL
        .iter()
        .copied()
        .filter(|m| m.capability() == Capability::Decide && serves(*m, false))
        .collect();
    assert!(decide.len() >= 10, "{decide:?}");
    let mut id = 1_000;
    for method in decide {
        for params in [None, Some(json!({})), Some(nonsense())] {
            id += 1;
            let e = error(&mut armctl, id, method, params.as_ref()).await;
            assert_eq!(
                (e["code"].as_str(), e["capability"].as_str()),
                (Some("forbidden"), Some("decide")),
                "{} {params:?}: {e}",
                method.as_str()
            );
        }
    }
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn dev_propose_is_served_with_dev_alone() {
    let h = Harness::start(Options {
        dev: true,
        ..Options::default()
    })
    .await;
    let mut app = h.app().await;
    let e = error(&mut app, 1_001, Method::DevPropose, Some(&json!({}))).await;
    assert_eq!(
        (e["code"].as_str(), e["path"].as_str()),
        (Some("invalid_params"), Some("key")),
        "{e}"
    );
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_served_allowed_method_with_bad_params_is_refused_at_their_path() {
    let h = Harness::start(Options::default()).await;
    let fake = Fake::start().await;
    let mut app = h.app().await;
    app.ok("bridges.register", url("b1", "B1", &fake.url)).await;
    // Operate, by armctl.
    let mut armctl = h.client("armctl").await;
    let e = armctl.err("bridges.set_enabled", json!({"id": "b1"})).await;
    assert_eq!(
        (e["code"].as_str(), e["path"].as_str()),
        (Some("invalid_params"), Some("enabled")),
        "{e}"
    );
    // Decide, by the app.
    let e = app
        .err(
            "proposals.approve",
            json!({"id": "prop_00000000000000000000000000", "revision": 1,
                   "payload_hash": "not a hash"}),
        )
        .await;
    assert_eq!(
        (e["code"].as_str(), e["path"].as_str()),
        (Some("invalid_params"), Some("payload_hash")),
        "{e}"
    );
    h.stop_now().await;
}
