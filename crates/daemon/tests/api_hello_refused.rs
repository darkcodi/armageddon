//! A refused hello beside the bridge's state, through `bridges.get`, `bridges.list` and the
//! bridges topic: its problems, kept until a hello is taken, a body that isn't a hello as one
//! problem, and a bridge that exits after one keeping it beside its exit. The test plays the
//! bridge.

#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

mod common;

use armageddon_proto::limits::MAX_PUSH_BODY_BYTES;
use common::api::{Client, Harness, Options, command, url};
use common::fake::Fake;
use serde_json::{Value, json};

/// A bridge's status through the three readers, once the topic has pushed one that `want`s.
async fn statuses(app: &mut Client, id: &str, want: impl Fn(&Value) -> bool) -> [Value; 3] {
    let pushed = app
        .push_where("a status the test wants", |p| {
            p["data"]["bridge"]["id"] == id && want(&p["data"]["bridge"]["status"])
        })
        .await;
    let got = app.ok("bridges.get", json!({"id": id})).await;
    let list = app.ok("bridges.list", json!({})).await;
    let listed = list["bridges"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["id"] == id)
        .unwrap()
        .clone();
    [
        got["status"].clone(),
        listed["status"].clone(),
        pushed["data"]["bridge"]["status"].clone(),
    ]
}

fn refused(status: &Value) -> bool {
    status.get("hello_refused").is_some()
}

/// The hello `hello(base)` gives, with the scope `id` declared twice: refused, quoting `id`.
fn twice(base: &str, id: &str) -> Value {
    let mut hello = common::hello(base);
    let scope = json!({"id": id, "label": "Twice", "kind": "search", "interval_seconds": 300});
    hello["scopes"] = json!([scope.clone(), scope]);
    hello
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_hello_shows_beside_the_state_until_one_is_taken() {
    let h = Harness::start(Options::default()).await;
    let mut app = h.app().await;
    let fake = Fake::start().await;
    app.ok("bridges.register", url("wiki", "Wiki", &fake.url))
        .await;
    app.ok("subscribe", json!({"topic": "bridges"})).await;

    // Registered elsewhere, and a scope twice whose id looks like a token.
    let mut hello = twice("http://127.0.0.1:9", "armb_dupdupdup");
    hello["base_url"] = json!("http://127.0.0.1:9/");
    let (status, body) = h.push("wiki", "/v1/hello", &hello).await;
    assert_eq!(status, 422, "{body}");
    for status in statuses(&mut app, "wiki", refused).await {
        assert_eq!(status["state"], "starting", "{status}");
        let problems = status["hello_refused"]["problems"].as_array().unwrap();
        let paths: Vec<_> = problems
            .iter()
            .map(|p| p["path"].as_str().unwrap())
            .collect();
        assert_eq!(paths, ["scopes[1].id", "base_url"], "{status}");
        assert!(
            problems[1]["message"]
                .as_str()
                .unwrap()
                .contains("registered at")
        );
        // The token-shaped id is masked: a problem can quote what was sent.
        let text = status.to_string();
        assert!(!text.contains("armb_dupdupdup"), "{text}");
        assert!(text.contains("is declared twice"), "{text}");
    }

    // A hello is taken: the refusal goes.
    let (status, body) = h.push("wiki", "/v1/hello", &common::hello(&fake.url)).await;
    assert_eq!(status, 200, "{body}");
    for status in statuses(&mut app, "wiki", |s| s["state"] == "ok").await {
        assert!(!refused(&status), "{status}");
    }

    // A newer hello refused after it: starting again, with why.
    let (status, _) = h.push("wiki", "/v1/hello", &twice(&fake.url, "dms")).await;
    assert_eq!(status, 422);
    for status in statuses(&mut app, "wiki", refused).await {
        assert_eq!(status["state"], "starting", "{status}");
        assert_eq!(
            status["hello_refused"]["problems"][0]["path"],
            "scopes[1].id"
        );
    }
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_body_that_isnt_a_hello_shows_as_one_problem() {
    let h = Harness::start(Options::default()).await;
    let mut app = h.app().await;
    let fake = Fake::start().await;
    app.ok("bridges.register", url("wiki", "Wiki", &fake.url))
        .await;
    app.ok("subscribe", json!({"topic": "bridges"})).await;

    // Not JSON: 400 invalid_json, kept as one problem.
    let (status, body) = h
        .push_raw("wiki", "/v1/hello", b"{\"protocol\": \"1.0\",".to_vec())
        .await;
    assert_eq!(
        (status, body["error"]["code"].as_str()),
        (400, Some("invalid_json"))
    );
    let mut first = String::new();
    for status in statuses(&mut app, "wiki", refused).await {
        assert_eq!(status["state"], "starting", "{status}");
        let problems = status["hello_refused"]["problems"].as_array().unwrap();
        assert_eq!(problems.len(), 1, "{status}");
        assert_eq!(problems[0]["message"], body["error"]["message"], "{status}");
        assert_eq!(problems[0]["path"], "", "{status}");
        first = status["hello_refused"]["at"].as_str().unwrap().to_owned();
    }

    // Inflating past the body's bound: 413 too_large, kept as one problem. Sent gzipped, so the
    // daemon reads it all and the answer arrives.
    let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    std::io::Write::write_all(&mut gzip, &vec![b' '; MAX_PUSH_BODY_BYTES + 1]).unwrap();
    let response = h
        .http
        .post(format!("{}/v1/hello", h.base))
        .header(
            "authorization",
            format!("Bearer {}", h.token("wiki").expose()),
        )
        .header("content-type", "application/json")
        .header("content-encoding", "gzip")
        .body(gzip.finish().unwrap())
        .send()
        .await
        .unwrap();
    let status = response.status().as_u16();
    let body: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    assert_eq!(
        (status, body["error"]["code"].as_str()),
        (413, Some("too_large"))
    );
    for status in statuses(&mut app, "wiki", |s| {
        s["hello_refused"]["at"]
            .as_str()
            .is_some_and(|at| at > first.as_str())
    })
    .await
    {
        let problems = status["hello_refused"]["problems"].as_array().unwrap();
        assert_eq!(problems.len(), 1, "{status}");
        assert_eq!(problems[0]["message"], body["error"]["message"], "{status}");
    }
    let kept = app.ok("bridges.get", json!({"id": "wiki"})).await["status"].clone();

    // A refusal of the token says nothing of the hello: what was kept stays.
    let response = h
        .http
        .post(format!("{}/v1/hello", h.base))
        .header("authorization", "Bearer armb_notthebridgestokenatall")
        .header("content-type", "application/json")
        .body(b"{".to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 401);
    let now = app.ok("bridges.get", json!({"id": "wiki"})).await["status"].clone();
    assert_eq!(now, kept);
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bridge_that_exits_after_a_refused_hello_keeps_it_beside_its_exit() {
    let h = Harness::start(Options::default()).await;
    let mut app = h.app().await;
    let go = h.home.join("go");
    let ran = h.home.join("ran");
    // Exits once, when told (or after 30 s, so a test that fails first leaves nothing waiting
    // for long); started again, it waits.
    let script = format!(
        "if [ -e '{ran}' ]; then exec sleep 600; fi\n\
         n=0; while [ ! -e '{go}' ] && [ $n -lt 600 ]; do sleep 0.05; n=$((n+1)); done\n\
         touch '{ran}'\nexit 3",
        ran = ran.display(),
        go = go.display(),
    );
    h.script("jira-bridge", &script);
    app.ok("subscribe", json!({"topic": "bridges"})).await;
    app.ok(
        "bridges.register",
        command("jira", "Jira", "jira-bridge", &[], json!([])),
    )
    .await;
    statuses(&mut app, "jira", |s| s["state"] == "starting").await;

    let (status, _) = h
        .push("jira", "/v1/hello", &twice("http://127.0.0.1:9", "dms"))
        .await;
    assert_eq!(status, 422);
    statuses(&mut app, "jira", refused).await;
    std::fs::write(&go, "").unwrap();

    for status in statuses(&mut app, "jira", |s| s["state"] == "exited").await {
        assert_eq!(status["exit"]["code"], 3, "{status}");
        assert_eq!(status["said_hello"], false, "{status}");
        assert_eq!(
            status["hello_refused"]["problems"][0]["path"], "scopes[1].id",
            "{status}"
        );
    }
    // Its next process hasn't been refused: nothing beside it.
    for status in statuses(&mut app, "jira", |s| s["state"] == "starting").await {
        assert!(!refused(&status), "{status}");
    }
    h.stop_now().await;
}

/// QA e545fec/01: a hello whose `state` is a token with an invisible character inside it is
/// refused quoting it, and the cleaning that drops the character used to join the token after
/// the mask had looked. Nothing of its body reaches the bridge's status, in any reader.
#[tokio::test(flavor = "multi_thread")]
async fn a_token_split_by_an_invisible_character_is_masked_in_a_refusal() {
    let body = "QAFAKESECRETq8HkvXyZwPpLmNbVcXzQwErTyUiOpAs";
    for split in [
        format!("armb_\u{200B}{body}"),
        format!("arm\u{200B}b_{body}"),
        format!("a\u{2060}rmb_\u{FEFF}{body}"),
    ] {
        let h = Harness::start(Options::default()).await;
        let mut app = h.app().await;
        let fake = Fake::start().await;
        app.ok("bridges.register", url("wiki", "Wiki", &fake.url))
            .await;
        app.ok("subscribe", json!({"topic": "bridges"})).await;

        let mut hello = common::hello(&fake.url);
        hello["state"] = json!(split);
        let (status, answer) = h.push("wiki", "/v1/hello", &hello).await;
        assert_eq!(status, 422, "{answer}");
        for status in statuses(&mut app, "wiki", refused).await {
            let problems = status["hello_refused"]["problems"].as_array().unwrap();
            assert!(!problems.is_empty(), "{status}");
            let shown = armageddon_proto::text::without_escaped(&status.to_string());
            let chars: Vec<char> = body.chars().collect();
            for window in chars.windows(8) {
                let window: String = window.iter().collect();
                assert!(
                    !shown.contains(&window),
                    "{split:?} left {window}: {status}"
                );
            }
            assert!(
                problems
                    .iter()
                    .any(|p| p["message"].as_str().unwrap().contains("armb_[redacted]")),
                "{status}"
            );
        }
    }
}
