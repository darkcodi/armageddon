//! The bridge → daemon API (SPEC §8) over HTTP, against the daemon's parts on a temporary data
//! folder: authentication, hello and its checks, bodies and their limits, the deadlines, and
//! SPEC §16.1's body on every refusal.

#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

mod common;
#[path = "ingest/registration.rs"]
mod registration;

use std::sync::Arc;
use std::time::{Duration, Instant};

use armageddon_core::clock::SystemClock;
use armageddon_core::token::Token;
use armageddon_proto::BridgeState;
use armageddond::ingest::{BindError, IngestServer};
use common::{
    Answer, Daemon, SECOND, config, event, events, gzip, hello, id, shapes, start, stored,
};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const URL: &str = "http://127.0.0.1:47900";

async fn ready(config: armageddond::ingest::IngestConfig) -> (tempfile::TempDir, Daemon, Token) {
    let data = tempfile::tempdir().unwrap();
    let d = start(data.path(), Arc::default(), config).await;
    let token = d.register_url("slack", URL).await;
    (data, d, token)
}

// Raw HTTP, for what a client library won't do: stop halfway, hold a connection idle. ----------

async fn connect(d: &Daemon) -> TcpStream {
    TcpStream::connect(d.server.local_addr()).await.unwrap()
}

/// Reads one response: its status and body, or `None` if the connection closed first or
/// nothing came within `wait`.
async fn response(stream: &mut TcpStream, wait: Duration) -> Option<(u16, Vec<u8>)> {
    let mut buffer = Vec::new();
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        if let Some(end) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buffer[..end]).to_string();
            let status: u16 = head.split_whitespace().nth(1)?.parse().ok()?;
            let length: usize = head
                .lines()
                .find_map(|l| {
                    let (name, value) = l.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse().ok())?
                })
                .unwrap_or(0);
            let body_start = end + 4;
            while buffer.len() < body_start + length {
                let mut chunk = [0u8; 4096];
                let n = tokio::time::timeout_at(deadline, stream.read(&mut chunk))
                    .await
                    .ok()?
                    .ok()?;
                if n == 0 {
                    return None;
                }
                buffer.extend_from_slice(&chunk[..n]);
            }
            return Some((status, buffer[body_start..body_start + length].to_vec()));
        }
        let mut chunk = [0u8; 4096];
        let n = tokio::time::timeout_at(deadline, stream.read(&mut chunk))
            .await
            .ok()?
            .ok()?;
        if n == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..n]);
    }
}

/// How long until the daemon closes `stream`, reading and dropping whatever comes.
async fn closed_after(stream: &mut TcpStream, limit: Duration) -> Option<Duration> {
    let start = Instant::now();
    let mut chunk = [0u8; 4096];
    loop {
        match tokio::time::timeout(limit, stream.read(&mut chunk)).await {
            Err(_) => return None,
            Ok(Ok(0) | Err(_)) => return Some(start.elapsed()),
            Ok(Ok(_)) => {}
        }
    }
}

fn request(method: &str, path: &str, token: Option<&Token>, extra: &str) -> String {
    let auth = token
        .map(|t| format!("Authorization: Bearer {}\r\n", t.expose()))
        .unwrap_or_default();
    format!("{method} {path} HTTP/1.1\r\nHost: daemon\r\n{auth}{extra}\r\n")
}

// hello_required ----------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn pushes_wait_for_a_hello_and_it_survives_a_restart() {
    let data = tempfile::tempdir().unwrap();
    let d = start(data.path(), Arc::default(), config()).await;
    let token = d.register_url("slack", URL).await;

    for answer in [
        d.post("/v1/events", &token, &events(0..2)).await,
        d.post("/v1/status", &token, &json!({"state": "ok"})).await,
        d.get("/v1/coverage", &token).await,
    ] {
        assert_eq!(
            (answer.status, answer.code()),
            (409, "hello_required".into())
        );
    }
    assert_eq!(stored(&d, "slack", "slack:msg:D1:0.0").await, None);

    d.hello(&token, URL).await;
    let answer = d.post("/v1/events", &token, &events(0..2)).await;
    assert_eq!(answer.status, 200, "{answer:?}");
    assert_eq!(answer.json["accepted"], 2);
    let secrets = d.secrets.clone();
    d.close().await;

    // The hello is kept: a URL bridge that kept running goes on pushing.
    let d = start(data.path(), secrets, config()).await;
    let answer = d.post("/v1/events", &token, &events(2..3)).await;
    assert_eq!((answer.status, &answer.json["accepted"]), (200, &json!(1)));
    d.close().await;
}

// Authentication ----------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn a_token_is_refused_before_the_body_is_read() {
    let (_data, d, good) = ready(config()).await;
    d.hello(&good, URL).await;
    let removed = d.register_url("gone", "http://127.0.0.1:47901").await;
    d.registry.remove(&id("gone")).await.unwrap();
    let old = d.register_url("old", "http://127.0.0.1:47902").await;
    d.registry.regenerate(&id("old")).await.unwrap();
    let wrong = Token::generate().unwrap();

    // A body that would be 413: 9 MiB declared, a little of it sent.
    let refused = [None, Some(&wrong), Some(&removed), Some(&old)];
    for token in refused {
        let mut stream = connect(&d).await;
        let head = request(
            "POST",
            "/v1/events",
            token,
            "Content-Type: application/json\r\nContent-Length: 9437184\r\n",
        );
        stream.write_all(head.as_bytes()).await.unwrap();
        stream.write_all(&[b' '; 1024]).await.unwrap();
        let (status, body) = response(&mut stream, 2 * SECOND).await.unwrap();
        let body: armageddon_proto::ErrorBody = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            (status, body.error.code.as_str()),
            (401, "unauthorized"),
            "{:?}",
            token.map(|_| "a token")
        );
    }
    // The same body with a good token is 413: the size is checked, after the token.
    let mut stream = connect(&d).await;
    let head = request(
        "POST",
        "/v1/events",
        Some(&good),
        "Content-Type: application/json\r\nContent-Length: 9437184\r\n",
    );
    stream.write_all(head.as_bytes()).await.unwrap();
    let (status, _) = response(&mut stream, 2 * SECOND).await.unwrap();
    assert_eq!(status, 413);

    // gzip may declare up to 8 MiB + 64 KiB, and no more; nothing of either body is sent.
    let max = armageddon_proto::limits::MAX_PUSH_BODY_BYTES + 64 * 1024;
    for (length, refused) in [(max + 1, true), (max, false)] {
        let mut stream = connect(&d).await;
        let head = request(
            "POST",
            "/v1/events",
            Some(&good),
            &format!("Content-Encoding: gzip\r\nContent-Length: {length}\r\n"),
        );
        stream.write_all(head.as_bytes()).await.unwrap();
        let answer = response(&mut stream, Duration::from_millis(500)).await;
        assert_eq!(
            answer.map(|(status, _)| status),
            refused.then_some(413),
            "{length}"
        );
    }

    // Malformed headers, and the scheme in any case.
    for header in ["Bearer", "Basic abc", "Token x", ""] {
        let answer = d
            .send(
                "POST",
                "/v1/events",
                None,
                None,
                &[("authorization", header)],
            )
            .await;
        assert_eq!(answer.code(), "unauthorized", "{header}");
        assert_eq!(
            answer.headers.get("www-authenticate").unwrap(),
            "Bearer",
            "{header}"
        );
    }
    let answer = d
        .send(
            "POST",
            "/v1/events",
            None,
            Some(serde_json::to_vec(&events(0..1)).unwrap()),
            &[("authorization", &format!("bearer {}", good.expose()))],
        )
        .await;
    assert_eq!(answer.status, 200, "{answer:?}");
    d.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_disabled_bridge_is_told_to_come_back_in_a_minute() {
    let (_data, d, token) = ready(config()).await;
    d.hello(&token, URL).await;
    d.registry.set_enabled(&id("slack"), false).await.unwrap();
    for answer in [
        d.post("/v1/events", &token, &events(0..1)).await,
        d.post("/v1/hello", &token, &hello(URL)).await,
        d.get("/v1/coverage", &token).await,
    ] {
        assert_eq!((answer.status, answer.code()), (503, "unavailable".into()));
        assert_eq!(answer.headers.get("retry-after").unwrap(), "60");
    }
    assert_eq!(stored(&d, "slack", "slack:msg:D1:0.0").await, None);
    d.registry.set_enabled(&id("slack"), true).await.unwrap();
    let answer = d.post("/v1/events", &token, &events(0..1)).await;
    assert_eq!(answer.status, 200);
    d.close().await;
}

// Hello -------------------------------------------------------------------------------------

/// Sends a hello changed by `change`, and returns its problems' paths and messages.
async fn problems(
    d: &Daemon,
    token: &Token,
    change: impl FnOnce(&mut Value),
) -> Vec<(String, String)> {
    let mut body = hello(URL);
    change(&mut body);
    let answer = d.post("/v1/hello", token, &body).await;
    assert_eq!(
        (answer.status, answer.code()),
        (422, "invalid_hello".into()),
        "{answer:?}"
    );
    answer
        .error()
        .error
        .problems
        .into_iter()
        .map(|p| (p.path, p.message))
        .collect()
}

fn push(value: &mut Value, at: &str, item: Value) {
    value[at].as_array_mut().unwrap().push(item);
}

#[tokio::test(flavor = "multi_thread")]
async fn each_thing_section_8_1_lists_is_a_problem_of_its_own() {
    let (_data, d, token) = ready(config()).await;
    let bad_schema = json!({"type": "nothing"});
    type Change = Box<dyn FnOnce(&mut Value)>;
    let cases: Vec<(&str, Change)> = vec![
        (
            "scopes[1].id",
            Box::new(|h| h["scopes"][1]["id"] = json!("dms")),
        ),
        (
            "action_kinds[1].kind",
            Box::new(|h| {
                push(
                    h,
                    "action_kinds",
                    json!({"kind": "test.echo", "label": "Again"}),
                )
            }),
        ),
        (
            "request_kinds[1].kind",
            Box::new(|h| push(h, "request_kinds", json!({"kind": "test.ping"}))),
        ),
        ("action_kinds", Box::new(|h| h["action_kinds"] = json!([]))),
        (
            "request_kinds",
            Box::new(|h| h["request_kinds"] = json!([{"kind": "scan"}])),
        ),
        (
            "action_kinds[1].payload_schema",
            Box::new(|h| {
                push(
                    h,
                    "action_kinds",
                    json!({"kind": "x.slack.huddle", "label": "Huddle"}),
                )
            }),
        ),
        (
            "action_kinds[1].preconditions[0]",
            Box::new(|h| {
                push(
                    h,
                    "action_kinds",
                    json!({"kind": "message.reply", "label": "Reply", "preconditions": ["no_such_check"]}),
                );
            }),
        ),
        (
            "base_url",
            Box::new(|h| h["base_url"] = json!("http://example.com:47900")),
        ),
        (
            "base_url",
            Box::new(|h| h["base_url"] = json!("http://127.0.0.1:47901")),
        ),
        (
            "base_url",
            Box::new(|h| h["base_url"] = json!("http://localhost:47900")),
        ),
        ("settings_schema.type", {
            let s = bad_schema.clone();
            Box::new(move |h| h["settings_schema"] = s)
        }),
        ("action_kinds[1].payload_schema.type", {
            let s = bad_schema.clone();
            Box::new(move |h| {
                push(
                    h,
                    "action_kinds",
                    json!({"kind": "x.slack.huddle", "label": "H", "payload_schema": s}),
                );
            })
        }),
        ("request_kinds[1].params_schema.type", {
            let s = bad_schema.clone();
            Box::new(move |h| {
                push(
                    h,
                    "request_kinds",
                    json!({"kind": "x.slack.lookup", "params_schema": s}),
                )
            })
        }),
        ("request_kinds[1].result_schema.type", {
            let s = bad_schema.clone();
            Box::new(move |h| {
                push(
                    h,
                    "request_kinds",
                    json!({"kind": "x.slack.lookup", "result_schema": s}),
                )
            })
        }),
        (
            "settings_schema.$schema",
            Box::new(|h| {
                h["settings_schema"] =
                    json!({"$schema": "http://json-schema.org/draft-07/schema#"});
            }),
        ),
        // Patterns that need backtracking (SPEC §8.1), at the pattern's own place.
        (
            "settings_schema.properties.handle.pattern",
            Box::new(|h| {
                h["settings_schema"] =
                    json!({"properties": {"handle": {"pattern": "^(?=.*[a-z])\\w+$"}}});
            }),
        ),
        (
            "request_kinds[1].params_schema.properties.q.pattern",
            Box::new(|h| {
                push(
                    h,
                    "request_kinds",
                    json!({"kind": "x.slack.lookup",
                           "params_schema": {"properties": {"q": {"pattern": "(\\w)\\1"}}}}),
                );
            }),
        ),
        (
            "settings_schema.propertyNames.pattern",
            Box::new(|h| {
                h["settings_schema"] = json!({"propertyNames": {"pattern": "(?<=x)y"}});
            }),
        ),
        (
            "action_kinds[1].payload_schema.patternProperties",
            Box::new(|h| {
                push(
                    h,
                    "action_kinds",
                    json!({"kind": "x.slack.huddle", "label": "H",
                           "payload_schema": {"patternProperties": {"(a)\\1": {}}}}),
                );
            }),
        ),
    ];
    for (path, change) in cases {
        let found = problems(&d, &token, change).await;
        assert!(found.iter().any(|(p, _)| p == path), "{path}: {found:?}");
    }

    // What checking a value against a schema would cost (SPEC §8.1), at the schema's own path,
    // with an example place in the value.
    let costly: Vec<(&str, Value, &str)> = vec![
        (
            "settings_schema",
            shapes::chain(30),
            "the value itself meets",
        ),
        (
            "settings_schema",
            shapes::crossing(30),
            "the value itself meets",
        ),
        (
            "settings_schema",
            shapes::ladder(6, 16),
            "a value at [0+] meets",
        ),
        ("settings_schema", shapes::following(), "a value at c.c"),
        (
            "settings_schema",
            shapes::comments_inside(),
            "a value at replies[0+]",
        ),
        (
            "settings_schema.$defs.a.$ref",
            json!({"$defs": {"a": {"$ref": "#/$defs/b"}, "b": {"allOf": [{"$ref": "#/$defs/a"}]}},
                   "$ref": "#/$defs/a"}),
            "never moves to a child",
        ),
        (
            "settings_schema.properties.a.$id",
            json!({"properties": {"a": {"$id": "urn:x"}}}),
            "$id only at its root",
        ),
        (
            "settings_schema.$dynamicRef",
            json!({"$dynamicRef": "#meta"}),
            "",
        ),
        (
            "settings_schema.unevaluatedProperties",
            json!({"unevaluatedProperties": false}),
            "",
        ),
        (
            "settings_schema.items.unevaluatedItems",
            json!({"items": {"unevaluatedItems": false}}),
            "",
        ),
    ];
    for (path, schema, words) in costly {
        let found = problems(&d, &token, |h| h["settings_schema"] = schema).await;
        assert!(
            found.iter().any(|(p, m)| p == path && m.contains(words)),
            "{path}: {found:?}"
        );
    }

    let found = problems(&d, &token, |h| {
        h["base_url"] = json!("http://127.0.0.1:47901")
    })
    .await;
    assert!(
        found[0].1.contains("registered at http://127.0.0.1:47900"),
        "{found:?}"
    );

    // All of them at once, each listed.
    let found = problems(&d, &token, |h| {
        h["scopes"][1]["id"] = json!("dms");
        h["action_kinds"] = json!([]);
        h["settings_schema"] = json!({"minimum": "one"});
    })
    .await;
    assert_eq!(found.len(), 3, "{found:?}");

    // Nothing was kept from any of them.
    let bridge = id("slack");
    assert!(!d.store.call(move |s| s.has_hello(&bridge)).await.unwrap());
    d.close().await;
}

#[tokio::test]
async fn a_schema_meeting_64_subschemas_at_a_value_is_accepted() {
    let (_data, d, token) = ready(config()).await;
    // The boundary: 64 applications at an item, accepted; 65, refused.
    let at = |extra: usize| json!({"items": {"allOf": vec![json!(true); extra]}});
    let answer = d
        .post("/v1/hello", &token, &{
            let mut h = hello(URL);
            h["settings_schema"] = at(63);
            h
        })
        .await;
    assert_eq!(answer.status, 200, "{answer:?}");
    let found = problems(&d, &token, |h| h["settings_schema"] = at(64)).await;
    assert_eq!(found[0].0, "settings_schema", "{found:?}");
    assert!(
        found[0]
            .1
            .contains("a value at [0+] meets 65 subschema applications"),
        "{found:?}"
    );
    // The comment tree with its shared part beside the anyOf, accepted.
    let answer = d
        .post("/v1/hello", &token, &{
            let mut h = hello(URL);
            h["settings_schema"] = shapes::comments_beside();
            h
        })
        .await;
    assert_eq!(answer.status, 200, "{answer:?}");
    d.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_schema_that_refers_outside_itself_is_refused_and_never_fetched() {
    let (_data, d, token) = ready(config()).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let remote = format!("http://{}/schema.json", listener.local_addr().unwrap());
    for schema in [
        json!({"$ref": remote}),
        json!({"type": "object", "properties": {"a": {"$ref": remote}}}),
        json!({"$id": remote, "$ref": "other.json"}),
    ] {
        let found = problems(&d, &token, |h| h["settings_schema"] = schema.clone()).await;
        assert!(
            found
                .iter()
                .any(|(p, m)| p == "settings_schema" && m.contains("refers outside itself")),
            "{schema}: {found:?}"
        );
    }
    let connected = tokio::time::timeout(Duration::from_millis(300), listener.accept()).await;
    assert!(connected.is_err(), "the daemon fetched the schema");
    d.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hello_is_accepted_with_its_warnings_and_replaces_the_last() {
    let (_data, d, token) = ready(config()).await;
    // A trailing slash is the same address.
    let mut body = hello(&format!("{URL}/"));
    body["event_kinds"] = json!(["message.dm", "x.slack.huddle"]);
    body["settings_schema"] = json!({"type": "object", "properties": {"a": {"$ref": "#/$defs/a"}}, "$defs": {"a": {"type": "string"}}});
    let answer = d.post("/v1/hello", &token, &body).await;
    assert_eq!(answer.status, 200, "{answer:?}");
    assert_eq!(answer.json["bridge_id"], "slack");
    assert_eq!(answer.json["protocol"], "1.0");
    assert_eq!(answer.json["daemon"]["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(answer.json["warnings"][0]["code"], "unknown_event_kind");
    assert!(
        answer.json["warnings"][0]["message"]
            .as_str()
            .unwrap()
            .contains("x.slack.huddle")
    );
    assert_eq!(d.status.get(&id("slack")).unwrap().state, BridgeState::Ok);

    // A second hello without `mentions`: its scope goes from coverage.
    let mut body = hello(URL);
    body["scopes"] =
        json!([{"id": "dms", "label": "DMs", "kind": "search", "interval_seconds": 300}]);
    body["state"] = json!("needs_settings");
    body["message"] = json!("Set a workspace");
    d.post("/v1/hello", &token, &body).await;
    let coverage = d.get("/v1/coverage", &token).await;
    let scopes: Vec<&str> = coverage.json["scopes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["scope"].as_str().unwrap())
        .collect();
    assert_eq!(scopes, ["dms"]);
    let status = d.status.get(&id("slack")).unwrap();
    assert_eq!(
        (status.state, status.message.as_deref()),
        (BridgeState::NeedsSettings, Some("Set a workspace"))
    );

    // A command bridge picks its own port: its base_url is taken as it comes.
    let command = d.register_command("jira").await;
    d.hello(&command, "http://127.0.0.1:51234").await;
    d.close().await;
}

// Bodies ------------------------------------------------------------------------------------

async fn gzipped(d: &Daemon, token: &Token, body: Vec<u8>, encoding: &str) -> Answer {
    d.send(
        "POST",
        "/v1/events",
        Some(token.expose()),
        Some(body),
        &[
            ("content-type", "application/json"),
            ("content-encoding", encoding),
        ],
    )
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn gzip_bodies_are_read_and_bad_ones_store_nothing() {
    let (_data, d, token) = ready(config()).await;
    d.hello(&token, URL).await;
    let json = serde_json::to_vec(&events(0..3)).unwrap();

    let answer = gzipped(&d, &token, gzip(&json), "gzip").await;
    assert_eq!(
        (answer.status, &answer.json["accepted"]),
        (200, &json!(3)),
        "{answer:?}"
    );

    // FNAME, FEXTRA and FCOMMENT in the member's header.
    let mut encoder = flate2::GzBuilder::new()
        .filename("events.json")
        .extra(vec![7; 10])
        .comment("c")
        .write(Vec::new(), flate2::Compression::fast());
    std::io::Write::write_all(&mut encoder, &serde_json::to_vec(&events(3..4)).unwrap()).unwrap();
    let answer = gzipped(&d, &token, encoder.finish().unwrap(), "gzip").await;
    assert_eq!(
        (answer.status, &answer.json["accepted"]),
        (200, &json!(1)),
        "{answer:?}"
    );

    let fresh = serde_json::to_vec(&events(10..11)).unwrap();
    let mut bad_crc = gzip(&fresh);
    let at = bad_crc.len() - 8;
    bad_crc[at] ^= 0xff;
    let mut trailing = gzip(&fresh);
    trailing.extend_from_slice(b"\n");
    for (name, body) in [("crc", bad_crc), ("trailing", trailing)] {
        let answer = gzipped(&d, &token, body, "gzip").await;
        assert_eq!(
            (answer.status, answer.code()),
            (400, "invalid_json".into()),
            "{name}"
        );
    }
    assert_eq!(stored(&d, "slack", "slack:msg:D1:10.0").await, None);

    for encoding in ["br", "deflate", "gzip, br"] {
        let answer = gzipped(&d, &token, gzip(&fresh), encoding).await;
        assert_eq!(
            (answer.status, answer.code()),
            (400, "invalid_json".into()),
            "{encoding}"
        );
        assert!(answer.error().error.message.contains("gzip"), "{answer:?}");
    }
    d.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_gzip_bomb_is_refused_at_the_limit() {
    let (_data, d, token) = ready(config()).await;
    d.hello(&token, URL).await;
    let mut big = b"{\"events\": [\"".to_vec();
    big.extend(std::iter::repeat_n(b'a', 64 * 1024 * 1024));
    let bomb = gzip(&big);
    assert!(bomb.len() < 100 * 1024, "{}", bomb.len());
    let t = Instant::now();
    let answer = gzipped(&d, &token, bomb, "gzip").await;
    assert_eq!((answer.status, answer.code()), (413, "too_large".into()));
    assert!(t.elapsed() < 5 * SECOND, "{:?}", t.elapsed());
    d.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn batch_limits_and_shapes() {
    let (_data, d, token) = ready(config()).await;
    d.hello(&token, URL).await;

    let answer = d.post("/v1/events", &token, &events(0..501)).await;
    assert_eq!(
        (answer.status, answer.code()),
        (413, "too_large".into()),
        "{answer:?}"
    );
    assert_eq!(stored(&d, "slack", "slack:msg:D1:0.0").await, None);

    let mut big = event(1);
    big["text"] = json!("a".repeat(64 * 1024 + 1));
    let answer = d
        .post(
            "/v1/events",
            &token,
            &json!({"events": [event(0), big, event(2)]}),
        )
        .await;
    assert_eq!(answer.status, 200, "{answer:?}");
    assert_eq!(answer.json["accepted"], 2);
    assert_eq!(answer.json["rejected"][0]["index"], 1);
    assert_eq!(answer.json["rejected"][0]["error"]["code"], "too_large");
    assert!(stored(&d, "slack", "slack:msg:D1:2.0").await.is_some());
    assert_eq!(stored(&d, "slack", "slack:msg:D1:1.0").await, None);

    let mut bad = event(5);
    bad["occurred_at"] = json!("yesterday");
    let answer = d
        .post("/v1/events", &token, &json!({"events": [bad]}))
        .await;
    assert_eq!(answer.json["rejected"][0]["error"]["code"], "invalid_field");

    for (path, body, field) in [
        ("/v1/events", json!({"events": []}), "events"),
        ("/v1/events", json!({"nothing": 1}), "events"),
        ("/v1/scans", json!({"scans": []}), "scans"),
        ("/v1/outcomes", json!({"outcomes": []}), "outcomes"),
        ("/v1/status", json!({"state": "sleepy"}), "state"),
    ] {
        let answer = d.post(path, &token, &body).await;
        let error = answer.error().error;
        assert_eq!(
            (answer.status, error.code.as_str(), error.field.as_deref()),
            (400, "invalid_json", Some(field)),
            "{path} {body}"
        );
    }
    let answer = d
        .post("/v1/scans", &token, &json!({"scans": vec![json!({}); 101]}))
        .await;
    assert_eq!((answer.status, answer.code()), (413, "too_large".into()));
    d.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn every_refusal_has_section_16_s_body() {
    let (_data, d, token) = ready(config()).await;
    d.hello(&token, URL).await;
    let t = Some(token.expose());
    let json_type = ("content-type", "application/json");
    let cases: Vec<(Answer, u16, &str)> = vec![
        (
            d.send("GET", "/v1/nothing", t, None, &[]).await,
            404,
            "not_found",
        ),
        (d.send("GET", "/", t, None, &[]).await, 404, "not_found"),
        (
            d.send("GET", "/v1/nothing", None, None, &[]).await,
            401,
            "unauthorized",
        ),
        (
            d.send("GET", "/v1/events", t, None, &[]).await,
            404,
            "not_found",
        ),
        (
            d.send("PUT", "/v1/hello", t, None, &[]).await,
            404,
            "not_found",
        ),
        (
            d.send("POST", "/v1/coverage", t, None, &[]).await,
            404,
            "not_found",
        ),
        (
            d.send("DELETE", "/v1/status", t, None, &[]).await,
            404,
            "not_found",
        ),
        (
            d.send(
                "POST",
                "/v1/events",
                t,
                Some(b"{not json".to_vec()),
                &[json_type],
            )
            .await,
            400,
            "invalid_json",
        ),
        (
            d.send(
                "POST",
                "/v1/events",
                t,
                Some(vec![0xff, 0xfe, 0x00]),
                &[json_type],
            )
            .await,
            400,
            "invalid_json",
        ),
        (
            d.send(
                "POST",
                "/v1/events",
                t,
                Some(serde_json::to_vec(&events(0..1)).unwrap()),
                &[("content-type", "text/plain")],
            )
            .await,
            400,
            "invalid_json",
        ),
        (
            d.send("POST", "/v1/events", t, None, &[]).await,
            400,
            "invalid_json",
        ),
        (
            d.send("POST", "/v1/hello", t, Some(b"[]".to_vec()), &[])
                .await,
            422,
            "invalid_hello",
        ),
        (
            d.send("POST", "/v1/hello", t, Some(b"nope".to_vec()), &[])
                .await,
            400,
            "invalid_json",
        ),
    ];
    for (answer, status, code) in cases {
        assert_eq!(
            (answer.status, answer.code()),
            (status, code.to_owned()),
            "{answer:?}"
        );
        assert!(!answer.error().error.message.is_empty());
    }
    // A body without a Content-Type is read as JSON.
    let answer = d
        .send(
            "POST",
            "/v1/events",
            t,
            Some(serde_json::to_vec(&events(0..1)).unwrap()),
            &[],
        )
        .await;
    assert_eq!(answer.status, 200, "{answer:?}");
    d.close().await;
}

// Status, coverage, outcomes -----------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn status_is_kept_and_replaced() {
    let (_data, d, token) = ready(config()).await;
    d.hello(&token, URL).await;
    let answer = d
        .post(
            "/v1/status",
            &token,
            &json!({"state": "degraded", "message": "Rate-limited", "until": "2026-12-15T10:40:00Z"}),
        )
        .await;
    assert_eq!((answer.status, answer.bytes.len()), (204, 0));
    let status = d.status.get(&id("slack")).unwrap();
    assert_eq!(status.state, BridgeState::Degraded);
    assert_eq!(status.message.as_deref(), Some("Rate-limited"));
    assert_eq!(status.until.unwrap().to_string(), "2026-12-15T10:40:00Z");

    d.post("/v1/status", &token, &json!({"state": "ok"})).await;
    let status = d.status.get(&id("slack")).unwrap();
    assert_eq!(
        (status.state, status.message, status.until),
        (BridgeState::Ok, None, None)
    );
    d.close().await;
}

/// A status message is an outside system's report: cut to 300 characters and cleaned of what
/// hides or reorders text, never refused (SPEC §8.5).
#[tokio::test(flavor = "multi_thread")]
async fn a_status_message_is_kept_cut_and_cleaned() {
    let (_data, d, token) = ready(config()).await;
    d.hello(&token, URL).await;
    // Two lines, a character that reorders, and more than 300 characters.
    let raw = format!(
        "Slack answered 503 \u{202e}fdp.exe\r\n  Retry at 10:40\u{2029}{}",
        "y".repeat(400)
    );
    let answer = d
        .post(
            "/v1/status",
            &token,
            &json!({"state": "error", "message": raw}),
        )
        .await;
    assert_eq!(answer.status, 204);
    let message = d.status.get(&id("slack")).unwrap().message.unwrap();
    assert_eq!(message.chars().count(), 300);
    assert!(
        message.starts_with("Slack answered 503 fdp.exe Retry at 10:40 yyy"),
        "{message}"
    );
    assert!(message.ends_with("y…"), "{message}");

    let at_300 = "m".repeat(300);
    d.post(
        "/v1/status",
        &token,
        &json!({"state": "degraded", "message": at_300}),
    )
    .await;
    let kept = d.status.get(&id("slack")).unwrap().message.unwrap();
    assert_eq!(kept, "m".repeat(300));
    d.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn coverage_answers_from_the_store() {
    let (_data, d, token) = ready(config()).await;
    d.hello(&token, URL).await;
    let report = |scan: &str, to: &str, status: &str| {
        json!({"scan_id": scan, "scope": "dms",
               "window": {"from": "2026-12-15T09:00:00Z", "to": to},
               "status": status, "events": 0,
               "started_at": "2026-12-15T10:00:00Z", "finished_at": "2026-12-15T10:00:01Z"})
    };
    let mut partial = report("s2", "2026-12-15T11:00:00Z", "partial");
    partial["error"] = json!({"code": "rate_limited", "message": "Slow down"});
    let answer = d
        .post(
            "/v1/scans",
            &token,
            &json!({"scans": [report("s1", "2026-12-15T10:00:00Z", "complete"),
                              partial,
                              {"scan_id": "s3"}]}),
        )
        .await;
    assert_eq!(answer.status, 200, "{answer:?}");
    assert_eq!(answer.json["accepted"], 2, "{}", answer.json);
    assert_eq!(answer.json["rejected"][0]["index"], 2);

    let coverage = d.get("/v1/coverage", &token).await;
    assert_eq!(coverage.status, 200);
    let dms = coverage.json["scopes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["scope"] == "dms")
        .unwrap()
        .clone();
    assert_eq!(dms["complete_until"], "2026-12-15T10:00:00Z");
    assert_eq!(dms["last_report"]["scan_id"], "s2");
    assert_eq!(dms["last_report"]["status"], "partial");
    d.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn outcomes_are_each_rejected_not_found_for_now() {
    let (_data, d, token) = ready(config()).await;
    d.hello(&token, URL).await;
    let outcome = common::spec_json("12.5").remove(0);
    let answer = d
        .post(
            "/v1/outcomes",
            &token,
            &json!({"outcomes": [outcome, {"type": "action"}]}),
        )
        .await;
    assert_eq!(answer.status, 200, "{answer:?}");
    assert_eq!(answer.json["accepted"], 0);
    assert_eq!(answer.json["rejected"][0]["index"], 0);
    assert_eq!(answer.json["rejected"][0]["error"]["code"], "not_found");
    assert_eq!(answer.json["rejected"][1]["index"], 1);
    assert_eq!(answer.json["rejected"][1]["error"]["code"], "invalid_field");
    d.close().await;
}

// Deadlines and connections -------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn a_stalled_store_answers_503_in_time_and_the_push_still_lands() {
    let mut config = config();
    config.push_timeout = Duration::from_millis(300);
    let (_data, d, token) = ready(config).await;
    d.hello(&token, URL).await;

    let (release, gate) = std::sync::mpsc::channel::<()>();
    let (entered, blocked) = tokio::sync::oneshot::channel();
    let stall = tokio::spawn({
        let store = d.store.clone();
        async move {
            store
                .call(move |_| {
                    let _ = entered.send(());
                    let _ = gate.recv();
                    Ok(())
                })
                .await
        }
    });
    // Spawning the task does not put its job ahead of the HTTP request.
    tokio::time::timeout(5 * SECOND, blocked)
        .await
        .expect("store did not enter the stall")
        .unwrap();
    let t = Instant::now();
    let answer = d.post("/v1/events", &token, &events(0..3)).await;
    let took = t.elapsed();
    assert_eq!((answer.status, answer.code()), (503, "unavailable".into()));
    assert!(answer.headers.get("retry-after").is_none(), "{answer:?}");
    assert!(
        took >= Duration::from_millis(250) && took < 2 * SECOND,
        "{took:?}"
    );

    // The job that timed out still runs, and commits: the retry finds duplicates.
    release.send(()).unwrap();
    stall.await.unwrap().unwrap();
    let answer = d.post("/v1/events", &token, &events(0..3)).await;
    assert_eq!(answer.status, 200, "{answer:?}");
    assert_eq!(
        (&answer.json["accepted"], &answer.json["duplicates"]),
        (&json!(0), &json!(3))
    );
    d.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_body_that_stops_halfway_gets_503_after_the_body_deadline() {
    let mut config = config();
    config.body_timeout = Duration::from_millis(300);
    let (_data, d, token) = ready(config).await;
    d.hello(&token, URL).await;
    let mut stream = connect(&d).await;
    let head = request(
        "POST",
        "/v1/events",
        Some(&token),
        "Content-Type: application/json\r\nContent-Length: 1000\r\n",
    );
    stream.write_all(head.as_bytes()).await.unwrap();
    stream.write_all(b"{\"events\": [").await.unwrap();
    let t = Instant::now();
    let (status, body) = response(&mut stream, 3 * SECOND).await.unwrap();
    assert_eq!(status, 503);
    assert!(
        t.elapsed() >= Duration::from_millis(250),
        "{:?}",
        t.elapsed()
    );
    let body: armageddon_proto::ErrorBody = serde_json::from_slice(&body).unwrap();
    assert_eq!(body.error.code.as_str(), "unavailable");
    d.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn slow_headers_and_idle_connections_are_closed() {
    let mut config = config();
    config.header_timeout = Duration::from_millis(300);
    let (_data, d, token) = ready(config).await;
    d.hello(&token, URL).await;

    // Half a request's headers, then nothing.
    let mut stream = connect(&d).await;
    stream
        .write_all(b"POST /v1/events HTTP/1.1\r\nHost:")
        .await
        .unwrap();
    let after = closed_after(&mut stream, 3 * SECOND).await.unwrap();
    assert!(after >= Duration::from_millis(250), "{after:?}");

    // One good request on a keep-alive connection, then nothing.
    let mut stream = connect(&d).await;
    stream
        .write_all(request("GET", "/v1/coverage", Some(&token), "").as_bytes())
        .await
        .unwrap();
    let (status, _) = response(&mut stream, 2 * SECOND).await.unwrap();
    assert_eq!(status, 200);
    let after = closed_after(&mut stream, 3 * SECOND).await.unwrap();
    assert!(after >= Duration::from_millis(250), "{after:?}");
    d.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn past_the_connection_limit_a_connection_waits_for_one_to_close() {
    let mut config = config();
    config.max_connections = 2;
    config.header_timeout = 10 * SECOND;
    // No push through the client before this: its pool would hold a connection open.
    let (_data, d, token) = ready(config).await;
    let first = connect(&d).await;
    let _second = connect(&d).await;
    tokio::time::sleep(Duration::from_millis(100)).await;

    let mut third = connect(&d).await;
    third
        .write_all(request("GET", "/v1/coverage", Some(&token), "").as_bytes())
        .await
        .unwrap();
    assert!(
        response(&mut third, Duration::from_millis(500))
            .await
            .is_none()
    );
    drop(first);
    let (status, _) = response(&mut third, 2 * SECOND).await.unwrap();
    assert_eq!(status, 409);
    d.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn only_loopback_is_listened_on() {
    let data = tempfile::tempdir().unwrap();
    let d = start(data.path(), Arc::default(), config()).await;
    for listen in ["0.0.0.0:0", "192.0.2.1:0", "[::]:0"] {
        let mut config = config();
        config.listen = listen.parse().unwrap();
        let bound = IngestServer::bind(
            config,
            d.registry.clone(),
            d.store.clone(),
            d.status.clone(),
            Arc::new(SystemClock),
            d.executor.clone(),
        )
        .await;
        assert!(matches!(bound, Err(BindError::NotLoopback(_))), "{listen}");
    }
    d.close().await;
}

#[tokio::test]
async fn a_hello_s_patterns_are_built_within_one_budget() {
    let (_data, d, token) = ready(config()).await;
    // A hello of 99 vendor kinds (100 at most, with test.ping), each with a pattern whose
    // automaton is just over 1 MiB, or about 256 KiB: refused at the first, or where they pass
    // 4 MiB together, building nothing more.
    let kinds = |n: usize, count: usize| -> Value {
        let mut kinds = vec![json!({"kind": "test.ping"})];
        kinds.extend((0..count).map(|i| {
            json!({"kind": format!("x.slack.k{i}"),
                   "params_schema": {"properties": {"q": {"pattern": format!("[\\s\\S]{{{n}}}x{i}")}}}})
        }));
        Value::Array(kinds)
    };
    for (n, words) in [
        (1000, "larger than 1 MiB"),
        (250, "together are larger than 4 MiB"),
    ] {
        let started = Instant::now();
        let found = problems(&d, &token, |h| h["request_kinds"] = kinds(n, 99)).await;
        let took = started.elapsed();
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(
            found[0].0.starts_with("request_kinds[")
                && found[0].0.ends_with("properties.q.pattern"),
            "{found:?}"
        );
        assert!(found[0].1.contains(words), "{found:?}");
        assert!(took < 5 * SECOND, "{n}: {took:?}");
    }
    d.close().await;
}
