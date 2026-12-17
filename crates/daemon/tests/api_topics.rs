//! Subscriptions (plan §3.3, SPEC §19): a snapshot and its `seq` atomic with the pushes that
//! follow, a fresh snapshot on subscribing again, unsubscribe, `lagged` for a subscriber 1,025
//! behind, and each topic's pushes in its golden's shape.

#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

mod common;

use std::collections::BTreeMap;
use std::time::Duration;

use common::api::{Client, Harness, Options, SECOND, command, until, url};
use common::fake::Fake;
use common::golden::{self, assert_shape};
use serde_json::{Value, json};

fn hello(base_url: &str, interval: u32) -> Value {
    let mut hello = common::hello(base_url);
    for scope in hello["scopes"].as_array_mut().unwrap() {
        scope["interval_seconds"] = json!(interval);
    }
    hello
}

fn now_minus(seconds: i64) -> String {
    (jiff::Timestamp::now() - jiff::SignedDuration::from_secs(seconds)).to_string()
}

fn complete(scan: &str, scope: &str) -> Value {
    json!({"scan_id": scan, "scope": scope,
           "window": {"from": now_minus(60), "to": now_minus(0)},
           "status": "complete", "events": 0,
           "started_at": now_minus(0), "finished_at": now_minus(0)})
}

/// A URL bridge `id` on `fake`, having said hello.
async fn url_bridge(h: &Harness, app: &mut Client, id: &str, fake: &Fake, interval: u32) {
    app.ok("bridges.register", url(id, id, &fake.url)).await;
    let (status, body) = h.push(id, "/v1/hello", &hello(&fake.url, interval)).await;
    assert_eq!(status, 200, "{body}");
}

/// The pushes up to the first that `last` matches, within 20 s.
async fn drain(c: &mut Client, last: impl Fn(&Value) -> bool) -> Vec<Value> {
    let mut pushes = Vec::new();
    loop {
        let push = c.push().await;
        let done = last(&push);
        pushes.push(push);
        if done {
            return pushes;
        }
    }
}

fn says(push: &Value, message: &str) -> bool {
    push["data"]["bridge"]["status"]["message"] == message
}

/// A status's state and message.
fn status(s: &Value) -> String {
    format!("{} {}", s["state"], s["message"])
}

/// Applies `bridges` pushes to a snapshot: id → state.
fn apply(snapshot: &Value, pushes: &[Value]) -> BTreeMap<String, String> {
    let mut states: BTreeMap<String, String> = snapshot
        .as_array()
        .unwrap()
        .iter()
        .map(|b| (b["id"].as_str().unwrap().to_owned(), status(&b["status"])))
        .collect();
    for push in pushes {
        let data = &push["data"];
        match data["change"].as_str().unwrap() {
            "changed" => {
                let b = &data["bridge"];
                states.insert(b["id"].as_str().unwrap().to_owned(), status(&b["status"]));
            }
            "removed" => {
                states.remove(data["id"].as_str().unwrap());
            }
            other => panic!("{other}"),
        }
    }
    states
}

#[tokio::test(flavor = "multi_thread")]
async fn a_subscriber_s_snapshot_and_pushes_have_no_gap_while_changes_race_it() {
    let h = Harness::start(Options::default()).await;
    let mut app = h.app().await;
    let fake = Fake::start().await;
    url_bridge(&h, &mut app, "splunk", &fake, 300).await;

    // Status pushes, each a change, while subscribers come and go.
    let changes = {
        let http = h.http.clone();
        let base = h.base.clone();
        let token = h.token("splunk").expose().to_owned();
        tokio::spawn(async move {
            for i in 0..300 {
                let state = if i % 2 == 0 { "degraded" } else { "ok" };
                let body = json!({"state": state, "message": format!("round {i}")});
                let r = http
                    .post(format!("{base}/v1/status"))
                    .header("authorization", format!("Bearer {token}"))
                    .header("content-type", "application/json")
                    .body(serde_json::to_vec(&body).unwrap())
                    .send()
                    .await
                    .unwrap();
                assert_eq!(r.status().as_u16(), 204);
            }
        })
    };
    let mut subscribers = Vec::new();
    for _ in 0..20 {
        let mut c = h.client("armctl").await;
        let result = c.ok("subscribe", json!({"topic": "bridges"})).await;
        subscribers.push((c, result));
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    changes.await.unwrap();
    // A last change each subscriber reads up to. Its health agrees, so the change stays: a
    // health round answering otherwise would be the bridge's latest word.
    let last = json!({"state": "degraded", "message": "last"});
    fake.set_health(last.clone());
    assert_eq!(h.push("splunk", "/v1/status", &last).await.0, 204);

    let list = app.ok("bridges.list", json!({})).await;
    let truth = apply(&list["bridges"], &[]);
    assert_eq!(truth["splunk"], "\"degraded\" \"last\"");
    for (i, (mut c, result)) in subscribers.into_iter().enumerate() {
        let pushes = drain(&mut c, |p| says(p, "last")).await;
        let first = result["seq"].as_u64().unwrap() + 1;
        for (seq, push) in (first..).zip(&pushes) {
            assert_eq!(push["topic"], "bridges");
            assert_eq!(push["seq"].as_u64().unwrap(), seq, "subscriber {i}: a gap");
        }
        assert_eq!(apply(&result["snapshot"], &pushes), truth, "subscriber {i}");
    }
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn bridges_pushes_are_in_the_golden_s_shape_and_subscribing_again_gives_a_fresh_snapshot() {
    let h = Harness::start(Options::default()).await;
    let mut app = h.app().await;
    let golden = golden::load("topics/bridges.json");
    let first = app.ok("subscribe", json!({"topic": "bridges"})).await;
    assert_eq!(
        (
            first["topic"].as_str(),
            first["snapshot"].as_array().map(Vec::len)
        ),
        (Some("bridges"), Some(0))
    );

    let fake = Fake::start().await;
    url_bridge(&h, &mut app, "splunk", &fake, 300).await;
    let ok = app
        .push_where("splunk ok", |p| {
            p["data"]["bridge"]["status"]["state"] == "ok"
        })
        .await;
    assert_eq!(
        ok["data"].as_object().unwrap().keys().collect::<Vec<_>>(),
        golden["pushes"][0]["data"]
            .as_object()
            .unwrap()
            .keys()
            .collect::<Vec<_>>()
    );

    // Again on the same connection: a fresh snapshot, at the topic's seq now.
    let again = app.ok("subscribe", json!({"topic": "bridges"})).await;
    assert_eq!(again["snapshot"][0]["id"], "splunk");
    assert_eq!(again["snapshot"][0]["status"]["state"], "ok");
    assert!(again["seq"].as_u64() >= ok["seq"].as_u64(), "{again} {ok}");
    let shape = json!({"topic": "bridges", "seq": 1, "snapshot": [again["snapshot"][0].clone()]});
    let mut expected = golden["response"]["result"].clone();
    expected["snapshot"] = json!([shape["snapshot"][0].clone()]);
    assert_shape("subscribe bridges", &expected, &again);

    app.ok("bridges.remove", json!({"id": "splunk"})).await;
    let removed = app
        .push_where("splunk removed", |p| p["data"]["change"] == "removed")
        .await;
    assert_shape("bridges removed", &golden["pushes"][1], &removed);
    assert_eq!(removed["data"]["id"], "splunk");
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn after_unsubscribe_no_push_comes() {
    let h = Harness::start(Options::default()).await;
    let mut app = h.app().await;
    app.ok("subscribe", json!({"topic": "bridges"})).await;
    let unsubscribed = app.ok("unsubscribe", json!({"topic": "bridges"})).await;
    assert_eq!(unsubscribed, json!({}));
    let fake = Fake::start().await;
    url_bridge(&h, &mut app, "splunk", &fake, 300).await;
    // The status answer comes after anything the daemon queued before it: nothing.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let id = app.send("status", json!({})).await;
    let line = app.line().await.unwrap();
    assert_eq!(line["id"], id, "a push after unsubscribe: {line}");
    // Unsubscribing what isn't subscribed answers too.
    app.ok("unsubscribe", json!({"topic": "coverage"})).await;
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_subscriber_more_than_1024_behind_is_told_lagged_and_its_subscription_ends() {
    let h = Harness::start(Options::default()).await;
    let mut app = h.app().await;
    let fake = Fake::start().await;
    url_bridge(&h, &mut app, "splunk", &fake, 300).await;
    until("splunk ok", async || {
        app.ok("bridges.get", json!({"id": "splunk"})).await["status"]["state"] == "ok"
    })
    .await;

    // A subscriber that reads nothing while 3,000 changes are made, each a long message.
    let mut slow = h.client("armctl").await;
    let subscribed = slow.ok("subscribe", json!({"topic": "bridges"})).await;
    let start = subscribed["seq"].as_u64().unwrap();
    let pad = "x".repeat(2000);
    for i in 0..3000 {
        let state = if i % 2 == 0 { "degraded" } else { "ok" };
        let (status, _) = h
            .push(
                "splunk",
                "/v1/status",
                &json!({"state": state, "message": format!("{i} {pad}")}),
            )
            .await;
        assert_eq!(status, 204);
    }
    let list = app.ok("status", json!({})).await;
    assert!(list.get("bridges").is_some());

    // It reads: some pushes in order, then `lagged`, then none for the topic.
    let mut seen = 0u64;
    let lagged = loop {
        let push = slow.push().await;
        if push["topic"] == "lagged" {
            break push;
        }
        seen += 1;
        assert_eq!(push["seq"].as_u64().unwrap(), start + seen);
    };
    assert_shape(
        "lagged",
        &golden::load("topics/lagged.json")["line"],
        &lagged,
    );
    assert_eq!(lagged["data"]["topic"], "bridges");
    let missed = lagged["data"]["missed"].as_u64().unwrap();
    assert!(missed > 0, "{lagged}");
    assert!(
        seen < 3000,
        "{seen} pushes kept for a subscriber that read nothing"
    );
    // Bounded: what it was sent is at most the topic's 1,024, the connection's queue and what
    // the socket holds.
    assert!(seen <= 1024 + 32 + 512, "{seen}");

    // The connection still answers, and the topic pushes no more.
    // Its health agrees, so the message stays.
    fake.set_health(json!({"state": "degraded", "message": "after", "version": "0.1.0"}));
    let (status, _) = h
        .push(
            "splunk",
            "/v1/status",
            &json!({"state": "degraded", "message": "after"}),
        )
        .await;
    assert_eq!(status, 204);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let id = slow.send("status", json!({})).await;
    let line = slow.line().await.unwrap();
    assert_eq!(line["id"], id, "a push after lagged: {line}");
    // Subscribing again gives a fresh snapshot.
    let again = slow.ok("subscribe", json!({"topic": "bridges"})).await;
    assert_eq!(again["snapshot"][0]["status"]["message"], "after");
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn coverage_pushes_a_stored_report_a_scope_gone_stale_by_time_and_a_removed_bridge() {
    let h = Harness::start(Options::default()).await;
    let mut app = h.app().await;
    let golden = golden::load("topics/coverage.json");
    let fake = Fake::start().await;
    // An interval of 1 s: stale 3 s after its last complete window.
    url_bridge(&h, &mut app, "slack", &fake, 1).await;
    let subscribed = app.ok("subscribe", json!({"topic": "coverage"})).await;
    assert_eq!(subscribed["topic"], "coverage");

    let (status, body) = h
        .push(
            "slack",
            "/v1/scans",
            &json!({"scans": [complete("s-1", "dms")]}),
        )
        .await;
    assert_eq!(
        (status, body["accepted"].as_u64()),
        (200, Some(1)),
        "{body}"
    );
    let fresh = app
        .push_where("dms fresh", |p| {
            p["data"]["scope"]["scope"] == "dms" && p["data"]["scope"]["health"]["state"] == "fresh"
        })
        .await;
    assert_shape("coverage changed", &golden["pushes"][0], &fresh);
    assert_eq!(fresh["data"]["scope"]["last_report"]["scan_id"], "s-1");

    // Nothing else happens: time alone turns it stale.
    let stale = app
        .push_where("dms stale", |p| {
            p["data"]["scope"]["scope"] == "dms" && p["data"]["scope"]["health"]["state"] == "stale"
        })
        .await;
    assert!(
        stale["data"]["scope"]["health"]["since"].is_string(),
        "{stale}"
    );
    let snapshot = app.ok("subscribe", json!({"topic": "coverage"})).await;
    let dms = snapshot["snapshot"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["scope"] == "dms")
        .unwrap()
        .clone();
    assert_eq!(dms["health"]["state"], "stale");
    let mut expected = golden["response"]["result"].clone();
    expected["snapshot"] = json!([golden["response"]["result"]["snapshot"][4].clone()]);
    let mut actual = snapshot.clone();
    actual["snapshot"] = json!([dms]);
    assert_shape("subscribe coverage", &expected, &actual);

    app.ok("bridges.remove", json!({"id": "slack"})).await;
    let removed = app
        .push_where("slack removed", |p| p["data"]["change"] == "bridge_removed")
        .await;
    assert_shape("coverage bridge_removed", &golden["pushes"][1], &removed);
    assert_eq!(removed["data"]["bridge"], "slack");
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bridge_s_log_pushes_each_line_after_its_snapshot() {
    let h = Harness::start(Options::default()).await;
    let mut app = h.app().await;
    let golden = golden::load("topics/bridge_log.json");
    h.script(
        "ticker",
        "i=0\nwhile true; do i=$((i+1)); echo \"INFO tick $i\"; sleep 0.05; done",
    );
    app.ok(
        "bridges.register",
        command("slack", "Slack", "ticker", &[], json!([])),
    )
    .await;
    until("a few lines", async || {
        let log = app
            .ok("bridges.log", json!({"id": "slack", "limit": 10}))
            .await;
        log["lines"].as_array().unwrap().len() >= 5
    })
    .await;

    let subscribed = app
        .ok("subscribe", json!({"topic": "bridge_log:slack"}))
        .await;
    let lines = subscribed["snapshot"]["lines"].as_array().unwrap();
    assert!(lines.len() >= 5, "{subscribed}");
    let seq = subscribed["seq"].as_u64().unwrap();
    assert_eq!(lines.last().unwrap()["seq"].as_u64(), Some(seq));
    for i in 1..=5 {
        let push = app.push().await;
        assert_eq!(push["topic"], "bridge_log:slack");
        assert_eq!(push["seq"].as_u64(), Some(seq + i), "{push}");
        assert_eq!(push["data"]["seq"], push["seq"]);
        assert_shape("bridge_log push", &golden["pushes"][0], &push);
    }
    assert_eq!(
        app.err("subscribe", json!({"topic": "bridge_log:nobody"}))
            .await["code"],
        "not_found"
    );
    let _ = SECOND;
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_log_subscriber_more_than_1024_behind_is_told_lagged() {
    let h = Harness::start(Options::default()).await;
    let mut app = h.app().await;
    // 5,000 lines of 2 KB once told to, then quiet.
    let go = h.root.path().join("go");
    h.script(
        "chatty",
        &format!(
            "while [ ! -e '{}' ]; do sleep 0.02; done\n\
             yes \"INFO $(head -c 2000 /dev/zero | tr '\\0' x)\" | head -n 5000\n\
             exec sleep 600",
            go.display()
        ),
    );
    app.ok(
        "bridges.register",
        command("chatty", "Chatty", "chatty", &[], json!([])),
    )
    .await;
    let mut slow = h.client("armctl").await;
    let subscribed = slow
        .ok("subscribe", json!({"topic": "bridge_log:chatty"}))
        .await;
    let start = subscribed["seq"].as_u64().unwrap();
    std::fs::write(&go, b"").unwrap();
    until("5,000 lines", async || {
        let log = app
            .ok("bridges.log", json!({"id": "chatty", "limit": 1}))
            .await;
        log["lines"][0]["seq"].as_u64().unwrap_or(0) >= start + 5000
    })
    .await;

    let mut seen = 0u64;
    let lagged = loop {
        let push = slow.push().await;
        if push["topic"] == "lagged" {
            break push;
        }
        seen += 1;
        assert_eq!(push["seq"].as_u64().unwrap(), start + seen);
    };
    assert_eq!(lagged["data"]["topic"], "bridge_log:chatty");
    assert!(lagged["data"]["missed"].as_u64().unwrap() > 0, "{lagged}");
    assert!(seen <= 1024 + 32 + 512, "{seen}");
    tokio::time::sleep(Duration::from_millis(200)).await;
    let id = slow.send("status", json!({})).await;
    let line = slow.line().await.unwrap();
    assert_eq!(line["id"], id, "a push after lagged: {line}");
    h.stop_now().await;
}
