//! The connection editor through a real private socket. No host keyring.
#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

mod common;

use armageddon_core::secrets::{BridgeSecrets, MemorySecrets, Secrets, SecretsError};
use common::api::{Client, Harness, Options, SECOND, command, files, log, until, url};
use common::fake::Fake;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex, mpsc};
use tokio::sync::Notify;

const EDIT: &str = "bridges.edit_connection";
const OLD: &str = "fixture-old-value";
const NEW: &str = "fixture-edited-value";
const PRIVATE: &str = "fixture-backend-detail";

#[derive(Default)]
struct Vault {
    memory: Arc<MemorySecrets>,
    reads: AtomicUsize,
    writes: AtomicUsize,
    gate: Mutex<Option<(bool, mpsc::Receiver<()>)>>,
    entered: Notify,
    completed: AtomicUsize,
    fail_set: AtomicBool,
    fail_get: AtomicBool,
}

impl Vault {
    fn counts(&self) -> (usize, usize) {
        (self.reads.load(SeqCst), self.writes.load(SeqCst))
    }

    fn hold(&self, write: bool) -> mpsc::Sender<()> {
        let (release, gate) = mpsc::channel();
        *self.gate.lock().unwrap() = Some((write, gate));
        release
    }

    fn wait(&self, write: bool) {
        let held = self.gate.lock().unwrap().take_if(|(set, _)| *set == write);
        if let Some((_, gate)) = held {
            self.entered.notify_one();
            let _ = gate.recv_timeout(15 * SECOND);
        }
    }

    async fn paused(&self) {
        tokio::time::timeout(5 * SECOND, self.entered.notified())
            .await
            .unwrap();
    }
}

impl Secrets for Vault {
    fn get(&self, user: &str) -> Result<Option<String>, SecretsError> {
        self.reads.fetch_add(1, SeqCst);
        self.wait(false);
        if self.fail_get.load(SeqCst) {
            return Err(SecretsError::NoAccess(PRIVATE.into()));
        }
        self.memory.get(user)
    }

    fn set(&self, user: &str, secret: &str) -> Result<(), SecretsError> {
        self.writes.fetch_add(1, SeqCst);
        self.wait(true);
        self.memory.set(user, secret)?;
        self.completed.fetch_add(1, SeqCst);
        if self.fail_set.load(SeqCst) {
            return Err(SecretsError::Failed(PRIVATE.into()));
        }
        Ok(())
    }

    fn delete(&self, user: &str) -> Result<(), SecretsError> {
        self.memory.delete(user)
    }
}

async fn setup() -> (Harness, Client, Arc<Vault>) {
    let _ = log();
    let vault = Arc::new(Vault::default());
    let mut h = Harness::prepare(Options {
        interactive_timeout: 3 * SECOND,
        secrets: Some(vault.clone()),
        ..Default::default()
    });
    h.secrets = vault.memory.clone();
    h.restart().await;
    let app = h.app().await;
    (h, app, vault)
}

fn cmd(name: &str, env: Value) -> Value {
    command("wiki", name, "sh", &["-c", "exec sleep 60"], env)
}

fn original() -> Value {
    cmd(
        "Original",
        json!([{"name":"SOURCE","secret":true,"value":OLD}]),
    )
}

fn replacement() -> Value {
    cmd(
        "Changed",
        json!([{"name":"SOURCE","secret":true,"value":NEW}]),
    )
}

fn selected(h: &Harness) -> BridgeSecrets {
    let item = h.secrets.get(&h.keyring_user("wiki")).unwrap().unwrap();
    BridgeSecrets::from_json(&item).unwrap()
}

async fn revision(app: &mut Client) -> Value {
    let value = app.ok("autonomy.get", json!({})).await["revision"].clone();
    assert!(value.is_string());
    value
}

async fn connection(app: &mut Client) -> Value {
    let value = app.ok("bridges.get", json!({"id":"wiki"})).await;
    safe(&value);
    value
}

async fn review(app: &mut Client, mut params: Value) -> Value {
    let before = revision(app).await;
    let _ = connection(app).await;
    params["revision"] = revision(app).await;
    assert_eq!(params["revision"], before);
    params
}

fn safe(value: &Value) {
    let text = value.to_string();
    assert!(
        ![OLD, NEW, PRIVATE, "armb_"]
            .iter()
            .any(|s| text.contains(s))
    );
}

async fn refused(app: &mut Client, params: Value, code: &str) -> Value {
    let answer = app.call(EDIT, params).await;
    safe(&answer);
    let e = answer["error"].clone();
    assert_eq!(e["code"], code, "{e}");
    e
}

async fn edited(app: &mut Client, params: Value) {
    let answer = app.call(EDIT, params).await;
    safe(&answer);
    assert_eq!(answer["result"], json!({}), "{answer}");
}

#[tokio::test]
async fn permissions_and_a_current_review_precede_access_even_after_replacement() {
    let (mut h, mut app, v) = setup().await;
    app.ok("bridges.register", original()).await;
    let old = review(&mut app, replacement()).await;
    app.ok("bridges.remove", json!({"id":"wiki"})).await;
    app.ok("bridges.register", original()).await;
    let before = v.counts();
    refused(&mut app, old, "conflict").await;
    refused(&mut app, replacement(), "invalid_params").await;
    let wrong = review(&mut app, url("wiki", "Wrong", "http://127.0.0.1:48999")).await;
    assert_eq!(
        refused(&mut app, wrong, "invalid_params").await["path"],
        "mode"
    );
    let valid = review(&mut app, replacement()).await;
    let mut malformed = valid.clone();
    malformed["mode"]["mode"] = json!(PRIVATE);
    refused(&mut app, malformed, "invalid_params").await;
    assert_eq!(v.counts(), before);

    h.set_app(Some(h.root.path().join("not-the-app")));
    h.restart().await;
    let mut cli = h.client("armctl").await;
    let before = v.counts();
    for params in [json!({}), valid] {
        assert_eq!(
            refused(&mut cli, params, "forbidden").await["capability"],
            "decide"
        );
    }
    assert_eq!(v.counts(), before);
    h.stop_now().await;
}

#[tokio::test]
async fn a_url_rename_keeps_the_hello_a_move_requires_another_and_neither_reads_secrets() {
    let (mut h, mut app, v) = setup().await;
    let a = Fake::start().await;
    let b = Fake::start().await;
    app.ok("bridges.register", url("wiki", "A", &a.url)).await;
    assert_eq!(
        h.push("wiki", "/v1/hello", &common::hello(&a.url)).await.0,
        200
    );
    let old = h.token("wiki");
    let before = v.counts();
    let rename = review(&mut app, url("wiki", "New", &a.url)).await;
    edited(&mut app, rename.clone()).await;
    refused(&mut app, rename, "conflict").await;
    let info = connection(&mut app).await;
    assert_eq!(info["name"], "New");
    assert!(info["hello"].is_object());
    let wrong = review(&mut app, original()).await;
    refused(&mut app, wrong, "invalid_params").await;
    let moved = review(&mut app, url("wiki", "New", &b.url)).await;
    edited(&mut app, moved).await;
    assert_eq!(v.counts(), before);
    assert!(connection(&mut app).await.get("hello").is_none());
    assert!(h.token("wiki") == old);
    h.restart().await;
    assert_eq!(
        h.push("wiki", "/v1/status", &json!({"state":"ok"})).await.0,
        409
    );
    assert_eq!(
        h.push("wiki", "/v1/hello", &common::hello(&b.url)).await.0,
        200
    );
    h.stop_now().await;
}

#[tokio::test]
async fn a_command_keeps_only_omitted_same_name_secrets_and_restarts_with_the_selected_slot() {
    let (mut h, mut app, v) = setup().await;
    app.ok("bridges.register", original()).await;
    let fake = Fake::start().await;
    assert_eq!(
        h.push("wiki", "/v1/hello", &common::hello(&fake.url))
            .await
            .0,
        200
    );
    let token = h.token("wiki");
    let old_user = h.keyring_user("wiki");
    let before = connection(&mut app).await["process_started_at"].clone();
    let keep = cmd("Kept", json!([{"name":"SOURCE","secret":true}]));
    let keep = review(&mut app, keep).await;
    edited(&mut app, keep).await;
    assert!(selected(&h).env["SOURCE"].expose() == OLD);
    assert!(h.keyring_user("wiki") == old_user);
    let now = connection(&mut app).await;
    assert!(now["process_started_at"].is_string() && now["process_started_at"] != before);
    let change = review(&mut app, replacement()).await;
    edited(&mut app, change.clone()).await;
    assert!(h.keyring_user("wiki") != old_user);
    assert!(connection(&mut app).await.get("hello").is_none());
    assert!(selected(&h).env["SOURCE"].expose() == NEW);
    assert_eq!(
        h.push("wiki", "/v1/status", &json!({"state":"ok"})).await.0,
        409
    );
    let before = v.counts();
    refused(&mut app, change, "conflict").await;
    let missing = review(
        &mut app,
        cmd("Invalid", json!([{"name":"RENAMED","secret":true}])),
    )
    .await;
    assert_eq!(
        refused(&mut app, missing, "invalid_params").await["path"],
        "mode.env[0].value"
    );
    assert_eq!(v.counts(), before);
    let vars = json!([
        {"name":"RENAMED","secret":true,"value":NEW},
        {"name":"PLAIN","value":"visible"}
    ]);
    let renamed = review(&mut app, cmd("Renamed", vars)).await;
    edited(&mut app, renamed).await;
    h.restart().await;
    let mut app = h.app().await;
    let info = connection(&mut app).await;
    assert_eq!(info["mode"]["env"][1]["value"], "visible");
    assert_eq!(
        info["mode"]["env"][0],
        json!({"name":"RENAMED","secret":true,"value":null})
    );
    let item = selected(&h);
    assert!(item.token == token && item.env.len() == 1 && item.env["RENAMED"].expose() == NEW);
    h.stop().await;
    for word in [OLD, NEW, PRIVATE] {
        assert!(!log().contains(word));
        assert!(
            !files(&h.data)
                .into_iter()
                .any(|(_, bytes)| bytes.windows(word.len()).any(|w| w == word.as_bytes()))
        );
    }
}

#[tokio::test]
async fn a_change_during_the_read_or_write_stops_the_edit_without_restarting() {
    for write in [false, true] {
        let (mut h, mut app, v) = setup().await;
        app.ok("bridges.register", original()).await;
        let pid = h.daemon().registry().bridge_pid(&common::id("wiki"));
        let old = h.keyring_user("wiki");
        let edit = review(&mut app, replacement()).await;
        let before = v.counts();
        let release = v.hold(write);
        let call = app.send(EDIT, edit.clone()).await;
        v.paused().await;
        let mut other = h.app().await;
        let fake = Fake::start().await;
        other
            .ok("bridges.register", url("other", "Unrelated", &fake.url))
            .await;
        let after = v.counts();
        release.send(()).unwrap();
        let answer = app.reply(call).await;
        safe(&answer);
        assert_eq!(answer["error"]["code"], "conflict");
        assert_eq!(after.1, before.1 + 1 + usize::from(write));
        assert_eq!(v.counts(), after);
        assert!(h.keyring_user("wiki") == old && selected(&h).env["SOURCE"].expose() == OLD);
        assert_eq!(connection(&mut app).await["name"], "Original");
        assert!(pid.is_some() && pid == h.daemon().registry().bridge_pid(&common::id("wiki")));
        h.restart().await;
        let mut app = h.app().await;
        refused(&mut app, edit, "conflict").await;
        assert!(h.keyring_user("wiki") == old);
        h.stop_now().await;
    }
}

#[tokio::test]
async fn an_unpublished_account_stops_the_read_the_stage_and_the_commit() {
    for hold in [None, Some(false), Some(true)] {
        let (h, mut app, v) = setup().await;
        app.ok("bridges.register", original()).await;
        let fake = Fake::start().await;
        assert_eq!(
            h.push("wiki", "/v1/hello", &common::hello(&fake.url))
                .await
                .0,
            200
        );
        let edit = review(&mut app, replacement()).await;
        let before = v.counts();
        let release = hold.map(|write| v.hold(write));
        let call = if hold.is_some() {
            let call = app.send(EDIT, edit.clone()).await;
            v.paused().await;
            Some(call)
        } else {
            None
        };
        h.daemon()
            .registry()
            .links()
            .reset(&common::id("wiki"), false, true, jiff::Timestamp::now())
            .await;
        if let Some(release) = release {
            release.send(()).unwrap();
        }
        if let Some(call) = call {
            let answer = app.reply(call).await;
            safe(&answer);
            assert_eq!(answer["error"]["code"], "conflict");
        } else {
            refused(&mut app, edit, "conflict").await;
        }
        assert_eq!(
            v.counts(),
            (
                before.0 + usize::from(hold.is_some()),
                before.1 + usize::from(hold == Some(true))
            )
        );
        assert!(selected(&h).env["SOURCE"].expose() == OLD);
        h.stop_now().await;
    }
}

#[tokio::test]
async fn a_lost_reply_finishes_once_and_a_competing_editor_must_reload() {
    let (h, mut app, v) = setup().await;
    app.ok("bridges.register", original()).await;
    let edit = review(&mut app, replacement()).await;
    let before = v.counts();
    let release = v.hold(true);
    app.send(EDIT, edit.clone()).await;
    v.paused().await;
    drop(app);
    let mut next = h.app().await;
    let second = next.send(EDIT, edit.clone()).await;
    assert_eq!(connection(&mut h.app().await).await["name"], "Original");
    assert_eq!(v.counts(), (before.0 + 1, before.1 + 1));
    release.send(()).unwrap();
    let answer = next.reply(second).await;
    safe(&answer);
    assert_eq!(answer["error"]["code"], "conflict");
    assert_eq!(connection(&mut next).await["name"], "Changed");
    assert!(selected(&h).env["SOURCE"].expose() == NEW);
    refused(&mut next, edit, "conflict").await;
    assert_eq!(v.counts(), (before.0 + 1, before.1 + 1));
    h.stop_now().await;
}

#[tokio::test]
async fn keyring_and_sql_errors_disclose_nothing_and_preserve_the_active_generation() {
    let (mut h, mut app, v) = setup().await;
    app.ok("bridges.register", original()).await;
    let edit = review(&mut app, replacement()).await;
    let old = h.keyring_user("wiki");
    let before = v.counts();
    v.fail_get.store(true, SeqCst);
    let e = refused(&mut app, edit.clone(), "unavailable").await;
    assert_eq!(e["keyring"], "refused");
    assert_eq!(v.counts().1, before.1);
    v.fail_get.store(false, SeqCst);
    v.fail_set.store(true, SeqCst);
    let e = refused(&mut app, edit.clone(), "unavailable").await;
    assert_eq!(e["keyring"], "failed");
    v.fail_set.store(false, SeqCst);
    rusqlite::Connection::open(h.data.join("armageddon.db"))
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER refuse_edit BEFORE UPDATE OF name ON bridges
         WHEN NEW.bridge_id='wiki' BEGIN SELECT RAISE(ABORT,'fixture-backend-detail'); END;",
        )
        .unwrap();
    refused(&mut app, edit, "internal").await;
    assert_eq!(v.counts().1, before.1 + 2);
    assert!(h.keyring_user("wiki") == old);
    h.restart().await;
    let mut app = h.app().await;
    assert_eq!(connection(&mut app).await["name"], "Original");
    assert!(h.keyring_user("wiki") == old && selected(&h).env["SOURCE"].expose() == OLD);
    assert!(!log().contains(PRIVATE));
    h.stop_now().await;
}

#[tokio::test]
async fn a_timed_out_set_cannot_displace_the_next_edit_even_when_disabled() {
    let (mut h, mut app, v) = setup().await;
    let mut new = original();
    new["enabled"] = json!(false);
    app.ok("bridges.register", new).await;
    let edit = review(&mut app, replacement()).await;
    let release = v.hold(true);
    let e = refused(&mut app, edit, "unavailable").await;
    assert_eq!(e["keyring"], "no_answer");
    let next = review(&mut app, cmd("Next", json!([]))).await;
    edited(&mut app, next).await;
    let user = h.keyring_user("wiki");
    release.send(()).unwrap();
    until("only the current user remains", async || {
        v.completed.load(SeqCst) == 3 && v.memory.users().len() == 1
    })
    .await;
    h.restart().await;
    let mut app = h.app().await;
    let info = connection(&mut app).await;
    assert_eq!(info["enabled"], false);
    assert_eq!(info["name"], "Next");
    assert!(info.get("process_started_at").is_none());
    assert!(user == h.keyring_user("wiki") && selected(&h).env.is_empty());
    h.stop_now().await;
}

#[tokio::test]
async fn editing_cannot_adopt_a_different_token_or_guess_a_missing_value() {
    let (h, mut app, v) = setup().await;
    app.ok("bridges.register", original()).await;
    let user = h.keyring_user("wiki");
    let mut item = selected(&h);
    let token = item.token.clone();
    let keep = review(
        &mut app,
        cmd("Kept", json!([{"name":"SOURCE","secret":true}])),
    )
    .await;
    let before = v.counts().1;
    item.token = armageddon_core::token::Token::generate().unwrap();
    h.secrets.set(&user, &item.to_json()).unwrap();
    refused(&mut app, keep.clone(), "conflict").await;
    assert!(h.daemon().registry().resolve(token.expose()).is_some());
    assert!(h.daemon().registry().resolve(item.token.expose()).is_none());

    h.secrets.set(&user, PRIVATE).unwrap();
    let e = refused(&mut app, keep.clone(), "unavailable").await;
    assert_eq!(e["keyring"], "unreadable");
    h.secrets.delete(&user).unwrap();
    refused(&mut app, keep.clone(), "unavailable").await;
    item.token = token.clone();
    item.env.clear();
    h.secrets.set(&user, &item.to_json()).unwrap();
    let e = refused(&mut app, keep, "invalid_params").await;
    assert_eq!(e["path"], "mode.env[0].value");
    assert!(!e.to_string().contains("SOURCE"));
    assert_eq!(v.counts().1, before);
    let filled = review(&mut app, replacement()).await;
    edited(&mut app, filled).await;
    assert!(h.token("wiki") == token && selected(&h).env["SOURCE"].expose() == NEW);
    h.stop_now().await;
}

#[tokio::test]
async fn removing_the_last_missing_secret_stages_the_same_token() {
    let (h, mut app, v) = setup().await;
    app.ok("bridges.register", original()).await;
    let old = h.keyring_user("wiki");
    let mut item = selected(&h);
    item.env.clear();
    h.secrets.set(&old, &item.to_json()).unwrap();

    let writes = v.counts().1;
    let change = review(&mut app, cmd("Fixed", json!([]))).await;
    edited(&mut app, change).await;
    assert_eq!(v.counts().1, writes + 1);
    assert!(h.keyring_user("wiki") != old);
    let fixed = selected(&h);
    assert!(fixed.token == item.token && fixed.env.is_empty());
    assert!(connection(&mut app).await["process_started_at"].is_string());
    h.stop_now().await;
}

#[tokio::test]
async fn removing_one_missing_secret_is_retryable_and_keeps_the_others_across_restart() {
    let (mut h, mut app, v) = setup().await;
    let vars = json!([
        {"name":"SOURCE","secret":true,"value":OLD},
        {"name":"EXTRA","secret":true,"value":NEW},
        {"name":"ANOTHER","secret":true,"value":PRIVATE}
    ]);
    app.ok("bridges.register", cmd("Original", vars)).await;
    let old = h.keyring_user("wiki");
    let mut item = selected(&h);
    item.env.remove("SOURCE").unwrap();
    h.secrets.set(&old, &item.to_json()).unwrap();
    drop(app);
    h.restart().await;
    let mut app = h.app().await;
    let keep = json!([{"name":"EXTRA","secret":true},{"name":"ANOTHER","secret":true}]);
    let change = review(&mut app, cmd("Fixed", keep.clone())).await;
    let writes = v.counts().1;
    v.fail_set.store(true, SeqCst);
    let error = refused(&mut app, change.clone(), "unavailable").await;
    assert_eq!(error["keyring"], "failed");
    assert_eq!(v.counts().1, writes + 1);
    assert!(h.keyring_user("wiki") == old);
    assert_eq!(revision(&mut app).await, change["revision"]);
    let before = connection(&mut app).await;
    assert_eq!(before["name"], "Original");
    assert_eq!(before["mode"]["env"].as_array().unwrap().len(), 3);
    assert!(before.get("process_started_at").is_none());

    v.fail_set.store(false, SeqCst);
    edited(&mut app, change).await;
    let user = h.keyring_user("wiki");
    assert!(user != old);
    assert_eq!(v.counts().1, writes + 2);
    let fixed = selected(&h);
    assert!(fixed.token == item.token && fixed.env == item.env);
    assert!(connection(&mut app).await["process_started_at"].is_string());

    // The declaration set now matches. Reordering it requires no credential write.
    let mut reordered = keep;
    reordered.as_array_mut().unwrap().reverse();
    let same = review(&mut app, cmd("Fixed", reordered)).await;
    edited(&mut app, same).await;
    assert_eq!(v.counts().1, writes + 2);
    drop(app);
    h.restart().await;
    let mut app = h.app().await;
    until("repaired command running", async || {
        connection(&mut app).await["process_started_at"].is_string()
    })
    .await;
    let after = connection(&mut app).await;
    assert_eq!(after["name"], "Fixed");
    assert_eq!(
        after["mode"]["env"],
        json!([
            {"name":"ANOTHER","secret":true,"value":null},
            {"name":"EXTRA","secret":true,"value":null}
        ])
    );
    assert!(h.keyring_user("wiki") == user);
    let restored = selected(&h);
    assert!(restored.token == item.token && restored.env == item.env);
    h.stop_now().await;
}
