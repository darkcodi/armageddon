//! BRIEF §10's cards, ready for `dev.propose` (`fixtures/cards/`): each is a `dev.propose`'s
//! params that pass its checks, a payload SPEC §15.2 takes, a kind its bridge declares, and
//! nothing named that the scenarios don't hold.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::path::{Path, PathBuf};

use armageddon_bridge::testing::FakeDaemon;
use armageddon_mock::{Mock, Scenario};
use armageddon_proto::local_api::dev::{DevPropose, Target};
use common::*;
use serde_json::Value;

/// The cards: every preview kind of sheet-previews but pagerduty's, which no scenario has.
const CARDS: [&str; 9] = [
    "approve-123",
    "assign-pay57",
    "comment-118",
    "comment-pay42",
    "move-pay42",
    "post-oncall",
    "react-priya",
    "reply-118",
    "reply-dana",
];

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The scenario a ref belongs to: its source is the scenario's name.
fn scenario_of(r#ref: &str) -> Scenario {
    let source = r#ref.split(':').next().unwrap();
    Scenario::named(source).unwrap_or_else(|e| panic!("{ref}: no scenario {source}: {e}"))
}

/// Every string in `value` that is a ref of a source a scenario plays.
fn refs(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::String(s)
            if ["slack:", "jira:", "gitlab:", "splunk:", "confluence:"]
                .iter()
                .any(|p| s.starts_with(p)) =>
        {
            out.push(s.clone());
        }
        Value::Array(items) => items.iter().for_each(|v| refs(v, out)),
        Value::Object(map) => map.values().for_each(|v| refs(v, out)),
        _ => {}
    }
}

/// What is wrong with the card `name`, in words; nothing when it is right.
fn wrong_with(name: &str) -> Vec<String> {
    let path = root().join(format!("fixtures/cards/{name}.json"));
    let text = std::fs::read_to_string(&path).unwrap();
    let value: Value = serde_json::from_str(&text).unwrap();
    let card: DevPropose = match serde_json::from_value(value.clone()) {
        Ok(card) => card,
        Err(e) => return vec![format!("{name}: not dev.propose's params: {e}")],
    };
    let mut wrong = Vec::new();
    if serde_json::to_value(&card).unwrap() != value {
        wrong.push(format!("{name}: not in canonical form"));
    }
    if let Err(problems) = card.check() {
        wrong.push(format!("{name}: dev.propose refuses it: {problems:?}"));
    }
    if card.key.as_str() != format!("card-{name}") {
        wrong.push(format!("{name}: its key is {}", card.key.as_str()));
    }

    let kind = card.kind.as_str();
    let schema = root().join(format!("protocol/v1/schemas/action-payload/{kind}.json"));
    let schema: Value = serde_json::from_str(&std::fs::read_to_string(schema).unwrap()).unwrap();
    let validator = jsonschema::options()
        .should_validate_formats(true)
        .build(&schema)
        .unwrap();
    for error in validator.iter_errors(&card.payload) {
        wrong.push(format!(
            "{name}: its payload fails {kind}'s schema at {}: {error}",
            error.instance_path()
        ));
    }

    let bridge = Scenario::named(card.bridge.as_str()).unwrap();
    if !bridge.action_kinds().any(|k| k == kind) {
        wrong.push(format!(
            "{name}: {} declares no {kind}",
            card.bridge.as_str()
        ));
    }

    // Everything it names: the payload's refs, the events and objects of its context, the
    // packet's sources and the new workstream's links.
    let mut named = Vec::new();
    refs(&card.payload, &mut named);
    named.extend(card.context.events.iter().map(|e| e.as_str().to_owned()));
    named.extend(
        card.context
            .objects
            .iter()
            .map(|o| o.object.r#ref.as_str().to_owned()),
    );
    named.extend(
        card.packet
            .sources
            .iter()
            .filter_map(|s| s.r#ref.as_ref())
            .map(|r| r.as_str().to_owned()),
    );
    if let Target::New { links, .. } = &card.workstream {
        named.extend(links.iter().map(|l| l.as_str().to_owned()));
    }
    if named.is_empty() {
        wrong.push(format!("{name}: names nothing"));
    }
    for r#ref in named {
        if !scenario_of(&r#ref).holds(&r#ref) {
            wrong.push(format!("{name}: no scenario holds {ref}"));
        }
    }
    wrong
}

#[test]
fn each_card_is_dev_proposes_params_for_what_the_scenarios_hold() {
    let wrong: Vec<String> = CARDS.iter().flat_map(|name| wrong_with(name)).collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The folder holds the cards and their README, nothing else, and each key is its own.
#[test]
fn the_cards_are_these_and_each_has_its_own_key() {
    let mut found: Vec<String> = std::fs::read_dir(root().join("fixtures/cards"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    found.sort();
    let mut expected: Vec<String> = CARDS.iter().map(|c| format!("{c}.json")).collect();
    expected.push("README.md".into());
    expected.sort();
    assert_eq!(found, expected);
}

/// The daemon takes a card's place from the events it holds, never from the proposer's words:
/// each Slack card's place is in an event the mock reports in its first start's history (the
/// last 24 h), as the place where the message is, or where what it answers is.
#[tokio::test]
async fn each_slack_cards_place_is_in_an_event_of_the_history() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let mock = Mock::new(Scenario::named("slack").unwrap());
    let (played, _clock) = at_now(mock.clone(), &daemon, dir.path()).await;
    for (name, field, scope, place) in [
        ("post-oncall", "to", "channel:C0456", "#checkout-oncall"),
        ("reply-dana", "in", "channel:C0123", "#team-payments"),
        ("react-priya", "on", "channel:C0789", "#infra-deploys"),
    ] {
        let path = root().join(format!("fixtures/cards/{name}.json"));
        let card: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let named = card["payload"][field].as_str().unwrap();
        let history = scan(
            &mock,
            &played,
            scope,
            "2026-12-14T11:24:00Z",
            "2026-12-15T11:24:00Z",
        )
        .await;
        let found = history
            .iter()
            .find(|e| e["id"] == named || e["location"]["ref"] == named)
            .unwrap_or_else(|| panic!("{name}: no event in {scope}'s history places {named}"));
        assert_eq!(found["location"]["label"], place, "{name}");
    }
}
