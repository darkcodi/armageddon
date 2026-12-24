//! Single-entry OS keyring vault for all bridge tokens and built-in provider
//! secrets. Keeping every credential in one item avoids per-bridge Keychain
//! prompts on macOS while transparently migrating legacy per-bridge entries.
use armageddon_proto as p;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{DirBuilder, File, OpenOptions},
    io,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::PathBuf,
    sync::{Mutex, MutexGuard},
};
use zeroize::{Zeroize, Zeroizing};

pub(super) const VAULT_SERVICE: &str = "dev.armageddon.vault.v1";
pub(super) const VAULT_ACCOUNT: &str = "default";
pub(super) const LEGACY_BRIDGE_SERVICE: &str = "dev.armageddon.bridge";
pub(super) const OLD_BRIDGE_SERVICE: &str = "dev.armageddon-new.bridge";
pub(super) const LEGACY_PROVIDER_SERVICE: &str = "dev.armageddon.provider.v1";

const LOCKED: &str = "Unlock your OS credential store or replace this token in Settings.";

// Serialize vault reads, migrations, and writes across threads in this process.
static VAULT_LOCK: Mutex<()> = Mutex::new(());

#[cfg(test)]
pub(super) use super::tests::Entry;
#[cfg(not(test))]
pub(super) use keyring::Entry;

pub(super) fn entry(service: &str, key: &str) -> Result<Entry, String> {
    Entry::new(service, key).map_err(|_| "Unable to open the OS credential store.".into())
}

#[derive(Default, Serialize, Deserialize)]
struct VaultData {
    #[serde(default)]
    bridges: BTreeMap<String, String>,
    #[serde(default)]
    providers: BTreeMap<String, BTreeMap<String, String>>,
}

impl Drop for VaultData {
    fn drop(&mut self) {
        for token in self.bridges.values_mut() {
            token.zeroize();
        }
        for secrets in self.providers.values_mut() {
            for value in secrets.values_mut() {
                value.zeroize();
            }
        }
    }
}

struct VaultGuard {
    _thread: MutexGuard<'static, ()>,
    file: Option<File>,
}

impl Drop for VaultGuard {
    fn drop(&mut self) {
        if let Some(file) = &self.file {
            let _ = file.unlock();
        }
    }
}

fn uses_real_keyring() -> bool {
    #[cfg(test)]
    {
        std::env::var_os("ARMAGEDDON_TEST_PRIVATE_KEYRING").is_some()
            || super::tests::shared_keys().is_some()
    }
    #[cfg(not(test))]
    {
        true
    }
}

fn lock_path() -> Option<PathBuf> {
    let home = PathBuf::from(std::env::var_os("HOME")?);
    #[cfg(target_os = "macos")]
    let dir = home.join("Library/Application Support/Armageddon");
    #[cfg(not(target_os = "macos"))]
    let dir = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".local/share"))
        .join("armageddon");
    Some(dir.join("vault.lock"))
}

fn open_lock_file() -> Option<File> {
    let path = lock_path()?;
    let parent = path.parent()?;
    if parent.is_symlink() || path.is_symlink() {
        return None;
    }
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)
        .ok()?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(&path)
        .ok()?;
    file.lock().ok()?;
    Some(file)
}

fn lock() -> Result<VaultGuard, String> {
    let thread = VAULT_LOCK.lock().map_err(|_| LOCKED.to_string())?;
    let file = if uses_real_keyring() {
        open_lock_file()
    } else {
        None
    };
    Ok(VaultGuard {
        _thread: thread,
        file,
    })
}

fn read_vault() -> Result<VaultData, String> {
    match entry(VAULT_SERVICE, VAULT_ACCOUNT)?.get_password() {
        Ok(text) => serde_json::from_str(&Zeroizing::new(text)).map_err(|_| LOCKED.into()),
        Err(keyring::Error::NoEntry) => Ok(VaultData::default()),
        Err(_) => Err(LOCKED.into()),
    }
}

fn write_vault(data: &VaultData) -> Result<(), String> {
    let target = entry(VAULT_SERVICE, VAULT_ACCOUNT)?;
    if data.bridges.is_empty() && data.providers.is_empty() {
        return match target.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(_) => Err(LOCKED.into()),
        };
    }
    let json = Zeroizing::new(serde_json::to_string(data).map_err(|_| LOCKED.to_string())?);
    target.set_password(&json).map_err(|_| LOCKED.into())
}

fn locked_io() -> io::Error {
    io::Error::other("Unlock the OS credential store")
}

pub(super) fn set_bridge_token(key: &str, token: &str) -> Result<(), String> {
    let _guard = lock()?;
    let mut vault = read_vault()?;
    vault.bridges.insert(key.into(), token.into());
    write_vault(&vault)
}

pub(super) fn bridge_token(key: &str) -> Result<Zeroizing<String>, String> {
    let _guard = lock()?;
    let mut vault = read_vault()?;
    if let Some(token) = vault.bridges.get(key) {
        return Ok(Zeroizing::new(token.clone()));
    }
    // Migrate on demand from legacy per-bridge entries, never removing the
    // original before confirming the vault copy.
    for service in [LEGACY_BRIDGE_SERVICE, OLD_BRIDGE_SERVICE] {
        let legacy = entry(service, key)?;
        match legacy.get_password() {
            Ok(raw) => {
                let token = Zeroizing::new(raw);
                vault.bridges.insert(key.into(), token.to_string());
                write_vault(&vault)?;
                let verified = read_vault()?;
                if verified.bridges.get(key).map(String::as_str) != Some(token.as_str()) {
                    return Err("Could not verify the migrated bridge token.".into());
                }
                let _ = legacy.delete_credential();
                return Ok(token);
            }
            Err(keyring::Error::NoEntry) => {}
            Err(_) => return Err(LOCKED.into()),
        }
    }
    Err(LOCKED.into())
}

pub(super) fn provider_secrets(key: &str) -> io::Result<BTreeMap<String, p::Secret>> {
    let _guard = lock().map_err(|_| locked_io())?;
    let mut vault = read_vault().map_err(|_| locked_io())?;
    if let Some(secrets) = vault.providers.get(key) {
        return Ok(secrets
            .iter()
            .map(|(k, v)| (k.clone(), p::Secret::new(v.clone())))
            .collect());
    }
    let legacy = entry(LEGACY_PROVIDER_SERVICE, key).map_err(|_| locked_io())?;
    match legacy.get_password() {
        Ok(raw) => {
            let text = Zeroizing::new(raw);
            let parsed: BTreeMap<String, String> =
                serde_json::from_str(&text).map_err(|_| locked_io())?;
            if !parsed.is_empty() {
                vault.providers.insert(key.into(), parsed.clone());
                write_vault(&vault).map_err(|_| locked_io())?;
                let verified = read_vault().map_err(|_| locked_io())?;
                if verified.providers.get(key) != Some(&parsed) {
                    return Err(locked_io());
                }
            }
            let _ = legacy.delete_credential();
            Ok(parsed
                .into_iter()
                .map(|(k, v)| (k, p::Secret::new(v)))
                .collect())
        }
        Err(keyring::Error::NoEntry) => Ok(BTreeMap::new()),
        Err(_) => Err(locked_io()),
    }
}

pub(super) fn apply_provider_secrets(
    key: &str,
    changes: &BTreeMap<String, Option<p::Secret>>,
) -> io::Result<()> {
    if changes.is_empty() {
        return Ok(());
    }
    let _guard = lock().map_err(|_| locked_io())?;
    let mut vault = read_vault().map_err(|_| locked_io())?;
    let mut migrated = false;
    let mut data = match vault.providers.get(key) {
        Some(existing) => existing.clone(),
        None => {
            let legacy = entry(LEGACY_PROVIDER_SERVICE, key).map_err(|_| locked_io())?;
            match legacy.get_password() {
                Ok(raw) => {
                    migrated = true;
                    serde_json::from_str(&Zeroizing::new(raw)).map_err(|_| locked_io())?
                }
                Err(keyring::Error::NoEntry) => BTreeMap::new(),
                Err(_) => return Err(locked_io()),
            }
        }
    };
    for (name, val) in changes {
        if let Some(v) = val {
            data.insert(name.clone(), v.expose().to_owned());
        } else {
            data.remove(name);
        }
    }
    if data.is_empty() {
        vault.providers.remove(key);
    } else {
        vault.providers.insert(key.into(), data);
    }
    write_vault(&vault).map_err(|_| locked_io())?;
    if migrated && let Ok(legacy) = entry(LEGACY_PROVIDER_SERVICE, key) {
        let _ = legacy.delete_credential();
    }
    Ok(())
}

/// Migrate a built-in bridge's legacy provider entry in the main process before
/// spawning child processes so any one-time Keychain prompts happen sequentially.
pub(super) fn migrate_provider(key: &str) {
    let _ = provider_secrets(key);
}

pub(super) fn forget(key: &str) -> Result<(), String> {
    if key.is_empty() {
        return Ok(());
    }
    let _guard = lock()?;
    let mut failed = false;
    match read_vault() {
        Ok(mut vault) => {
            let removed_bridge = vault.bridges.remove(key).is_some();
            let removed_provider = vault.providers.remove(key).is_some();
            if (removed_bridge || removed_provider) && write_vault(&vault).is_err() {
                failed = true;
            }
        }
        Err(_) => failed = true,
    }
    for service in [
        OLD_BRIDGE_SERVICE,
        LEGACY_BRIDGE_SERVICE,
        LEGACY_PROVIDER_SERVICE,
    ] {
        if !matches!(
            entry(service, key)?.delete_credential(),
            Ok(()) | Err(keyring::Error::NoEntry)
        ) {
            failed = true;
        }
    }
    if failed {
        return Err(
            "Connection removed, but the OS credential store could not delete the token.".into(),
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stores_multiple_bridges_and_providers_in_one_vault_entry() {
        let a = format!("vault-a-{}", uuid::Uuid::new_v4());
        let b = format!("vault-b-{}", uuid::Uuid::new_v4());
        set_bridge_token(&a, "tok-a").unwrap();
        set_bridge_token(&b, "tok-b").unwrap();
        let changes_a = BTreeMap::from([("token".into(), Some(p::Secret::new("prov-a")))]);
        let changes_b = BTreeMap::from([("token".into(), Some(p::Secret::new("prov-b")))]);
        apply_provider_secrets(&a, &changes_a).unwrap();
        apply_provider_secrets(&b, &changes_b).unwrap();

        assert_eq!(bridge_token(&a).unwrap().as_str(), "tok-a");
        assert_eq!(bridge_token(&b).unwrap().as_str(), "tok-b");
        assert_eq!(provider_secrets(&a).unwrap()["token"].expose(), "prov-a");
        assert_eq!(provider_secrets(&b).unwrap()["token"].expose(), "prov-b");

        // No per-bridge entries were created in legacy services.
        for key in [&a, &b] {
            for svc in [LEGACY_BRIDGE_SERVICE, LEGACY_PROVIDER_SERVICE] {
                assert!(matches!(
                    entry(svc, key).unwrap().get_password(),
                    Err(keyring::Error::NoEntry)
                ));
            }
        }

        // Forgetting one bridge leaves the other intact.
        forget(&a).unwrap();
        assert!(bridge_token(&a).is_err());
        assert!(provider_secrets(&a).unwrap().is_empty());
        assert_eq!(bridge_token(&b).unwrap().as_str(), "tok-b");
        assert_eq!(provider_secrets(&b).unwrap()["token"].expose(), "prov-b");

        forget(&b).unwrap();
        assert!(bridge_token(&b).is_err());
        assert!(provider_secrets(&b).unwrap().is_empty());
    }

    #[test]
    fn migrates_legacy_bridge_and_provider_entries_into_vault() {
        let key = format!("legacy-{}", uuid::Uuid::new_v4());
        let old_bridge = entry(LEGACY_BRIDGE_SERVICE, &key).unwrap();
        let old_provider = entry(LEGACY_PROVIDER_SERVICE, &key).unwrap();
        old_bridge.set_password("legacy-bridge-tok").unwrap();
        old_provider
            .set_password(r#"{"token":"legacy-provider-tok"}"#)
            .unwrap();

        assert_eq!(bridge_token(&key).unwrap().as_str(), "legacy-bridge-tok");
        assert!(matches!(
            old_bridge.get_password(),
            Err(keyring::Error::NoEntry)
        ));

        migrate_provider(&key);
        assert!(matches!(
            old_provider.get_password(),
            Err(keyring::Error::NoEntry)
        ));
        assert_eq!(
            provider_secrets(&key).unwrap()["token"].expose(),
            "legacy-provider-tok"
        );

        // Updating a provider secret in place works after migration.
        let update = BTreeMap::from([("token".into(), Some(p::Secret::new("rotated")))]);
        apply_provider_secrets(&key, &update).unwrap();
        assert_eq!(provider_secrets(&key).unwrap()["token"].expose(), "rotated");

        forget(&key).unwrap();
    }
}
