//! Activity, a bridge's Recent, *Check* and suggestions through the socket (M4-api-activity):
//! `activity.list`, `bridges.recent`, `bridges.check_action` and `suggestions.accept`, each read
//! by proto's types, with core's refusals.

#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

mod common;

use armageddon_proto::local_api::activity::ActivityPage;
use armageddon_proto::local_api::recent::{RecentItem, RecentPage};
use common::api::{Client, Harness, Options, until, url};
use common::fake::{ActionAnswer, Fake};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

/// A daemon with `--dev`, and `b1`, a URL bridge that has said hello: test.echo and
/// message.send, and scan requests.
async fn setup() -> (Harness, Client, Fake) {
    let h = Harness::start(Options {
        dev: true,
        ..Options::default()
    })
    .await;
    let fake = Fake::start().await;
    let mut app = h.app().await;
    app.ok("bridges.register", url("b1", "B1", &fake.url)).await;
    let mut hello = common::hello(&fake.url);
    hello["action_kinds"].as_array_mut().unwrap().push(
        json!({"kind": "message.send", "label": "Send", "payload_schema": null, "preconditions": []}),
    );
    hello["request_kinds"]
        .as_array_mut()
        .unwrap()
        .push(json!({"kind": "scan"}));
    let (status, body) = h.push("b1", "/v1/hello", &hello).await;
    assert_eq!(status, 200, "{body}");
    (h, app, fake)
}

fn read<T: DeserializeOwned>(what: &str, value: Value) -> T {
    serde_json::from_value(value.clone()).unwrap_or_else(|e| panic!("{what}: {e}: {value}"))
}

/// A test.echo proposed, in a new workstream titled `title` or in none.
async fn propose(app: &mut Client, key: &str, title: Option<&str>) -> String {
    let workstream = match title {
        Some(title) => json!({"target": "new", "title": title}),
        None => json!({"target": "none"}),
    };
    let proposed = app
        .ok(
            "dev.propose",
            json!({
                "key": key, "workstream": workstream, "bridge": "b1", "kind": "test.echo",
                "payload": {"text": format!("echo {key}")},
                "packet": {"why_now": "a test", "provenance": {"by": "dev"},
                           "prepared_at": jiff::Timestamp::now().to_string()}
            }),
        )
        .await;
    proposed["proposal"].as_str().unwrap().to_owned()
}

/// `id` approved as it is now.
async fn approve(app: &mut Client, id: &str) {
    let proposal: armageddon_proto::local_api::proposals::Proposal = read(
        "proposals.get",
        app.ok("proposals.get", json!({"id": id})).await,
    );
    let armageddon_proto::local_api::proposals::What::Action(brief) = &proposal.brief.what else {
        panic!("a suggestion")
    };
    let hash = proposal.payload_hash().unwrap().unwrap();
    app.ok(
        "proposals.approve",
        json!({"id": id, "revision": brief.revision, "payload_hash": hash}),
    )
    .await;
}

async fn state(app: &mut Client, id: &str) -> String {
    app.ok("proposals.get", json!({"id": id})).await["brief"]["state"]["state"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn until_state(app: &mut Client, id: &str, want: &str) {
    until(&format!("{id} {want}"), async || {
        state(app, id).await == want
    })
    .await;
}

/// The idempotency key of `id`'s approval.
async fn key_of(app: &mut Client, id: &str) -> String {
    app.ok("proposals.get", json!({"id": id})).await["brief"]["state"]["approval"]
        ["idempotency_key"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn succeeded() -> ActionAnswer {
    ActionAnswer::Json(
        200,
        json!({"status": "final", "outcome": {
            "type": "action", "idempotency_key": "$key", "status": "succeeded",
            "at": "2026-12-15T10:05:14Z", "receipt": null, "error": null
        }}),
    )
}

fn conflict() -> ActionAnswer {
    ActionAnswer::Json(
        409,
        json!({"error": {"code": "conflict", "message": "the bridge's words"}}),
    )
}

/// A page of `activity.list` with `params`: its proposals, newest first, and its `next`.
async fn listed(c: &mut Client, params: Value) -> (Vec<String>, Option<String>) {
    let page: ActivityPage = read("activity.list", c.ok("activity.list", params).await);
    let proposals = page
        .items
        .iter()
        .map(|i| match &i.item {
            armageddon_proto::local_api::activity::Happened::Action { proposal, .. }
            | armageddon_proto::local_api::activity::Happened::Disposition { proposal } => {
                proposal.id.as_str().to_owned()
            }
            other => panic!("{other:?}"),
        })
        .collect();
    (proposals, page.next.map(|n| n.as_str().to_owned()))
}

#[tokio::test(flavor = "multi_thread")]
async fn activity_lists_newest_first_with_archived_and_by_its_cursor() {
    let (h, mut app, fake) = setup().await;
    fake.answer_post(succeeded());
    let p1 = propose(&mut app, "k1", Some("PAY-42")).await;
    let ws = app.ok("workstreams.list", json!({})).await["workstreams"][0]["id"].clone();
    let ws_id = ws.as_str().unwrap().to_owned();
    async fn propose_in_ws(app: &mut Client, key: &str, ws_id: &str) -> String {
        let proposed = app
            .ok(
                "dev.propose",
                json!({
                    "key": key, "workstream": {"target": "existing", "id": ws_id},
                    "bridge": "b1", "kind": "test.echo",
                    "payload": {"text": format!("echo {key}")},
                    "packet": {"why_now": "a test", "provenance": {"by": "dev"},
                               "prepared_at": jiff::Timestamp::now().to_string()}
                }),
            )
            .await;
        proposed["proposal"].as_str().unwrap().to_owned()
    }
    approve(&mut app, &p1).await;
    until_state(&mut app, &p1, "sent").await;
    let p2 = propose_in_ws(&mut app, "k2", &ws_id).await;
    app.ok("proposals.dismiss", json!({"id": p2})).await;
    let p3 = propose_in_ws(&mut app, "k3", &ws_id).await;
    app.ok("proposals.reject", json!({"id": p3})).await;
    // armctl reads it too; workstream_id is required in v0.3.0.
    let mut armctl = h.client("armctl").await;
    assert_eq!(
        armctl.err("activity.list", json!({})).await["path"],
        "workstream_id"
    );
    let page: ActivityPage = read(
        "activity.list",
        armctl
            .ok("activity.list", json!({"workstream_id": ws}))
            .await,
    );
    let types: Vec<String> = page
        .items
        .iter()
        .map(|i| {
            serde_json::to_value(&i.item).unwrap()["type"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(types, ["disposition", "disposition", "action"]);
    assert_eq!(
        listed(&mut armctl, json!({"workstream_id": ws})).await,
        (vec![p3.clone(), p2.clone(), p1.clone()], None)
    );

    // PAY-42 archived: its items are still returned for its own workstream when queried with `archived`.
    app.ok(
        "workstreams.set_state",
        json!({"id": ws, "state": "archived"}),
    )
    .await;
    assert!(
        listed(&mut armctl, json!({"workstream_id": ws}))
            .await
            .0
            .is_empty()
    );
    assert_eq!(
        listed(&mut armctl, json!({"workstream_id": ws, "archived": true}))
            .await
            .0,
        [p3.clone(), p2.clone(), p1.clone()]
    );

    // A page at a time, by the cursor.
    let mut seen = Vec::new();
    let mut before: Option<String> = None;
    loop {
        let mut params = json!({"workstream_id": ws, "archived": true, "limit": 1});
        if let Some(before) = &before {
            params["before"] = json!(before);
        }
        let (page, next) = listed(&mut armctl, params).await;
        seen.extend(page);
        match next {
            Some(next) => before = Some(next),
            None => break,
        }
    }
    assert_eq!(seen, [p3, p2, p1]);
    let e = armctl
        .err(
            "activity.list",
            json!({"workstream_id": ws, "before": "not-ours"}),
        )
        .await;
    assert_eq!(
        (e["code"].as_str(), e["path"].as_str()),
        (Some("invalid_params"), Some("before")),
        "{e}"
    );
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn recent_holds_a_bridge_s_requests_and_actions_newest_first() {
    let (h, mut app, fake) = setup().await;
    app.ok("bridges.scan_now", json!({"id": "b1", "scopes": ["dms"]}))
        .await;
    fake.answer_post(succeeded());
    let p1 = propose(&mut app, "k1", None).await;
    approve(&mut app, &p1).await;
    until_state(&mut app, &p1, "sent").await;
    let key = key_of(&mut app, &p1).await;
    let mut armctl = h.client("armctl").await;
    let page: RecentPage = read(
        "bridges.recent",
        armctl.ok("bridges.recent", json!({"bridge": "b1"})).await,
    );
    let calls: Vec<Value> = page
        .items
        .iter()
        .map(|i| serde_json::to_value(i).unwrap())
        .collect();
    let kinds: Vec<(&str, &str)> = calls
        .iter()
        .map(|c| {
            (
                c["call"]["type"].as_str().unwrap(),
                c["call"]["kind"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        kinds,
        [("action", "test.echo"), ("request", "scan")],
        "{calls:?}"
    );
    assert_eq!(calls[0]["call"]["idempotency_key"], key.as_str());
    assert_eq!(calls[0]["call"]["status"], "succeeded");
    let e = armctl
        .err("bridges.recent", json!({"bridge": "nobody"}))
        .await;
    assert_eq!(e["code"], "not_found", "{e}");
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_check_asks_the_bridge_once_and_answers_the_action_as_it_now_stands() {
    let (h, mut app, fake) = setup().await;
    // b1 answers 409: the outcome can't be known.
    fake.answer_post(conflict());
    let p1 = propose(&mut app, "k1", None).await;
    approve(&mut app, &p1).await;
    until_state(&mut app, &p1, "unknown").await;
    let key = key_of(&mut app, &p1).await;

    // Asked by armctl: Check is Operate. b1 says it succeeded.
    fake.answer_get(succeeded());
    let mut armctl = h.client("armctl").await;
    let item: RecentItem = read(
        "bridges.check_action",
        armctl
            .ok(
                "bridges.check_action",
                json!({"bridge": "b1", "idempotency_key": key}),
            )
            .await,
    );
    let item = serde_json::to_value(&item).unwrap();
    assert_eq!(
        (
            item["call"]["idempotency_key"].as_str(),
            item["call"]["status"].as_str()
        ),
        (Some(key.as_str()), Some("succeeded")),
        "{item}"
    );
    // One Get, and the Post never again.
    assert_eq!(
        fake.action_calls(),
        [format!("POST {key}"), format!("GET {key}")]
    );
    assert_eq!(state(&mut app, &p1).await, "sent");

    // A key that isn't one of b1's actions.
    let e = armctl
        .err(
            "bridges.check_action",
            json!({"bridge": "b1", "idempotency_key": "act_00000000000000000000000000"}),
        )
        .await;
    assert_eq!(e["code"], "not_found", "{e}");
    // A bridge never registered: not_found, as for every `bridges.*`, never "try later".
    let e = armctl
        .err(
            "bridges.check_action",
            json!({"bridge": "nope", "idempotency_key": key}),
        )
        .await;
    assert_eq!(
        (e["code"].as_str(), e["message"].as_str()),
        (Some("not_found"), Some("no bridge nope")),
        "{e}"
    );

    // b1 stopped: nothing asked, nothing recorded.
    app.ok("bridges.set_enabled", json!({"id": "b1", "enabled": false}))
        .await;
    let e = armctl
        .err(
            "bridges.check_action",
            json!({"bridge": "b1", "idempotency_key": key}),
        )
        .await;
    assert_eq!(e["code"], "unavailable", "{e}");
    assert_eq!(
        fake.action_calls(),
        [format!("POST {key}"), format!("GET {key}")]
    );
    let recent = armctl.ok("bridges.recent", json!({"bridge": "b1"})).await;
    assert_eq!(recent["items"].as_array().unwrap().len(), 1, "{recent}");
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_app_accepts_a_suggestion() {
    let (mut h, mut app, fake) = setup().await;
    // Its health says so too: a health round answering otherwise, after the push or after the
    // restart, would withdraw the card.
    let said = json!({"state": "needs_settings", "message": "Needs a token"});
    fake.set_health(said.clone());
    let (status, body) = h.push("b1", "/v1/status", &said).await;
    assert_eq!(status, 204, "{body}");
    let mut card = String::new();
    until("b1's card", async || {
        let inbox = app
            .ok("proposals.list", json!({"filter": "needs_you"}))
            .await;
        match inbox["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["what"]["suggestion"] == "bridge.setup")
        {
            Some(row) => {
                card = row["id"].as_str().unwrap().to_owned();
                true
            }
            None => false,
        }
    })
    .await;
    // The app is elsewhere now: no connection of this test may decide.
    h.set_app(Some("/nowhere/armageddon".into()));
    h.restart().await;
    let mut armctl = h.client("armctl").await;
    let e = armctl.err("suggestions.accept", json!({"id": card})).await;
    assert_eq!(e["code"], "forbidden", "{e}");
    let mut app = h.app().await;
    assert_eq!(state(&mut app, &card).await, "pending");
    h.stop_now().await;
}
