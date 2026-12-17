//! What the keyring did, through the local API: each failure on the calls that reach it, and a
//! bridge the keyring stops, with what it did beside its state. The keyring is a fake: the
//! person's own is never reached.

#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

mod common;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use armageddon_core::secrets::{BridgeSecrets, MemorySecrets, Secrets, SecretsError};
use common::api::{Harness, Options, command, until, url};
use common::fake::Fake;
use common::id;
use serde_json::{Value, json};

/// A keyring that fails as it is told, or hangs past the daemon's wait.
#[derive(Default)]
struct Failing {
    inner: Arc<MemorySecrets>,
    read_error: Mutex<Option<SecretsError>>,
    held_read: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
    write_error: Mutex<Option<SecretsError>>,
    sets: AtomicUsize,
    deletes: Mutex<Vec<String>>,
    hang: AtomicBool,
}

impl Failing {
    fn new() -> Arc<Self> {
        Arc::default()
    }

    fn fail_read(&self, error: Option<SecretsError>) {
        *self.read_error.lock().unwrap() = error;
    }

    fn fail_write(&self, error: Option<SecretsError>) {
        *self.write_error.lock().unwrap() = error;
    }

    // Retired generations are disposed of asynchronously. Count every
    // set, and any attempt to delete the item still selected by SQLite.
    fn writes(&self, h: &Harness) -> usize {
        let active = h.keyring_user("wiki");
        self.sets.load(Ordering::SeqCst)
            + self
                .deletes
                .lock()
                .unwrap()
                .iter()
                .filter(|u| **u == active)
                .count()
    }

    fn failed(&self, error: &Mutex<Option<SecretsError>>) -> Result<(), SecretsError> {
        if self.hang.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_secs(3));
        }
        match error.lock().unwrap().clone() {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

impl Secrets for Failing {
    fn get(&self, user: &str) -> Result<Option<String>, SecretsError> {
        let held = self.held_read.lock().unwrap().take();
        if let Some(release) = held {
            release.recv_timeout(Duration::from_secs(20)).unwrap();
        }
        self.failed(&self.read_error)?;
        self.inner.get(user)
    }
    fn set(&self, user: &str, secret: &str) -> Result<(), SecretsError> {
        self.sets.fetch_add(1, Ordering::SeqCst);
        self.failed(&self.write_error)?;
        self.inner.set(user, secret)
    }
    fn delete(&self, user: &str) -> Result<(), SecretsError> {
        self.deletes.lock().unwrap().push(user.to_owned());
        self.failed(&self.write_error)?;
        self.inner.delete(user)
    }
}

async fn started(keyring: Arc<Failing>) -> Harness {
    let mut h = Harness::prepare(Options {
        interactive_timeout: Duration::from_secs(1),
        ..Options::default()
    });
    h.secrets = keyring.inner.clone();
    h.set_secrets(keyring);
    h.restart().await;
    h
}

fn keyring(error: &Value) -> &Value {
    &error["keyring"]
}

fn failures() -> [(SecretsError, &'static str); 5] {
    [
        (SecretsError::Absent("no secret service".into()), "absent"),
        (SecretsError::Unavailable("no session bus".into()), "absent"),
        (SecretsError::NoAccess("prompt dismissed".into()), "refused"),
        (SecretsError::Unreadable("not UTF-8".into()), "unreadable"),
        (SecretsError::Failed("the keyring failed".into()), "failed"),
    ]
}

#[tokio::test(flavor = "multi_thread")]
async fn each_keyring_failure_says_what_the_keyring_did_on_register_and_regenerate() {
    let fake = Failing::new();
    let h = started(fake.clone()).await;
    let mut app = h.app().await;
    app.ok(
        "bridges.register",
        url("wiki", "Wiki", "http://127.0.0.1:9"),
    )
    .await;

    for (error, said) in failures() {
        fake.fail_write(Some(error.clone()));
        let refused = app
            .err(
                "bridges.register",
                url("jira", "Jira", "http://127.0.0.1:9"),
            )
            .await;
        assert_eq!(refused["code"], "unavailable", "{error:?}: {refused}");
        assert_eq!(keyring(&refused), said, "{error:?}: {refused}");
        fake.fail_write(None);
        if !matches!(error, SecretsError::Unreadable(_)) {
            fake.fail_read(Some(error));
            let before = fake.writes(&h);
            let refused = app
                .err("bridges.regenerate_token", json!({"id":"wiki"}))
                .await;
            assert_eq!(fake.writes(&h), before);
            assert_eq!(refused["code"], "unavailable");
            assert_eq!(keyring(&refused), said);
            assert!(refused.get("regeneration_recovery").is_none());
        }
    }

    // It hangs past the daemon's wait: no answer.
    fake.fail_read(None);
    fake.hang.store(true, Ordering::SeqCst);
    let before = fake.writes(&h);
    let refused = app.err(REGENERATE, json!({"id": "wiki"})).await;
    assert_eq!(keyring(&refused), "no_answer", "{refused}");
    assert_eq!(fake.writes(&h), before);
    let refused = app
        .err(
            "bridges.register",
            url("jira", "Jira", "http://127.0.0.1:9"),
        )
        .await;
    assert_eq!(keyring(&refused), "no_answer", "{refused}");
    fake.hang.store(false, Ordering::SeqCst);

    // The keyring answers again. The daemon will undo the hung register if it lands late.
    let registered = app
        .ok(
            "bridges.register",
            url("confluence", "Confluence", "http://127.0.0.1:9"),
        )
        .await;
    assert_eq!(registered["id"], "confluence");
    h.stop_now().await;
}

/// A registered bridge whose token read at start finds no keyring is blocked with the keyring
/// absent, not waiting for an unlock; a refused read says refused. Both through `bridges.get`
/// and the bridges topic.
#[tokio::test(flavor = "multi_thread")]
async fn a_bridge_the_keyring_stops_at_start_says_what_the_keyring_did() {
    let cases = [
        (SecretsError::Absent("no secret service".into()), "absent"),
        // No session bus: read again until there is one, absent meanwhile.
        (SecretsError::Unavailable("no session bus".into()), "absent"),
        (SecretsError::NoAccess("prompt dismissed".into()), "refused"),
    ];
    for (error, said) in cases {
        let fake = Failing::new();
        let mut h = started(fake.clone()).await;
        let mut app = h.app().await;
        app.ok(
            "bridges.register",
            url("wiki", "Wiki", "http://127.0.0.1:9"),
        )
        .await;
        fake.fail_read(Some(error.clone()));
        h.restart().await;
        let mut app = h.app().await;
        let mut status = Value::Null;
        until("the read at start to fail", async || {
            status = app.ok("bridges.get", json!({"id": "wiki"})).await["status"].clone();
            status["keyring"] == said
        })
        .await;
        assert_eq!(status["state"], "blocked", "{error:?}: {status}");
        assert_eq!(status["reason"], "keyring_unavailable", "{status}");
        let subscribed = app.ok("subscribe", json!({"topic": "bridges"})).await;
        let wiki = &subscribed["snapshot"][0];
        assert_eq!(wiki["id"], "wiki");
        assert_eq!(wiki["status"]["keyring"], said, "{error:?}: {wiki}");
        h.stop_now().await;
    }
}

/// While the read at start hasn't answered, the bridge waits on the keyring: no answer. And a
/// bridge the person enables again is read again, and says what the keyring did this time.
#[tokio::test(flavor = "multi_thread")]
async fn a_read_waiting_or_read_again_says_what_the_keyring_did() {
    let fake = Failing::new();
    let mut h = started(fake.clone()).await;
    let mut app = h.app().await;
    app.ok(
        "bridges.register",
        url("wiki", "Wiki", "http://127.0.0.1:9"),
    )
    .await;

    // A late client must still see the pending read until we release it.
    let (release, held) = std::sync::mpsc::channel();
    *fake.held_read.lock().unwrap() = Some(held);
    h.restart().await;
    let mut app = h.app().await;
    let status = app.ok("bridges.get", json!({"id": "wiki"})).await["status"].clone();
    assert_eq!(
        (&status["state"], &status["keyring"]),
        (&json!("blocked"), &json!("no_answer")),
        "{status}"
    );
    fake.fail_read(Some(SecretsError::NoAccess("prompt dismissed".into())));
    release.send(()).unwrap();
    until("the pending read to report its refusal", async || {
        app.ok("bridges.get", json!({"id": "wiki"})).await["status"]["keyring"] == "refused"
    })
    .await;
    h.restart().await;
    let mut app = h.app().await;
    until("the read at start to be refused", async || {
        app.ok("bridges.get", json!({"id": "wiki"})).await["status"]["keyring"] == "refused"
    })
    .await;

    // Enabled again, it is read again: the keyring isn't there this time.
    fake.fail_read(Some(SecretsError::Absent("no secret service".into())));
    let refused = app
        .err(
            "bridges.set_enabled",
            json!({"id": "wiki", "enabled": true}),
        )
        .await;
    assert_eq!(keyring(&refused), "absent", "{refused}");
    let status = app.ok("bridges.get", json!({"id": "wiki"})).await["status"].clone();
    assert_eq!(
        (&status["reason"], &status["keyring"]),
        (&json!("keyring_unavailable"), &json!("absent")),
        "{status}"
    );
    h.stop_now().await;
}

const REGENERATE: &str = "bridges.regenerate_token";

#[derive(Clone, Copy, Debug)]
enum Damage {
    Missing,
    Malformed,
    Unreadable,
    Incomplete,
}

impl Damage {
    fn apply(self, fake: &Failing, user: &str) {
        fake.fail_read(None);
        match self {
            Self::Missing => fake.inner.delete(user).unwrap(),
            Self::Malformed => fake.inner.set(user, "{").unwrap(),
            Self::Unreadable => fake.fail_read(Some(SecretsError::Unreadable("not UTF-8".into()))),
            Self::Incomplete => {
                let mut item =
                    BridgeSecrets::from_json(&fake.inner.get(user).unwrap().unwrap()).unwrap();
                assert!(item.env.remove("SECOND").is_some());
                fake.inner.set(user, &item.to_json()).unwrap();
            }
        }
    }
}

/// The old hello survives a restart. Even a good health answer cannot substitute for
/// a hello with the replacement token.
#[tokio::test(flavor = "multi_thread")]
async fn regenerate_repairs_an_unreadable_url_token_after_restart() {
    let fake = Failing::new();
    let mut h = started(fake.clone()).await;
    let server = Fake::start().await;
    let hello = common::hello(&server.url);
    h.app()
        .await
        .ok("bridges.register", url("wiki", "Wiki", &server.url))
        .await;
    let old = h.token("wiki");
    assert_eq!(h.push("wiki", "/v1/hello", &hello).await.0, 200);
    Damage::Unreadable.apply(&fake, &h.keyring_user("wiki"));
    h.restart().await;
    let mut app = h.app().await;
    let wiki = json!({"id":"wiki"});
    until("the blocked bridge", async || {
        app.ok("bridges.get", wiki.clone()).await["status"]["keyring"] == "unreadable"
    })
    .await;
    let before = fake.writes(&h);
    app.ok(REGENERATE, wiki.clone()).await;
    assert_eq!(fake.writes(&h), before + 1);
    fake.fail_read(None);
    assert!(old != h.token("wiki"));
    let registry = h.daemon().registry();
    assert!(registry.resolve(old.expose()).is_none());
    assert_eq!(
        app.ok("bridges.test", wiki.clone()).await["result"],
        "answered"
    );
    assert_eq!(
        app.ok("bridges.get", wiki.clone()).await["status"]["state"],
        "starting"
    );
    assert_eq!(h.push("wiki", "/v1/hello", &hello).await.0, 200);
    assert_eq!(app.ok("bridges.get", wiki).await["status"]["state"], "ok");
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn regenerate_replaces_only_the_token_for_bridges_without_secrets() {
    for managed in [true, false] {
        let fake = Failing::new();
        let h = started(fake.clone()).await;
        let server = Fake::start().await;
        let mut app = h.app().await;
        let params = if managed {
            h.script("wiki-bridge", "exec sleep 600");
            command(
                "wiki",
                "Wiki",
                "wiki-bridge",
                &[],
                json!([{"name":"PLAIN","value":"yes"}]),
            )
        } else {
            url("wiki", "Wiki", &server.url)
        };
        app.ok("bridges.register", params).await;
        let wiki = id("wiki");
        let registry = h.daemon().registry();
        let hello = common::hello(&server.url);
        if managed {
            until("the command running", async || {
                registry.bridge_pid(&wiki).is_some()
            })
            .await;
        }
        assert_eq!(h.push("wiki", "/v1/hello", &hello).await.0, 200);
        for damage in [Damage::Missing, Damage::Malformed, Damage::Unreadable] {
            let pid = registry.bridge_pid(&wiki);
            let old = h.token("wiki");
            damage.apply(&fake, &h.keyring_user("wiki"));
            let before = fake.writes(&h);
            app.ok(REGENERATE, json!({"id":"wiki"})).await;
            assert_eq!(fake.writes(&h), before + 1);
            fake.fail_read(None);
            assert!(registry.resolve(old.expose()).is_none());
            assert_eq!(
                registry.resolve(h.token("wiki").expose()),
                Some(wiki.clone())
            );
            if managed {
                until("the replacement process", async || {
                    registry.bridge_pid(&wiki).is_some_and(|p| Some(p) != pid)
                })
                .await;
            }
            assert_eq!(
                app.ok("bridges.get", json!({"id":"wiki"})).await["status"]["state"],
                "starting"
            );
            assert_eq!(h.push("wiki", "/v1/hello", &hello).await.0, 200);
        }
        h.stop_now().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_missing_command_secret_blocks_start_until_the_connection_is_repaired() {
    use armageddond::registry::BridgeError;
    let fake = Failing::new();
    let mut h = started(fake.clone()).await;
    h.script("wiki-bridge", "exec sleep 60");
    let mut app = h.app().await;
    let env = json!([
        {"name":"FIRST","value":"first-value","secret":true},
        {"name":"SECOND","value":"second-value","secret":true}
    ]);
    let params = command("wiki", "Wiki", "wiki-bridge", &[], env);
    app.ok("bridges.register", params.clone()).await;
    let wiki = id("wiki");
    let original = h.token("wiki");
    Damage::Incomplete.apply(&fake, &h.keyring_user("wiki"));
    h.restart().await;
    let mut app = h.app().await;
    let registry = h.daemon().registry();
    until("the incomplete command to be noticed", async || {
        matches!(
            registry.get(&wiki).and_then(|b| b.error),
            Some(BridgeError::SecretMissing(_))
        )
    })
    .await;
    assert!(registry.bridge_pid(&wiki).is_none());
    let status = app.ok("bridges.get", json!({"id":"wiki"})).await["status"].clone();
    assert_eq!(status["state"], "blocked");
    assert_eq!(status["reason"], "keyring_unavailable");
    assert_eq!(status["keyring"], "incomplete");
    let snapshot = app.ok("subscribe", json!({"topic":"bridges"})).await;
    assert_eq!(snapshot["snapshot"][0]["status"], status);
    let restart = app.call("bridges.restart", json!({"id":"wiki"})).await;
    for private in ["FIRST", "SECOND", "first-value", "second-value", "armb_"] {
        assert!(!restart.to_string().contains(private));
        assert!(!status.to_string().contains(private));
    }
    assert_eq!(restart["error"]["code"], "unavailable");
    assert_eq!(restart["error"]["keyring"], "incomplete");
    assert!(registry.bridge_pid(&wiki).is_none());
    let mut repair = params;
    repair["revision"] = app.ok("autonomy.get", json!({})).await["revision"].clone();
    app.ok("bridges.edit_connection", repair).await;
    until("the repaired command to start", async || {
        registry.bridge_pid(&wiki).is_some()
    })
    .await;
    let status = app.ok("bridges.get", json!({"id":"wiki"})).await["status"].clone();
    assert_eq!(status["state"], "starting");
    assert!(status.get("keyring").is_none());
    assert!(h.token("wiki") == original);
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn regenerate_preserves_every_required_secret_or_changes_nothing() {
    let fake = Failing::new();
    let h = started(fake.clone()).await;
    h.script("wiki-bridge", "exec sleep 600");
    let mut app = h.app().await;
    let env = json!([
        {"name":"FIRST","value":"first-value","secret":true},
        {"name":"SECOND","value":"second-value","secret":true}
    ]);
    let params = command("wiki", "Wiki", "wiki-bridge", &[], env);
    app.ok("bridges.register", params.clone()).await;
    let wiki = id("wiki");
    let registry = h.daemon().registry();
    let item = || {
        BridgeSecrets::from_json(&fake.inner.get(&h.keyring_user("wiki")).unwrap().unwrap())
            .unwrap()
    };
    let first = item();
    app.ok(REGENERATE, json!({"id":"wiki"})).await;
    let saved = item();
    assert!(saved.env == first.env && saved.token != first.token);
    until("the command running", async || {
        registry.bridge_pid(&wiki).is_some()
    })
    .await;

    for enabled in [true, false] {
        if !enabled {
            app.ok("bridges.set_enabled", json!({"id":"wiki","enabled":false}))
                .await;
        }
        let pid = registry.bridge_pid(&wiki);
        assert_eq!(pid.is_some(), enabled);
        let bridge = registry.get(&wiki);
        let status = registry.status(&wiki);
        for damage in [
            Damage::Missing,
            Damage::Malformed,
            Damage::Unreadable,
            Damage::Incomplete,
        ] {
            fake.inner
                .set(&h.keyring_user("wiki"), &saved.to_json())
                .unwrap();
            damage.apply(&fake, &h.keyring_user("wiki"));
            let bytes = fake.inner.get(&h.keyring_user("wiki")).unwrap();
            let before = fake.writes(&h);
            let reply = app.call(REGENERATE, json!({"id":"wiki"})).await;
            assert_eq!(fake.writes(&h), before, "{damage:?}, enabled={enabled}");
            assert!(fake.inner.get(&h.keyring_user("wiki")).unwrap() == bytes);
            assert_eq!(registry.resolve(saved.token.expose()), Some(wiki.clone()));
            assert_eq!(registry.bridge_pid(&wiki), pid);
            assert!(registry.get(&wiki) == bridge);
            assert!(registry.status(&wiki) == status);
            let error = &reply["error"];
            assert_eq!(error["code"], "unavailable");
            assert!(error.get("keyring").is_none());
            let recovery = match damage {
                Damage::Incomplete => "reenter_secrets",
                _ => "restore_item",
            };
            assert_eq!(error["regeneration_recovery"], recovery);
            let words = error["message"].as_str().unwrap();
            for private in [
                "FIRST",
                "SECOND",
                "first-value",
                "second-value",
                saved.token.expose(),
            ] {
                assert!(!reply.to_string().contains(private));
            }
            if matches!(damage, Damage::Incomplete) {
                assert!(words.contains("bridges.update"));
            } else {
                assert!(words.contains("restore") && words.contains("deletes"));
            }
        }
    }
    // The last case left a readable item. Re-entering the values repairs it.
    app.ok("bridges.update", params).await;
    app.ok(REGENERATE, json!({"id":"wiki"})).await;
    let repaired = item();
    assert!(repaired.env == saved.env && repaired.token != saved.token);
    assert!(registry.bridge_pid(&wiki).is_none());
    h.stop_now().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn regenerate_reports_the_write_failure_after_an_unreadable_get() {
    let fake = Failing::new();
    let h = started(fake.clone()).await;
    let mut app = h.app().await;
    app.ok(
        "bridges.register",
        url("wiki", "Wiki", "http://127.0.0.1:9"),
    )
    .await;
    let old = h.token("wiki");
    let wiki = id("wiki");
    let registry = h.daemon().registry();
    let bridge = registry.get(&wiki);
    let status = registry.status(&wiki);
    Damage::Unreadable.apply(&fake, &h.keyring_user("wiki"));
    for (error, said) in failures() {
        fake.fail_write(Some(error));
        let before = fake.writes(&h);
        let refused = app.err(REGENERATE, json!({"id":"wiki"})).await;
        assert_eq!(fake.writes(&h), before + 1);
        assert_eq!(refused["code"], "unavailable");
        assert_eq!(keyring(&refused), said);
        assert!(refused.get("regeneration_recovery").is_none());
        assert!(old == h.token("wiki"));
        assert_eq!(registry.resolve(old.expose()), Some(wiki.clone()));
        assert!(registry.get(&wiki) == bridge);
        assert!(registry.status(&wiki) == status);
    }
    h.stop_now().await;
}
