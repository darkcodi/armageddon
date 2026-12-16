//! What the keyring did, through the local API: each failure on the calls that reach it, and a
//! bridge the keyring stops, with what it did beside its state. The keyring is a fake: the
//! person's own is never reached.

#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

mod common;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use armageddon_core::secrets::{MemorySecrets, Secrets, SecretsError};
use common::api::{Harness, Options, until, url};
use serde_json::{Value, json};

/// A keyring that fails as it is told, or hangs past the daemon's wait.
struct Failing {
    inner: MemorySecrets,
    error: Mutex<Option<SecretsError>>,
    hang: AtomicBool,
}

impl Failing {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: MemorySecrets::default(),
            error: Mutex::new(None),
            hang: AtomicBool::new(false),
        })
    }

    fn fail(&self, error: Option<SecretsError>) {
        *self.error.lock().unwrap() = error;
    }

    fn failed(&self) -> Result<(), SecretsError> {
        if self.hang.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_secs(3));
        }
        match self.error.lock().unwrap().clone() {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

impl Secrets for Failing {
    fn get(&self, user: &str) -> Result<Option<String>, SecretsError> {
        self.failed()?;
        self.inner.get(user)
    }
    fn set(&self, user: &str, secret: &str) -> Result<(), SecretsError> {
        self.failed()?;
        self.inner.set(user, secret)
    }
    fn delete(&self, user: &str) -> Result<(), SecretsError> {
        self.failed()?;
        self.inner.delete(user)
    }
}

async fn started(keyring: Arc<Failing>) -> Harness {
    let mut h = Harness::prepare(Options {
        interactive_timeout: Duration::from_secs(1),
        ..Options::default()
    });
    h.set_secrets(keyring);
    h.restart().await;
    h
}

fn keyring(error: &Value) -> &Value {
    &error["keyring"]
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

    let cases = [
        (SecretsError::Absent("no secret service".into()), "absent"),
        (SecretsError::Unavailable("no session bus".into()), "absent"),
        (SecretsError::NoAccess("prompt dismissed".into()), "refused"),
        (SecretsError::Unreadable("not UTF-8".into()), "unreadable"),
        (SecretsError::Failed("the keyring failed".into()), "failed"),
    ];
    for (error, said) in cases {
        fake.fail(Some(error.clone()));
        let refused = app
            .err(
                "bridges.register",
                url("jira", "Jira", "http://127.0.0.1:9"),
            )
            .await;
        assert_eq!(refused["code"], "unavailable", "{error:?}: {refused}");
        assert_eq!(keyring(&refused), said, "{error:?}: {refused}");
        let refused = app
            .err("bridges.regenerate_token", json!({"id": "wiki"}))
            .await;
        assert_eq!(refused["code"], "unavailable", "{error:?}: {refused}");
        assert_eq!(keyring(&refused), said, "{error:?}: {refused}");
    }

    // It hangs past the daemon's wait: no answer.
    fake.fail(None);
    fake.hang.store(true, Ordering::SeqCst);
    let refused = app
        .err(
            "bridges.register",
            url("jira", "Jira", "http://127.0.0.1:9"),
        )
        .await;
    assert_eq!(keyring(&refused), "no_answer", "{refused}");
    let refused = app
        .err("bridges.regenerate_token", json!({"id": "wiki"}))
        .await;
    assert_eq!(keyring(&refused), "no_answer", "{refused}");
    fake.hang.store(false, Ordering::SeqCst);

    // The keyring answers again: the calls go through. (The hung register's write landed late,
    // and the daemon is undoing it: jira is being removed.)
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
        fake.fail(Some(error.clone()));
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

    fake.hang.store(true, Ordering::SeqCst);
    h.restart().await;
    let mut app = h.app().await;
    let status = app.ok("bridges.get", json!({"id": "wiki"})).await["status"].clone();
    assert_eq!(
        (&status["state"], &status["keyring"]),
        (&json!("blocked"), &json!("no_answer")),
        "{status}"
    );
    fake.hang.store(false, Ordering::SeqCst);
    fake.fail(Some(SecretsError::NoAccess("prompt dismissed".into())));
    h.restart().await;
    let mut app = h.app().await;
    until("the read at start to be refused", async || {
        app.ok("bridges.get", json!({"id": "wiki"})).await["status"]["keyring"] == "refused"
    })
    .await;

    // Enabled again, it is read again: the keyring isn't there this time.
    fake.fail(Some(SecretsError::Absent("no secret service".into())));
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
