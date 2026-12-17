//! Only disabled registrations and private in-memory items. Observe the
//! credential selected at restart without assuming a particular keyring user.

use super::*;
use std::sync::{Mutex, mpsc};
use tokio::sync::Notify;
use tokio::time::timeout;

#[derive(Default)]
struct Gated {
    memory: MemorySecrets,
    last_read: Mutex<Option<BridgeSecrets>>,
    last_write: Mutex<Option<BridgeSecrets>>,
    next: Mutex<Option<mpsc::Receiver<()>>>,
    entered: Notify,
    landed: Notify,
    fail_after_set: AtomicBool,
    deleted: Notify,
}

impl Gated {
    fn hold_one_set(&self) -> mpsc::Sender<()> {
        let (tx, rx) = mpsc::channel();
        *self.next.lock().unwrap() = Some(rx);
        tx
    }

    fn written(&self) -> BridgeSecrets {
        self.last_write.lock().unwrap().clone().unwrap()
    }

    async fn reopened(self: &Arc<Self>, data: &Path) -> (Daemon, BridgeSecrets) {
        self.last_read.lock().unwrap().take();
        let d = open(data, self.clone(), 5 * SECOND).await;
        let read = self.last_read.lock().unwrap().take().unwrap();
        assert!(d.registry.resolve(read.token.expose()).is_some());
        (d, read)
    }
}

impl Secrets for Gated {
    fn get(&self, user: &str) -> Result<Option<String>, SecretsError> {
        let value = self.memory.get(user)?;
        *self.last_read.lock().unwrap() = value
            .as_deref()
            .map(|v| BridgeSecrets::from_json(v).unwrap());
        Ok(value)
    }

    fn set(&self, user: &str, secret: &str) -> Result<(), SecretsError> {
        // Take the gate out before waiting. Later writes must be free to finish.
        let hold = self.next.lock().unwrap().take();
        if let Some(rx) = &hold {
            self.entered.notify_one();
            rx.recv_timeout(20 * SECOND)
                .map_err(|_| SecretsError::Failed("test gate closed".into()))?;
        }
        self.memory.set(user, secret)?;
        *self.last_write.lock().unwrap() = Some(BridgeSecrets::from_json(secret).unwrap());
        if hold.is_some() {
            self.landed.notify_one();
        }
        if self.fail_after_set.swap(false, Ordering::SeqCst) {
            return Err(SecretsError::Failed("lost reply".into()));
        }
        Ok(())
    }

    fn delete(&self, user: &str) -> Result<(), SecretsError> {
        self.memory.delete(user)?;
        self.deleted.notify_one();
        Ok(())
    }
}

fn mode() -> NewMode {
    NewMode::Command {
        program: "/bin/sh".into(),
        args: Vec::new(),
        cwd: None,
        env: vec![NewVar {
            name: "TEST_CREDENTIAL".into(),
            secret: true,
            value: Some(Token::generate().unwrap().expose().to_owned()),
        }],
    }
}

async fn register(d: &Daemon, secrets: &Gated) -> BridgeSecrets {
    d.registry
        .register(NewBridge {
            id: Some("proof".into()),
            name: "Original".into(),
            enabled: false,
            mode: mode(),
        })
        .await
        .unwrap();
    let item = secrets.written();
    assert!(d.registry.resolve(item.token.expose()).is_some());
    item
}

fn change() -> Changed {
    Changed {
        id: id("proof"),
        name: "Edited".into(),
        mode: mode(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_sql_update_preserves_the_same_name_secret_on_restart() {
    let data = tempfile::tempdir().unwrap();
    let secrets = Arc::new(Gated::default());
    let d = open(data.path(), secrets.clone(), 5 * SECOND).await;
    let original = register(&d, &secrets).await;
    rusqlite::Connection::open(data.path().join("armageddon.db"))
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER fail_edit BEFORE UPDATE OF name ON bridges
             WHEN NEW.bridge_id='proof' AND NEW.name='Edited'
             BEGIN SELECT RAISE(ABORT, 'edit rejected by fixture'); END;",
        )
        .unwrap();

    let release = secrets.hold_one_set();
    let (result, ()) = tokio::join!(d.registry.update(change()), async {
        timeout(5 * SECOND, secrets.entered.notified())
            .await
            .unwrap();
        release.send(()).unwrap();
    });
    assert!(matches!(result, Err(RegistryError::Store(_))));
    assert!(secrets.written().env != original.env);
    assert!(d.registry.get(&id("proof")).unwrap().registration.name == "Original");
    d.close().await;

    let (d, read) = secrets.reopened(data.path()).await;
    assert!(d.registry.get(&id("proof")).unwrap().registration.name == "Original");
    assert!(read.token == original.token);
    d.close().await;
    assert!(
        read.env == original.env,
        "failed SQL changed the active credential"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_timed_out_update_cannot_overwrite_a_replacement_on_restart() {
    let data = tempfile::tempdir().unwrap();
    let secrets = Arc::new(Gated::default());
    let d = open(data.path(), secrets.clone(), SECOND).await;
    let original = register(&d, &secrets).await;
    let release = secrets.hold_one_set();
    let (result, _) = tokio::join!(d.registry.update(change()), async {
        timeout(5 * SECOND, secrets.entered.notified())
            .await
            .unwrap();
    });
    assert!(matches!(result, Err(RegistryError::KeyringTimeout)));
    timeout(5 * SECOND, d.registry.remove(&id("proof")))
        .await
        .unwrap()
        .unwrap();
    let replacement = register(&d, &secrets).await;
    assert!(replacement.token != original.token);
    release.send(()).unwrap();
    timeout(5 * SECOND, secrets.landed.notified())
        .await
        .unwrap();
    assert!(secrets.written().token == original.token);
    assert!(d.registry.resolve(replacement.token.expose()).is_some());
    assert!(d.registry.resolve(original.token.expose()).is_none());
    d.close().await;

    let (d, read) = secrets.reopened(data.path()).await;
    let replaced = d.registry.resolve(replacement.token.expose()).is_some();
    let retired = d.registry.resolve(original.token.expose()).is_none();
    d.close().await;
    assert!(
        replaced && retired && read == replacement,
        "a late write displaced the replacement credential after restart"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rotation_that_wrote_then_failed_disposes_only_the_unused_slot() {
    let data = tempfile::tempdir().unwrap();
    let secrets = Arc::new(Gated::default());
    let d = open(data.path(), secrets.clone(), 5 * SECOND).await;
    let original = register(&d, &secrets).await;
    let active = user(data.path(), "proof");
    secrets.fail_after_set.store(true, Ordering::SeqCst);
    let result = d.registry.regenerate(&id("proof")).await;
    assert!(matches!(
        result,
        Err(RegistryError::Keyring(SecretsError::Failed(_)))
    ));
    timeout(5 * SECOND, secrets.deleted.notified())
        .await
        .unwrap();
    assert!(secrets.memory.users() == [active]);
    assert!(d.registry.resolve(original.token.expose()).is_some());
    assert!(
        d.registry
            .resolve(secrets.written().token.expose())
            .is_none()
    );
    d.close().await;
    let (d, read) = secrets.reopened(data.path()).await;
    assert!(read == original);
    d.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn dropping_a_pending_edit_never_selects_its_slot() {
    let data = tempfile::tempdir().unwrap();
    let secrets = Arc::new(Gated::default());
    let d = open(data.path(), secrets.clone(), 5 * SECOND).await;
    let original = register(&d, &secrets).await;
    let release = secrets.hold_one_set();
    tokio::select! {
        _ = d.registry.update(change()) => panic!("the edit passed the gate"),
        entered = timeout(5 * SECOND, secrets.entered.notified()) => entered.unwrap()
    }
    release.send(()).unwrap();
    timeout(5 * SECOND, secrets.deleted.notified())
        .await
        .unwrap();
    assert!(secrets.memory.users().len() == 1);
    assert!(item(data.path(), &secrets.memory, "proof").unwrap() == original);
    d.close().await;
}

#[tokio::test]
async fn the_writer_switches_tokens_before_the_rotation_caller_resumes() {
    use std::task::{Context, Wake, Waker};

    struct Ready(Notify);
    impl Wake for Ready {
        fn wake(self: Arc<Self>) {
            self.0.notify_one();
        }
    }

    let data = tempfile::tempdir().unwrap();
    let secrets = Arc::new(Gated::default());
    let d = open(data.path(), secrets.clone(), 10 * SECOND).await;
    let old = register(&d, &secrets).await;
    let bridge = id("proof");
    let previous = user(data.path(), "proof");
    // Drive one wake at a time. Stop polling immediately after the
    // activation job replies, as if the caller were lost at shutdown.
    {
        let ready = Arc::new(Ready(Notify::new()));
        let waker = Waker::from(ready.clone());
        let mut rotate = std::pin::pin!(d.registry.regenerate(&bridge));
        timeout(5 * SECOND, async {
            while user(data.path(), "proof") == previous {
                if rotate
                    .as_mut()
                    .poll(&mut Context::from_waker(&waker))
                    .is_ready()
                {
                    break;
                }
                ready.0.notified().await;
            }
        })
        .await
        .unwrap();
    }
    // A following writer must already see the matching token map.
    let fresh = secrets.written();
    let owner = d.registry.clone();
    let consistent = d
        .store
        .call(move |s| {
            let selected = s.keyring_basis(&bridge)?.user();
            Ok(selected.is_some_and(|slot| slot != previous)
                && owner.resolve(old.token.expose()).is_none()
                && owner.resolve(fresh.token.expose()) == Some(bridge))
        })
        .await
        .unwrap();
    assert!(consistent, "a new generation still admitted the old token");
    d.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restart_skips_a_writer_still_alive_but_disposes_later_entries() {
    let data = tempfile::tempdir().unwrap();
    let secrets = Arc::new(Gated::default());
    let d = open(data.path(), secrets.clone(), 5 * SECOND).await;
    let original = register(&d, &secrets).await;
    let release = secrets.hold_one_set();
    tokio::select! {
        _ = d.registry.update(change()) => panic!("the edit passed the gate"),
        entered = timeout(5 * SECOND, secrets.entered.notified()) => entered.unwrap()
    }
    d.close().await;

    let (d, read) = secrets.reopened(data.path()).await;
    assert!(read == original);
    d.registry.regenerate(&id("proof")).await.unwrap();
    let selected = user(data.path(), "proof");
    // This rotation retired the old active item at a later cursor. If
    // recovery deleted the held stage first it could never reclaim its write.
    timeout(5 * SECOND, secrets.deleted.notified())
        .await
        .unwrap();
    assert!(secrets.memory.users() == [selected.clone()]);
    let held = d.store.call(|s| s.retired_keyring(0)).await.unwrap();
    assert!(!held.is_empty());
    release.send(()).unwrap();
    timeout(5 * SECOND, secrets.landed.notified())
        .await
        .unwrap();
    timeout(5 * SECOND, secrets.deleted.notified())
        .await
        .unwrap();
    assert!(secrets.memory.users() == [selected]);
    d.close().await;
}
