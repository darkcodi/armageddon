//! The OS keyring as the daemon's [`Secrets`]: Secret Service over D-Bus (zbus, pure Rust, no
//! libdbus or OpenSSL) on Linux, the Keychain on macOS (plan §3.7, the S4 answer).
//!
//! The store is built when it's first needed and built again after a failure. One built before
//! the session bus was up, or before the keyring was unlocked, would otherwise fail until the
//! daemon restarted. Every call blocks (an unlock dialog waits for the person), so the registry
//! makes them from a blocking thread under a timeout.

use std::sync::{Arc, Mutex, PoisonError};

use armageddon_core::secrets::{Secrets, SecretsError};
use keyring_core::{CredentialStore, Entry, Error};

/// The keyring service the daemon's items live under, unless configured otherwise.
pub const DEFAULT_SERVICE: &str = "armageddon";

type Build = dyn Fn() -> Result<Arc<CredentialStore>, SecretsError> + Send + Sync;

pub struct KeyringSecrets {
    service: String,
    build: Box<Build>,
    store: Mutex<Option<Arc<CredentialStore>>>,
}

impl KeyringSecrets {
    pub fn new(service: impl Into<String>) -> Self {
        Self::with_builder(service, || {
            check_session_bus()?;
            build_store().map_err(|e| describe(e).0)
        })
    }

    fn with_builder(
        service: impl Into<String>,
        build: impl Fn() -> Result<Arc<CredentialStore>, SecretsError> + Send + Sync + 'static,
    ) -> Self {
        Self {
            service: service.into(),
            build: Box::new(build),
            store: Mutex::new(None),
        }
    }

    fn entry(&self, user: &str) -> Result<Entry, SecretsError> {
        let store = match self.cached() {
            Some(store) => store,
            None => {
                // Built outside the lock: building connects, and a connect that never returns
                // mustn't keep another bridge's call from starting. Callers that race may each
                // build one; the first kept is the one everyone uses.
                let built = (self.build)()?;
                self.store
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .get_or_insert(built)
                    .clone()
            }
        };
        store
            .build(&self.service, user, None)
            .map_err(|e| self.failed(e))
    }

    fn cached(&self) -> Option<Arc<CredentialStore>> {
        self.store
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The error, and the store dropped when the failure may be the store's own (no bus yet,
    /// locked), so the next call builds it again.
    fn failed(&self, error: Error) -> SecretsError {
        let (error, rebuild) = describe(error);
        if rebuild {
            *self.store.lock().unwrap_or_else(PoisonError::into_inner) = None;
        }
        error
    }
}

/// The error, never carrying a secret, and whether the store should be built again.
fn describe(error: Error) -> (SecretsError, bool) {
    match error {
        Error::NoStorageAccess(e) => (SecretsError::NoAccess(e.to_string()), true),
        Error::PlatformFailure(e) => (SecretsError::Failed(e.to_string()), true),
        Error::NoDefaultStore => (SecretsError::Failed("no keyring is available".into()), true),
        other => (
            match other {
                // These carry the item's bytes: never shown.
                Error::BadEncoding(_) | Error::BadDataFormat(..) => {
                    SecretsError::Failed("the item doesn't read back".into())
                }
                Error::Ambiguous(_) => SecretsError::Failed("more than one item matches".into()),
                Error::NoEntry => SecretsError::Failed("no such item".into()),
                Error::BadStoreFormat(what) | Error::NotSupportedByStore(what) => {
                    SecretsError::Failed(what)
                }
                Error::TooLong(what, limit) => {
                    SecretsError::Failed(format!("{what} is longer than {limit}"))
                }
                Error::Invalid(what, why) => SecretsError::Failed(format!("{what}: {why}")),
                _ => SecretsError::Failed("the keyring failed".into()),
            },
            false,
        ),
    }
}

impl Secrets for KeyringSecrets {
    fn get(&self, user: &str) -> Result<Option<String>, SecretsError> {
        match self.entry(user)?.get_password() {
            Ok(secret) => Ok(Some(secret)),
            Err(Error::NoEntry) => Ok(None),
            Err(e) => Err(self.failed(e)),
        }
    }

    fn set(&self, user: &str, secret: &str) -> Result<(), SecretsError> {
        self.entry(user)?
            .set_password(secret)
            .map_err(|e| self.failed(e))
    }

    fn delete(&self, user: &str) -> Result<(), SecretsError> {
        match self.entry(user)?.delete_credential() {
            Ok(()) | Err(Error::NoEntry) => Ok(()),
            Err(e) => Err(self.failed(e)),
        }
    }
}

#[cfg(target_os = "macos")]
fn build_store() -> keyring_core::Result<Arc<CredentialStore>> {
    let store: Arc<CredentialStore> = apple_native_keyring_store::keychain::Store::new()?;
    Ok(store)
}

#[cfg(not(target_os = "macos"))]
fn build_store() -> keyring_core::Result<Arc<CredentialStore>> {
    let store: Arc<CredentialStore> = zbus_secret_service_keyring_store::Store::new()?;
    Ok(store)
}

/// Whether the session bus answers a plain connect. zbus 5.19 never returns when it can't
/// connect (a missing socket, a stale one, an explicit address to nowhere: all measured), so
/// this is checked first, and a bus that isn't there fails at once.
#[cfg(not(target_os = "macos"))]
fn check_session_bus() -> Result<(), SecretsError> {
    let socket = bus_socket(
        std::env::var("DBUS_SESSION_BUS_ADDRESS").ok().as_deref(),
        std::env::var_os("XDG_RUNTIME_DIR").as_deref(),
    );
    match socket {
        Some(path) => check_socket(&path),
        // Another kind of address, or none to find: zbus tries it.
        None => Ok(()),
    }
}

#[cfg(not(target_os = "macos"))]
fn check_socket(path: &std::path::Path) -> Result<(), SecretsError> {
    std::os::unix::net::UnixStream::connect(path)
        .map(drop)
        .map_err(|e| {
            SecretsError::Unavailable(format!("no session bus at {}: {e}", path.display()))
        })
}

/// The socket zbus would connect to, as zbus finds it: the address's first `unix:path=`, or
/// `$XDG_RUNTIME_DIR/bus` when there is no address. `None` when it is something else.
#[cfg(not(target_os = "macos"))]
fn bus_socket(
    address: Option<&str>,
    runtime_dir: Option<&std::ffi::OsStr>,
) -> Option<std::path::PathBuf> {
    match address {
        Some(address) => {
            let first = address.split(';').next()?;
            let params = first.strip_prefix("unix:")?;
            let path = params.split(',').find_map(|kv| kv.strip_prefix("path="))?;
            // An escaped path is left to zbus.
            (!path.contains('%')).then(|| path.into())
        }
        None => Some(std::path::Path::new(runtime_dir?).join("bus")),
    }
}

#[cfg(target_os = "macos")]
fn check_session_bus() -> Result<(), SecretsError> {
    Ok(())
}

#[cfg(all(test, not(target_os = "macos")))]
mod tests {
    use std::ffi::OsStr;
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    use super::*;

    /// A built store that waits for the gate: a connect that hangs.
    #[test]
    fn a_build_that_hangs_holds_up_no_other_call_and_the_first_store_kept_is_used() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::{Condvar, mpsc};

        struct Gate {
            open: Mutex<bool>,
            opened: Condvar,
            builds: AtomicUsize,
        }
        let gate = Arc::new(Gate {
            open: Mutex::new(false),
            opened: Condvar::new(),
            builds: AtomicUsize::new(0),
        });
        let keyring = Arc::new(KeyringSecrets::with_builder("armageddon-test", {
            let gate = gate.clone();
            move || {
                // The first build hangs until the gate opens.
                if gate.builds.fetch_add(1, Ordering::SeqCst) == 0 {
                    let mut open = gate.open.lock().unwrap();
                    while !*open {
                        open = gate.opened.wait(open).unwrap();
                    }
                }
                let store: Arc<CredentialStore> = keyring_core::mock::Store::new().unwrap();
                Ok(store)
            }
        }));

        let (hung_tx, hung_rx) = mpsc::channel();
        let hung = std::thread::spawn({
            let keyring = keyring.clone();
            move || hung_tx.send(keyring.get("bridge/b")).unwrap()
        });
        while gate.builds.load(Ordering::SeqCst) == 0 {
            std::thread::yield_now();
        }
        // Another bridge's call starts, and ends, while the first build hangs.
        let t = Instant::now();
        keyring.set("bridge/b", "kept").unwrap();
        assert!(t.elapsed() < Duration::from_secs(1));
        assert!(
            hung_rx.try_recv().is_err(),
            "the first call is still building"
        );

        *gate.open.lock().unwrap() = true;
        gate.opened.notify_all();
        // The late build was dropped: the hung call, and every call after, uses the store kept
        // first, which holds b.
        assert_eq!(hung_rx.recv().unwrap().unwrap().as_deref(), Some("kept"));
        hung.join().unwrap();
        assert_eq!(keyring.get("bridge/b").unwrap().as_deref(), Some("kept"));
        assert_eq!(gate.builds.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn the_bus_socket_is_found_as_zbus_finds_it() {
        let run = Some(OsStr::new("/run/user/1000"));
        let cases: [(Option<&str>, Option<PathBuf>); 6] = [
            (None, Some("/run/user/1000/bus".into())),
            (Some("unix:path=/a/bus"), Some("/a/bus".into())),
            (
                Some("unix:guid=x,path=/a/bus;tcp:host=h"),
                Some("/a/bus".into()),
            ),
            (Some("unix:abstract=/a"), None),
            (Some("tcp:host=localhost,port=1"), None),
            (Some("unix:path=/a%20b/bus"), None),
        ];
        for (address, socket) in cases {
            assert_eq!(bus_socket(address, run), socket, "{address:?}");
        }
        assert_eq!(bus_socket(None, None), None);
    }

    #[test]
    fn a_bus_that_isnt_there_fails_at_once_as_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        // Missing, and stale: a socket file nobody listens on.
        let stale = dir.path().join("stale");
        drop(std::os::unix::net::UnixListener::bind(&stale).unwrap());
        for path in [dir.path().join("missing"), stale] {
            let t = Instant::now();
            let error = check_socket(&path).unwrap_err();
            assert!(matches!(error, SecretsError::Unavailable(_)), "{error:?}");
            assert!(t.elapsed() < Duration::from_secs(1));
        }
        let live = dir.path().join("live");
        let _listener = std::os::unix::net::UnixListener::bind(&live).unwrap();
        assert_eq!(check_socket(&live), Ok(()));
    }
}
