//! Requests, through the SDK, against the fake Splunk.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::*;
use serde_json::{Value, json};

const NEWEST: &str = "splunk:event:app~8~4E1F:8:977@1797328770500";
const MIDDLE: &str = "splunk:event:app~8~4E1F:8:31@1797328500123";
const OLDEST: &str = "splunk:event:app~7~4E1F:7:2001@1797328330000";
const NOW: &str = "1797328800.000";
const DAY_AGO: &str = "1797242400.000";

fn id(n: u32) -> String {
    format!("req_01JFAX7Z9Y8X7W6V5U4T3S2R{n:02}")
}

/// `POST /v1/requests`: the status and the body.
async fn ask(started: &Started, n: u32, kind: &str, params: Value) -> (u16, Value) {
    let body = json!({"request_id": id(n), "kind": kind, "params": params, "deadline": LATER});
    started.post("/v1/requests", &body).await
}

/// Asks, and gives the outcome, which must have the status.
async fn answered_with(
    started: &Started,
    n: u32,
    kind: &str,
    params: Value,
    status: &str,
) -> Value {
    let (accepted, body) = ask(started, n, kind, params).await;
    assert_eq!(accepted, 202, "{body}");
    let outcome = started.outcome(&id(n)).await;
    assert_eq!(outcome["status"], status, "{outcome}");
    outcome
}

async fn completed(started: &Started, n: u32, kind: &str, params: Value) -> Value {
    answered_with(started, n, kind, params, "completed").await
}

async fn failed(started: &Started, n: u32, kind: &str, params: Value) -> Value {
    answered_with(started, n, kind, params, "failed").await["error"].clone()
}

/// The events pushed for request `n`.
fn events_of(started: &Started, n: u32) -> Vec<Value> {
    started
        .daemon
        .of("/v1/events")
        .iter()
        .flat_map(|s| s.body["events"].as_array().cloned().unwrap_or_default())
        .filter(|e| e["request_id"] == id(n).as_str())
        .collect()
}

fn event_ids(events: &[Value]) -> Vec<&str> {
    events.iter().map(|e| e["id"].as_str().unwrap()).collect()
}

/// The newest search's form, as pairs.
fn last_search(started: &Started) -> Vec<(String, String)> {
    searches(&started.world).last().cloned().unwrap()
}

fn pairs(form: &[(String, String)]) -> Vec<(&str, &str)> {
    form.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect()
}

const LINE: [(&str, &str); 8] = [
    ("f", "_time"),
    ("f", "_raw"),
    ("f", "_bkt"),
    ("f", "_cd"),
    ("f", "index"),
    ("f", "host"),
    ("f", "source"),
    ("f", "sourcetype"),
];

#[tokio::test]
async fn hello_declares_the_requests_and_the_table_kind() {
    let started = start().await;
    let hellos = started.daemon.of("/v1/hello");
    let kinds = hellos.last().unwrap().body["request_kinds"].clone();
    let names: Vec<&str> = kinds
        .as_array()
        .unwrap()
        .iter()
        .map(|k| k["kind"].as_str().unwrap())
        .collect();
    for kind in ["search", "thread", "object", "x.splunk.query"] {
        assert!(names.contains(&kind), "{kind}: {names:?}");
    }
    let table = kinds
        .as_array()
        .unwrap()
        .iter()
        .find(|k| k["kind"] == "x.splunk.query")
        .unwrap();
    assert_eq!(table["params_schema"]["required"], json!(["query"]));
    assert!(table["result_schema"]["properties"]["rows"].is_object());
}

#[tokio::test]
async fn search_answers_the_newest_log_lines_of_the_last_day() {
    let started = start().await;
    let params = json!({"query": GW_ERRORS, "scope": null, "limit": 2});
    let outcome = completed(&started, 1, "search", params).await;
    assert_eq!(outcome["events"], 2);

    let events = events_of(&started, 1);
    assert_eq!(event_ids(&events), [NEWEST, MIDDLE]);
    let line = &events[1];
    assert_eq!(line["kind"], "query.result");
    assert_eq!(line["subject"], MIDDLE);
    assert!(line.get("subject_title").is_none());
    assert!(line.get("scope").is_none());
    assert_eq!(line["fields"]["query"], GW_ERRORS);
    assert_eq!(line["fields"]["host"], "gw-2");

    let form = last_search(&started);
    let mut expected = vec![
        ("search", "search index=app level=ERROR | head 3"),
        ("earliest_time", DAY_AGO),
        ("latest_time", NOW),
        ("exec_mode", "oneshot"),
        ("count", "3"),
    ];
    expected.extend(LINE);
    assert_eq!(pairs(&form), expected);
}

#[tokio::test]
async fn a_scoped_search_runs_inside_the_watched_query() {
    let started = start().await;
    let params = json!({"query": "host=gw-2", "scope": "query:gw-errors", "limit": null});
    completed(&started, 1, "search", params).await;

    let events = events_of(&started, 1);
    assert_eq!(event_ids(&events), [MIDDLE]);
    assert_eq!(events[0]["subject"], "splunk:search:armageddon/gw-errors");
    assert_eq!(events[0]["subject_title"], "gw-errors");
    let spl = "index=app level=ERROR | search host=gw-2";
    assert_eq!(events[0]["fields"]["query"], spl);

    let form = last_search(&started);
    let search = format!("search {spl} | head 51");
    assert!(pairs(&form).contains(&("search", search.as_str())));
}

#[tokio::test]
async fn a_search_that_makes_a_table_points_to_the_table_kind() {
    let started = start().await;
    let params = json!({"query": COUNTS, "scope": null, "limit": 10});
    let error = failed(&started, 1, "search", params).await;
    assert_eq!(error["code"], "invalid_params");
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("x.splunk.query"),
        "{error}"
    );
    assert!(events_of(&started, 1).is_empty());
}

#[tokio::test]
async fn the_thread_is_the_lines_around_a_line_from_its_source() {
    let started = start().await;
    let before = searches(&started.world).len();
    let outcome = completed(&started, 1, "thread", json!({"ref": OLDEST})).await;
    assert_eq!(outcome["events"], 4);

    let events = events_of(&started, 1);
    assert_eq!(
        event_ids(&events),
        [
            "splunk:event:app~7~4E1F:7:1990@1797328300000",
            "splunk:event:app~7~4E1F:7:1999@1797328325000",
            OLDEST,
            "splunk:event:app~7~4E1F:7:2010@1797328350000",
        ]
    );
    for event in &events {
        assert_eq!(event["subject"], OLDEST, "{event}");
    }

    let searches = searches(&started.world);
    let [fetch, older, newer] = &searches[before..] else {
        panic!("three searches: {searches:?}");
    };
    let mut expected = vec![
        (
            "search",
            "search index=\"app\" | where _bkt=\"app~7~4E1F\" AND _cd=\"7:2001\"",
        ),
        ("earliest_time", "1797328330.000"),
        ("latest_time", "1797328331.000"),
        ("exec_mode", "oneshot"),
        ("count", "2"),
    ];
    expected.extend(["*", "_time", "_raw", "_bkt", "_cd"].map(|f| ("f", f)));
    assert_eq!(pairs(fetch), expected);

    let around =
        "search index=\"app\" host=\"gw-1\" source=\"/var/log/gw.log\" sourcetype=\"gw:json\"";
    let reversed = format!("{around} | reverse");
    let older = pairs(older);
    assert!(older.contains(&("search", around)), "{older:?}");
    assert!(older.contains(&("earliest_time", "1797328270.000")));
    assert!(older.contains(&("latest_time", "1797328330.000")));
    assert!(older.contains(&("count", "20")));
    let newer = pairs(newer);
    assert!(newer.contains(&("search", reversed.as_str())), "{newer:?}");
    assert!(newer.contains(&("earliest_time", "1797328330.000")));
    assert!(newer.contains(&("latest_time", "1797328390.000")));
    assert!(newer.contains(&("count", "21")));
}

#[tokio::test]
async fn object_reads_a_line_with_its_own_fields() {
    let started = start().await;
    let outcome = completed(&started, 1, "object", json!({"ref": MIDDLE})).await;
    assert_eq!(outcome["events"], 0);
    let result = &outcome["result"];
    let raw = "{\"level\":\"ERROR\",\"msg\":\"withdrawal stuck\",\"source\":\"gw/src/withdrawals.rs:130\"}";
    assert_eq!(result["ref"], MIDDLE);
    assert_eq!(result["title"], raw);
    assert_eq!(result["text"], raw);
    assert_eq!(result["text_format"], "plain");
    assert_eq!(
        result["fields"],
        json!({
            "time": "2026-12-15T09:55:00.123+00:00", "index": "app", "host": "gw-2",
            "source": ["/var/log/gw.log", "gw/src/withdrawals.rs:130"],
            "sourcetype": "gw:json"
        })
    );
    let url = result["url"].as_str().unwrap();
    assert!(url.starts_with("http://127.0.0.1/app/search/search?q=search+index"));
    assert!(
        url.ends_with("&earliest=1797328500&latest=1797328501"),
        "{url}"
    );
}

#[tokio::test]
async fn object_reads_a_watched_query_without_a_search() {
    let started = start().await;
    let before = searches(&started.world).len();
    let outcome = completed(
        &started,
        1,
        "object",
        json!({"ref": "splunk:search:armageddon/gw-errors"}),
    )
    .await;
    let result = &outcome["result"];
    assert_eq!(result["title"], "gw-errors");
    assert_eq!(result["text"], GW_ERRORS);
    assert_eq!(
        result["fields"],
        json!({
            "query": GW_ERRORS, "scope": "query:gw-errors",
            "max_lines": 50, "interval_minutes": 2
        })
    );
    let url = result["url"].as_str().unwrap();
    assert!(url.ends_with("&earliest=-60m&latest=now"), "{url}");
    assert_eq!(searches(&started.world).len(), before);

    let error = failed(
        &started,
        2,
        "object",
        json!({"ref": "splunk:search:armageddon/nope"}),
    )
    .await;
    assert_eq!(error["code"], "not_found");
}

#[tokio::test]
async fn a_line_splunk_no_longer_has_is_not_found() {
    let started = start().await;
    let gone = "splunk:event:app~8~4E1F:8:999@1797328500123";
    let error = failed(&started, 1, "object", json!({"ref": gone})).await;
    assert_eq!(error["code"], "not_found");
    let error = failed(&started, 2, "thread", json!({"ref": gone})).await;
    assert_eq!(error["code"], "not_found");
}

#[tokio::test]
async fn the_table_kind_gives_rows_as_splunk_gives_them() {
    let started = start().await;
    let outcome = completed(&started, 1, "x.splunk.query", json!({"query": COUNTS})).await;
    assert_eq!(outcome["events"], 0);
    assert_eq!(
        outcome["result"],
        json!({
            "fields": ["host", "count"],
            "rows": [{"host": "gw-1", "count": "12"}, {"host": "gw-2", "count": "3"}],
            "truncated": false,
            "messages": []
        })
    );
    let form = last_search(&started);
    assert_eq!(
        pairs(&form),
        [
            ("search", "search index=app | stats count by host"),
            ("earliest_time", DAY_AGO),
            ("latest_time", NOW),
            ("exec_mode", "oneshot"),
            ("count", "101"),
        ]
    );

    started.world.lock().unwrap().warning = Some("Some results were cut");
    let params = json!({
        "query": COUNTS, "limit": 1,
        "earliest": "2026-12-15T09:00:00Z", "latest": "2026-12-15T09:30:00+00:00"
    });
    let outcome = completed(&started, 2, "x.splunk.query", params).await;
    let result = &outcome["result"];
    assert_eq!(result["rows"], json!([{"host": "gw-1", "count": "12"}]));
    assert_eq!(result["truncated"], true);
    assert_eq!(result["messages"], json!(["Some results were cut"]));
    let form = last_search(&started);
    let form = pairs(&form);
    assert!(
        form.contains(&("earliest_time", "1797325200.000")),
        "{form:?}"
    );
    assert!(form.contains(&("latest_time", "1797327000.000")));
    assert!(form.contains(&("count", "2")));
}

#[tokio::test]
async fn params_the_bridge_cannot_read_are_refused() {
    let started = start().await;
    let cases = [
        ("object", json!({"ref": "jira:issue:PAY-7"}), "params.ref"),
        (
            "object",
            json!({"ref": "splunk:event:app\"~8~4E1F:8:31@1"}),
            "params.ref",
        ),
        (
            "thread",
            json!({"ref": "splunk:search:armageddon/gw-errors"}),
            "params.ref",
        ),
        (
            "search",
            json!({"query": "index=app | collect index=x", "scope": null}),
            "params.query",
        ),
        (
            "search",
            json!({"query": "`gw_errors`", "scope": null}),
            "params.query",
        ),
        (
            "search",
            json!({"query": "  ", "scope": null}),
            "params.query",
        ),
        (
            "search",
            json!({"query": "x", "scope": null, "limit": 500}),
            "params.limit",
        ),
        (
            "search",
            json!({"query": "x", "scope": "query:nope"}),
            "params.scope",
        ),
        (
            "search",
            json!({"query": "| makeresults", "scope": "query:gw-errors"}),
            "params.query",
        ),
        (
            "x.splunk.query",
            json!({"query": "index=app | stats count", "limit": 5000}),
            "params.limit",
        ),
        ("x.splunk.query", json!({}), "params.query"),
        (
            "x.splunk.query",
            json!({"query": "| sendemail to=x@example.com"}),
            "params.query",
        ),
    ];
    for (n, (kind, params, path)) in (1..).zip(cases) {
        let (status, body) = ask(&started, n, kind, params.clone()).await;
        assert_eq!(status, 422, "{kind} {params}: {body}");
        assert_eq!(body["error"]["code"], "invalid_params", "{body}");
        assert_eq!(body["error"]["problems"][0]["path"], path, "{body}");
    }
}

#[tokio::test]
async fn splunk_errors_fail_the_request() {
    let started = start().await;
    let error = failed(&started, 1, "x.splunk.query", json!({"query": BROKEN})).await;
    assert_eq!(error["code"], "invalid_params");
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("Error in 'rex' command"),
        "{error}"
    );

    started.world.lock().unwrap().fail = Some(("/search/jobs", 503));
    let params = json!({"query": GW_ERRORS, "scope": null});
    let error = failed(&started, 2, "search", params).await;
    assert_eq!(error["code"], "upstream_error");

    started.world.lock().unwrap().fail = Some(("/search/jobs", 401));
    let error = failed(&started, 3, "thread", json!({"ref": OLDEST})).await;
    assert_eq!(error["code"], "unauthorized");
}
