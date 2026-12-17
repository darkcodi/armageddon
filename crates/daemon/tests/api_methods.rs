//! Every method of the local API, and every error the daemon can give, against its golden in
//! `fixtures/local_api/`, shape-strict: the same keys at every level, the same JSON types and
//! tags, and the values the test chose. The scenario is the goldens' own: the bridges of
//! `bridges.list`, saying the hellos it shows, with fake §9 servers answering for them.

#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

mod common;

use std::sync::Arc;
use std::time::Duration;

use armageddond::timer::ManualTimer;
use common::api::{Client, Harness, Options, SECOND, command, until, url};
use common::fake::{Fake, PutAnswer};
use common::golden::{self, assert_shape};
use serde_json::{Value, json};

/// A time `seconds` before now, RFC 3339.
fn ago(seconds: i64) -> String {
    let at = jiff::Timestamp::now() - jiff::SignedDuration::from_secs(seconds);
    at.to_string()
}

const HOUR: i64 = 3600;

/// The golden list's bridge `id`.
fn listed(id: &str) -> Value {
    golden::method("bridges.list")["result"]["bridges"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["id"] == id)
        .unwrap()
        .clone()
}

/// The hello that gives `facts` (a listed bridge's `hello`), announcing `base_url`.
fn hello_of(facts: &Value, base_url: &str, state: &str, message: Option<&str>) -> Value {
    let action_kinds: Vec<Value> = facts["action_kinds"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| {
            json!({"kind": a["kind"], "label": a["label"], "payload_schema": null,
                   "preconditions": a["preconditions"]})
        })
        .collect();
    let mut hello = json!({
        "protocol": facts["protocol"],
        "bridge": {"name": facts["name"], "version": facts["version"]},
        "base_url": base_url,
        "system": facts["system"],
        "state": state,
        "scopes": facts["scopes"],
        "event_kinds": facts["event_kinds"],
        "action_kinds": action_kinds,
        "request_kinds": facts["request_kinds"],
    });
    if let Some(account) = facts.get("account") {
        hello["account"] = account.clone();
    }
    if let Some(message) = message {
        hello["message"] = json!(message);
    }
    if facts["has_settings"] == true {
        hello["settings_schema"] =
            golden::method("bridges.settings_get")["result"]["schema"].clone();
    }
    hello
}

/// A scan report of `scope` over `[from, to]` seconds ago.
fn scan(id: &str, scope: &str, from: i64, to: i64, status: &str) -> Value {
    let mut report = json!({
        "scan_id": id, "scope": scope,
        "window": {"from": ago(from), "to": ago(to)},
        "status": status, "events": 0,
        "started_at": ago(to), "finished_at": ago(to),
    });
    if status != "complete" {
        report["error"] = json!({"code": "rate_limited", "message": "Slow down"});
    }
    report
}

/// A program that logs a few lines, then waits to be stopped: on stdout, some with no level;
/// then, once those are read, warnings on stderr. Two pipes have no order between them, so the
/// pause gives the log one.
fn long_lived(lines: usize) -> String {
    let mut out = String::new();
    let mut err = String::new();
    for i in 0..lines {
        match i % 4 {
            2 => out.push_str(&format!("echo \"scan s-{i} dms complete, 0 events\"\n")),
            3 => err.push_str(&format!("echo \"WARN scan s-{i} 429, retry in 2 s\" >&2\n")),
            _ => out.push_str(&format!(
                "echo \"INFO scan s-{i} dms complete, 0 events\"\n"
            )),
        }
    }
    format!("{out}sleep 0.3\n{err}exec sleep 600")
}

struct Scenario {
    h: Harness,
    app: Client,
    slack: Fake,
    jira: Fake,
    gitlab: Fake,
    splunk: Fake,
    confluence: Fake,
}

/// Pushes `hello` as `bridge`, and waits for Links to have called its health.
async fn say_hello(s: &Harness, fake: &Fake, bridge: &str, hello: &Value) {
    let (status, body) = s.push(bridge, "/v1/hello", hello).await;
    assert_eq!(status, 200, "{bridge}'s hello: {body}");
    until("a health check", async || fake.health_calls() > 0).await;
}

/// [`say_hello`] on `clock`, moved a second at a time until the health check comes.
async fn say_hello_on(clock: &ManualTimer, s: &Harness, fake: &Fake, bridge: &str, hello: &Value) {
    let (status, body) = s.push(bridge, "/v1/hello", hello).await;
    assert_eq!(status, 200, "{bridge}'s hello: {body}");
    until("a health check", async || {
        clock.advance(Duration::from_secs(1));
        fake.health_calls() > 0
    })
    .await;
}

async fn scenario() -> Scenario {
    // Registered and declared an hour ago, watched since: GitLab's and Splunk's histories, which
    // end an hour back, are behind once 3 intervals of watching have passed (SPEC §11.3). A
    // daemon started now would give each scope those intervals first.
    let clock = Arc::new(ManualTimer::new(
        jiff::Timestamp::now() - jiff::SignedDuration::from_secs(HOUR),
    ));
    let h = Harness::start(Options {
        timer: clock.clone(),
        ..Options::default()
    })
    .await;
    let mut app = h.app().await;
    let (slack, jira, gitlab, splunk, confluence) = (
        Fake::start().await,
        Fake::start().await,
        Fake::start().await,
        Fake::start().await,
        Fake::start().await,
    );

    // The command bridges, as the golden list shows them.
    for id in ["slack", "jira", "gitlab"] {
        let golden = listed(id);
        let program = golden["mode"]["program"].as_str().unwrap();
        h.script(program, &long_lived(12));
        let mut env = golden["mode"]["env"].clone();
        for var in env.as_array_mut().unwrap() {
            if var["secret"] == true {
                var["value"] = json!("test-secret-value");
            }
        }
        let args: Vec<&str> = golden["mode"]["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a.as_str().unwrap())
            .collect();
        let params = command(id, golden["name"].as_str().unwrap(), program, &args, env);
        app.ok("bridges.register", params).await;
    }
    app.ok("bridges.register", url("splunk", "Splunk", &splunk.url))
        .await;

    // Confluence, as the register golden asks for it.
    h.script("~/bin/confluence-bridge", &long_lived(2));
    let register = golden::load("methods/bridges.register.json");
    let registered = app
        .ok("bridges.register", register["request"]["params"].clone())
        .await;
    assert_shape(
        "bridges.register",
        &register["response"]["result"],
        &registered,
    );
    assert_eq!(registered["id"], "confluence");
    assert_eq!(registered["mode"], register["response"]["result"]["mode"]);

    // Their hellos and their health, as the golden list shows them.
    gitlab.set_health(json!({"state": "degraded", "message": "Rate-limited", "version": "2.0.0"}));
    confluence.set_health(json!({"state": "needs_settings",
                                 "message": "Needs a base URL and a token", "version": "0.3.1"}));
    slack.set_settings(golden::method("bridges.settings_get")["result"]["settings"].clone());
    for (id, fake, state, message) in [
        ("slack", &slack, "ok", None),
        ("jira", &jira, "ok", None),
        ("gitlab", &gitlab, "degraded", Some("Rate-limited")),
        ("splunk", &splunk, "ok", None),
        (
            "confluence",
            &confluence,
            "needs_settings",
            Some("Needs a base URL and a token"),
        ),
    ] {
        let hello = hello_of(&listed(id)["hello"], &fake.url, state, message);
        say_hello_on(&clock, &h, fake, id, &hello).await;
    }
    // An hour on: a minute ahead of the reports' times, so none ends after the daemon's now.
    clock.set(jiff::Timestamp::now() + jiff::SignedDuration::from_secs(60));
    let (status, _) = h
        .push(
            "gitlab",
            "/v1/status",
            &json!({"state": "degraded", "message": "Rate-limited", "until": ago(-HOUR)}),
        )
        .await;
    assert_eq!(status, 204);

    // An event in time: before its window is complete, so not late.
    let mut event = golden::method("events.search")["result"]["events"][0]["event"].clone();
    event["observed_at"] = json!(ago(60));
    event["occurred_at"] = json!(ago(120));
    let (status, body) = h
        .push("slack", "/v1/events", &json!({"events": [event]}))
        .await;
    assert_eq!(
        (status, body["accepted"].as_u64()),
        (200, Some(1)),
        "{body}"
    );

    // Coverage: Slack's and Jira's scopes fresh; GitLab's behind; Splunk's with a history.
    for (id, scopes, to) in [
        (
            "slack",
            vec![
                "channel:C0123",
                "channel:C0456",
                "channel:C0789",
                "dms",
                "mentions",
            ],
            0,
        ),
        ("jira", vec!["project:PAY", "project:CHK"], 0),
        ("gitlab", vec!["project:pay/api", "project:pay/web"], HOUR),
    ] {
        let scans: Vec<Value> = scopes
            .iter()
            .enumerate()
            .map(|(i, scope)| scan(&format!("{id}-{i}"), scope, to + HOUR, to, "complete"))
            .collect();
        let (status, body) = h.push(id, "/v1/scans", &json!({"scans": scans})).await;
        assert_eq!(
            (status, body["accepted"].as_u64()),
            (200, Some(scopes.len() as u64))
        );
    }
    let splunk_scans = json!({"scans": [
        scan("cp95-1", "saved:checkout-p95", 25 * HOUR, 20 * HOUR, "complete"),
        scan("cp95-2", "saved:checkout-p95", 20 * HOUR, 19 * HOUR, "partial"),
        scan("cp95-3", "saved:checkout-p95", 18 * HOUR, HOUR, "complete"),
        scan("cp95-4", "saved:checkout-p95", HOUR, HOUR / 2, "partial"),
        scan("p5xx-1", "saved:payments-5xx", 25 * HOUR, 10 * HOUR, "complete"),
        scan("p5xx-2", "saved:payments-5xx", 10 * HOUR, 9 * HOUR, "failed"),
        scan("p5xx-3", "saved:payments-5xx", 9 * HOUR, HOUR, "complete"),
        scan("p5xx-4", "saved:payments-5xx", HOUR, HOUR / 2, "partial"),
    ]});
    let (status, body) = h.push("splunk", "/v1/scans", &splunk_scans).await;
    assert_eq!(
        (status, body["accepted"].as_u64()),
        (200, Some(8)),
        "{body}"
    );
    let mut late = json!({"id": "splunk:hit:1", "kind": "alert.fired", "occurred_at": ago(3 * HOUR),
                          "observed_at": ago(2 * HOUR), "scope": "saved:checkout-p95",
                          "subject": "splunk:alert:checkout-p95", "text": "p95 over 2 s",
                          "text_format": "plain", "mentions_me": false, "refs": []});
    late["scan_id"] = json!("cp95-3");
    let (status, body) = h
        .push("splunk", "/v1/events", &json!({"events": [late]}))
        .await;
    assert_eq!(status, 200, "{body}");

    // A settings revision for each, from a read.
    for id in ["slack", "jira", "gitlab", "splunk", "confluence"] {
        app.ok("bridges.settings_get", json!({"id": id})).await;
    }
    // GitLab's settings saved, needing a restart.
    gitlab.answer_puts(PutAnswer::Saved {
        restart_required: true,
    });
    let put = golden::load("methods/bridges.settings_put.json");
    let mut params = put["request"]["params"].clone();
    params["put"]["base_revision"] = json!("r1");
    let saved = app.ok("bridges.settings_put", params).await;
    assert_shape("bridges.settings_put", &put["response"]["result"], &saved);
    assert_eq!(saved["restart_required"], true);

    Scenario {
        h,
        app,
        slack,
        jira,
        gitlab,
        splunk,
        confluence,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn every_method_answers_in_its_golden_s_shape() {
    let mut s = scenario().await;
    let app = &mut s.app;

    let hello = golden::method("hello");
    let mut plain = s.h.app().await;
    assert_shape(
        "hello",
        &hello["result"],
        &plain.hello("app").await["result"],
    );

    let status = app.ok("status", json!({})).await;
    assert_shape("status", &golden::method("status")["result"], &status);
    assert_eq!(status["bridges"]["total"], 5);

    // The list: each bridge in the shape of the golden's of the same id.
    let list = app.ok("bridges.list", json!({})).await;
    let ids: Vec<&str> = list["bridges"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids.len(), 5, "{ids:?}");
    for bridge in list["bridges"].as_array().unwrap() {
        let id = bridge["id"].as_str().unwrap();
        let golden = listed(id);
        assert_shape(&format!("bridges.list: {id}"), &golden, bridge);
        if id != "splunk" {
            assert_eq!(bridge["mode"]["program"], golden["mode"]["program"], "{id}");
            assert_eq!(bridge["mode"]["args"], golden["mode"]["args"], "{id}");
        }
        assert_eq!(bridge["status"]["state"], golden["status"]["state"], "{id}");
    }

    // Get: a bridge whose process ended unasked, as the golden's.
    s.h.script(
        "wiki-bridge",
        "echo 'ERROR error: WIKI_BASE_URL is not set' >&2\nexit 2",
    );
    let wiki = command(
        "wiki",
        "Wiki",
        "wiki-bridge",
        &["--site", "acme.atlassian.net"],
        json!([{"name": "WIKI_USER", "value": "zed@acme.dev"},
               {"name": "WIKI_TOKEN", "value": "test-secret-value", "secret": true}]),
    );
    app.ok("bridges.register", wiki).await;
    let mut got = Value::Null;
    until("wiki to have exited", async || {
        got = app.ok("bridges.get", json!({"id": "wiki"})).await;
        got["status"]["state"] == "exited"
            && got["status"]["last_lines"]
                .as_array()
                .is_some_and(|l| l.iter().any(|l| l["event"]["kind"] == "restart_scheduled"))
    })
    .await;
    assert_shape(
        "bridges.get",
        &golden::method("bridges.get")["result"],
        &got,
    );
    app.ok(
        "bridges.set_enabled",
        json!({"id": "wiki", "enabled": false}),
    )
    .await;

    // Slack's script writes its warnings after a pause: wait for them, so the log holds both
    // streams whatever the pace of the steps before.
    let mut reader = s.h.app().await;
    until("slack's warnings in its log", async || {
        let log = reader
            .ok("bridges.log", json!({"id": "slack", "limit": 100}))
            .await;
        log["lines"]
            .as_array()
            .is_some_and(|lines| lines.iter().any(|l| l["stream"] == "stderr"))
    })
    .await;

    // The log, paged back from a line: before the end of a run like the golden's three (two
    // stdout lines at info, then one with no level).
    let tail = app
        .ok("bridges.log", json!({"id": "slack", "limit": 100}))
        .await;
    let tail = tail["lines"].as_array().unwrap();
    let like_golden = |w: &[Value]| {
        w.iter().all(|l| l["stream"] == "stdout")
            && w[0]["level"] == "info"
            && w[1]["level"] == "info"
            && w[2].get("level").is_none()
    };
    let run = tail
        .windows(3)
        .find(|w| like_golden(w))
        .unwrap_or_else(|| panic!("no run like the golden's: {tail:?}"));
    let log = app
        .ok(
            "bridges.log",
            json!({"id": "slack", "before": run[2]["seq"].as_u64().unwrap() + 1, "limit": 3}),
        )
        .await;
    assert_shape(
        "bridges.log",
        &golden::method("bridges.log")["result"],
        &log,
    );
    assert_eq!(log["lines"].as_array().unwrap().len(), 3);

    // Subscribe to a log, then unsubscribe.
    let subscribed = app
        .ok("subscribe", json!({"topic": "bridge_log:slack"}))
        .await;
    let mut expected = golden::method("subscribe")["result"].clone();
    // Slack's log also starts with the daemon's own line, and has lines with no level.
    let lines = expected["snapshot"]["lines"].as_array_mut().unwrap();
    lines.push(listed_daemon_line());
    lines
        .push(json!({"seq": 1, "at": "2026-12-15T10:41:02Z", "stream": "stdout", "text": "plain"}));
    assert_shape("subscribe", &expected, &subscribed);
    assert_eq!(subscribed["topic"], "bridge_log:slack");
    let unsubscribed = app
        .ok("unsubscribe", json!({"topic": "bridge_log:slack"}))
        .await;
    assert_shape(
        "unsubscribe",
        &golden::method("unsubscribe")["result"],
        &unsubscribed,
    );

    // Test, scan now, the token, the settings.
    let test = app.ok("bridges.test", json!({"id": "slack"})).await;
    assert_shape(
        "bridges.test",
        &golden::method("bridges.test")["result"],
        &test,
    );
    let scan = app
        .ok(
            "bridges.scan_now",
            json!({"id": "splunk", "scopes": ["saved:checkout-p95"]}),
        )
        .await;
    assert_shape(
        "bridges.scan_now",
        &golden::method("bridges.scan_now")["result"],
        &scan,
    );
    let token = app.ok("bridges.token", json!({"id": "splunk"})).await;
    assert_shape(
        "bridges.token",
        &golden::method("bridges.token")["result"],
        &token,
    );
    assert_eq!(token["token"], s.h.token("splunk").expose());
    let settings = app.ok("bridges.settings_get", json!({"id": "slack"})).await;
    assert_shape(
        "bridges.settings_get",
        &golden::method("bridges.settings_get")["result"],
        &settings,
    );

    // Search and coverage.
    let found = app
        .ok(
            "events.search",
            json!({"text": "PAY-42", "bridge": "slack", "limit": 20}),
        )
        .await;
    assert_shape(
        "events.search",
        &golden::method("events.search")["result"],
        &found,
    );
    let coverage = app.ok("coverage", json!({"bridge": "splunk"})).await;
    assert_shape("coverage", &golden::method("coverage")["result"], &coverage);
    for scope in coverage["scopes"].as_array().unwrap() {
        assert_eq!(scope["health"]["state"], "stale", "{scope}");
    }

    // Update Confluence as the golden does.
    let update = golden::load("methods/bridges.update.json");
    let updated = app
        .ok("bridges.update", update["request"]["params"].clone())
        .await;
    assert_shape("bridges.update", &update["response"]["result"], &updated);
    assert_eq!(updated["mode"], update["response"]["result"]["mode"]);

    // Disable Splunk, regenerate its token, restart and remove GitLab.
    let disabled = app
        .ok(
            "bridges.set_enabled",
            json!({"id": "splunk", "enabled": false}),
        )
        .await;
    assert_shape(
        "bridges.set_enabled",
        &golden::method("bridges.set_enabled")["result"],
        &disabled,
    );
    let before = s.h.token("splunk");
    let regenerated = app
        .ok("bridges.regenerate_token", json!({"id": "splunk"}))
        .await;
    assert_shape(
        "bridges.regenerate_token",
        &golden::method("bridges.regenerate_token")["result"],
        &regenerated,
    );
    assert_ne!(s.h.token("splunk").expose(), before.expose());
    let restarted = app.ok("bridges.restart", json!({"id": "gitlab"})).await;
    assert_shape(
        "bridges.restart",
        &golden::method("bridges.restart")["result"],
        &restarted,
    );
    let removed = app.ok("bridges.remove", json!({"id": "gitlab"})).await;
    assert_shape(
        "bridges.remove",
        &golden::method("bridges.remove")["result"],
        &removed,
    );
    assert_eq!(
        app.err("bridges.get", json!({"id": "gitlab"})).await["code"],
        "not_found"
    );
    drop((s.slack, s.jira, s.gitlab, s.splunk, s.confluence));
    s.h.stop_now().await;
}

/// A daemon line of the kind a log's snapshot starts with.
fn listed_daemon_line() -> Value {
    json!({"stream": "daemon", "seq": 1, "at": "2026-12-15T10:41:02Z", "event": {"kind": "started"}})
}

#[tokio::test(flavor = "multi_thread")]
async fn every_error_the_daemon_gives_answers_in_its_golden_s_shape() {
    let h = Harness::start(Options {
        links: armageddond::links::LinksConfig {
            timeouts: armageddon_bridge::client::Timeouts {
                call: Duration::from_millis(500),
                ..Default::default()
            },
            ..Options::default().links
        },
        ..Options::default()
    })
    .await;
    let error = |name: &str| golden::load(&format!("errors/{name}.json"));
    let check = |name: &str, actual: &Value| {
        let golden = error(name);
        assert_shape(name, &golden["response"]["error"], &actual["error"]);
    };

    // Before hello, and a version the daemon doesn't speak.
    let mut raw = Client::connect(&h.socket).await;
    check("hello_required", &raw.call("status", json!({})).await);
    let golden = error("unsupported_version");
    check(
        "unsupported_version",
        &raw.call("hello", golden["request"]["params"].clone()).await,
    );

    let mut app = h.app().await;
    let fake = Fake::start().await;
    app.ok("bridges.register", url("gitlab", "GitLab", &fake.url))
        .await;
    let mut facts = listed("gitlab")["hello"].clone();
    facts["has_settings"] = json!(true);
    say_hello(
        &h,
        &fake,
        "gitlab",
        &hello_of(&facts, &fake.url, "ok", None),
    )
    .await;

    for name in ["unknown_method", "not_found", "invalid_params"] {
        let golden = error(name);
        let request = &golden["request"];
        let params = request.get("params").cloned().unwrap_or(json!({}));
        let answer = app.call(request["method"].as_str().unwrap(), params).await;
        check(name, &answer);
    }
    let golden = error("invalid_params");
    let answer = app
        .call("bridges.register", golden["request"]["params"].clone())
        .await;
    assert_eq!(answer["error"]["path"], "mode.base_url");

    // The bridge's settings: a stale base, refused values, no answer in time.
    let golden = error("conflict");
    let answer = app
        .call("bridges.settings_put", golden["request"]["params"].clone())
        .await;
    check("conflict", &answer);
    assert_eq!(answer["error"]["revision"], "r1");
    fake.answer_puts(PutAnswer::Invalid);
    let mut params = error("invalid_settings")["request"]["params"].clone();
    params["put"]["base_revision"] = json!("r1");
    check(
        "invalid_settings",
        &app.call("bridges.settings_put", params).await,
    );
    fake.hold(true);
    let mut params = error("unavailable")["request"]["params"].clone();
    params["id"] = json!("gitlab");
    let answer = app.call("bridges.settings_get", params).await;
    check("unavailable", &answer);
    assert_eq!(answer["error"]["failure"]["kind"], "timeout");
    fake.hold(false);

    drop(fake);
    h.stop_now().await;

    // A client that isn't the app: decide goes by the peer's executable alone.
    let h = Harness::start(Options {
        app: Some("/nowhere/armageddon".into()),
        ..Options::default()
    })
    .await;
    let mut plain = h.client("armctl").await;
    let golden = error("forbidden");
    check(
        "forbidden",
        &plain
            .call("bridges.remove", golden["request"]["params"].clone())
            .await,
    );
    h.stop_now().await;
}

#[test]
fn the_shape_comparison_finds_each_difference() {
    let g = json!({"a": 1, "b": [{"kind": "x", "n": 1}, {"kind": "y"}], "c": null});
    let same = json!({"a": 2, "b": [{"kind": "y"}, {"kind": "x", "n": 5}], "c": null});
    assert!(golden::diff(&g, &same).is_empty());
    let cases = [
        json!({"a": 1, "b": [{"kind": "x", "n": 1}, {"kind": "y"}]}),
        json!({"a": 1, "b": [{"kind": "x", "n": 1}, {"kind": "y"}], "c": null, "d": 1}),
        json!({"a": 1.5, "b": [{"kind": "x", "n": 1}, {"kind": "y"}], "c": null}),
        json!({"a": 1, "b": [{"kind": "x", "n": 1}], "c": null}),
        json!({"a": 1, "b": [{"kind": "z"}, {"kind": "x", "n": 1}, {"kind": "y"}], "c": null}),
        json!({"a": 1, "b": [], "c": null}),
        json!({"a": 1, "b": [{"kind": "x", "n": "1"}, {"kind": "y"}], "c": null}),
    ];
    for case in cases {
        assert!(!golden::diff(&g, &case).is_empty(), "{case}");
    }
    let _ = SECOND;
}
