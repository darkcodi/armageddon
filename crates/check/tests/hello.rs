//! Check 1 judges a hello by the daemon's own check, and a bridge that never says hello fails
//! it at the deadline while the run still ends.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::time::{Duration, Instant};

use armageddon_check::{Options, Report, Target, Verdict};
use serde_json::{Value, json};

/// Where the hello says the bridge serves; nothing does, and check 1 needn't call it.
const BASE_URL: &str = "http://127.0.0.1:9";

fn options(wait: Duration) -> Options {
    Options {
        target: Target::Url(BASE_URL.try_into().unwrap()),
        settings: None,
        token: None,
        port: 0,
        wait: Some(wait),
    }
}

fn hello() -> Value {
    json!({
        "protocol": "1.0",
        "bridge": {"name": "Test", "version": "0.1.0"},
        "base_url": BASE_URL,
        "system": "slack",
        "state": "ok",
        "scopes": [{"id": "dms", "label": "DMs", "kind": "search", "interval_seconds": 300}],
        "event_kinds": ["message.dm"],
        "action_kinds": [{"kind": "test.echo", "label": "Test", "payload_schema": null,
            "preconditions": []}],
        "request_kinds": [{"kind": "test.ping"}]
    })
}

/// Runs the checker, says `hello` to it as a bridge would, and returns the report.
async fn checked(hello: Value) -> Report {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let run = tokio::spawn(armageddon_check::run(
        options(Duration::from_secs(20)),
        move |listening: &armageddon_check::Listening| {
            let token = listening
                .env
                .iter()
                .find(|(k, _)| *k == "ARMAGEDDON_TOKEN")
                .map(|(_, v)| v.clone())
                .unwrap();
            let _ = tx.send((listening.url.clone(), token));
        },
    ));
    let (address, token) = rx.await.unwrap();
    let answer = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(format!("{address}/v1/hello"))
        .bearer_auth(token)
        .header("content-type", "application/json")
        .body(serde_json::to_vec(&hello).unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(answer.status(), 422);
    let report = tokio::time::timeout(Duration::from_secs(30), run)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    cleared(&report);
    report
}

/// Removes the folder a URL-mode run keeps for the person's bridge, which this test played.
fn cleared(report: &Report) {
    let state = report
        .still_running
        .as_ref()
        .expect("a URL-mode run keeps its folder");
    std::fs::remove_dir_all(state.parent().unwrap()).unwrap();
}

fn only_check_one_failed(report: &Report) -> String {
    let Verdict::Fail(why) = &report.checks[0].verdict else {
        panic!("{}", report.lines());
    };
    assert_eq!(
        report.checks.len(),
        armageddon_check::CHECKS.len(),
        "{}",
        report.lines()
    );
    assert!(
        report.checks[1..]
            .iter()
            .all(|c| matches!(c.verdict, Verdict::NotRun(_))),
        "{}",
        report.lines()
    );
    why.clone()
}

#[tokio::test]
async fn a_secret_the_form_cant_reach_fails_check_one_at_its_path() {
    let mut hello = hello();
    hello["settings_schema"] = json!({"type": "object", "properties": {"servers": {
        "type": "array",
        "items": {"type": "object", "properties": {
            "token": {"type": "string", "format": "secret"}}}}}});
    let why = only_check_one_failed(&checked(hello).await);
    assert!(
        why.contains("settings_schema.properties.servers.items.properties.token"),
        "{why}"
    );
}

#[tokio::test]
async fn a_pattern_that_needs_backtracking_fails_check_one_at_its_path() {
    let mut hello = hello();
    hello["settings_schema"] = json!({"type": "object", "properties": {
        "handle": {"type": "string", "pattern": "^(?=.*[a-z])\\w+$"}}});
    let why = only_check_one_failed(&checked(hello).await);
    assert!(
        why.contains("settings_schema.properties.handle.pattern"),
        "{why}"
    );
}

#[tokio::test]
async fn no_hello_fails_check_one_at_the_deadline_and_the_run_ends() {
    let started = Instant::now();
    let report = tokio::time::timeout(
        Duration::from_secs(30),
        armageddon_check::run(options(Duration::from_secs(1)), |_| {}),
    )
    .await
    .unwrap()
    .unwrap();
    let why = only_check_one_failed(&report);
    // With --url the checker has no log of the bridge's.
    assert_eq!(why, "no hello within 1 s (SPEC §8.1)");
    // It ends: within its 30 s timeout, with load's margin.
    assert!(started.elapsed() < Duration::from_secs(25));
    assert!(report.failed());
    assert!(report.kept.is_none(), "{}", report.lines());
    cleared(&report);
}

#[tokio::test]
async fn a_label_that_hides_or_reorders_text_fails_check_one_at_its_path() {
    let mut hello = hello();
    hello["scopes"][0]["label"] = json!("DMs \u{202e}gnp.exe");
    let why = only_check_one_failed(&checked(hello).await);
    assert!(why.contains("scopes[0].label: holds U+202E"), "{why}");
}

#[tokio::test]
async fn schemas_over_256_kib_fail_check_one_at_their_path() {
    let mut hello = hello();
    let properties: serde_json::Map<String, Value> = (0..10_000)
        .map(|i| (format!("p{i:05}"), json!({"type": "string"})))
        .collect();
    hello["settings_schema"] = json!({"type": "object", "properties": properties});
    let why = only_check_one_failed(&checked(hello).await);
    assert!(
        why.contains("settings_schema: the hello's schemas hold"),
        "{why}"
    );
}

/// SPEC §8.1: patterns run in linear time. `^(a+)+$` takes a backtracking engine exponential
/// time on `aaa…a!`; check 1's daemon accepts it and matches in one pass.
#[test]
fn a_catastrophic_pattern_is_accepted_and_matches_in_linear_time() {
    let mut hello = hello();
    hello["settings_schema"] = json!({"type": "object", "properties": {
        "handle": {"type": "string", "pattern": "^(a+)+$"}}});
    let hello: armageddon_proto::Hello = serde_json::from_value(hello).unwrap();
    let mode = armageddon_core::store::Mode::Url(BASE_URL.try_into().unwrap());
    assert!(armageddond::ingest::hello::check(&hello, &mode).is_ok());

    let schema =
        armageddond::schema::compile(&json!({"type": "string", "pattern": "^(a+)+$"})).unwrap();
    let text = json!(format!("{}!", "a".repeat(1024 * 1024)));
    let started = Instant::now();
    let problem = armageddond::schema::first_problem(&schema, &text).unwrap();
    // ~30 ms in debug; a backtracking engine wouldn't end.
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
    assert!(problem.ends_with("does not match \"^(a+)+$\""), "{problem}");
}

#[tokio::test]
async fn an_invalid_precondition_declaration_fails_check_one_at_its_path() {
    let mut hello = hello();
    hello["preconditions"] = json!([{
        "name": "wrong.exists",
        "about": "The target still exists."
    }]);
    let why = only_check_one_failed(&checked(hello).await);
    assert!(why.contains("preconditions[0].name"), "{why}");
}

#[test]
fn valid_hello_preconditions_are_accepted() {
    let mut hello = hello();
    hello["preconditions"] = json!([{
        "name": "slack.thread_quiet_since",
        "params": {"type": "object", "properties": {"since": {"type": "string"}}},
        "about": "No new replies in this thread since drafting.",
        "default": false
    }]);
    let hello: armageddon_proto::Hello = serde_json::from_value(hello).unwrap();
    let mode = armageddon_core::store::Mode::Url(BASE_URL.try_into().unwrap());
    assert!(armageddond::ingest::hello::check(&hello, &mode).is_ok());
}
