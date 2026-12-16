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

/// The error, never carrying a secret, and whether the store should be built again. Its
/// variant is what the keyring did, as the local API says it ([`SecretsError::failure`]):
///
/// | | Linux (Secret Service) | macOS (Keychain) |
/// | --- | --- | --- |
/// | absent | `PlatformFailure`: no provider (`Unavailable`) or D-Bus `ServiceUnknown`; `NoDefaultStore` | `NoStorageAccess`: errSecNotAvailable, errSecNoSuchKeychain; `NoDefaultStore` |
/// | refused | `NoStorageAccess` (locked, a dismissed prompt); `TooLong`, `Invalid`, `NotSupportedByStore` | `NoStorageAccess` otherwise; `PlatformFailure`: errSecUserCanceled, errSecAuthFailed, errSecInteractionNotAllowed; `TooLong`, `Invalid`, `NotSupportedByStore` |
/// | unreadable | `BadEncoding`, `BadDataFormat` | the same |
/// | failed | the rest | the rest |
///
/// No bus at all is found before the store is built ([`check_session_bus`]): absent, and
/// retried. A timeout is the registry's (no_answer).
fn describe(error: Error) -> (SecretsError, bool) {
    match error {
        Error::NoStorageAccess(e) => (
            match platform::storage(e.as_ref()) {
                Platform::Absent => SecretsError::Absent(e.to_string()),
                Platform::Refused | Platform::Failed => SecretsError::NoAccess(e.to_string()),
            },
            true,
        ),
        Error::PlatformFailure(e) => (
            match platform::failure(e.as_ref()) {
                Platform::Absent => SecretsError::Absent(e.to_string()),
                Platform::Refused => SecretsError::NoAccess(e.to_string()),
                Platform::Failed => SecretsError::Failed(e.to_string()),
            },
            true,
        ),
        Error::NoDefaultStore => (SecretsError::Absent("no keyring is available".into()), true),
        other => (
            match other {
                // These carry the item's bytes: never shown.
                Error::BadEncoding(_) | Error::BadDataFormat(..) => {
                    SecretsError::Unreadable("the item doesn't read back".into())
                }
                Error::NotSupportedByStore(what) => SecretsError::NoAccess(what),
                Error::TooLong(what, limit) => {
                    SecretsError::NoAccess(format!("{what} is longer than {limit}"))
                }
                Error::Invalid(what, why) => SecretsError::NoAccess(format!("{what}: {why}")),
                Error::Ambiguous(_) => SecretsError::Failed("more than one item matches".into()),
                Error::NoEntry => SecretsError::Failed("no such item".into()),
                Error::BadStoreFormat(what) => SecretsError::Failed(what),
                _ => SecretsError::Failed("the keyring failed".into()),
            },
            false,
        ),
    }
}

/// What a store's own error inside a keyring-core one says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Platform {
    Absent,
    Refused,
    Failed,
}

type PlatformError = dyn std::error::Error + Send + Sync;

#[cfg(not(target_os = "macos"))]
mod platform {
    use secret_service::Error as Service;

    use super::{Platform, PlatformError};

    /// `NoStorageAccess`: locked, no result, a dismissed prompt. All refusals.
    pub(super) fn storage(_: &PlatformError) -> Platform {
        Platform::Refused
    }

    /// `PlatformFailure`: no provider on the bus is absent; the rest failed.
    pub(super) fn failure(error: &PlatformError) -> Platform {
        match error.downcast_ref::<Service>() {
            Some(Service::Unavailable) => Platform::Absent,
            Some(Service::Zbus(e)) if service_unknown(e) => Platform::Absent,
            Some(Service::ZbusFdo(zbus::fdo::Error::ServiceUnknown(_))) => Platform::Absent,
            Some(Service::Locked | Service::NoResult | Service::Prompt) => Platform::Refused,
            _ => Platform::Failed,
        }
    }

    /// D-Bus answered that no one owns, or can start, the Secret Service's name.
    fn service_unknown(error: &zbus::Error) -> bool {
        match error {
            zbus::Error::FDO(e) => matches!(**e, zbus::fdo::Error::ServiceUnknown(_)),
            zbus::Error::MethodError(name, ..) => {
                name.as_str() == "org.freedesktop.DBus.Error.ServiceUnknown"
            }
            _ => false,
        }
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use security_framework::base::Error as Keychain;

    use super::{Platform, PlatformError};

    /// errSecNotAvailable, errSecNoSuchKeychain: no keychain to use.
    const ABSENT: [i32; 2] = [-25291, -25294];
    /// errSecUserCanceled (the prompt dismissed), errSecAuthFailed, errSecInteractionNotAllowed
    /// (locked, and no prompt can show).
    const REFUSED: [i32; 3] = [-128, -25293, -25308];

    fn code(error: &PlatformError) -> Option<i32> {
        error.downcast_ref::<Keychain>().map(|e| e.code())
    }

    /// `NoStorageAccess`: a missing keychain is absent; the rest refused.
    pub(super) fn storage(error: &PlatformError) -> Platform {
        match code(error) {
            Some(c) if ABSENT.contains(&c) => Platform::Absent,
            _ => Platform::Refused,
        }
    }

    /// `PlatformFailure`: what the crate leaves unsorted, a dismissed prompt among it.
    pub(super) fn failure(error: &PlatformError) -> Platform {
        match code(error) {
            Some(c) if REFUSED.contains(&c) => Platform::Refused,
            Some(c) if ABSENT.contains(&c) => Platform::Absent,
            _ => Platform::Failed,
        }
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
    use std::os::unix::process::CommandExt;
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

    /// Set in the child the test below runs under a bus of its own.
    const ABSENT_CHILD: &str = "ARMAGEDDON_TEST_KEYRING_ABSENT_CHILD";

    /// A real session bus with no Secret Service on it says absent, and at once. The bus is the
    /// test's own (`dbus-run-session` with a config that lists no service directories, so D-Bus
    /// can't start a keyring daemon against anyone's keyrings), its socket and HOME in a temp
    /// folder: the person's session and keyring are never reached. It guards the downcasts
    /// against a store's version that changes its errors.
    #[test]
    fn a_bus_with_no_secret_service_is_absent() {
        if std::env::var_os(ABSENT_CHILD).is_some() {
            let keyring = KeyringSecrets::new("armageddon-test-absent");
            let error = keyring.get("bridge/absent").unwrap_err();
            // Past the bus check: the Secret Service's own error, read through the downcast.
            assert!(matches!(error, SecretsError::Absent(_)), "{error:?}");
            assert_eq!(
                error.failure(),
                armageddon_proto::local_api::KeyringFailure::Absent,
                "{error:?}"
            );
            eprintln!("on a bus of its own: {error}");
            return;
        }
        let Some(run) = which("dbus-run-session") else {
            eprintln!("no dbus-run-session on PATH: the real bus isn't tried here");
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("session.conf");
        std::fs::write(
            &config,
            format!(
                r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>unix:dir={}</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
"#,
                dir.path().display()
            ),
        )
        .unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir(&home).unwrap();
        // A group of its own: the bus daemon and the test under it end with it.
        let mut child = std::process::Command::new(run)
            .arg(format!("--config-file={}", config.display()))
            .arg("--")
            .arg(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "keyring::tests::a_bus_with_no_secret_service_is_absent",
            ])
            .args(["--nocapture", "--test-threads=1"])
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &home)
            .env("XDG_RUNTIME_DIR", dir.path())
            .env("XDG_DATA_HOME", home.join("data"))
            .env("XDG_CONFIG_HOME", home.join("config"))
            .env(ABSENT_CHILD, "1")
            .process_group(0)
            .spawn()
            .unwrap();
        // Ends whatever of the group is left: only what this test started, by its group's id.
        let end_group = |pgid: u32| {
            let _ = std::process::Command::new("kill")
                .args(["-KILL", "--", &format!("-{pgid}")])
                .stderr(std::process::Stdio::null())
                .status();
        };
        let deadline = Instant::now() + Duration::from_secs(20);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() > deadline {
                end_group(child.id());
                let _ = child.wait();
                panic!("the keyring on a bus of its own didn't answer within 20 s");
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        end_group(child.id());
        assert!(status.success(), "the child said otherwise: {status}");
    }

    fn which(program: &str) -> Option<PathBuf> {
        std::env::split_paths(&std::env::var_os("PATH")?)
            .map(|dir| dir.join(program))
            .find(|path| path.is_file())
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

/// What each keyring error says the keyring did.
#[cfg(test)]
mod failures {
    use armageddon_proto::local_api::KeyringFailure as F;

    use super::*;

    fn said(error: Error) -> F {
        describe(error).0.failure()
    }

    fn boxed(e: impl std::error::Error + Send + Sync + 'static) -> Box<PlatformError> {
        Box::new(e)
    }

    #[test]
    fn the_stores_shared_errors() {
        assert_eq!(said(Error::NoDefaultStore), F::Absent);
        assert_eq!(said(Error::BadEncoding(vec![0xff])), F::Unreadable);
        assert_eq!(
            said(Error::BadDataFormat(vec![0xff], boxed(std::fmt::Error))),
            F::Unreadable
        );
        assert_eq!(said(Error::TooLong("user".into(), 255)), F::Refused);
        assert_eq!(
            said(Error::Invalid("service".into(), "empty".into())),
            F::Refused
        );
        assert_eq!(
            said(Error::NotSupportedByStore("attributes".into())),
            F::Refused
        );
        assert_eq!(said(Error::BadStoreFormat("odd".into())), F::Failed);
        assert_eq!(said(Error::NoEntry), F::Failed);
        // Whatever the store's own error, unknown to us: failed, not silently absent.
        assert_eq!(
            said(Error::PlatformFailure(boxed(std::fmt::Error))),
            F::Failed
        );
        // The item's bytes never reach the error.
        let (error, _) = describe(Error::BadEncoding(b"armb_secret".to_vec()));
        assert!(!error.to_string().contains("armb_secret"), "{error}");
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn the_secret_service_s_errors() {
        use secret_service::Error as S;
        let fdo = || zbus::fdo::Error::ServiceUnknown("org.freedesktop.secrets".into());
        assert_eq!(
            said(Error::PlatformFailure(boxed(S::Unavailable))),
            F::Absent
        );
        assert_eq!(
            said(Error::PlatformFailure(boxed(S::ZbusFdo(fdo())))),
            F::Absent
        );
        assert_eq!(
            said(Error::PlatformFailure(boxed(S::Zbus(zbus::Error::FDO(
                Box::new(fdo())
            ))))),
            F::Absent
        );
        assert_eq!(said(Error::NoStorageAccess(boxed(S::Locked))), F::Refused);
        assert_eq!(said(Error::NoStorageAccess(boxed(S::Prompt))), F::Refused);
        assert_eq!(
            said(Error::PlatformFailure(boxed(S::Crypto("bad")))),
            F::Failed
        );
        assert_eq!(
            said(Error::PlatformFailure(boxed(S::PromptDisconnected))),
            F::Failed
        );
        // Another D-Bus error is no keyring absent.
        assert_eq!(
            said(Error::PlatformFailure(boxed(S::ZbusFdo(
                zbus::fdo::Error::AccessDenied("no".into())
            )))),
            F::Failed
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_keychain_s_errors() {
        use security_framework::base::Error as K;
        let storage = |code| said(Error::NoStorageAccess(boxed(K::from_code(code))));
        let platform = |code| said(Error::PlatformFailure(boxed(K::from_code(code))));
        assert_eq!(storage(-25291), F::Absent, "errSecNotAvailable");
        assert_eq!(storage(-25294), F::Absent, "errSecNoSuchKeychain");
        assert_eq!(storage(-61), F::Refused, "wrPermErr");
        assert_eq!(storage(-25292), F::Refused, "errSecReadOnly");
        assert_eq!(platform(-128), F::Refused, "errSecUserCanceled");
        assert_eq!(platform(-25293), F::Refused, "errSecAuthFailed");
        assert_eq!(platform(-25308), F::Refused, "errSecInteractionNotAllowed");
        assert_eq!(platform(-34018), F::Failed, "errSecMissingEntitlement");
    }
}
