//! The bridges through the local API: what survives a restart, a register raced at the
//! keyring or cut by a stop, a status recomputed on every fact, the refusals and their paths,
//! the mode given back as entered, and secrets that stay out of answers, pushes, logs and files.

#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

mod common;

use std::sync::Arc;
use std::time::Duration;

use armageddon_core::secrets::Secrets;
use common::api::{Gated, Harness, Options, command, files, log, until, url};
use common::fake::Fake;
use serde_json::{Value, json};

fn now_minus(seconds: i64) -> String {
    (jiff::Timestamp::now() - jiff::SignedDuration::from_secs(seconds)).to_string()
}

/// A program that waits to be stopped.
const SLEEPS: &str = "exec sleep 600";

#[tokio::test(flavor = "multi_thread")]
async fn a_command_bridge_and_what_it_pushed_survive_a_restart() {
    let mut h = Harness::start(Options::default()).await;
    let mut app = h.app().await;
    let fake = Fake::start().await;
    h.script("slack-bridge", SLEEPS);
    let params = command(
        "slack",
        "Slack",
        "slack-bridge",
        &["--workspace", "acme"],
        json!([{"name": "SLACK_USER", "value": "zed"},
               {"name": "SLACK_TOKEN", "value": "test-secret-value", "secret": true}]),
    );
    let registered = app.ok("bridges.register", params).await;
    let token = h.token("slack");
    let (status, _) = h
        .push("slack", "/v1/hello", &common::hello(&fake.url))
        .await;
    assert_eq!(status, 200);
    let mut event = common::event(1);
    event["text"] = json!("restart marker PAY-77");
    let (status, body) = h
        .push("slack", "/v1/events", &json!({"events": [event]}))
        .await;
    assert_eq!(
        (status, body["accepted"].as_u64()),
        (200, Some(1)),
        "{body}"
    );
    let report = json!({"scan_id": "s-1", "scope": "dms",
                        "window": {"from": now_minus(60), "to": now_minus(0)},
                        "status": "complete", "events": 1,
                        "started_at": now_minus(0), "finished_at": now_minus(0)});
    let (status, _) = h
        .push("slack", "/v1/scans", &json!({"scans": [report]}))
        .await;
    assert_eq!(status, 200);
    drop(app);

    h.restart().await;
    let mut app = h.app().await;
    let got = app.ok("bridges.get", json!({"id": "slack"})).await;
    for key in ["id", "name", "mode", "enabled", "registered_at"] {
        assert_eq!(got[key], registered[key], "{key}");
    }
    assert_eq!(h.token("slack").expose(), token.expose());
    until("slack running again", async || {
        let got = app.ok("bridges.get", json!({"id": "slack"})).await;
        got.get("process_started_at").is_some()
    })
    .await;
    let found = app
        .ok(
            "events.search",
            json!({"text": "PAY-77", "bridge": "slack"}),
        )
        .await;
    assert_eq!(found["events"].as_array().unwrap().len(), 1, "{found}");
    let coverage = app.ok("coverage", json!({"bridge": "slack"})).await;
    let dms = coverage["scopes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["scope"] == "dms")
        .unwrap()
        .clone();
    assert_eq!(dms["last_report"]["scan_id"], "s-1", "{dms}");
    // Its old token still pushes: the bridge says hello again after its restart.
    let (status, _) = h
        .push("slack", "/v1/hello", &common::hello(&fake.url))
        .await;
    assert_eq!(status, 200);
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_register_of_an_id_held_at_the_keyring_answers_conflict_at_once() {
    let mut h = Harness::prepare(Options::default());
    let gated = Arc::new(Gated::new(h.secrets.clone()));
    h.set_secrets(gated.clone());
    h.restart().await;
    let mut first = h.app().await;
    let mut second = h.app().await;
    let params = url("splunk", "Splunk", "http://127.0.0.1:47831");
    let id = first.send("bridges.register", params.clone()).await;
    until("the first held at the keyring", async || {
        gated.waiting() == 1
    })
    .await;

    let started = std::time::Instant::now();
    let refused = second.err("bridges.register", params).await;
    assert_eq!(refused["code"], "conflict", "{refused}");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );

    gated.open();
    let answer = first.reply(id).await;
    assert_eq!(answer["result"]["id"], "splunk", "{answer}");
    assert_eq!(
        gated.waiting(),
        1,
        "the refused ones never reached the keyring"
    );
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_register_cut_by_stop_leaves_no_half_bridge_and_no_orphan_token_that_works() {
    let mut h = Harness::prepare(Options {
        call_grace: Duration::from_millis(300),
        ..Options::default()
    });
    let memory = h.secrets.clone();

    // Twice: the held write lands while the daemon is stopped, or after it started again.
    for lands_while_stopped in [true, false] {
        let gated = Arc::new(Gated::new(memory.clone()));
        h.set_secrets(gated.clone());
        h.restart().await;
        let id = if lands_while_stopped {
            "cut-a"
        } else {
            "cut-b"
        };
        let mut app = h.app().await;
        app.send("bridges.register", url(id, id, "http://127.0.0.1:47831"))
            .await;
        until("the register held at the keyring", async || {
            gated.waiting() == 1
        })
        .await;
        h.stop().await;
        // The call was given its grace, then ended: the connection is gone with no answer.
        assert_eq!(app.line().await, None);

        h.set_secrets(memory.clone());
        if lands_while_stopped {
            gated.open();
            until("the held write to land", async || {
                gated.written.lock().unwrap().is_some()
            })
            .await;
        }
        h.restart().await;
        let mut app = h.app().await;
        assert_eq!(
            app.err("bridges.get", json!({"id": id})).await["code"],
            "not_found"
        );
        let list = app.ok("bridges.list", json!({})).await;
        assert!(
            list["bridges"]
                .as_array()
                .unwrap()
                .iter()
                .all(|b| b["id"] != id),
            "{list}"
        );
        if lands_while_stopped {
            until("startup to dispose of the uncommitted item", async || {
                memory.users().is_empty()
            })
            .await;
        } else {
            gated.open();
            until("the held write to land", async || {
                gated.written.lock().unwrap().is_some()
            })
            .await;
            // Ingest refuses the orphan even if disposal has already completed.
            let orphan = gated.written.lock().unwrap().take().unwrap();
            let answer = h
                .http
                .post(format!("{}/v1/hello", h.base))
                .bearer_auth(orphan.token.expose())
                .header("content-type", "application/json")
                .body(serde_json::to_vec(&common::hello("http://127.0.0.1:47831")).unwrap())
                .send()
                .await
                .unwrap();
            assert_eq!(answer.status(), 401);
            until(
                "the in-process restart to reclaim the late write",
                async || memory.users().is_empty(),
            )
            .await;
            // The next registration has a distinct active item.
            app.ok("bridges.register", url(id, id, "http://127.0.0.1:47831"))
                .await;
            let (status, _) = h
                .push(id, "/v1/hello", &common::hello("http://127.0.0.1:47831"))
                .await;
            assert_eq!(status, 200);
        }
        h.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_status_is_recomputed_on_every_fact_ok_unreachable_ok() {
    let h = Harness::start(Options::default()).await;
    let mut app = h.app().await;
    let fake = Fake::start().await;
    app.ok("bridges.register", url("splunk", "Splunk", &fake.url))
        .await;
    app.ok("subscribe", json!({"topic": "bridges"})).await;
    let (status, _) = h
        .push("splunk", "/v1/hello", &common::hello(&fake.url))
        .await;
    assert_eq!(status, 200);
    let state =
        |want: &'static str| move |p: &Value| p["data"]["bridge"]["status"]["state"] == want;
    let since = |p: &Value| {
        p["data"]["bridge"]["status"]["since"]
            .as_str()
            .unwrap()
            .to_owned()
    };

    let ok1 = app.push_where("ok", state("ok")).await;
    fake.set_healthy(false);
    let down = app.push_where("unreachable", state("unreachable")).await;
    fake.set_healthy(true);
    let ok2 = app.push_where("ok again", state("ok")).await;
    assert!(since(&ok1) < since(&down), "{ok1} {down}");
    assert!(since(&down) < since(&ok2), "{down} {ok2}");
    let got = app.ok("bridges.get", json!({"id": "splunk"})).await;
    assert_eq!(got["status"]["since"].as_str().unwrap(), since(&ok2));
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn each_refusal_names_its_path_and_never_a_value() {
    let _ = log();
    let h = Harness::start(Options::default()).await;
    let mut app = h.app().await;
    h.script("fine-bridge", SLEEPS);
    let secret = "test-secret-value-\u{0}-held";
    let fine = "test-secret-value-fine";
    let var = |value: &str| json!([{"name": "TOKEN", "value": value, "secret": true}]);
    let cases: Vec<(Value, &str)> = vec![
        (
            json!({"name": " ", "mode": {"mode": "url", "base_url": "http://127.0.0.1:1"}}),
            "name",
        ),
        (
            json!({"id": "Bad Id", "name": "x", "mode": {"mode": "url", "base_url": "http://127.0.0.1:1"}}),
            "id",
        ),
        (
            json!({"name": "x", "mode": {"mode": "url", "base_url": "http://example.com:80"}}),
            "mode.base_url",
        ),
        (
            command("a", "a", "no-such-bridge-anywhere", &[], var(fine)),
            "mode.program",
        ),
        (command("a", "a", "", &[], json!([])), "mode.program"),
        (
            command("a", "a", "fine-bridge", &["ok", "a\u{0}b"], json!([])),
            "mode.args[1]",
        ),
        (
            command(
                "a",
                "a",
                "fine-bridge",
                &[],
                json!([{"name": "A", "value": "1"}, {"name": "B=C", "value": "2"}]),
            ),
            "mode.env[1].name",
        ),
        (
            command("a", "a", "fine-bridge", &[], var(secret)),
            "mode.env[0].value",
        ),
    ];
    let mut with_cwd = command("a", "a", "fine-bridge", &[], var(fine));
    with_cwd["mode"]["cwd"] = json!("~/no/such/folder");
    let mut cases = cases;
    cases.push((with_cwd, "mode.cwd"));

    for (params, path) in &cases {
        let answer = app.call("bridges.register", params.clone()).await;
        let error = &answer["error"];
        assert_eq!(error["code"], "invalid_params", "{params}: {answer}");
        assert_eq!(error["path"], *path, "{params}: {answer}");
        let text = answer.to_string();
        assert!(!text.contains("test-secret-value"), "{text}");
    }
    // The same refusals from an update.
    app.ok(
        "bridges.register",
        command("b", "b", "fine-bridge", &[], json!([])),
    )
    .await;
    for (params, path) in cases.iter().filter(|(_, p)| p.starts_with("mode.")) {
        let mut params = params.clone();
        params["id"] = json!("b");
        params["name"] = json!("b");
        let answer = app.call("bridges.update", params.clone()).await;
        assert_eq!(answer["error"]["path"], *path, "{params}: {answer}");
        assert!(
            !answer.to_string().contains("test-secret-value"),
            "{answer}"
        );
    }
    let logged = log();
    assert!(!logged.contains("test-secret-value"), "a secret in the log");
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_command_mode_is_given_back_as_entered_and_runs_in_the_folder_it_resolves() {
    let h = Harness::start(Options::default()).await;
    let mut app = h.app().await;
    std::fs::create_dir_all(h.home.join("wiki")).unwrap();
    std::fs::create_dir_all(h.home.join("notes")).unwrap();
    let out = h.root.path().join("pwd");
    h.script(
        "~/bin/x",
        &format!("pwd > '{}'\nexec sleep 600", out.display()),
    );
    let mode = json!({
        "mode": "command", "program": "~/bin/x", "args": ["--site", "acme"],
        "env": [{"name": "PLAIN", "value": "shown"},
                {"name": "TOKEN", "value": "test-secret-value", "secret": true}],
        "cwd": "~/wiki",
    });
    let mut shown = mode.clone();
    shown["env"][1]["value"] = Value::Null;
    app.ok(
        "bridges.register",
        json!({"id": "wiki", "name": "Wiki", "mode": mode}),
    )
    .await;
    let check = async |app: &mut common::api::Client, shown: &Value| {
        let got = app.ok("bridges.get", json!({"id": "wiki"})).await;
        assert_eq!(&got["mode"], shown);
        let list = app.ok("bridges.list", json!({})).await;
        assert_eq!(&list["bridges"][0]["mode"], shown);
    };
    check(&mut app, &shown).await;
    // The file exists before the shell has written into it: wait for the whole line.
    until("it ran", async || {
        std::fs::read_to_string(&out).is_ok_and(|text| text.ends_with('\n'))
    })
    .await;
    let ran_in = std::fs::read_to_string(&out).unwrap();
    assert_eq!(
        ran_in.trim(),
        h.home
            .join("wiki")
            .canonicalize()
            .unwrap()
            .to_str()
            .unwrap()
    );

    // An update: another folder, the secret kept with no value given.
    std::fs::remove_file(&out).unwrap();
    let mut changed = shown.clone();
    changed["cwd"] = json!("~/notes");
    changed["args"] = json!(["--site", "other"]);
    let mut sent = changed.clone();
    sent["env"][1].as_object_mut().unwrap().remove("value");
    app.ok(
        "bridges.update",
        json!({"id": "wiki", "name": "Wiki", "mode": sent}),
    )
    .await;
    check(&mut app, &changed).await;
    until("it ran again", async || {
        std::fs::read_to_string(&out).is_ok_and(|text| text.ends_with('\n'))
    })
    .await;
    let ran_in = std::fs::read_to_string(&out).unwrap();
    assert_eq!(
        ran_in.trim(),
        h.home
            .join("notes")
            .canonicalize()
            .unwrap()
            .to_str()
            .unwrap()
    );
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_settings_secret_is_in_no_answer_push_log_or_file() {
    let secret = "test-secret-value-settings-7Q";
    let env_secret = "test-secret-value-env-3K";
    let _ = log();
    let mut h = Harness::start(Options::default()).await;
    let mut app = h.app().await;
    let fake = Fake::start().await;
    h.script("slack-bridge", SLEEPS);
    let params = command(
        "slack",
        "Slack",
        "slack-bridge",
        &[],
        json!([{"name": "SLACK_TOKEN", "value": env_secret, "secret": true}]),
    );
    let mut lines = vec![app.ok("bridges.register", params).await];
    for topic in ["bridges", "coverage", "bridge_log:slack"] {
        lines.push(app.ok("subscribe", json!({"topic": topic})).await);
    }
    let mut hello = common::hello(&fake.url);
    hello["settings_schema"] = json!({"type": "object", "properties": {
        "api_token": {"type": "string", "format": "secret"}}});
    let (status, _) = h.push("slack", "/v1/hello", &hello).await;
    assert_eq!(status, 200);
    lines.push(app.ok("bridges.settings_get", json!({"id": "slack"})).await);
    let put = json!({"id": "slack", "put": {"base_revision": "r1", "values": {"channel": "C1"},
                                            "secrets": {"api_token": secret}}});
    lines.push(app.ok("bridges.settings_put", put).await);
    // The bridge got it: that is where it goes.
    assert!(String::from_utf8_lossy(&fake.puts()[0]).contains(secret));
    lines.push(app.ok("bridges.get", json!({"id": "slack"})).await);
    lines.push(app.ok("bridges.list", json!({})).await);
    lines.push(app.ok("status", json!({})).await);
    // Whatever was pushed meanwhile.
    let id = app.send("status", json!({})).await;
    loop {
        let line = app.line().await.unwrap();
        let done = line["id"] == id;
        lines.push(line);
        if done {
            break;
        }
    }
    h.stop().await;

    for line in &lines {
        let text = line.to_string();
        assert!(
            !text.contains(secret) && !text.contains(env_secret),
            "{text}"
        );
    }
    let logged = log();
    assert!(logged.contains("settings"), "the log was captured");
    assert!(
        !logged.contains(secret) && !logged.contains(env_secret),
        "a secret in the log"
    );
    for (path, bytes) in files(&h.data) {
        for s in [secret, env_secret] {
            assert!(
                !bytes.windows(s.len()).any(|w| w == s.as_bytes()),
                "{} holds a secret",
                path.display()
            );
        }
    }
}

/// A keyring whose every call is refused, as a dismissed unlock dialog does, until it is
/// unlocked.
struct Locked {
    inner: Arc<armageddon_core::secrets::MemorySecrets>,
    locked: std::sync::atomic::AtomicBool,
    calls: std::sync::atomic::AtomicUsize,
}

impl Locked {
    fn refused<T>(&self) -> Option<Result<T, armageddon_core::secrets::SecretsError>> {
        use std::sync::atomic::Ordering;
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.locked.load(Ordering::SeqCst).then(|| {
            Err(armageddon_core::secrets::SecretsError::NoAccess(
                "dismissed".into(),
            ))
        })
    }
}

impl Secrets for Locked {
    fn get(&self, user: &str) -> Result<Option<String>, armageddon_core::secrets::SecretsError> {
        self.refused().unwrap_or_else(|| self.inner.get(user))
    }
    fn set(&self, user: &str, secret: &str) -> Result<(), armageddon_core::secrets::SecretsError> {
        self.refused()
            .unwrap_or_else(|| self.inner.set(user, secret))
    }
    fn delete(&self, user: &str) -> Result<(), armageddon_core::secrets::SecretsError> {
        self.refused().unwrap_or_else(|| self.inner.delete(user))
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_register_the_keyring_refuses_calls_it_no_more_and_frees_its_id_at_once() {
    use std::sync::atomic::Ordering;
    let mut h = Harness::prepare(Options::default());
    let locked = Arc::new(Locked {
        inner: h.secrets.clone(),
        locked: std::sync::atomic::AtomicBool::new(true),
        calls: std::sync::atomic::AtomicUsize::new(0),
    });
    h.set_secrets(locked.clone());
    h.restart().await;
    let mut app = h.app().await;
    let refused = app
        .err(
            "bridges.register",
            url("wiki", "Wiki", "http://127.0.0.1:9"),
        )
        .await;
    assert_eq!(refused["code"], "unavailable", "{refused}");
    let after_register = locked.calls.load(Ordering::SeqCst);
    assert_eq!(
        after_register, 1,
        "the write, and nothing to undo in the keyring"
    );
    // The harness's keyring_retry is 1 s.
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(
        locked.calls.load(Ordering::SeqCst),
        after_register,
        "the daemon went on calling the keyring"
    );

    // Unlocked: the id was freed at once, and nothing of the first is left.
    locked.locked.store(false, Ordering::SeqCst);
    let started = std::time::Instant::now();
    let registered = app
        .ok(
            "bridges.register",
            url("wiki", "Wiki", "http://127.0.0.1:9"),
        )
        .await;
    assert_eq!(registered["id"], "wiki", "{registered}");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_register_whose_write_timed_out_then_landed_is_deleted_once() {
    use std::sync::atomic::Ordering;
    let mut h = Harness::prepare(Options {
        interactive_timeout: Duration::from_millis(500),
        ..Options::default()
    });
    let memory = h.secrets.clone();
    let gated = Arc::new(Gated::new(memory.clone()));
    let _open_at_end = open_at_end(gated.clone());
    h.set_secrets(gated.clone());
    h.restart().await;
    let mut app = h.app().await;
    let params = url("wiki", "Wiki", "http://127.0.0.1:9");
    let refused = app.err("bridges.register", params.clone()).await;
    assert_eq!(refused["code"], "unavailable", "{refused}");

    // While its write is held, the id is being removed, not registered.
    let again = app.err("bridges.register", params.clone()).await;
    assert_eq!(again["code"], "conflict", "{again}");
    assert!(
        again["message"].as_str().unwrap().contains("being removed"),
        "{again}"
    );
    assert_eq!(gated.deletes.load(Ordering::SeqCst), 0);

    gated.open();
    until("the landed write to be deleted", async || {
        gated.deletes.load(Ordering::SeqCst) == 1
    })
    .await;
    until("the id to be free", async || memory.users().is_empty()).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(
        gated.deletes.load(Ordering::SeqCst),
        1,
        "deleted once, and no more"
    );
    assert_eq!(gated.waiting(), 1, "no write but the first");
    let registered = app.ok("bridges.register", params).await;
    assert_eq!(registered["id"], "wiki", "{registered}");
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_landed_write_whose_delete_is_refused_is_left_to_the_next_start() {
    readd_after_late_registration(false).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hung_delete_cannot_hold_the_id_or_remove_the_new_item() {
    readd_after_late_registration(true).await;
}

async fn readd_after_late_registration(hang: bool) {
    use std::sync::atomic::Ordering;
    let mut h = Harness::prepare(Options {
        interactive_timeout: Duration::from_millis(500),
        ..Options::default()
    });
    let memory = h.secrets.clone();
    let gated = Arc::new(Gated::new(memory.clone()));
    let (release, wait) = std::sync::mpsc::channel();
    if hang {
        *gated.hold_delete.lock().unwrap() = Some(wait);
    } else {
        gated.refuse_deletes.store(true, Ordering::SeqCst);
    }
    let _open_at_end = open_at_end(gated.clone());
    h.set_secrets(gated.clone());
    h.restart().await;
    let mut app = h.app().await;
    let params = url("wiki", "Wiki", "http://127.0.0.1:9");
    let refused = app.err("bridges.register", params.clone()).await;
    assert_eq!(refused["code"], "unavailable", "{refused}");
    gated.open();
    until("the delete to be tried", async || {
        gated.deletes.load(Ordering::SeqCst) == 1
    })
    .await;
    let old = gated.written.lock().unwrap().take().unwrap();
    assert_eq!(memory.users().len(), 1);
    let registered = app.ok("bridges.register", params).await;
    assert_eq!(registered["id"], "wiki", "{registered}");
    let fresh = h.token("wiki");
    assert!(fresh != old.token);
    let registry = h.daemon().registry();
    assert!(registry.resolve(old.token.expose()).is_none());
    assert!(registry.resolve(fresh.expose()).is_some());

    // Another activation woke cleanup. Neither it nor the retry timer (1 s)
    // may reopen a refused or still outstanding prompt.
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(gated.deletes.load(Ordering::SeqCst), 1);
    assert_eq!(memory.users().len(), 2);
    if hang {
        release.send(()).unwrap();
        until("the old delete to finish", async || {
            memory.users().len() == 1
        })
        .await;
    }
    h.set_secrets(memory.clone());
    h.restart().await;
    until("the next start to reclaim only the old item", async || {
        memory.users().len() == 1
    })
    .await;
    assert!(h.token("wiki") == fresh);
    assert!(h.daemon().registry().resolve(old.token.expose()).is_none());
    h.stop_now().await;
}

/// Opens the gate when dropped: a failed assert with it shut would hold the runtime's end.
fn open_at_end(gated: Arc<Gated>) -> impl Drop {
    struct OpenAtEnd(Arc<Gated>);
    impl Drop for OpenAtEnd {
        fn drop(&mut self) {
            self.0.open();
        }
    }
    OpenAtEnd(gated)
}

#[tokio::test(flavor = "multi_thread")]
async fn last_heard_from_never_goes_back_and_is_the_daemon_s_own_time() {
    let h = Harness::start(Options::default()).await;
    let mut app = h.app().await;
    let fake = Fake::start().await;
    app.ok("bridges.register", url("splunk", "Splunk", &fake.url))
        .await;
    let (status, _) = h
        .push("splunk", "/v1/hello", &common::hello(&fake.url))
        .await;
    assert_eq!(status, 200);
    let seen = async |app: &mut common::api::Client| -> jiff::Timestamp {
        let got = app.ok("bridges.get", json!({"id": "splunk"})).await;
        got["last_seen_at"].as_str().unwrap().parse().unwrap()
    };
    let hello_at = seen(&mut app).await;
    // Health answers, after the hello; then no more.
    let mut answered = hello_at;
    until("a health answer after the hello", async || {
        answered = seen(&mut app).await;
        answered > hello_at
    })
    .await;
    fake.set_healthy(false);
    tokio::time::sleep(Duration::from_millis(600)).await;
    let heard = seen(&mut app).await;
    assert!(heard >= answered);

    // A regenerate resets what the health answered: what was heard stays.
    app.ok("bridges.regenerate_token", json!({"id": "splunk"}))
        .await;
    assert_eq!(seen(&mut app).await, heard);
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(seen(&mut app).await, heard);

    assert_eq!(
        h.push("splunk", "/v1/status", &json!({"state":"ok"}))
            .await
            .0,
        409
    );
    assert_eq!(
        h.push("splunk", "/v1/hello", &common::hello(&fake.url))
            .await
            .0,
        200
    );

    // A status that dates itself an hour ahead moves it to when the daemon heard it, no further.
    let ahead = jiff::Timestamp::now() + jiff::SignedDuration::from_hours(1);
    let (status, body) = h
        .push(
            "splunk",
            "/v1/status",
            &json!({"state": "degraded", "message": "slow", "until": ahead.to_string()}),
        )
        .await;
    assert!(status == 200 || status == 204, "{status} {body}");
    let pushed = seen(&mut app).await;
    assert!(pushed > heard, "{pushed} {heard}");
    assert!(pushed <= jiff::Timestamp::now(), "{pushed}");
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_bridges_keep_the_order_they_were_added_in_across_a_restart() {
    let mut h = Harness::start(Options::default()).await;
    let mut app = h.app().await;
    let fakes = [Fake::start().await, Fake::start().await];
    // Ids that sort the other way.
    for (id, fake) in ["zeta", "alpha"].into_iter().zip(&fakes) {
        app.ok("bridges.register", url(id, id, &fake.url)).await;
        let (status, _) = h.push(id, "/v1/hello", &common::hello(&fake.url)).await;
        assert_eq!(status, 200);
    }
    let ids = |list: &Value| -> Vec<String> {
        list.as_array()
            .unwrap()
            .iter()
            .map(|b| b["id"].as_str().unwrap().to_owned())
            .collect()
    };
    let bridges_of = |scopes: &Value| -> Vec<String> {
        let mut seen: Vec<String> = Vec::new();
        for s in scopes.as_array().unwrap() {
            let b = s["bridge"].as_str().unwrap().to_owned();
            if seen.last() != Some(&b) {
                seen.push(b);
            }
        }
        seen
    };
    for round in ["before a restart", "after"] {
        let list = app.ok("bridges.list", json!({})).await;
        assert_eq!(ids(&list["bridges"]), ["zeta", "alpha"], "{round}: {list}");
        let subscribed = app.ok("subscribe", json!({"topic": "bridges"})).await;
        assert_eq!(
            ids(&subscribed["snapshot"]),
            ["zeta", "alpha"],
            "{round}: {subscribed}"
        );
        app.ok("unsubscribe", json!({"topic": "bridges"})).await;
        let coverage = app.ok("coverage", json!({})).await;
        assert_eq!(
            bridges_of(&coverage["scopes"]),
            ["zeta", "alpha"],
            "{round}: {coverage}"
        );
        h.restart().await;
        app = h.app().await;
    }
    h.stop_now().await;
}

// Restored URL bridges ---------------------------------------------------------

/// With the clock still, only the startup check or an explicit Test can call health.
async fn recorded_url(
    address: &str,
    state: &str,
) -> (Harness, Arc<armageddond::timer::ManualTimer>) {
    let timer = Arc::new(armageddond::timer::ManualTimer::new(jiff::Timestamp::now()));
    let h = Harness::start(Options {
        timer: timer.clone(),
        links: Default::default(),
        ..Options::default()
    })
    .await;
    let mut app = h.app().await;
    app.ok("bridges.register", url("hook", "Hook", address))
        .await;
    let mut hello = common::hello(address);
    hello["state"] = json!(state);
    hello["settings_schema"] = json!({"type":"object"});
    let (status, body) = h.push("hook", "/v1/hello", &hello).await;
    assert_eq!(status, 200, "{body}");
    (h, timer)
}

async fn hook(app: &mut common::api::Client) -> Value {
    app.ok("bridges.get", json!({"id":"hook"})).await
}

#[tokio::test(flavor = "multi_thread")]
async fn restored_url_with_no_listener_starts_then_becomes_unreachable() {
    use armageddon_core::clock::Clock;

    // Keep the port reserved without listening so no other test can answer.
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let address = format!("http://{}", socket.local_addr().unwrap());
    let (mut h, timer) = recorded_url(&address, "ok").await;
    let before = hook(&mut h.app().await).await;
    assert_eq!(before["status"]["state"], "ok");
    assert_eq!(before["hello"]["has_settings"], true);
    let db = h.data.join("armageddon.db");
    let watched = || {
        rusqlite::Connection::open(&db)
            .unwrap()
            .query_row(
                "SELECT watched_since FROM bridges WHERE bridge_id = 'hook'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .unwrap()
    };
    let since = watched();
    // First tied with the hello, then earlier even than registration.
    for start in [
        timer.now(),
        timer.now() - jiff::SignedDuration::from_mins(2),
    ] {
        timer.set(start);
        h.restart().await;
        let mut app = h.app().await;
        let got = hook(&mut app).await;
        assert_eq!(got["status"]["state"], "starting", "{got}");
        assert_eq!(
            got["status"]["since"]
                .as_str()
                .unwrap()
                .parse::<jiff::Timestamp>()
                .unwrap(),
            start
        );
        assert_eq!(got["hello"], before["hello"]);
        assert_eq!(got["last_seen_at"], before["last_seen_at"]);
        assert_eq!(watched(), since);
        let sub = app.ok("subscribe", json!({"topic": "bridges"})).await;
        assert_eq!(sub["snapshot"][0]["status"], got["status"]);

        // Two more rounds plus the immediate one. The test clock hasn't moved.
        for _ in 0..2 {
            app.ok("bridges.test", json!({"id":"hook"})).await;
        }
        let down = app
            .push_where("third failure", |push| {
                let state = &push["data"]["bridge"]["status"]["state"];
                assert_ne!(state, "ok", "{push}");
                state == "unreachable"
            })
            .await;
        let status = &down["data"]["bridge"]["status"];
        assert_eq!(status["failures"], 3, "{status}");
        assert_eq!(status["failure"]["kind"], "connect");
    }
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn restored_url_uses_its_first_health_answer_even_with_the_clock_set_back() {
    use armageddon_core::clock::Clock;

    let fake = Fake::start().await;
    let (mut h, timer) = recorded_url(&fake.url, "degraded").await;
    fake.set_health(json!({"state":"ok", "message":"live"}));
    for n in 1..=2 {
        h.restart().await;
        let mut app = h.app().await;
        until("the first answer", async || {
            hook(&mut app).await["status"]["message"] == "live"
        })
        .await;
        assert_eq!(hook(&mut app).await["status"]["state"], "ok");
        assert_eq!(fake.health_calls(), n);
        timer.set(timer.now() - jiff::SignedDuration::from_mins(1));
    }
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn restored_url_accepts_a_fresh_hello_before_the_next_health_round() {
    let fake = Fake::start().await;
    let (mut h, _timer) = recorded_url(&fake.url, "ok").await;
    fake.set_healthy(false);
    h.restart().await;
    let mut app = h.app().await;
    assert_eq!(hook(&mut app).await["status"]["state"], "starting");
    let mut hello = common::hello(&fake.url);
    hello["state"] = json!("needs_settings");
    assert_eq!(h.push("hook", "/v1/hello", &hello).await.0, 200);
    assert_eq!(hook(&mut app).await["status"]["state"], "needs_settings");
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn restored_url_checks_once_when_its_token_arrives_late_and_again_when_enabled() {
    let fake = Fake::start().await;
    let (mut h, _timer) = recorded_url(&fake.url, "ok").await;
    let mut gate = Gated::new(h.secrets.clone());
    gate.gate_reads = true;
    let gate = Arc::new(gate);
    let _release = open_at_end(gate.clone());
    h.set_secrets(gate.clone());
    h.restart().await;
    let mut app = h.app().await;
    assert_eq!(hook(&mut app).await["status"]["state"], "blocked");
    assert_eq!(h.daemon().registry().links().tasks(), 0);
    assert_eq!(fake.health_calls(), 0);
    fake.set_health(json!({"state":"degraded", "message":"first"}));
    gate.open();
    until("the late token's check", async || {
        hook(&mut app).await["status"]["state"] == "degraded"
    })
    .await;
    assert_eq!(fake.health_calls(), 1);
    assert_eq!(h.daemon().registry().links().tasks(), 1);
    app.ok("bridges.set_enabled", json!({"id":"hook", "enabled":false}))
        .await;
    fake.set_health(json!({"state":"ok", "message":"second"}));
    app.ok("bridges.set_enabled", json!({"id":"hook", "enabled":true}))
        .await;
    until("the turn-on's check", async || {
        hook(&mut app).await["status"]["message"] == "second"
    })
    .await;
    assert_eq!(fake.health_calls(), 2);
    h.stop_now().await;
}
