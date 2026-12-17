//! The keyring is not part of SQLite's transaction. Write a complete item to
//! a fresh, journalled user. Only a committed activation selects that user.
//! Never retry a set or delete an item whose writer might still be running.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use armageddon_core::secrets::{BridgeSecrets, Secrets, SecretsError};
use armageddon_core::store::{KeyringBasis, KeyringStage, RetiredKeyring};
use armageddon_proto::BridgeId;
use tokio::runtime::Handle;
use tokio::sync::{Semaphore, watch};

use super::{Registry, RegistryError, joined, spawn_keyring};

// A blocking call can outlive the Registry and even an in-process restart.
// Keep the lease and worker permit on the blocking thread until it returns.
// No mutex is held during a keyring operation.
static LEASED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
static WRITERS: Semaphore = Semaphore::const_new(32);
static DELETES: Semaphore = Semaphore::const_new(4);

struct Lease(String);

impl Lease {
    fn take(user: String) -> Option<Self> {
        let mut users = LEASED.lock().unwrap_or_else(PoisonError::into_inner);
        users.insert(user.clone()).then(|| Self(user))
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        LEASED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.0);
    }
}

/// Travels with the blocking write, then the activation job. A cancelled
/// caller may drop either future, including before it receives the stage.
pub(super) struct Pending {
    stage: KeyringStage,
    registry: Weak<Registry>,
    runtime: Handle,
    _lease: Lease,
    active: bool,
    denied: bool,
}

impl Pending {
    pub(super) fn stage(&self) -> &KeyringStage {
        &self.stage
    }

    pub(super) fn activated(&mut self) {
        self.active = true;
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        if self.active {
            return;
        }
        // Startup recovers the journal if shutdown wins this race.
        let Some(registry) = self.registry.upgrade() else {
            return;
        };
        let stage = self.stage.clone();
        if self.denied {
            registry
                .denied
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(stage.user());
        }
        self.runtime.spawn(async move {
            if registry
                .store
                .call(move |s| s.abandon_keyring(&stage))
                .await
                .is_ok()
            {
                registry.cleanup.send_replace(());
            }
        });
    }
}

pub(super) enum Purpose<'a> {
    Register(&'a BridgeId),
    Edit,
    Change,
}

impl Registry {
    pub(super) async fn stage(
        &self,
        basis: &KeyringBasis,
        item: &BridgeSecrets,
        purpose: Purpose<'_>,
    ) -> Result<Pending, RegistryError> {
        let permit = WRITERS
            .try_acquire()
            .map_err(|_| RegistryError::KeyringTimeout)?;
        let editing = matches!(purpose, Purpose::Edit);
        let registry = self.me.clone();
        let runtime = Handle::current();
        let basis = basis.clone();
        let mut pending = self
            .store
            .call(move |s| {
                if editing {
                    let Some(owner) = registry.upgrade() else {
                        return Ok(None);
                    };
                    if !owner.edit_published(s, &basis)? {
                        return Ok(None);
                    }
                }
                Ok(s.stage_keyring(&basis)?.and_then(|stage| {
                    let lease = Lease::take(stage.user())?;
                    Some(Pending {
                        stage,
                        registry,
                        runtime,
                        _lease: lease,
                        active: false,
                        denied: false,
                    })
                }))
            })
            .await?
            .ok_or(RegistryError::Changed)?;
        let json = item.to_json();
        let secrets = self.secrets.clone();
        let mut write = spawn_keyring(secrets, move |s| {
            let _permit = permit;
            let result = s.set(&pending.stage.user(), &json);
            // NoAccess includes a prompt with no result. Retain the row
            // until deletion is confirmed, but defer that prompt to startup.
            pending.denied = matches!(result, Err(SecretsError::NoAccess(_)));
            Ok((pending, result))
        });
        match tokio::time::timeout(self.interactive_timeout, &mut write).await {
            Ok(result) => {
                let (pending, result) = joined(result)?;
                result?;
                Ok(pending)
            }
            Err(_) => {
                // Preserve the fast duplicate-registration refusal until the
                // original write finishes. No caller waits for its prompt.
                if let Purpose::Register(id) = purpose {
                    self.undoing
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .insert(id.clone());
                    let id = id.clone();
                    let owner = self.me.clone();
                    tokio::spawn(async move {
                        let result = write.await;
                        if let Some(registry) = owner.upgrade() {
                            registry
                                .undoing
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .remove(&id);
                        }
                        // Disposal is separate. A stuck delete cannot block this id.
                        drop(result);
                    });
                }
                Err(RegistryError::KeyringTimeout)
            }
        }
    }
}

/// One worker per Registry. Scan by cursor so a refusal on page one cannot
/// hide the rest. Failed deletes remain in the journal for a later round.
pub(super) async fn cleanup(registry: Weak<Registry>, mut wake: watch::Receiver<()>) {
    let mut deferred = BTreeSet::new();
    loop {
        let mut cursor = 0;
        let mut retry = false;
        loop {
            let Some(owner) = registry.upgrade() else {
                return;
            };
            let page = owner.store.call(move |s| s.retired_keyring(cursor)).await;
            let secrets = owner.secrets.clone();
            let timeout = owner.keyring_timeout;
            drop(owner);
            let Ok(page) = page else {
                retry = true;
                break;
            };
            if page.is_empty() {
                break;
            }
            for retired in page {
                cursor = retired.cursor();
                if !deferred.contains(&cursor)
                    && !dispose(&registry, &retired, secrets.clone(), timeout, &mut deferred).await
                {
                    retry = true;
                }
            }
        }
        if retry {
            let Some(owner) = registry.upgrade() else {
                return;
            };
            let wait = owner.keyring_retry.max(Duration::from_millis(50));
            drop(owner);
            tokio::select! {
                changed = wake.changed() => if changed.is_err() { return },
                () = tokio::time::sleep(wait) => {}
            }
        } else if wake.changed().await.is_err() {
            return;
        }
    }
}

async fn dispose(
    owner: &Weak<Registry>,
    retired: &RetiredKeyring,
    secrets: Arc<dyn Secrets>,
    timeout: Duration,
    deferred: &mut BTreeSet<i64>,
) -> bool {
    let Some(registry) = owner.upgrade() else {
        return true;
    };
    if registry
        .denied
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .contains(&retired.user())
    {
        return true;
    }
    drop(registry);
    let Some(lease) = Lease::take(retired.user()) else {
        return false;
    };
    let Ok(permit) = DELETES.try_acquire() else {
        return false;
    };
    let delete = spawn_keyring(secrets, move |s| {
        let _permit = permit;
        s.delete(&lease.0)
    });
    match tokio::time::timeout(timeout, delete).await {
        Ok(Ok(Ok(()))) => {}
        Ok(Ok(Err(SecretsError::Unavailable(_)))) => return false,
        // Retain the journal entry for next startup. Another activation
        // must not reopen a dismissed or still pending unlock dialog.
        _ => {
            deferred.insert(retired.cursor());
            return true;
        }
    }
    let Some(registry) = owner.upgrade() else {
        return false;
    };
    let entry = retired.clone();
    registry
        .store
        .call(move |s| s.finish_keyring_cleanup(&entry))
        .await
        .is_ok()
}
