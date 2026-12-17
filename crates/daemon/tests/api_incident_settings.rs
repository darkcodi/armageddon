//! Private settings only. No agent host, saved-search invocation or Slack delivery.
#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

mod common;

use armageddon_proto::local_api::agents::incident::{
    ApplyIncidentSettings, GetIncidentSettings, IncidentSettings, MAX_QUERY_BYTES,
};
use common::api::{Client, Harness, Options, command, log, until, url};
use common::fake::Fake;
use serde_json::{Value, json};

const GET: &str = "agents.incident_settings";
const APPLY: &str = "agents.apply_incident_settings";
const PRIVATE: &str = "private-literal-canary";
const QUERY: &str = "  index=ops | search x=\"private-literal-canary\" | stats count  ";

fn hello(id: &str, fake: &Fake) -> Value {
    let mut body = common::hello(&fake.url);
    if id == "splunk" {
        body["system"] = json!("splunk");
        body["event_kinds"] = json!(["alert.fired"]);
        body["request_kinds"] = json!([{"kind":"search"},{"kind":"test.ping"}]);
        body["scopes"] = json!([{"id":"saved:latency","label":"Latency","kind":"search","interval_seconds":300}]);
    } else {
        body["account"] = json!({"id":"U12","name":"Ops"});
        body["scopes"] =
            json!([{"id":"channel:C42","label":"Ops","kind":"channel","interval_seconds":300}]);
        body["action_kinds"] = json!([{"kind":"message.send","label":"Send","preconditions":[]},
            {"kind":"test.echo","label":"Echo","preconditions":[]}]);
    }
    body
}

async fn declare(h: &Harness, id: &str, body: Value) {
    let (status, response) = h.push(id, "/v1/hello", &body).await;
    assert_eq!(status, 200, "{response}");
}

async fn setup() -> (Harness, Client, Fake) {
    let _ = log();
    let h = Harness::start(Options::default()).await;
    let fake = Fake::start().await;
    let mut app = h.app().await;
    for id in ["splunk", "slack"] {
        app.ok("bridges.register", url(id, id, &fake.url)).await;
        declare(&h, id, hello(id, &fake)).await;
    }
    (h, app, fake)
}

async fn get(app: &mut Client) -> Value {
    let args = json!({"bridge":"splunk"});
    let wire = app.ok(GET, args.clone()).await;
    let view: IncidentSettings = serde_json::from_value(wire.clone()).unwrap();
    serde_json::from_value::<GetIncidentSettings>(args)
        .unwrap()
        .check_result(&view)
        .unwrap();
    assert_eq!(json!(view), wire);
    wire
}

fn set(view: &Value) -> Value {
    let mut p = json!({"bridge":"splunk","revision":view["revision"],
        "change":{"op":"set","config":{"subject":"splunk:search:ops/latency-p95",
        "query":QUERY,"scope":"saved:latency","metric":"Latency","unit":"ms",
        "channel":view["channels"][0]}}});
    if !view["saved"].is_null() {
        p["change"]["replace"] = view["saved"]["id"].clone();
    }
    p
}

fn remove(view: &Value) -> Value {
    json!({"bridge":"splunk","revision":view["revision"],"change":{"op":"remove","id":view["saved"]["id"]}})
}

async fn apply(app: &mut Client, p: Value) -> Value {
    let result = app.ok(APPLY, p.clone()).await;
    let view: IncidentSettings = serde_json::from_value(result.clone()).unwrap();
    serde_json::from_value::<ApplyIncidentSettings>(p)
        .unwrap()
        .check_result(&view)
        .unwrap();
    assert_eq!(json!(view), result);
    assert_eq!(get(app).await, result);
    result
}

async fn denied(app: &mut Client, p: Value, code: &str) {
    let error = app.err(APPLY, p).await;
    assert_eq!(error["code"], code, "{error}");
    assert!(!error.to_string().contains(PRIVATE));
}

async fn quiet(h: Harness, app: &mut Client, fake: &Fake) {
    for method in [
        "agents.settings_get",
        "bridges.list",
        "autonomy.get",
        "status",
    ] {
        assert!(
            !app.call(method, json!({}))
                .await
                .to_string()
                .contains(PRIVATE)
        );
    }
    assert_eq!(
        app.ok("proposals.list", json!({"filter":"needs_you"}))
            .await["rows"],
        json!([])
    );
    assert_eq!(
        app.ok("agents.list", json!({})).await,
        json!({"sessions":[]})
    );
    assert!(fake.requests().is_empty() && fake.action_calls().is_empty() && fake.puts().is_empty());
    h.stop_now().await;
    assert!(!log().contains(PRIVATE));
}

fn actions(h: &Harness) -> i64 {
    rusqlite::Connection::open(h.data.join("armageddon.db"))
        .unwrap()
        .query_row("SELECT count(*) FROM app_actions", [], |r| r.get(0))
        .unwrap()
}

#[tokio::test]
async fn only_decide_sees_the_literal_and_reads_are_passive() {
    let (mut h, mut app, fake) = setup().await;
    let n = actions(&h);
    let before = get(&mut app).await;
    assert_eq!(actions(&h), n);
    let p = set(&before);
    let saved = apply(&mut app, p.clone()).await;
    assert_eq!(saved["saved"]["config"]["query"], QUERY);
    assert!(actions(&h) > n);
    drop(app);
    h.set_app(Some("/nowhere/not-the-app".into()));
    h.restart().await;
    for client in ["armctl", "app"] {
        let mut c = h.client(client).await;
        for (method, params) in [(GET, json!({"bridge":"splunk"})), (APPLY, p.clone())] {
            for args in [params, json!({"bridge":[PRIVATE]})] {
                let e = c.err(method, args).await;
                assert_eq!(e["code"], "forbidden");
                assert_eq!(e["capability"], "decide");
                assert!(!e.to_string().contains(PRIVATE));
            }
        }
    }
    assert!(fake.requests().is_empty() && fake.action_calls().is_empty());
    h.stop_now().await;
}

#[tokio::test]
async fn one_winner_replaces_exactly_and_stale_edits_never_replay() {
    let (h, mut app, fake) = setup().await;
    let p = set(&get(&mut app).await);
    let mut other = h.app().await;
    let (a, b) = tokio::join!(app.call(APPLY, p.clone()), other.call(APPLY, p.clone()));
    let (yes, no) = if a["result"].is_null() {
        (b, a)
    } else {
        (a, b)
    };
    assert_eq!(no["error"]["code"], "conflict");
    let saved = get(&mut app).await;
    assert_eq!(yes["result"], saved);
    denied(&mut app, p, "conflict").await;
    let mut p = set(&saved);
    p["change"]["config"]
        .as_object_mut()
        .unwrap()
        .remove("channel");
    let edited = apply(&mut app, p.clone()).await;
    assert_ne!(edited["saved"]["id"], saved["saved"]["id"]);
    denied(&mut app, p, "conflict").await;
    let mut old = remove(&saved);
    old["revision"] = edited["revision"].clone();
    denied(&mut app, old, "conflict").await;
    assert_eq!(get(&mut app).await, edited);
    quiet(h, &mut app, &fake).await;
}

#[tokio::test]
async fn losing_the_reply_never_duplicates_the_mapping() {
    let (h, mut app, fake) = setup().await;
    let p = set(&get(&mut app).await);
    let mut other = h.app().await;
    let (release, gate) = common::hold_writer(h.daemon().store().clone()).await;
    app.send(APPLY, p.clone()).await;
    denied(&mut app, json!({}), "invalid_params").await;
    drop(app);
    release.send(()).unwrap();
    gate.await.unwrap();
    until("one committed search", async || {
        !get(&mut other).await["saved"].is_null()
    })
    .await;
    let saved = get(&mut other).await;
    denied(&mut other, p, "conflict").await;
    assert_eq!(get(&mut other).await, saved);
    quiet(h, &mut other, &fake).await;
}

#[tokio::test]
async fn malformed_ambiguous_and_oversized_input_is_private_and_inert() {
    let (h, mut app, fake) = setup().await;
    let v = get(&mut app).await;
    for (path, value) in [
        ("/change/op", json!(PRIVATE)),
        ("/change/config/unit", json!(PRIVATE)),
        ("/change/config/channel", Value::Null),
        (
            "/change/config/query",
            json!("x".repeat(MAX_QUERY_BYTES + 1)),
        ),
        ("/change/config/query", json!("armb_credential")),
        ("/change/config/metric", json!("x".repeat(49))),
        ("/change/config/scope", json!("saved:other")),
        ("/change/config/channel/account", json!("other")),
        ("/change/config/channel/to", json!("slack:channel:G32")),
        ("/change/config/subject", json!("splunk:fired:search/name")),
    ] {
        let mut p = set(&v);
        *p.pointer_mut(path).unwrap() = value;
        denied(&mut app, p, "invalid_params").await;
    }
    for extra in ["id", "replace", "extra"] {
        let mut p = set(&v);
        p["change"][extra] = Value::Null;
        denied(&mut app, p, "invalid_params").await;
    }
    let line = json!({"id":820,"method":APPLY,"params":set(&v)}).to_string();
    for raw in [
        line.replace("\"query\":", r#""qu\u0065ry":"lost","query":"#),
        line.replace("\"op\":", r#""op":"remove","op":"#),
        line.replace("\"account\":", r#""account":"U2","account":"#),
        format!(r#"{{"id":820,"method":"{GET}","params":{{"bridge":"lost","bridge":"splunk"}}}}"#),
    ] {
        app.write(format!("{raw}\n").as_bytes()).await.unwrap();
        let answer = app.reply(820).await;
        assert_eq!(answer["error"]["code"], "invalid_params");
        assert!(!answer.to_string().contains(PRIVATE));
    }
    assert_eq!(get(&mut app).await, v);
    let mut p = set(&v);
    p["change"]["config"]["query"] = json!("é".repeat(MAX_QUERY_BYTES / 2));
    p["change"]["config"]["metric"] = json!("a".repeat(48));
    let saved = apply(&mut app, p).await;
    let mut mixed = remove(&saved);
    mixed["change"]["config"] = saved["saved"]["config"].clone();
    denied(&mut app, mixed, "invalid_params").await;
    assert_eq!(get(&mut app).await, saved);
    quiet(h, &mut app, &fake).await;
}

#[tokio::test]
async fn setting_requires_both_fresh_publications_but_removal_needs_neither() {
    for first in ["splunk", "slack"] {
        let (mut h, mut app, fake) = setup().await;
        let before = get(&mut app).await;
        let saved = apply(&mut app, set(&before)).await;
        drop(app);
        h.restart().await;
        let mut app = h.app().await;
        let restored = get(&mut app).await;
        assert_eq!(restored, saved);
        denied(&mut app, set(&saved), "unavailable").await;
        declare(&h, first, hello(first, &fake)).await;
        denied(&mut app, set(&saved), "unavailable").await;
        let second = if first == "splunk" { "slack" } else { "splunk" };
        declare(&h, second, hello(second, &fake)).await;
        let next = apply(&mut app, set(&saved)).await;
        drop(app);
        h.restart().await;
        let mut app = h.app().await;
        assert!(apply(&mut app, remove(&next)).await["saved"].is_null());
        quiet(h, &mut app, &fake).await;
    }
}

#[tokio::test]
async fn a_disabled_source_or_replaced_destination_keeps_only_exact_removal() {
    for id in ["splunk", "slack"] {
        let (h, mut app, fake) = setup().await;
        let v = get(&mut app).await;
        let saved = apply(&mut app, set(&v)).await;
        if id == "splunk" {
            app.ok("bridges.set_enabled", json!({"id":id,"enabled":false}))
                .await;
        } else {
            let mut other = hello(id, &fake);
            other["account"]["id"] = json!("U22");
            declare(&h, id, other).await;
            declare(&h, id, hello(id, &fake)).await;
        }
        let current = get(&mut app).await;
        assert_eq!(current["saved"]["id"], saved["saved"]["id"]);
        assert!(!current["saved"]["problem"].is_null());
        denied(&mut app, remove(&saved), "conflict").await;
        assert!(apply(&mut app, remove(&current)).await["saved"].is_null());
        quiet(h, &mut app, &fake).await;
    }
}

#[tokio::test]
async fn a_committed_but_unpublished_change_on_either_bridge_fails_closed() {
    for id in ["splunk", "slack"] {
        let (h, mut app, fake) = setup().await;
        let before = get(&mut app).await;
        let current = h
            .daemon()
            .store()
            .call(move |s| {
                let mut row = s
                    .hellos()?
                    .into_iter()
                    .find(|r| r.bridge.as_str() == id)
                    .unwrap();
                row.hello.account = Some(serde_json::from_value(json!({"id":"U55"})).unwrap());
                let _ = s.set_hello(&row.bridge, &row.hello, row.received_at)?;
                let req = serde_json::from_value(json!({"bridge":"splunk"})).unwrap();
                Ok(json!(s.incident_settings(&req).unwrap()))
            })
            .await
            .unwrap();
        denied(&mut app, set(&before), "conflict").await;
        denied(&mut app, set(&current), "unavailable").await;
        assert_eq!(
            app.err(GET, json!({"bridge":"splunk"})).await["code"],
            "unavailable"
        );
        quiet(h, &mut app, &fake).await;
    }
}

#[tokio::test]
async fn storage_diagnostics_never_escape_and_failed_replacement_rolls_back() {
    let (h, mut app, fake) = setup().await;
    let v = get(&mut app).await;
    let saved = apply(&mut app, set(&v)).await;
    rusqlite::Connection::open(h.data.join("armageddon.db")).unwrap().execute_batch(&format!(
        "CREATE TRIGGER refuse BEFORE INSERT ON incident_searches BEGIN SELECT RAISE(ABORT,'{PRIVATE}'); END;"
    )).unwrap();
    denied(&mut app, set(&saved), "internal").await;
    assert_eq!(get(&mut app).await, saved);
    quiet(h, &mut app, &fake).await;
}

// Only this harness's command and MemorySecrets. Its short values also
// occur in ordinary JSON field names and the operation discriminator.
async fn launch(app: &mut Client, secret: &str) {
    app.ok(
        "bridges.register",
        command(
            "local",
            "Local",
            "sh",
            &["-c", "exec sleep 60"],
            json!([
                {"name":"PRIVATE","secret":true,"value":secret},
                {"name":"TINY","secret":true,"value":"a"},
                {"name":"SHORT","secret":true,"value":"set"}
            ]),
        ),
    )
    .await;
}

#[tokio::test]
async fn secrets_are_checked_in_decoded_values_and_only_during_the_launch() {
    let (h, mut app, fake) = setup().await;
    let secret = "quoted-\"value-Ω";
    launch(&mut app, secret).await;
    let v = get(&mut app).await;
    for (field, value) in [
        ("query", format!("index=query token={secret}")),
        ("metric", "set".into()),
        ("query", "index=logs password=\"set\"".into()),
        ("query", "a".into()),
    ] {
        let mut p = set(&v);
        p["change"]["config"][field] = json!(value);
        denied(&mut app, p, "invalid_params").await;
    }
    assert_eq!(get(&mut app).await, v);
    let mut p = set(&v);
    p["change"]["config"]["query"] = json!("quoted value");
    apply(&mut app, p).await;
    app.ok("bridges.set_enabled", json!({"id":"local","enabled":false}))
        .await;
    let mut p = set(&get(&mut app).await);
    p["change"]["config"]["query"] = json!(secret);
    apply(&mut app, p).await;
    quiet(h, &mut app, &fake).await;
}

async fn rotate_after_save(secret: &str) -> (Harness, Client, Fake, Value) {
    use armageddon_core::secrets::{BridgeSecrets, SecretValue, Secrets};
    let (mut h, mut app, fake) = setup().await;
    launch(&mut app, "previous-value").await;
    let v = get(&mut app).await;
    let saved = apply(&mut app, set(&v)).await;
    drop(app);
    h.stop().await;
    // Rotate just this private launch value. The client still holds a
    // valid removal handle from before the value became confidential.
    let user = h.keyring_user("local");
    let mut item = BridgeSecrets::from_json(&h.secrets.get(&user).unwrap().unwrap()).unwrap();
    item.env
        .insert("PRIVATE".to_owned(), SecretValue::new(secret));
    h.secrets.set(&user, &item.to_json()).unwrap();
    h.restart().await;
    let app = h.app().await;
    (h, app, fake, saved)
}

#[tokio::test]
async fn a_new_live_secret_blocks_disclosure_but_allows_exact_removal() {
    let (h, mut app, fake, saved) = rotate_after_save(PRIVATE).await;
    let e = app.err(GET, json!({"bridge":"splunk"})).await;
    assert_eq!(e["code"], "unavailable");
    assert!(!e.to_string().contains(PRIVATE));
    assert!(apply(&mut app, remove(&saved)).await["saved"].is_null());
    quiet(h, &mut app, &fake).await;
}

#[tokio::test]
async fn a_withheld_answer_after_removal_cannot_be_reported_as_a_refused_edit() {
    // The channel account is still in the picker after the mapping is gone.
    let (h, mut app, fake, saved) = rotate_after_save("U12").await;
    let reply = app.err(APPLY, remove(&saved)).await;
    assert!(!reply.to_string().contains(PRIVATE));
    assert!(!reply.to_string().contains("U12"));
    assert_eq!(
        app.err(GET, json!({"bridge":"splunk"})).await["code"],
        "unavailable"
    );
    app.ok("bridges.set_enabled", json!({"id":"local","enabled":false}))
        .await;
    assert!(get(&mut app).await["saved"].is_null());
    assert_eq!(reply["code"], "internal", "removal already committed");
    quiet(h, &mut app, &fake).await;
}

#[tokio::test]
async fn a_secret_in_an_unselected_choice_prevents_a_write_before_commit() {
    let (h, mut app, fake) = setup().await;
    launch(&mut app, "U12").await;
    let v = h
        .daemon()
        .store()
        .call(|s| {
            let req = serde_json::from_value(json!({"bridge":"splunk"})).unwrap();
            Ok(json!(s.incident_settings(&req).unwrap()))
        })
        .await
        .unwrap();
    let mut p = set(&v);
    p["change"]["config"]
        .as_object_mut()
        .unwrap()
        .remove("channel");
    denied(&mut app, p, "unavailable").await;
    assert_eq!(
        app.err(GET, json!({"bridge":"splunk"})).await["code"],
        "unavailable"
    );
    app.ok("bridges.set_enabled", json!({"id":"local","enabled":false}))
        .await;
    assert!(get(&mut app).await["saved"].is_null());
    quiet(h, &mut app, &fake).await;
}

#[tokio::test]
async fn a_stored_hello_with_no_publication_is_not_a_picker_choice() {
    let (h, mut app, fake) = setup().await;
    app.ok("bridges.register", url("pending", "New", &fake.url))
        .await;
    let body = hello("pending", &fake);
    let current = h
        .daemon()
        .store()
        .call(move |s| {
            let at = s.hellos()?[0].received_at;
            let _ = s.set_hello(
                &common::id("pending"),
                &serde_json::from_value(body).unwrap(),
                at,
            )?;
            let req = serde_json::from_value(json!({"bridge":"splunk"})).unwrap();
            Ok(json!(s.incident_settings(&req).unwrap()))
        })
        .await
        .unwrap();
    assert_eq!(current["channels"][0]["bridge"], "pending");
    denied(&mut app, set(&current), "unavailable").await;
    assert_eq!(
        app.err(GET, json!({"bridge":"splunk"})).await["code"],
        "unavailable"
    );
    declare(&h, "pending", hello("pending", &fake)).await;
    assert_eq!(get(&mut app).await, current);
    quiet(h, &mut app, &fake).await;
}

#[tokio::test]
async fn overflow_withholds_every_choice_and_still_allows_exact_removal() {
    use armageddon_proto::local_api::agents::incident::MAX_CHANNELS;
    let (h, mut app, fake) = setup().await;
    let before = get(&mut app).await;
    let saved = apply(&mut app, set(&before)).await;
    // One existing channel plus six private declarations, each within
    // the protocol bound. Last declaration grows by exactly one channel.
    let many = |n| {
        let mut body = hello("slack", &fake);
        body["scopes"] = Value::Array(
            (0..n)
                .map(|i| {
                    json!({"id":format!("channel:C{i}"),
            "kind":"channel","label":"Test","interval_seconds":300})
                })
                .collect(),
        );
        body
    };
    for i in 0..6 {
        let id = format!("chat-{i}");
        app.ok("bridges.register", url(&id, &id, &fake.url)).await;
        declare(&h, &id, many(if i < 5 { 200 } else { MAX_CHANNELS - 1001 })).await;
    }
    let full = get(&mut app).await;
    assert_eq!(full["channels"].as_array().unwrap().len(), MAX_CHANNELS);
    declare(&h, "chat-5", many(MAX_CHANNELS - 1000)).await;
    let over = get(&mut app).await;
    assert_eq!(over["source"], "too_many_destinations");
    assert_eq!(over["channels"], json!([]));
    assert_eq!(over["saved"]["id"], saved["saved"]["id"]);
    let mut stale = set(&full);
    stale["revision"] = over["revision"].clone();
    denied(&mut app, stale, "unavailable").await;
    assert!(apply(&mut app, remove(&over)).await["saved"].is_null());
    quiet(h, &mut app, &fake).await;
}

#[tokio::test]
async fn malformed_envelopes_never_quote_private_input_and_other_extensions_still_work() {
    let (h, mut app, fake) = setup().await;
    for method in [GET, APPLY] {
        let req = json!({"id":PRIVATE,"method":method,"params":{"bridge":"splunk"}});
        app.write(format!("{req}\n").as_bytes()).await.unwrap();
        let error = app.reply(0).await;
        assert_eq!(error["error"]["code"], "invalid_params");
        assert!(!error.to_string().contains(PRIVATE));
    }
    app.ok("agents.settings_get", json!({"ignored":"extension"}))
        .await;
    quiet(h, &mut app, &fake).await;
}
