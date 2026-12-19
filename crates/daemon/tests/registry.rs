//! The bridge registry against a real store on disk, real bridge processes, and secrets in
//! memory (never the person's keyring).

// Test helpers state what they expect with unwrap and panic, as tests do; clippy.toml's test
// allowance covers #[test] functions only, not the helpers beside them.
#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

#[path = "registry/keyring_proof.rs"]
mod keyring_proof;

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use armageddon_core::bridge_run::backoff::Backoff;
use armageddon_core::clock::SystemClock;
use armageddon_core::secrets::{BridgeSecrets, MemorySecrets, Secrets, SecretsError};
use armageddon_core::store::{Mode, Store};
use armageddon_core::token::Token;
use armageddon_proto::{BridgeId, Event, PerItem};
use armageddond::ingest::StatusBoard;
use armageddond::links::{Links, LinksConfig};
use armageddond::registry::{
    BridgeError, Changed, Lookup, NewBridge, NewMode, NewVar, Paths, Registry, RegistryConfig,
    RegistryError,
};
use armageddond::store::{StoreHandle, StoreThread};
use armageddond::supervisor::{RunState, Supervisor, SupervisorConfig, Timing};
use armageddond::timer::SystemTimer;
use sha2::{Digest as _, Sha256};

const SECRET: &str = "hunter2-confluence-api-key";

fn id(s: &str) -> BridgeId {
    BridgeId::try_from(s).unwrap()
}

/// The daemon's parts over one data folder.
struct Daemon {
    registry: Arc<Registry>,
    sup: Arc<Supervisor>,
    store: StoreHandle,
    thread: StoreThread,
}

async fn open(data: &Path, secrets: Arc<dyn Secrets>, timeout: Duration) -> Daemon {
    open_with(data, secrets, timeout, SECOND).await
}

async fn open_with(
    data: &Path,
    secrets: Arc<dyn Secrets>,
    timeout: Duration,
    retry: Duration,
) -> Daemon {
    open_full(data, secrets, timeout, retry, Lookup::from_env()).await
}

async fn open_full(
    data: &Path,
    secrets: Arc<dyn Secrets>,
    timeout: Duration,
    retry: Duration,
    lookup: Lookup,
) -> Daemon {
    let paths = Paths {
        data_dir: data.to_owned(),
        daemon_url: "http://127.0.0.1:47998".into(),
    };
    let store = Store::open(&paths.database()).unwrap();
    let (thread, handle) = StoreThread::spawn(store, 64).unwrap();
    let sup = Arc::new(Supervisor::new(SupervisorConfig {
        daemon_url: paths.daemon_url.clone(),
        state_root: paths.state_root(),
        records: paths.data_dir.join("run/groups"),
        inherited_env: vec![("PATH".into(), "/usr/bin:/bin".into())],
        timing: Timing {
            grace: Duration::from_millis(300),
            backoff: Backoff::new(
                Duration::from_millis(20),
                Duration::from_millis(160),
                Duration::from_millis(500),
            ),
        },
        clock: Arc::new(SystemClock),
        changes: Arc::new(armageddond::changes::Changes::new()),
    }));
    let links = Links::new(
        LinksConfig::default(),
        Arc::new(SystemTimer),
        handle.clone(),
        Arc::new(StatusBoard::new()),
        sup.clone(),
    );
    let registry = Registry::load(
        RegistryConfig {
            paths,
            keyring_timeout: timeout,
            interactive_timeout: timeout,
            keyring_retry: retry,
            clock: Arc::new(SystemClock),
            lookup,
            // No executor here: what the registry's jobs return waits in it.
            carrier: Arc::default(),
        },
        handle.clone(),
        secrets,
        sup.clone(),
        links,
    )
    .await
    .unwrap();
    Daemon {
        registry,
        sup,
        store: handle,
        thread,
    }
}

impl Daemon {
    /// Stops every bridge and closes the store.
    async fn close(self) {
        self.sup.shutdown().await;
        drop(self.registry);
        drop(self.store);
        let thread = self.thread;
        tokio::task::spawn_blocking(move || thread.join())
            .await
            .unwrap();
    }
}

const SECOND: Duration = Duration::from_secs(1);

/// Writes the hash of its token and its secret variable into its state folder, then waits.
const RECORDER: &str = r#"d="$ARMAGEDDON_STATE_DIR"
printf %s "$ARMAGEDDON_TOKEN" | { sha256sum 2>/dev/null || shasum -a 256; } | cut -d' ' -f1 > "$d/t"
printf %s "$CONFLUENCE_TOKEN" > "$d/s"
mv "$d/t" "$d/token.sha256"
exec sleep 1000"#;

fn command(bridge: &str) -> NewBridge {
    NewBridge {
        id: Some(bridge.into()),
        enabled: true,
        name: "Confluence".into(),
        mode: NewMode::Command {
            // A bare name, found on the daemon's PATH.
            program: "sh".into(),
            args: vec!["-c".into(), RECORDER.into()],
            cwd: None,
            env: vec![
                NewVar {
                    name: "CONFLUENCE_USER".into(),
                    value: Some("zed@acme.dev".into()),
                    secret: false,
                },
                NewVar {
                    name: "CONFLUENCE_TOKEN".into(),
                    value: Some(SECRET.into()),
                    secret: true,
                },
            ],
        },
    }
}

fn url(bridge: &str) -> NewBridge {
    NewBridge {
        id: Some(bridge.into()),
        enabled: true,
        name: "GitLab".into(),
        mode: NewMode::Url {
            url: "http://127.0.0.1:47900".into(),
        },
    }
}

fn slot(data: &Path, bridge: &str) -> Option<String> {
    let db = rusqlite::Connection::open_with_flags(
        data.join("armageddon.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    armageddon_core::store::keyring_user(&db, &id(bridge)).unwrap()
}

fn user(data: &Path, bridge: &str) -> String {
    slot(data, bridge).unwrap()
}

fn item(data: &Path, secrets: &MemorySecrets, bridge: &str) -> Option<BridgeSecrets> {
    secrets
        .get(&slot(data, bridge)?)
        .unwrap()
        .map(|json| BridgeSecrets::from_json(&json).unwrap())
}

fn sha256(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Waits for `path` to hold `want`.
async fn file_holds(path: &Path, want: &str) {
    let deadline = Instant::now() + 10 * SECOND;
    loop {
        let got = std::fs::read_to_string(path).unwrap_or_default();
        if got.trim() == want {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{} holds {got:?}, not {want:?}",
            path.display()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn running(sup: &Supervisor, bridge: &str) -> bool {
    matches!(sup.status(&id(bridge)), Some(RunState::Running { .. }))
}

async fn until_running(sup: &Supervisor, bridge: &str) {
    let deadline = Instant::now() + 10 * SECOND;
    while !running(sup, bridge) {
        assert!(
            Instant::now() < deadline,
            "{bridge}: {:?}",
            sup.status(&id(bridge))
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn contains(haystack: &[u8], needle: &str) -> bool {
    haystack
        .windows(needle.len())
        .any(|w| w == needle.as_bytes())
}

/// The database file and its WAL, as bytes.
fn database_bytes(data: &Path) -> Vec<u8> {
    let mut bytes = std::fs::read(data.join("armageddon.db")).unwrap();
    bytes.extend(std::fs::read(data.join("armageddon.db-wal")).unwrap_or_default());
    bytes
}

// Register ------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn a_registered_bridge_has_a_token_in_the_keyring_and_nowhere_in_the_database() {
    let data = tempfile::tempdir().unwrap();
    let secrets = Arc::new(MemorySecrets::new());
    let d = open(data.path(), secrets.clone(), SECOND).await;
    let bridge = d.registry.register(command("confluence")).await.unwrap();
    assert_eq!(bridge.error, None);

    let Mode::Command(spec) = &bridge.registration.mode else {
        panic!("{bridge:?}")
    };
    assert_eq!(spec.program, "sh", "as entered");
    assert!(
        spec.path.starts_with('/') && spec.path.ends_with("/sh"),
        "{}",
        spec.path
    );
    assert_eq!(secrets.users(), [user(data.path(), "confluence")]);
    let item = item(data.path(), &secrets, "confluence").unwrap();
    let token = item.token.expose().to_owned();
    assert_eq!(Token::parse(&token).unwrap(), item.token);
    assert_eq!(item.env["CONFLUENCE_TOKEN"].expose(), SECRET);
    assert_eq!(d.registry.resolve(&token), Some(id("confluence")));
    assert_eq!(d.registry.resolve("armb_nottherealtoken"), None);

    // The process got both.
    let state = data.path().join("bridges/confluence");
    file_holds(&state.join("token.sha256"), &sha256(&token)).await;
    file_holds(&state.join("s"), SECRET).await;

    // Neither is in the database: not in the file and its WAL while open, nor in the file
    // once closed (which checkpoints the WAL into it).
    let bytes = database_bytes(data.path());
    assert!(
        contains(&bytes, "zed@acme.dev"),
        "the search reads the file"
    );
    assert!(!contains(&bytes, &token) && !contains(&bytes, token.get(5..).unwrap()));
    assert!(!contains(&bytes, SECRET));
    d.close().await;
    let bytes = database_bytes(data.path());
    assert!(contains(&bytes, "zed@acme.dev"));
    assert!(!contains(&bytes, &token) && !contains(&bytes, token.get(5..).unwrap()));
    assert!(!contains(&bytes, SECRET));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_registration_leaves_nothing_behind() {
    let data = tempfile::tempdir().unwrap();
    let secrets = Arc::new(MemorySecrets::new());
    let d = open(data.path(), secrets.clone(), SECOND).await;
    d.registry.register(url("gitlab")).await.unwrap();

    let with = |f: &dyn Fn(&mut NewBridge)| {
        let mut b = command("confluence");
        f(&mut b);
        b
    };
    let var = |name: &str| NewVar {
        name: name.into(),
        value: Some("x".into()),
        secret: false,
    };
    let program = |p: &str| {
        let p = p.to_owned();
        move |b: &mut NewBridge| {
            if let NewMode::Command { program, .. } = &mut b.mode {
                *program = p.clone();
            }
        }
    };
    let env = |vars: Vec<NewVar>| {
        move |b: &mut NewBridge| {
            if let NewMode::Command { env, .. } = &mut b.mode {
                env.extend(vars.clone());
            }
        }
    };
    let cases: Vec<(NewBridge, &str)> = vec![
        (with(&|b| b.id = Some("Confluence".into())), "id"),
        (with(&|b| b.id = Some("../etc".into())), "id"),
        (with(&|b| b.id = Some(String::new())), "id"),
        (with(&|b| b.name = "  ".into()), "name"),
        (with(&program("bin/bridge")), "mode.program"),
        (with(&program("no-such-bridge-anywhere")), "mode.program"),
        (with(&program("")), "mode.program"),
        (
            with(&|b| {
                if let NewMode::Command { args, .. } = &mut b.mode {
                    args.push("a\0b".into());
                }
            }),
            "mode.args[2]",
        ),
        (
            with(&|b| {
                if let NewMode::Command { cwd, .. } = &mut b.mode {
                    *cwd = Some("relative/folder".into());
                }
            }),
            "mode.cwd",
        ),
        (
            with(&env(vec![var("ARMAGEDDON_TOKEN")])),
            "mode.env[2].name",
        ),
        (with(&env(vec![var("CONFLUENCE_USER")])), "mode.env[2].name"),
        (with(&env(vec![var("A=B")])), "mode.env[2].name"),
        (
            with(&env(vec![NewVar {
                name: "KEPT".into(),
                value: None,
                secret: true,
            }])),
            "mode.env[2].value",
        ),
        (
            NewBridge {
                mode: NewMode::Url {
                    url: "http://example.com:47900".into(),
                },
                ..url("elsewhere")
            },
            "mode.base_url",
        ),
    ];
    for (bridge, want) in cases {
        match d.registry.register(bridge.clone()).await.unwrap_err() {
            RegistryError::Invalid { path, .. } => assert_eq!(path, want, "{bridge:?}"),
            other => panic!("{bridge:?}: {other:?}"),
        }
    }
    let taken = d.registry.register(url("gitlab")).await.unwrap_err();
    assert!(matches!(taken, RegistryError::Exists(_)), "{taken:?}");
    let missing = d
        .registry
        .register(with(&program("no-such-bridge-anywhere")))
        .await
        .unwrap_err();
    assert!(
        missing.to_string().contains("give the full path"),
        "{missing}"
    );

    // A row the registry doesn't know of makes the insert fail, before the keyring write: no
    // keyring item is made.
    let mut ghost = d.store.call(|s| s.bridges()).await.unwrap().remove(0);
    ghost.id = id("ghost");
    d.store
        .call(move |s| s.insert_bridge(&ghost))
        .await
        .unwrap();
    let got = d.registry.register(url("ghost")).await.unwrap_err();
    assert!(matches!(got, RegistryError::Changed), "{got:?}");

    assert_eq!(secrets.users(), [user(data.path(), "gitlab")]);
    let rows = d.store.call(|s| s.bridges()).await.unwrap();
    let ids: Vec<_> = rows.iter().map(|r| r.id.to_string()).collect();
    assert_eq!(ids, ["ghost", "gitlab"]);
    assert!(!data.path().join("bridges/confluence").exists());
    d.close().await;
}

// Regenerate ----------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn regenerating_refuses_the_old_token_at_once_and_restarts_with_the_new() {
    let data = tempfile::tempdir().unwrap();
    let secrets = Arc::new(MemorySecrets::new());
    let d = open(data.path(), secrets.clone(), SECOND).await;
    d.registry.register(command("confluence")).await.unwrap();
    let old = item(data.path(), &secrets, "confluence").unwrap().token;
    let state = data.path().join("bridges/confluence");
    file_holds(&state.join("token.sha256"), &sha256(old.expose())).await;

    assert_eq!(
        d.registry.regenerate(&id("confluence")).await.unwrap(),
        None
    );
    let new = item(data.path(), &secrets, "confluence").unwrap();
    assert_ne!(new.token, old);
    assert_eq!(d.registry.resolve(old.expose()), None);
    assert_eq!(
        d.registry.resolve(new.token.expose()),
        Some(id("confluence"))
    );
    assert_eq!(new.env["CONFLUENCE_TOKEN"].expose(), SECRET);

    // The bridge runs again, with the new token and its secret.
    file_holds(&state.join("token.sha256"), &sha256(new.token.expose())).await;
    file_holds(&state.join("s"), SECRET).await;
    until_running(&d.sup, "confluence").await;
    d.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_url_bridge_gets_its_new_token_and_only_url_bridges_reveal_theirs() {
    let data = tempfile::tempdir().unwrap();
    let secrets = Arc::new(MemorySecrets::new());
    let d = open(data.path(), secrets.clone(), SECOND).await;
    d.registry.register(url("gitlab")).await.unwrap();
    d.registry.register(command("confluence")).await.unwrap();
    let shown = d.registry.token(&id("gitlab")).await.unwrap();
    assert_eq!(shown, item(data.path(), &secrets, "gitlab").unwrap().token);
    assert!(matches!(
        d.registry.token(&id("confluence")).await,
        Err(RegistryError::NotRevealed(_))
    ));

    let new = d.registry.regenerate(&id("gitlab")).await.unwrap().unwrap();
    assert_eq!(d.registry.resolve(shown.expose()), None);
    assert_eq!(d.registry.resolve(new.expose()), Some(id("gitlab")));
    assert_eq!(d.registry.token(&id("gitlab")).await.unwrap(), new);
    d.close().await;
}

// Enable ----------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn set_enabled_stops_and_starts_a_command_bridge() {
    let data = tempfile::tempdir().unwrap();
    let secrets = Arc::new(MemorySecrets::new());
    let d = open(data.path(), secrets.clone(), SECOND).await;
    d.registry.register(command("confluence")).await.unwrap();
    until_running(&d.sup, "confluence").await;
    let token = item(data.path(), &secrets, "confluence").unwrap().token;

    d.registry
        .set_enabled(&id("confluence"), false)
        .await
        .unwrap();
    assert_eq!(d.sup.status(&id("confluence")), Some(RunState::Stopped));
    let rows = d.store.call(|s| s.bridges()).await.unwrap();
    assert!(!rows[0].enabled);
    assert!(
        !d.registry
            .get(&id("confluence"))
            .unwrap()
            .registration
            .enabled
    );
    // A disabled bridge keeps its token: M2-ingest answers it 503.
    assert_eq!(d.registry.resolve(token.expose()), Some(id("confluence")));

    d.registry
        .set_enabled(&id("confluence"), true)
        .await
        .unwrap();
    until_running(&d.sup, "confluence").await;
    assert!(d.store.call(|s| s.bridges()).await.unwrap()[0].enabled);
    d.close().await;
}

// Remove ----------------------------------------------------------------------------------

fn message(n: u32) -> PerItem<Event> {
    serde_json::from_value(serde_json::json!({
        "id": format!("confluence:page:{n}"), "kind": "ticket.updated",
        "occurred_at": "2026-12-15T10:00:00Z", "scope": "space:ENG",
        "subject": format!("confluence:page:{n}"), "text": "Release notes"
    }))
    .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn removing_stops_and_forgets_the_bridge_but_keeps_its_events() {
    let data = tempfile::tempdir().unwrap();
    let secrets = Arc::new(MemorySecrets::new());
    let d = open(data.path(), secrets.clone(), SECOND).await;
    d.registry.register(command("confluence")).await.unwrap();
    until_running(&d.sup, "confluence").await;
    let token = item(data.path(), &secrets, "confluence").unwrap().token;
    let got = d
        .store
        .call(|s| s.ingest_events(&id("confluence"), &[message(1)], jiff::Timestamp::now()))
        .await
        .unwrap()
        .0;
    assert_eq!(got.accepted, 1);

    d.registry.remove(&id("confluence")).await.unwrap();
    assert_eq!(d.sup.status(&id("confluence")), None);
    assert!(secrets.users().is_empty());
    assert!(d.store.call(|s| s.bridges()).await.unwrap().is_empty());
    assert!(d.registry.list().is_empty());
    assert_eq!(d.registry.resolve(token.expose()), None);
    assert!(!data.path().join("bridges/confluence").exists());
    let kept = d
        .store
        .call(|s| s.event(&id("confluence"), &"confluence:page:1".try_into().unwrap()))
        .await
        .unwrap();
    assert!(kept.is_some());
    assert!(matches!(
        d.registry.remove(&id("confluence")).await,
        Err(RegistryError::Unknown(_))
    ));
    d.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_symlink_planted_as_the_state_folder_is_unlinked_not_followed() {
    let data = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    std::fs::write(elsewhere.path().join("precious"), "keep me").unwrap();
    let secrets = Arc::new(MemorySecrets::new());
    let d = open(data.path(), secrets.clone(), SECOND).await;
    d.registry.register(url("gitlab")).await.unwrap();
    d.registry.register(url("jira")).await.unwrap();
    std::fs::create_dir_all(data.path().join("bridges")).unwrap();
    let link = data.path().join("bridges/gitlab");
    std::os::unix::fs::symlink(elsewhere.path(), &link).unwrap();
    // A dangling one: following it finds nothing, but the link is there.
    let dangling = data.path().join("bridges/jira");
    std::os::unix::fs::symlink(elsewhere.path().join("nothing"), &dangling).unwrap();

    d.registry.remove(&id("gitlab")).await.unwrap();
    d.registry.remove(&id("jira")).await.unwrap();
    for link in [&link, &dangling] {
        assert!(
            std::fs::symlink_metadata(link).is_err(),
            "{} is gone",
            link.display()
        );
    }
    assert_eq!(
        std::fs::read_to_string(elsewhere.path().join("precious")).unwrap(),
        "keep me"
    );
    d.close().await;
}

fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_state_folder_its_bridge_made_read_only_is_removed_all_the_same() {
    let data = tempfile::tempdir().unwrap();
    let secrets = Arc::new(MemorySecrets::new());
    let d = open(data.path(), secrets.clone(), SECOND).await;
    d.registry.register(command("confluence")).await.unwrap();
    until_running(&d.sup, "confluence").await;
    // As Go's module cache leaves them: read-only, deep down, with files in them.
    let state = data.path().join("bridges/confluence");
    let cache = state.join("cache");
    let deeper = cache.join("mod/pkg");
    std::fs::create_dir_all(&deeper).unwrap();
    std::fs::write(cache.join("file"), "x").unwrap();
    std::fs::write(deeper.join("file"), "x").unwrap();
    for folder in [&deeper, &cache.join("mod"), &cache] {
        set_mode(folder, 0o500);
    }
    // Write-only: not even listable.
    std::fs::create_dir(state.join("drop")).unwrap();
    std::fs::write(state.join("drop/file"), "x").unwrap();
    set_mode(&state.join("drop"), 0o300);
    // A link to a read-only folder elsewhere: unlinked, and its target left as it was.
    let elsewhere = tempfile::tempdir().unwrap();
    let inner = elsewhere.path().join("inner");
    std::fs::create_dir(&inner).unwrap();
    std::os::unix::fs::symlink(elsewhere.path(), state.join("link")).unwrap();
    set_mode(&inner, 0o500);
    set_mode(elsewhere.path(), 0o500);

    d.registry.remove(&id("confluence")).await.unwrap();
    let modes = [elsewhere.path(), inner.as_path()].map(|p| {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(p).unwrap().permissions().mode() & 0o777
    });
    set_mode(elsewhere.path(), 0o700);
    set_mode(&inner, 0o700);
    assert_eq!(modes, [0o500, 0o500], "the link was followed");
    assert!(!state.exists());
    assert!(d.registry.get(&id("confluence")).is_none());
    assert!(d.store.call(|s| s.bridges()).await.unwrap().is_empty());
    d.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_state_folder_that_wont_go_keeps_the_row_until_it_does() {
    let data = tempfile::tempdir().unwrap();
    let memory = Arc::new(MemorySecrets::new());
    let d = open(data.path(), memory.clone(), SECOND).await;
    let token = d
        .registry
        .register(command("confluence"))
        .await
        .map(|_| item(data.path(), &memory, "confluence").unwrap().token)
        .unwrap();
    until_running(&d.sup, "confluence").await;
    let root = data.path().join("bridges");
    let state = root.join("confluence");
    std::fs::write(state.join("from-the-bridge"), "x").unwrap();
    // Even its parent is read-only: nothing in the folder can help.
    set_mode(&root, 0o500);

    let got = d.registry.remove(&id("confluence")).await;
    let stuck = d.registry.get(&id("confluence"));
    let rows = d.store.call(|s| s.bridges()).await.unwrap();
    let folder_stays = state.exists();
    set_mode(&root, 0o700);

    assert!(matches!(got, Err(RegistryError::StateDir(_))), "{got:?}");
    let stuck = stuck.unwrap();
    assert!(stuck.registration.removing);
    assert_eq!(stuck.error.unwrap().code(), "removal_unfinished");
    assert_eq!(rows.len(), 1);
    assert!(rows[0].removing);
    assert!(folder_stays);
    assert_eq!(memory.users(), Vec::<String>::new());
    assert_eq!(d.registry.resolve(token.expose()), None);
    assert_eq!(d.sup.status(&id("confluence")), None);
    d.close().await;

    // The next start finishes it: nothing of the bridge is left to be found again.
    let d = open(data.path(), memory.clone(), SECOND).await;
    assert!(!state.exists());
    assert!(d.registry.get(&id("confluence")).is_none());
    assert!(d.store.call(|s| s.bridges()).await.unwrap().is_empty());
    d.registry.register(command("confluence")).await.unwrap();
    until_running(&d.sup, "confluence").await;
    assert!(!state.join("from-the-bridge").exists());
    d.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bridge_registered_again_starts_with_no_hello() {
    let data = tempfile::tempdir().unwrap();
    let secrets = Arc::new(MemorySecrets::new());
    let d = open(data.path(), secrets.clone(), SECOND).await;
    d.registry.register(url("gitlab")).await.unwrap();
    let hello: armageddon_proto::Hello = serde_json::from_value(serde_json::json!({
        "protocol": "1.0", "bridge": {"name": "G", "version": "1"},
        "base_url": "http://127.0.0.1:47900", "system": "gitlab", "state": "ok",
        "scopes": [{"id": "mrs", "label": "MRs", "kind": "project", "interval_seconds": 300}],
        "event_kinds": [], "action_kinds": [{"kind": "test.echo", "label": "T", "preconditions": []}],
        "request_kinds": [{"kind": "test.ping"}]
    }))
    .unwrap();
    d.store
        .call(move |s| s.set_hello(&id("gitlab"), &hello, jiff::Timestamp::now()))
        .await
        .unwrap();
    d.registry.remove(&id("gitlab")).await.unwrap();
    d.registry.register(url("gitlab")).await.unwrap();
    let scopes = d
        .store
        .call(|s| s.coverage_all(&id("gitlab"), jiff::Timestamp::now()))
        .await
        .unwrap();
    assert!(scopes.is_empty());
    d.close().await;
}

/// Memory secrets whose delete can be made to fail.
struct Flaky {
    inner: MemorySecrets,
    fail_delete: AtomicBool,
}

impl Secrets for Flaky {
    fn get(&self, user: &str) -> Result<Option<String>, SecretsError> {
        self.inner.get(user)
    }
    fn set(&self, user: &str, secret: &str) -> Result<(), SecretsError> {
        self.inner.set(user, secret)
    }
    fn delete(&self, user: &str) -> Result<(), SecretsError> {
        if self.fail_delete.load(Ordering::SeqCst) {
            return Err(SecretsError::NoAccess("locked".into()));
        }
        self.inner.delete(user)
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_removal_cut_short_is_finished_at_the_next_start_never_undone() {
    let data = tempfile::tempdir().unwrap();
    let secrets = Arc::new(Flaky {
        inner: MemorySecrets::new(),
        fail_delete: AtomicBool::new(true),
    });
    let d = open(data.path(), secrets.clone(), SECOND).await;
    d.registry.register(command("confluence")).await.unwrap();
    until_running(&d.sup, "confluence").await;
    let token = BridgeSecrets::from_json(
        &secrets
            .get(&user(data.path(), "confluence"))
            .unwrap()
            .unwrap(),
    )
    .unwrap()
    .token;

    assert!(matches!(
        d.registry.remove(&id("confluence")).await,
        Err(RegistryError::Keyring(_))
    ));
    assert_eq!(d.registry.resolve(token.expose()), None);
    assert_eq!(d.sup.status(&id("confluence")), None);
    let shown = d.registry.get(&id("confluence")).unwrap();
    assert!(shown.registration.removing);
    assert!(matches!(shown.error, Some(BridgeError::Removal(_))));
    d.close().await;

    // Restarted while the keyring still refuses: not started, not mapped, still being removed.
    let d = open(data.path(), secrets.clone(), SECOND).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(d.sup.status(&id("confluence")), None);
    assert_eq!(d.registry.resolve(token.expose()), None);
    assert!(
        d.registry
            .get(&id("confluence"))
            .unwrap()
            .registration
            .removing
    );
    d.close().await;

    // Once the keyring answers, the removal completes.
    secrets.fail_delete.store(false, Ordering::SeqCst);
    let d = open(data.path(), secrets.clone(), SECOND).await;
    assert!(d.registry.list().is_empty());
    assert!(secrets.inner.users().is_empty());
    assert!(d.store.call(|s| s.bridges()).await.unwrap().is_empty());
    assert!(!data.path().join("bridges/confluence").exists());
    d.close().await;
}

// Start -----------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn a_reopened_daemon_has_the_same_bridges_and_tokens() {
    let data = tempfile::tempdir().unwrap();
    let secrets = Arc::new(MemorySecrets::new());
    let d = open(data.path(), secrets.clone(), SECOND).await;
    d.registry.register(command("confluence")).await.unwrap();
    d.registry.register(url("gitlab")).await.unwrap();
    let before: Vec<_> = d.registry.list();
    let tokens = [
        item(data.path(), &secrets, "confluence").unwrap().token,
        item(data.path(), &secrets, "gitlab").unwrap().token,
    ];
    d.close().await;

    let d = open(data.path(), secrets.clone(), SECOND).await;
    assert_eq!(d.registry.list(), before);
    assert_eq!(
        d.registry.resolve(tokens[0].expose()),
        Some(id("confluence"))
    );
    assert_eq!(d.registry.resolve(tokens[1].expose()), Some(id("gitlab")));
    until_running(&d.sup, "confluence").await;
    let state = data.path().join("bridges/confluence");
    file_holds(&state.join("token.sha256"), &sha256(tokens[0].expose())).await;
    d.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bridge_whose_token_is_missing_at_start_is_not_started_and_says_why() {
    let data = tempfile::tempdir().unwrap();
    let secrets = Arc::new(MemorySecrets::new());
    let d = open(data.path(), secrets.clone(), SECOND).await;
    d.registry.register(command("confluence")).await.unwrap();
    d.registry.register(command("jira")).await.unwrap();
    let lost = item(data.path(), &secrets, "confluence").unwrap().token;
    d.close().await;
    secrets.delete(&user(data.path(), "confluence")).unwrap();

    let d = open(data.path(), secrets.clone(), SECOND).await;
    until_running(&d.sup, "jira").await;
    let confluence = d.registry.get(&id("confluence")).unwrap();
    assert_eq!(confluence.error, Some(BridgeError::TokenMissing));
    assert_eq!(
        BridgeError::TokenMissing.to_string(),
        "its token isn't in the keyring"
    );
    assert_eq!(d.sup.status(&id("confluence")), None);
    assert_eq!(d.registry.resolve(lost.expose()), None);
    // Never a new token in secret.
    assert!(item(data.path(), &secrets, "confluence").is_none());
    d.close().await;
}

// The keyring not answering -----------------------------------------------------------------

/// Memory secrets whose first call for one user takes `delay`: an unlock dialog answered late.
struct Slow {
    inner: MemorySecrets,
    deleted: AtomicBool,
    delay: Duration,
    waited: std::sync::atomic::AtomicBool,
}

impl Secrets for Slow {
    fn get(&self, user: &str) -> Result<Option<String>, SecretsError> {
        self.inner.get(user)
    }
    fn set(&self, user: &str, secret: &str) -> Result<(), SecretsError> {
        if !self.waited.swap(true, Ordering::SeqCst) {
            std::thread::sleep(self.delay);
        }
        self.inner.set(user, secret)
    }
    fn delete(&self, user: &str) -> Result<(), SecretsError> {
        self.inner.delete(user)?;
        self.deleted.store(true, Ordering::SeqCst);
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_keyring_that_never_answers_fails_the_call_in_time_and_nothing_else_waits() {
    let data = tempfile::tempdir().unwrap();
    let secrets = Arc::new(Slow {
        inner: MemorySecrets::new(),
        deleted: AtomicBool::new(false),
        // Long against the timeout; short enough for the runtime to end after the test.
        delay: Duration::from_secs(2),
        waited: AtomicBool::new(true),
    });
    let d = open(data.path(), secrets.clone(), Duration::from_millis(200)).await;
    d.registry.register(url("gitlab")).await.unwrap();
    let gitlab = BridgeSecrets::from_json(
        &secrets
            .inner
            .get(&user(data.path(), "gitlab"))
            .unwrap()
            .unwrap(),
    )
    .unwrap()
    .token;

    let started = Instant::now();
    secrets.waited.store(false, Ordering::SeqCst);
    let stuck = tokio::spawn({
        let registry = d.registry.clone();
        async move { registry.register(url("stuck")).await }
    });
    // While it waits on the keyring: reads answer at once, and another bridge goes ahead.
    tokio::time::sleep(Duration::from_millis(50)).await;
    let t = Instant::now();
    assert_eq!(d.registry.resolve(gitlab.expose()), Some(id("gitlab")));
    assert_eq!(d.registry.list().len(), 1);
    assert!(t.elapsed() < Duration::from_millis(20), "{:?}", t.elapsed());
    d.registry.register(url("jira")).await.unwrap();
    assert!(started.elapsed() < Duration::from_millis(200));

    let got = stuck.await.unwrap();
    assert!(matches!(got, Err(RegistryError::KeyringTimeout)), "{got:?}");
    assert!(started.elapsed() < SECOND, "{:?}", started.elapsed());
    assert!(d.registry.get(&id("stuck")).is_none());
    // Its id stays taken, being removed, while its write is still waiting on the keyring.
    let again = d.registry.register(url("stuck")).await.unwrap_err();
    assert!(matches!(again, RegistryError::Removing(_)), "{again:?}");

    // Once the write lands, the registration is undone: its row and the item it wrote go.
    let rows = || async {
        d.store
            .call(|s| s.bridges())
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.id.as_str().to_owned())
            .collect::<Vec<_>>()
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    while rows().await.len() != 2 || !secrets.deleted.load(Ordering::SeqCst) {
        assert!(Instant::now() < deadline, "{:?}", rows().await);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(rows().await, ["gitlab", "jira"]);
    let mut expected = [user(data.path(), "gitlab"), user(data.path(), "jira")];
    expected.sort();
    assert_eq!(secrets.inner.users(), expected);
    d.close().await;
}

// A keyring locked at login --------------------------------------------------------------------

/// Memory secrets whose reads wait until the gate opens: a keyring locked until the person
/// answers the unlock dialog.
struct Locked {
    inner: Arc<MemorySecrets>,
    open: std::sync::Mutex<bool>,
    opened: std::sync::Condvar,
    reads: std::sync::atomic::AtomicUsize,
    /// How many reads wait for the gate; the ones after go straight through.
    waiting: usize,
    fail_delete: std::sync::atomic::AtomicBool,
}

impl Locked {
    fn new(inner: Arc<MemorySecrets>) -> Self {
        Self::first(inner, usize::MAX)
    }

    fn first(inner: Arc<MemorySecrets>, waiting: usize) -> Self {
        Self {
            waiting,
            fail_delete: false.into(),
            inner,
            open: std::sync::Mutex::new(false),
            opened: std::sync::Condvar::new(),
            reads: 0.into(),
        }
    }

    fn unlock(&self) {
        *self.open.lock().unwrap() = true;
        self.opened.notify_all();
    }
}

impl Secrets for Locked {
    fn get(&self, user: &str) -> Result<Option<String>, SecretsError> {
        // Only the first `waiting` reads wait.
        if self.reads.fetch_add(1, Ordering::SeqCst) >= self.waiting {
            return self.inner.get(user);
        }
        // A read under way has its answer already: it only hasn't come back yet.
        let answer = self.inner.get(user);
        let mut open = self.open.lock().unwrap();
        while !*open {
            open = self.opened.wait(open).unwrap();
        }
        answer
    }
    fn set(&self, user: &str, secret: &str) -> Result<(), SecretsError> {
        self.inner.set(user, secret)
    }
    fn delete(&self, user: &str) -> Result<(), SecretsError> {
        if self.fail_delete.load(Ordering::SeqCst) {
            return Err(SecretsError::Failed("the keyring failed".into()));
        }
        self.inner.delete(user)
    }
}

/// Registers a command bridge and a URL bridge, then closes, leaving their items in `secrets`.
async fn two_bridges(data: &Path, secrets: &Arc<MemorySecrets>) -> [Token; 2] {
    let d = open(data, secrets.clone(), SECOND).await;
    d.registry.register(command("confluence")).await.unwrap();
    d.registry.register(url("gitlab")).await.unwrap();
    d.close().await;
    [
        item(data, secrets, "confluence").unwrap().token,
        item(data, secrets, "gitlab").unwrap().token,
    ]
}

#[tokio::test(flavor = "multi_thread")]
async fn a_read_that_answers_after_load_maps_and_starts_its_bridge() {
    let data = tempfile::tempdir().unwrap();
    let memory = Arc::new(MemorySecrets::new());
    let tokens = two_bridges(data.path(), &memory).await;

    let locked = Arc::new(Locked::new(memory.clone()));
    let t = Instant::now();
    let d = open(data.path(), locked.clone(), Duration::from_millis(200)).await;
    assert!(t.elapsed() < SECOND, "load waited {:?}", t.elapsed());
    for b in ["confluence", "gitlab"] {
        let error = d.registry.get(&id(b)).unwrap().error.unwrap();
        assert_eq!(error.code(), "keyring_unavailable", "{b}");
    }
    assert_eq!(d.registry.resolve(tokens[0].expose()), None);
    assert_eq!(d.sup.status(&id("confluence")), None);

    // The person unlocks the keyring: no reload, and no second read.
    locked.unlock();
    until_running(&d.sup, "confluence").await;
    assert_eq!(
        d.registry.resolve(tokens[0].expose()),
        Some(id("confluence"))
    );
    assert_eq!(d.registry.resolve(tokens[1].expose()), Some(id("gitlab")));
    assert!(d.registry.list().iter().all(|b| b.error.is_none()));
    assert_eq!(locked.reads.load(Ordering::SeqCst), 2);
    d.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bridge_removed_while_its_read_waits_stays_gone() {
    let data = tempfile::tempdir().unwrap();
    let memory = Arc::new(MemorySecrets::new());
    let tokens = two_bridges(data.path(), &memory).await;

    let locked = Arc::new(Locked::new(memory.clone()));
    let d = open(data.path(), locked.clone(), Duration::from_millis(200)).await;
    let old = user(data.path(), "confluence");
    d.registry.remove(&id("confluence")).await.unwrap();
    assert!(memory.get(&old).unwrap().is_none());
    // The read under way still brings back the item it read before the removal.
    locked.unlock();
    let deadline = Instant::now() + 10 * SECOND;
    while d.registry.resolve(tokens[1].expose()).is_none() {
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(d.registry.resolve(tokens[0].expose()), None);
    assert!(d.registry.get(&id("confluence")).is_none());
    assert_eq!(d.sup.status(&id("confluence")), None);
    d.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_token_regenerated_while_the_read_at_start_waits_is_the_one_kept() {
    let data = tempfile::tempdir().unwrap();
    let memory = Arc::new(MemorySecrets::new());
    let [command_token, old] = two_bridges(data.path(), &memory).await;

    // The two reads at start wait; a read after them (the regenerate's) doesn't.
    let locked = Arc::new(Locked::first(memory.clone(), 2));
    let d = open(data.path(), locked.clone(), Duration::from_millis(200)).await;
    let new = d.registry.regenerate(&id("gitlab")).await.unwrap().unwrap();
    assert_eq!(d.registry.resolve(new.expose()), Some(id("gitlab")));

    // The late read brings back the old item: too late, it changes nothing.
    locked.unlock();
    until_running(&d.sup, "confluence").await;
    assert_eq!(
        d.registry.resolve(command_token.expose()),
        Some(id("confluence"))
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(d.registry.resolve(old.expose()), None);
    assert_eq!(d.registry.resolve(new.expose()), Some(id("gitlab")));
    assert!(d.registry.get(&id("gitlab")).unwrap().error.is_none());
    d.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bridge_left_marked_removing_while_its_read_waits_is_never_mapped_or_started() {
    let data = tempfile::tempdir().unwrap();
    let memory = Arc::new(MemorySecrets::new());
    let tokens = two_bridges(data.path(), &memory).await;

    let locked = Arc::new(Locked::new(memory.clone()));
    let d = open(data.path(), locked.clone(), Duration::from_millis(200)).await;
    locked.fail_delete.store(true, Ordering::SeqCst);
    assert!(d.registry.remove(&id("confluence")).await.is_err());
    let marked = d.registry.get(&id("confluence")).unwrap();
    assert!(marked.registration.removing);

    // Its item is still in the keyring, and the waiting read now returns it.
    locked.unlock();
    let deadline = Instant::now() + 10 * SECOND;
    while d.registry.resolve(tokens[1].expose()).is_none() {
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(d.registry.resolve(tokens[0].expose()), None);
    assert_eq!(d.sup.status(&id("confluence")), None);
    let still = d.registry.get(&id("confluence")).unwrap();
    assert!(still.registration.removing);
    assert_eq!(still.error.unwrap().code(), "removal_unfinished");
    d.close().await;
}

/// Memory secrets that answer the first `left` reads with `error`.
struct Refusing {
    inner: Arc<MemorySecrets>,
    left: std::sync::atomic::AtomicUsize,
    error: SecretsError,
}

impl Secrets for Refusing {
    fn get(&self, user: &str) -> Result<Option<String>, SecretsError> {
        let before = self
            .left
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1));
        if before.is_ok() {
            return Err(self.error.clone());
        }
        self.inner.get(user)
    }
    fn set(&self, user: &str, secret: &str) -> Result<(), SecretsError> {
        self.inner.set(user, secret)
    }
    fn delete(&self, user: &str) -> Result<(), SecretsError> {
        self.inner.delete(user)
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_keyring_with_no_bus_yet_is_tried_again_until_it_answers() {
    let data = tempfile::tempdir().unwrap();
    let memory = Arc::new(MemorySecrets::new());
    let tokens = two_bridges(data.path(), &memory).await;
    let secrets = Arc::new(Refusing {
        inner: memory.clone(),
        left: 4.into(),
        error: SecretsError::Unavailable("no session bus".into()),
    });
    let d = open_with(data.path(), secrets, SECOND, Duration::from_millis(50)).await;
    until_running(&d.sup, "confluence").await;
    assert_eq!(d.registry.resolve(tokens[1].expose()), Some(id("gitlab")));
    assert!(d.registry.list().iter().all(|b| b.error.is_none()));
    d.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_read_refused_at_start_isnt_tried_again_and_set_enabled_is_the_way_back() {
    let data = tempfile::tempdir().unwrap();
    let memory = Arc::new(MemorySecrets::new());
    let tokens = two_bridges(data.path(), &memory).await;
    // The two reads at start, and the first set_enabled's: a dismissed unlock dialog.
    let secrets = Arc::new(Refusing {
        inner: memory.clone(),
        left: 3.into(),
        error: SecretsError::NoAccess("the person dismissed the dialog".into()),
    });
    let retry = Duration::from_millis(100);
    let d = open_with(data.path(), secrets.clone(), SECOND, retry).await;
    let code = |b: &str| d.registry.get(&id(b)).unwrap().error.map(|e| e.code());

    // Well past the retry: nothing read again, so no dialog came back.
    tokio::time::sleep(retry * 5).await;
    for (b, token) in [("confluence", &tokens[0]), ("gitlab", &tokens[1])] {
        assert_eq!(d.registry.resolve(token.expose()), None, "{b}");
        assert_eq!(code(b), Some("keyring_unavailable"), "{b}");
    }
    assert_eq!(d.sup.status(&id("confluence")), None);

    // A set_enabled whose read is refused says so on the bridge.
    let refused = d.registry.set_enabled(&id("confluence"), true).await;
    assert!(refused.is_err(), "{refused:?}");
    assert_eq!(code("confluence"), Some("keyring_unavailable"));
    assert_eq!(d.sup.status(&id("confluence")), None);

    // The keyring answers now: each bridge comes back with the token it had.
    d.registry
        .set_enabled(&id("confluence"), true)
        .await
        .unwrap();
    until_running(&d.sup, "confluence").await;
    d.registry.set_enabled(&id("gitlab"), true).await.unwrap();
    assert_eq!(
        d.registry.resolve(tokens[0].expose()),
        Some(id("confluence"))
    );
    assert_eq!(d.registry.resolve(tokens[1].expose()), Some(id("gitlab")));
    assert_eq!((code("confluence"), code("gitlab")), (None, None));
    d.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_set_enabled_whose_read_fails_says_why_on_the_bridge() {
    let data = tempfile::tempdir().unwrap();
    let memory = Arc::new(MemorySecrets::new());
    two_bridges(data.path(), &memory).await;
    let secrets = Arc::new(Refusing {
        inner: memory.clone(),
        left: 0.into(),
        error: SecretsError::Failed("a D-Bus error".into()),
    });
    let d = open(data.path(), secrets.clone(), SECOND).await;
    until_running(&d.sup, "confluence").await;
    let confluence = id("confluence");
    let code = || d.registry.get(&confluence).unwrap().error.map(|e| e.code());
    assert_eq!(code(), None);

    let refused = |want: &'static str| {
        let d = &d;
        let confluence = &confluence;
        async move {
            d.registry.set_enabled(confluence, false).await.unwrap();
            let got = d.registry.set_enabled(confluence, true).await;
            assert!(got.is_err(), "{want}: {got:?}");
            let error = d.registry.get(confluence).unwrap().error.map(|e| e.code());
            assert_eq!(error, Some(want));
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert!(!running(&d.sup, "confluence"), "{want}: not started");
        }
    };
    secrets.left.store(1, Ordering::SeqCst);
    refused("keyring_unavailable").await;
    memory.delete(&user(data.path(), "confluence")).unwrap();
    refused("token_missing").await;
    memory
        .set(&user(data.path(), "confluence"), "not a bridge's item")
        .unwrap();
    refused("keyring_item_unreadable").await;
    d.close().await;
}

// The program ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn the_program_is_kept_as_entered_and_its_resolved_path_is_what_runs() {
    use std::os::unix::fs::PermissionsExt;

    let data = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let on_path = tempfile::tempdir().unwrap();
    // Each writes its own name, so the test sees which file ran.
    let script = |path: &Path, name: &str| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let body =
            format!("#!/bin/sh\necho {name} > \"$ARMAGEDDON_STATE_DIR/ran\"\nexec sleep 30\n");
        std::fs::write(path, body).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    let tilde = home.path().join("bin/tilde-bridge");
    let bare = on_path.path().join("bare-bridge");
    script(&tilde, "tilde");
    script(&bare, "bare");
    let lookup = Lookup {
        home: Some(home.path().into()),
        path: Some(on_path.path().into()),
        ..Lookup::default()
    };
    let entered = |id_: &str, program: &str| NewBridge {
        mode: NewMode::Command {
            program: program.into(),
            args: vec![],
            cwd: None,
            env: vec![],
        },
        ..command(id_)
    };

    let secrets = Arc::new(MemorySecrets::new());
    let d = open_full(data.path(), secrets.clone(), SECOND, SECOND, lookup).await;
    d.registry
        .register(entered("tilde", "~/bin/tilde-bridge"))
        .await
        .unwrap();
    d.registry
        .register(entered("bare", "bare-bridge"))
        .await
        .unwrap();
    let specs = |registry: &Registry| {
        registry
            .list()
            .into_iter()
            .map(|b| match b.registration.mode {
                Mode::Command(spec) => (spec.program, spec.path),
                Mode::Url(_) | Mode::Builtin(_) => panic!("a command bridge"),
            })
            .collect::<Vec<_>>()
    };
    let want = vec![
        ("bare-bridge".to_owned(), bare.to_str().unwrap().to_owned()),
        (
            "~/bin/tilde-bridge".to_owned(),
            tilde.to_str().unwrap().to_owned(),
        ),
    ];
    assert_eq!(specs(&d.registry), want);
    for name in ["tilde", "bare"] {
        file_holds(&data.path().join(format!("bridges/{name}/ran")), name).await;
    }
    d.close().await;

    // After a restart, with neither HOME nor PATH finding them, the stored paths still run.
    for name in ["tilde", "bare"] {
        std::fs::remove_file(data.path().join(format!("bridges/{name}/ran"))).unwrap();
    }
    let d = open_full(data.path(), secrets, SECOND, SECOND, Lookup::default()).await;
    assert_eq!(specs(&d.registry), want);
    for name in ["tilde", "bare"] {
        file_holds(&data.path().join(format!("bridges/{name}/ran")), name).await;
    }
    d.close().await;
}

// Ids, enabled, and update -------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn an_id_is_made_from_the_name_and_a_taken_one_gets_a_number() {
    let data = tempfile::tempdir().unwrap();
    let d = open(data.path(), Arc::new(MemorySecrets::new()), SECOND).await;
    let named = |name: &str| NewBridge {
        id: None,
        name: name.into(),
        ..url("x")
    };
    let mut got = Vec::new();
    for name in [
        "Confluence Cloud",
        "  confluence -- CLOUD!  ",
        "日本",
        "日本",
        &"a".repeat(60),
        &"a".repeat(60),
    ] {
        let bridge = d.registry.register(named(name)).await.unwrap();
        got.push(bridge.registration.id.as_str().to_owned());
    }
    let a40 = "a".repeat(40);
    let a38 = format!("{}-2", "a".repeat(38));
    assert_eq!(
        got,
        [
            "confluence-cloud",
            "confluence-cloud-2",
            "bridge",
            "bridge-2",
            &a40,
            &a38,
        ]
    );
    // An id the app chose that is taken is `Exists`, never renamed.
    let taken = d
        .registry
        .register(NewBridge {
            id: Some("bridge".into()),
            ..named("Bridge")
        })
        .await
        .unwrap_err();
    assert!(matches!(taken, RegistryError::Exists(_)), "{taken:?}");
    d.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bridge_registered_disabled_is_not_started_but_has_its_token() {
    let data = tempfile::tempdir().unwrap();
    let secrets = Arc::new(MemorySecrets::new());
    let d = open(data.path(), secrets.clone(), SECOND).await;
    let bridge = d
        .registry
        .register(NewBridge {
            enabled: false,
            ..command("confluence")
        })
        .await
        .unwrap();
    assert!(!bridge.registration.enabled);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(d.sup.status(&id("confluence")), None);
    let token = item(data.path(), &secrets, "confluence").unwrap().token;
    assert_eq!(d.registry.resolve(token.expose()), Some(id("confluence")));
    let rows = d.store.call(|s| s.bridges()).await.unwrap();
    assert!(!rows[0].enabled);
    d.close().await;
}

/// `command("confluence")`'s variables, the secret one given `secret`.
fn recorder_with(secret: Option<&str>, extra: Vec<NewVar>) -> NewMode {
    let NewMode::Command { program, args, .. } = command("confluence").mode else {
        panic!("a command bridge");
    };
    let mut env = vec![
        NewVar {
            name: "CONFLUENCE_USER".into(),
            value: Some("zed@acme.dev".into()),
            secret: false,
        },
        NewVar {
            name: "CONFLUENCE_TOKEN".into(),
            value: secret.map(str::to_owned),
            secret: true,
        },
    ];
    env.extend(extra);
    NewMode::Command {
        program,
        args,
        cwd: None,
        env,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_update_keeps_a_secret_given_no_value_and_restarts_with_it() {
    let data = tempfile::tempdir().unwrap();
    let secrets = Arc::new(MemorySecrets::new());
    let d = open(data.path(), secrets.clone(), SECOND).await;
    d.registry.register(command("confluence")).await.unwrap();
    let state = data.path().join("bridges/confluence");
    let token = item(data.path(), &secrets, "confluence").unwrap().token;
    file_holds(&state.join("token.sha256"), &sha256(token.expose())).await;
    std::fs::remove_file(state.join("s")).unwrap();
    std::fs::remove_file(state.join("token.sha256")).unwrap();

    // A new name, the secret kept: the bridge restarts with the same token and secret.
    let updated = d
        .registry
        .update(Changed {
            id: id("confluence"),
            name: " Wiki ".into(),
            mode: recorder_with(None, vec![]),
        })
        .await
        .unwrap();
    assert_eq!(updated.registration.name, "Wiki");
    file_holds(&state.join("s"), SECRET).await;
    file_holds(&state.join("token.sha256"), &sha256(token.expose())).await;
    let rows = d.store.call(|s| s.bridges()).await.unwrap();
    assert_eq!(rows[0].name, "Wiki");

    // A new value replaces it; a variable taken out leaves the keyring item.
    std::fs::remove_file(state.join("s")).unwrap();
    d.registry
        .update(Changed {
            id: id("confluence"),
            name: "Wiki".into(),
            mode: recorder_with(Some("rotated-key"), vec![]),
        })
        .await
        .unwrap();
    file_holds(&state.join("s"), "rotated-key").await;
    let NewMode::Command { program, args, .. } = command("confluence").mode else {
        panic!("a command bridge");
    };
    d.registry
        .update(Changed {
            id: id("confluence"),
            name: "Wiki".into(),
            mode: NewMode::Command {
                program,
                args,
                cwd: None,
                env: vec![],
            },
        })
        .await
        .unwrap();
    let kept = item(data.path(), &secrets, "confluence").unwrap();
    assert!(kept.env.is_empty(), "{:?}", kept.env.keys());
    assert_eq!(kept.token.expose(), token.expose());

    // Run as a URL bridge now: the process stops, and the token stays.
    let url_mode = d
        .registry
        .update(Changed {
            id: id("confluence"),
            name: "Wiki".into(),
            mode: url("x").mode,
        })
        .await
        .unwrap();
    assert!(matches!(url_mode.registration.mode, Mode::Url(_)));
    assert!(!running(&d.sup, "confluence"));
    assert_eq!(d.registry.resolve(token.expose()), Some(id("confluence")));
    assert_eq!(
        d.registry.token(&id("confluence")).await.unwrap().expose(),
        token.expose()
    );
    let rows = d.store.call(|s| s.bridges()).await.unwrap();
    assert!(matches!(rows[0].mode, Mode::Url(_)));
    d.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_names_the_field_and_never_the_value() {
    let data = tempfile::tempdir().unwrap();
    let secrets = Arc::new(MemorySecrets::new());
    let d = open(data.path(), secrets.clone(), SECOND).await;
    d.registry.register(command("confluence")).await.unwrap();
    let nul_secret = "never-shown\0-secret-value";
    let fine_secret = "a-fine-secret-never-shown";
    let missing_program = |secret: &str| {
        let NewMode::Command { args, env, .. } = recorder_with(Some(secret), vec![]) else {
            panic!("a command bridge");
        };
        NewMode::Command {
            program: "no-such-bridge-anywhere".into(),
            args,
            cwd: None,
            env,
        }
    };
    let update = |mode: NewMode| Changed {
        id: id("confluence"),
        name: "Confluence".into(),
        mode,
    };
    let register = |mode: NewMode| NewBridge {
        id: Some("other".into()),
        mode,
        ..command("other")
    };
    let mut refused = vec![
        (
            d.registry
                .register(register(recorder_with(Some(nul_secret), vec![])))
                .await
                .map(|_| ()),
            "mode.env[1].value",
        ),
        (
            d.registry
                .register(register(missing_program(fine_secret)))
                .await
                .map(|_| ()),
            "mode.program",
        ),
    ];
    for (mode, path) in [
        (recorder_with(Some(nul_secret), vec![]), "mode.env[1].value"),
        (missing_program(fine_secret), "mode.program"),
        // No value, and none to keep.
        (
            recorder_with(
                None,
                vec![NewVar {
                    name: "NEW".into(),
                    value: None,
                    secret: true,
                }],
            ),
            "mode.env[2].value",
        ),
        (
            recorder_with(
                None,
                vec![NewVar {
                    name: "PLAIN".into(),
                    value: None,
                    secret: false,
                }],
            ),
            "mode.env[2].value",
        ),
    ] {
        refused.push((d.registry.update(update(mode)).await.map(|_| ()), path));
    }
    for (got, path) in refused {
        let e = got.unwrap_err();
        match &e {
            RegistryError::Invalid { path: got, .. } => assert_eq!(got, path, "{e:?}"),
            other => panic!("{path}: {other:?}"),
        }
        for shown in [e.to_string(), format!("{e:?}")] {
            for secret in ["never-shown", "-secret-value", fine_secret] {
                assert!(!shown.contains(secret), "{shown}");
            }
        }
    }
    // Nothing changed: the old secret is still the one kept.
    let kept = item(data.path(), &secrets, "confluence").unwrap();
    assert_eq!(kept.env["CONFLUENCE_TOKEN"].expose(), SECRET);
    assert!(item(data.path(), &secrets, "other").is_none());
    d.close().await;
}

/// Memory secrets whose writes wait until the gate opens: an unlock dialog not answered yet.
struct Gated {
    inner: MemorySecrets,
    open: std::sync::Mutex<bool>,
    opened: std::sync::Condvar,
    waiting: std::sync::atomic::AtomicUsize,
}

impl Gated {
    fn open(&self) {
        *self.open.lock().unwrap() = true;
        self.opened.notify_all();
    }
}

impl Secrets for Gated {
    fn get(&self, user: &str) -> Result<Option<String>, SecretsError> {
        self.inner.get(user)
    }
    fn set(&self, user: &str, secret: &str) -> Result<(), SecretsError> {
        self.waiting.fetch_add(1, Ordering::SeqCst);
        let mut open = self.open.lock().unwrap();
        while !*open {
            open = self.opened.wait(open).unwrap();
        }
        drop(open);
        self.inner.set(user, secret)
    }
    fn delete(&self, user: &str) -> Result<(), SecretsError> {
        self.inner.delete(user)
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_register_of_an_id_held_at_the_keyring_is_refused_at_once() {
    let data = tempfile::tempdir().unwrap();
    let secrets = Arc::new(Gated {
        inner: MemorySecrets::new(),
        open: std::sync::Mutex::new(false),
        opened: std::sync::Condvar::new(),
        waiting: std::sync::atomic::AtomicUsize::new(0),
    });
    let d = open(data.path(), secrets.clone(), 10 * SECOND).await;
    let first = tokio::spawn({
        let registry = d.registry.clone();
        async move { registry.register(url("gitlab")).await }
    });
    let deadline = Instant::now() + 10 * SECOND;
    while secrets.waiting.load(Ordering::SeqCst) == 0 {
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    let t = Instant::now();
    let second = d.registry.register(url("gitlab")).await.unwrap_err();
    assert!(matches!(second, RegistryError::Exists(_)), "{second:?}");
    assert!(
        t.elapsed() < Duration::from_millis(500),
        "{:?}",
        t.elapsed()
    );
    // A name that would make the same id makes the next one instead; its own write waits too.
    let named = tokio::spawn({
        let registry = d.registry.clone();
        async move {
            registry
                .register(NewBridge {
                    id: None,
                    ..url("x")
                })
                .await
        }
    });
    while secrets.waiting.load(Ordering::SeqCst) < 2 {
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // Held at the keyring, neither shows as registered yet.
    assert!(d.registry.list().is_empty());

    secrets.open();
    let first = first.await.unwrap().unwrap();
    let named = named.await.unwrap().unwrap();
    assert_eq!(first.registration.id, id("gitlab"));
    assert_eq!(named.registration.id, id("gitlab-2"));
    assert_eq!(d.registry.list().len(), 2);
    d.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn builtin_bridge_launches_sibling_armctl_and_scopes_claude_config_dir() {
    use armageddon_proto::local_api::BuiltinBridge;
    use std::os::unix::fs::PermissionsExt as _;

    let data = tempfile::tempdir().unwrap();
    let bin = tempfile::tempdir().unwrap();
    let out = tempfile::tempdir().unwrap();
    let fake_armctl = bin.path().join("armctl");
    let log_dir = out.path().display();
    let script = format!(
        "#!/bin/sh\n\
         printf '%s\\n' \"$*\" > \"{log_dir}/$ARMAGEDDON_BRIDGE_ID.args\"\n\
         printf '%s' \"${{CLAUDE_CONFIG_DIR:-}}\" > \"{log_dir}/$ARMAGEDDON_BRIDGE_ID.claude\"\n\
         sleep 30\n"
    );
    std::fs::write(&fake_armctl, script).unwrap();
    std::fs::set_permissions(&fake_armctl, std::fs::Permissions::from_mode(0o755)).unwrap();

    let lookup = Lookup {
        armctl: Some(fake_armctl),
        claude_config_dir: Some("/custom/claude".into()),
        ..Lookup::default()
    };
    let secrets = Arc::new(MemorySecrets::new());
    let d = open_full(data.path(), secrets, SECOND, SECOND, lookup).await;

    let gitlab = d
        .registry
        .register(NewBridge {
            id: Some("gitlab".into()),
            name: "GitLab".into(),
            mode: NewMode::Builtin {
                builtin: BuiltinBridge::Gitlab,
            },
            enabled: true,
        })
        .await
        .unwrap();
    let slack = d
        .registry
        .register(NewBridge {
            id: Some("slack".into()),
            name: "Slack".into(),
            mode: NewMode::Builtin {
                builtin: BuiltinBridge::Slack,
            },
            enabled: true,
        })
        .await
        .unwrap();
    assert_eq!(
        gitlab.registration.mode,
        Mode::Builtin(BuiltinBridge::Gitlab)
    );
    assert_eq!(slack.registration.mode, Mode::Builtin(BuiltinBridge::Slack));

    // Built-in tokens are managed by the daemon and never revealed.
    assert!(matches!(
        d.registry.token(&id("gitlab")).await,
        Err(RegistryError::NotRevealed(_))
    ));

    let wait_for = |name: &str| {
        let p = out.path().join(name);
        async move {
            let deadline = Instant::now() + 10 * SECOND;
            while !p.exists() {
                assert!(
                    Instant::now() < deadline,
                    "timed out waiting for {}",
                    p.display()
                );
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            std::fs::read_to_string(&p).unwrap()
        }
    };
    assert_eq!(wait_for("gitlab.args").await.trim(), "bridge run gitlab");
    assert_eq!(wait_for("slack.args").await.trim(), "bridge run slack");
    assert_eq!(wait_for("gitlab.claude").await, "");
    assert_eq!(wait_for("slack.claude").await, "/custom/claude");

    // Restart succeeds for a built-in bridge.
    d.registry.restart(&id("gitlab")).await.unwrap();

    // Update allows renaming a built-in bridge.
    let renamed = d
        .registry
        .update(Changed {
            id: id("gitlab"),
            name: "Work GitLab".into(),
            mode: NewMode::Builtin {
                builtin: BuiltinBridge::Gitlab,
            },
        })
        .await
        .unwrap();
    assert_eq!(renamed.registration.name, "Work GitLab");
    assert_eq!(
        renamed.registration.mode,
        Mode::Builtin(BuiltinBridge::Gitlab)
    );

    d.registry.remove(&id("gitlab")).await.unwrap();
    d.registry.remove(&id("slack")).await.unwrap();
    d.close().await;
}
