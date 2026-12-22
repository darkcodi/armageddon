//! The SDK's server (SPEC §9), settings (§9.2, §9.3) and hello (§7.4, §8.1), against a fake
//! daemon: §20.2 checks 1–4 and 11.

// Tests state what they expect with `unwrap`, as clippy.toml allows inside `#[test]`; this
// covers their helpers too.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use std::time::{Duration, Instant};

use armageddon_bridge::sdk::{Level, Sdk, StartError};
use armageddon_proto::limits::MAX_CALL_BODY_BYTES;
use armageddon_proto::{BridgeState, Hello};
use serde_json::{Value, json};
use support::*;

async fn body(response: reqwest::Response) -> (u16, Value) {
    read(response).await
}

/// §20.2 check 1: a hello within 30 s, valid, even unconfigured, whose `base_url` answers.
#[tokio::test]
async fn hello_comes_at_start_unconfigured_and_its_base_url_answers() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let started = start(Room::default(), &daemon, dir.path()).await;
    let seen = daemon
        .wait_for(Duration::from_secs(30), |s| {
            s.iter().any(|s| s.path == "/v1/hello")
        })
        .await;
    let hello: Hello = serde_json::from_value(seen[0].body.clone()).unwrap();
    assert!(hello.check().is_empty(), "{:?}", hello.check());
    assert_eq!(hello.state, BridgeState::NeedsSettings);
    assert_eq!(hello.message.as_deref(), Some("Set a room"));
    assert!(hello.scopes.is_empty());
    assert_eq!(hello.settings_schema, Some(settings_schema()));
    assert_eq!(hello.max_in_flight(), 4);
    assert_eq!(seen[0].protocol.as_deref(), Some("1.0"));
    assert_eq!(&hello.base_url, started.running.base_url());

    let (status, health) = body(
        http()
            .get(hello.base_url.endpoint("/v1/health"))
            .bearer_auth(TOKEN)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(health["state"], "needs_settings");
}

/// hello announces `http://127.0.0.1:<port>`, the address bound, and the log says so first.
#[tokio::test]
async fn hello_announces_the_address_bound_and_the_log_names_it() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let started = start(Room::default(), &daemon, dir.path()).await;
    let base = started.running.base_url().to_string();
    assert!(base.starts_with("http://127.0.0.1:"), "{base}");
    assert_ne!(base, "http://127.0.0.1:0");
    let lines = started.lines.all();
    assert_eq!(
        lines.first(),
        Some(&(Level::Info, format!("listening on {base}")))
    );
}

/// URL mode: served on the port the person registered, and hello says exactly that address.
#[tokio::test]
async fn url_mode_serves_on_the_registered_port() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    // A free port, found by binding and letting go: on a shared host another process can
    // take it before the bridge binds it, so a port taken is tried again with another, a
    // bounded number of times. Binding comes before hello, so a refused start told nobody.
    let mut tries = 0;
    let (port, running) = loop {
        tries += 1;
        let port = {
            let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            probe.local_addr().unwrap().port()
        };
        let env =
            armageddon_bridge::sdk::Env::url_mode(&daemon.url, "echo", TOKEN, dir.path(), port)
                .unwrap();
        let lines = Lines::default();
        match Sdk::new(Room::default(), env)
            .clock(FakeClock::default())
            .log(lines.log())
            .start()
            .await
        {
            Ok(running) => break (port, running),
            Err(StartError::Bind { error, .. })
                if error.kind() == std::io::ErrorKind::AddrInUse && tries < 10 => {}
            Err(e) => panic!("try {tries}: {e}"),
        }
    };
    let expected = format!("http://127.0.0.1:{port}");
    assert_eq!(running.base_url().to_string(), expected);
    let seen = daemon
        .wait_for(Duration::from_secs(10), |s| !s.is_empty())
        .await;
    assert_eq!(seen[0].body["base_url"], expected.as_str());
}

/// §20.2 check 2: no token, a wrong one, a prefix of it, or one byte more gets `401`, on every
/// endpoint and on none at all.
#[tokio::test]
async fn every_call_without_the_whole_token_gets_401() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let started = start(Room::default(), &daemon, dir.path()).await;
    let calls = [
        ("GET", "/v1/health"),
        ("GET", "/v1/settings"),
        ("PUT", "/v1/settings"),
        ("POST", "/v1/actions"),
        ("GET", "/v1/actions/act_1"),
        ("POST", "/v1/requests"),
        ("GET", "/v1/nothing-here"),
    ];
    let prefix = TOKEN.strip_suffix('n').unwrap();
    let longer = format!("{TOKEN}x");
    let wrong = format!("{prefix}X");
    let headers: [Option<String>; 7] = [
        None,
        Some(format!("Bearer {wrong}")),
        Some(format!("Bearer {prefix}")),
        Some(format!("Bearer {longer}")),
        Some(TOKEN.to_owned()),
        Some(format!("Basic {TOKEN}")),
        Some(format!("Digest {TOKEN}")),
    ];
    for (method, path) in calls {
        for header in &headers {
            let mut request = http().request(method.parse().unwrap(), started.url(path));
            if let Some(header) = header {
                request = request.header("authorization", header);
            }
            let (status, error) = body(request.body("{}").send().await.unwrap()).await;
            assert_eq!(status, 401, "{method} {path} with {header:?}");
            assert_eq!(error["error"]["code"], "unauthorized", "{method} {path}");
        }
        let right = http()
            .request(method.parse().unwrap(), started.url(path))
            .header("authorization", format!("bearer {TOKEN}"))
            .body("{}")
            .send()
            .await
            .unwrap();
        assert_ne!(
            right.status().as_u16(),
            401,
            "{method} {path} with the token"
        );
    }
}

/// §20.2 check 3: health within 2 s, with a valid state and the version.
#[tokio::test]
async fn health_answers_at_once_with_the_state_and_version() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let started = start(Room::default(), &daemon, dir.path()).await;
    let at = Instant::now();
    let (status, health) = body(
        http()
            .get(started.url("/v1/health"))
            .bearer_auth(TOKEN)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert!(at.elapsed() < Duration::from_secs(2));
    assert_eq!(status, 200);
    let health: armageddon_proto::Health = serde_json::from_value(health).unwrap();
    assert_eq!(health.version.as_deref(), Some("9.9.9"));
}

/// A body over 1 MiB gets `413` (SPEC §18); one of exactly 1 MiB is read.
#[tokio::test]
async fn a_body_over_one_mebibyte_gets_413() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let started = start(Room::default(), &daemon, dir.path()).await;
    let put = |size: usize| {
        let mut body = br#"{"base_revision":"r0","values":{}}"#.to_vec();
        body.resize(size, b' ');
        http()
            .put(started.url("/v1/settings"))
            .bearer_auth(TOKEN)
            .body(body)
            .send()
    };
    let (status, error) = body(put(MAX_CALL_BODY_BYTES + 1).await.unwrap()).await;
    assert_eq!(
        (status, &error["error"]["code"]),
        (413, &json!("too_large"))
    );
    let (status, _) = body(put(MAX_CALL_BODY_BYTES).await.unwrap()).await;
    assert_eq!(status, 200);
}

/// §20.2 check 4, and the rules of §9.2 and §9.3.
#[tokio::test]
async fn settings_withhold_secrets_check_revisions_and_values_and_bring_a_new_hello() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let started = start(Room::default(), &daemon, dir.path()).await;
    daemon
        .wait_for(Duration::from_secs(10), |s| {
            s.iter().any(|s| s.path == "/v1/hello")
        })
        .await;
    let get = || async {
        body(
            http()
                .get(started.url("/v1/settings"))
                .bearer_auth(TOKEN)
                .send()
                .await
                .unwrap(),
        )
        .await
    };
    let base = started.running.base_url().to_string();
    let put = |value: Value| {
        let base = base.clone();
        async move { put_settings(&base, &value).await }
    };

    assert_eq!(
        get().await,
        (
            200,
            json!({"revision": "r0", "values": {}, "secrets_set": []})
        )
    );

    // Unknown fields anywhere are ignored (§20.2 check 11).
    let (status, reply) = put(json!({
        "base_revision": "r0",
        "values": {"room": "ops"},
        "secrets": {"api_token": SECRET},
        "unknown": {"anything": 1}
    }))
    .await;
    assert_eq!(
        (status, reply),
        (200, json!({"revision": "r1", "restart_required": false}))
    );
    let (_, settings) = get().await;
    assert_eq!(settings["values"], json!({"room": "ops"}));
    assert_eq!(settings["secrets_set"], json!(["api_token"]));
    assert!(!settings.to_string().contains(SECRET));

    // A new hello follows, configured.
    let seen = daemon
        .wait_for(Duration::from_secs(10), |s| {
            s.iter().filter(|s| s.path == "/v1/hello").count() == 2
        })
        .await;
    let hello = seen.iter().rfind(|s| s.path == "/v1/hello").unwrap();
    assert_eq!(hello.body["state"], "ok");
    assert_eq!(hello.body["scopes"][0]["id"], "room:ops");

    // A stale base revision: 409, and nothing changes.
    let (status, error) = put(json!({"base_revision": "r0", "values": {"room": "x"}})).await;
    assert_eq!((status, &error["error"]["code"]), (409, &json!("conflict")));

    // An invalid value: 422 with its path, and nothing changes.
    let (status, error) = put(json!({"base_revision": "r1", "values": {"room": ""}})).await;
    assert_eq!(status, 422);
    assert_eq!(error["error"]["code"], "invalid_settings");
    assert_eq!(error["error"]["problems"][0]["path"], "room");
    assert_eq!(get().await.1["revision"], "r1");
    assert_eq!(
        daemon.of("/v1/hello").len(),
        2,
        "a refused PUT brings no hello"
    );

    // restart_required comes from the bridge.
    let (status, reply) =
        put(json!({"base_revision": "r1", "values": {"room": "ops", "interval_minutes": 9}})).await;
    assert_eq!(
        (status, reply),
        (200, json!({"revision": "r2", "restart_required": true}))
    );
    assert!(!started.lines.text().contains(SECRET));
}

/// The revision and the secrets survive a restart.
#[tokio::test]
async fn settings_survive_a_restart() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    {
        let started = start(Room::default(), &daemon, dir.path()).await;
        let (status, _) = put_settings(
            started.running.base_url().as_ref(),
            &json!({"base_revision": "r0", "values": {"room": "ops"}, "secrets": {"api_token": SECRET}}),
        )
        .await;
        assert_eq!(status, 200);
        started.running.stop(Duration::ZERO).await;
    }
    let started = start(Room::default(), &daemon, dir.path()).await;
    let (_, settings) = body(
        http()
            .get(started.url("/v1/settings"))
            .bearer_auth(TOKEN)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(settings["revision"], "r1");
    assert_eq!(settings["secrets_set"], json!(["api_token"]));
    // Configured from what was kept: the first hello is already ok.
    let seen = daemon
        .wait_for(Duration::from_secs(10), |s| {
            s.iter().filter(|s| s.path == "/v1/hello").count() >= 3
        })
        .await;
    let last = seen.iter().rfind(|s| s.path == "/v1/hello").unwrap();
    assert_eq!(last.body["state"], "ok");
}

#[tokio::test]
async fn an_unknown_endpoint_or_method_gets_a_spec_error_body() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let started = start(Room::default(), &daemon, dir.path()).await;
    for (method, path, expected) in [
        ("GET", "/v1/nothing", 404),
        ("DELETE", "/v1/health", 405),
        ("POST", "/v1/requests", 400),
    ] {
        let (status, error) = body(
            http()
                .request(method.parse().unwrap(), started.url(path))
                .bearer_auth(TOKEN)
                .send()
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(status, expected, "{method} {path}");
        assert!(
            error["error"]["code"].is_string(),
            "{method} {path}: {error}"
        );
    }
}

/// A `validate` that panics answers `500` in fixed words and stores nothing; a
/// `restart_required` that panics stores the settings and asks for a restart. Each is logged
/// once.
#[tokio::test]
async fn a_panic_in_validate_or_restart_required_is_answered() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let started = start(Room::default(), &daemon, dir.path()).await;
    let base = started.running.base_url().to_string();

    let (status, reply) = put_settings(
        &base,
        &json!({"base_revision": "r0", "values": {"room": "panic"}}),
    )
    .await;
    assert_eq!(status, 500, "{reply}");
    assert_eq!(reply["error"]["code"], "internal");
    assert_eq!(
        reply["error"]["message"],
        "the bridge failed while checking these settings"
    );
    let errors = started.lines.at(Level::Error);
    assert_eq!(
        errors.iter().filter(|l| l.contains("validate")).count(),
        1,
        "{errors:?}"
    );

    // Nothing was stored: r0 is still the base.
    let (status, reply) = put_settings(
        &base,
        &json!({"base_revision": "r0", "values": {"room": "ops", "interval_minutes": 99}}),
    )
    .await;
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply["restart_required"], true);
    let errors = started.lines.at(Level::Error);
    assert_eq!(
        errors
            .iter()
            .filter(|l| l.contains("restart_required"))
            .count(),
        1,
        "{errors:?}"
    );
    assert!(!started.lines.text().contains("fell over"));
}

#[tokio::test]
async fn check_endpoint_requires_auth_and_answers_via_bridge_client() {
    use armageddon_bridge::client::BridgeClient;
    use armageddon_proto::{CheckRequest, CheckResponse, Preconditions};

    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let started = start(Room::default(), &daemon, dir.path()).await;

    // Missing token -> 401.
    let (status, _) = body(
        http()
            .post(started.url("/v1/check"))
            .header("content-type", "application/json")
            .body(r#"{"preconditions":{}}"#)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, 401);

    let client = BridgeClient::new(started.running.base_url().clone(), TOKEN).unwrap();
    assert_eq!(
        client
            .check_preconditions(&CheckRequest::default())
            .await
            .unwrap(),
        CheckResponse::Ok
    );

    let mut map = serde_json::Map::new();
    map.insert("room.unknown".into(), json!(true));
    let req = CheckRequest {
        preconditions: Preconditions::try_from(map).unwrap(),
        ignore_receipts: Vec::new(),
    };
    assert!(matches!(
        client.check_preconditions(&req).await.unwrap(),
        CheckResponse::Unsupported { precondition, .. } if precondition.as_str() == "room.unknown"
    ));
}
