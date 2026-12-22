//! A run's MCP endpoint (M6-mcp): it takes one connection with the run's secret from a child
//! of the run's claude, then is gone; a run that never connects is reported in time.
//!
//! Here the test process is the peer, so "claude" is its parent.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use armageddon_agents::fake::FakeHost;
use armageddon_agents::mcp::endpoint::{self, End, Endpoint, SECRET_ENV, parent_of};
use armageddon_agents::mcp::{Bounds, RunRef, Server};
use armageddon_agents::model::{AgentKind, SubagentCapability};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

const WAIT: Duration = Duration::from_secs(5);

fn our_parent() -> u32 {
    parent_of(std::process::id()).unwrap()
}

fn dir() -> tempfile::TempDir {
    let d = tempfile::Builder::new().prefix("ep").tempdir().unwrap();
    std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    d
}

fn quick(e: Endpoint) -> Endpoint {
    e.with_bounds(Duration::from_millis(600), Duration::from_millis(400))
}

async fn connect_with(path: &Path, line: &[u8]) -> UnixStream {
    let mut s = UnixStream::connect(path).await.unwrap();
    s.write_all(line).await.unwrap();
    s
}

/// Whether the endpoint closed this connection.
async fn closed(s: &mut UnixStream) -> bool {
    let mut b = [0u8; 1];
    matches!(
        tokio::time::timeout(WAIT, s.read(&mut b)).await,
        Ok(Ok(0) | Err(_))
    )
}

#[test]
fn parent_of_reads_the_kernels_answer() {
    let me = std::process::id();
    let p = parent_of(me).unwrap();
    assert_ne!(p, me);
    assert!(parent_of(u32::MAX).is_none());
}

#[tokio::test]
async fn bind_makes_a_private_socket_with_a_random_name_in_a_private_folder() {
    let d = dir();
    let sub = d.path().join("run");
    let a = Endpoint::bind(&sub).unwrap();
    let b = Endpoint::bind(&sub).unwrap();
    assert_eq!(std::fs::metadata(&sub).unwrap().mode() & 0o777, 0o700);
    for e in [&a, &b] {
        let name = e.path().file_name().unwrap().to_str().unwrap();
        let stem = name.strip_suffix(".sock").unwrap();
        assert_eq!(stem.len(), 16);
        assert!(stem.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(std::fs::metadata(e.path()).unwrap().mode() & 0o777, 0o600);
        assert_eq!(e.secret().len(), 64);
    }
    assert_ne!(a.path(), b.path());
    assert_ne!(a.secret(), b.secret());
    let path = a.path().to_owned();
    drop(a);
    assert!(!path.exists(), "dropping an endpoint removes its socket");
}

/// A folder in `base` whose socket path is `len` bytes long.
fn folder_for(base: &Path, len: usize) -> std::path::PathBuf {
    // `<base>/<name>/<16 hex>.sock`.
    let used = base.as_os_str().len() + 1 + 1 + 21;
    assert!(
        used < len,
        "the test's temporary folder is too long: {}",
        base.display()
    );
    base.join("d".repeat(len - used))
}

#[tokio::test]
async fn a_socket_path_one_byte_too_long_is_refused_naming_it() {
    let d = dir();
    let max = endpoint::MAX_SOCKET_PATH;
    let over = folder_for(d.path(), max + 1);
    let e = Endpoint::bind(&over).err().unwrap();
    assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput);
    assert_eq!(
        e.to_string(),
        format!(
            "the endpoint's socket path is {} bytes, more than the {max} a Unix socket allows \
             here: {}/<16 hex>.sock",
            max + 1,
            over.display()
        )
    );
    assert!(endpoint::check_dir(&over).is_err());
    assert!(!over.exists(), "nothing is made for a path that can't bind");
    // At the limit, it binds.
    let fits = folder_for(d.path(), max);
    endpoint::check_dir(&fits).unwrap();
    let ep = Endpoint::bind(&fits).unwrap();
    assert_eq!(ep.path().as_os_str().len(), max);
    assert!(ep.path().exists());
}

#[test]
fn the_limit_is_each_systems_sun_path_less_its_nul() {
    let want = if cfg!(target_os = "macos") { 103 } else { 107 };
    assert_eq!(endpoint::MAX_SOCKET_PATH, want);
}

#[tokio::test]
async fn an_accept_stopped_before_anyone_connects_leaves_no_socket() {
    let d = dir();
    let e = Endpoint::bind(d.path()).unwrap();
    let path = e.path().to_owned();
    // As when the daemon stops a run before claude connects.
    let r = tokio::time::timeout(Duration::from_millis(100), e.accept()).await;
    assert!(r.is_err());
    assert!(!path.exists());
    assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn a_folder_others_can_enter_is_refused() {
    let d = dir();
    let open = d.path().join("open");
    std::fs::create_dir(&open).unwrap();
    std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(Endpoint::bind(&open).is_err());
    let file = d.path().join("file");
    std::fs::write(&file, "").unwrap();
    assert!(Endpoint::bind(&file).is_err());
}

#[tokio::test]
async fn the_config_entry_carries_the_secret_in_its_environment_only() {
    let d = dir();
    let e = Endpoint::bind(d.path()).unwrap();
    let m = e.mcp_server("/usr/bin/armctl");
    assert_eq!(m.command, "/usr/bin/armctl");
    assert_eq!(m.args, vec!["mcp", "--socket", e.path().to_str().unwrap()]);
    assert_eq!(m.env, vec![(SECRET_ENV.to_owned(), e.secret().to_owned())]);
    assert!(!m.args.iter().any(|a| a.contains(e.secret())));
}

#[tokio::test]
async fn the_right_secret_from_claudes_child_is_taken_once_and_the_socket_goes() {
    let d = dir();
    let e = Endpoint::bind(d.path()).unwrap();
    e.parent().set(our_parent());
    let (path, secret) = (e.path().to_owned(), e.secret().to_owned());
    let accepted = tokio::spawn(e.accept());
    // The first request may follow the secret at once: it must reach the server whole.
    let mut line = format!("{secret}\n").into_bytes();
    line.extend_from_slice(b"first\n");
    let _c = connect_with(&path, &line).await;
    let s = tokio::time::timeout(WAIT, accepted)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let mut got = String::new();
    BufReader::new(s).read_line(&mut got).await.unwrap();
    assert_eq!(got, "first\n");
    assert!(!path.exists());
    assert!(UnixStream::connect(&path).await.is_err());
}

#[tokio::test]
async fn a_wrong_secret_is_closed_and_the_right_one_still_wins() {
    let d = dir();
    let e = quick(Endpoint::bind(d.path()).unwrap());
    e.parent().set(our_parent());
    let (path, secret) = (e.path().to_owned(), e.secret().to_owned());
    let accepted = tokio::spawn(e.accept());
    let mut wrong_secret = secret.clone().into_bytes();
    wrong_secret[0] = if wrong_secret[0] == b'a' { b'b' } else { b'a' };
    wrong_secret.push(b'\n');
    let cases: Vec<Vec<u8>> = vec![
        wrong_secret,
        format!("{secret}x\n").into_bytes(),
        secret.as_bytes()[1..]
            .iter()
            .copied()
            .chain(*b"\n")
            .collect(),
        b"\n".to_vec(),
        vec![b'a'; 200],
    ];
    for line in cases {
        let mut s = connect_with(&path, &line).await;
        assert!(closed(&mut s).await, "{:?}", String::from_utf8_lossy(&line));
    }
    let _ok = connect_with(&path, format!("{secret}\n").as_bytes()).await;
    tokio::time::timeout(WAIT, accepted)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn a_secret_line_over_the_bound_is_closed_at_once() {
    let d = dir();
    let e = Endpoint::bind(d.path())
        .unwrap()
        .with_bounds(Duration::from_secs(4), Duration::from_secs(3));
    e.parent().set(our_parent());
    let (path, secret) = (e.path().to_owned(), e.secret().to_owned());
    let accepted = tokio::spawn(e.accept());
    // One byte over, no newline: refused on its length, not at the attempt's time limit.
    let started = Instant::now();
    let mut s = connect_with(&path, &[b'a'; 129]).await;
    assert!(closed(&mut s).await);
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "{:?}",
        started.elapsed()
    );
    // Exactly the bound is read: the secret's own length is far under it.
    assert!(secret.len() < endpoint::SECRET_LINE_MAX);
    let _ok = connect_with(&path, format!("{secret}\n").as_bytes()).await;
    tokio::time::timeout(WAIT, accepted)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn a_peer_whose_parent_is_not_the_runs_claude_is_refused() {
    let d = dir();
    let e = quick(Endpoint::bind(d.path()).unwrap());
    // Not our parent: our own pid.
    e.parent().set(std::process::id());
    let (path, secret) = (e.path().to_owned(), e.secret().to_owned());
    let accepted = tokio::spawn(e.accept());
    let mut s = connect_with(&path, format!("{secret}\n").as_bytes()).await;
    assert!(closed(&mut s).await);
    let end = tokio::time::timeout(WAIT, accepted).await.unwrap().unwrap();
    assert_eq!(end.err(), Some(End::NeverConnected));
    assert!(!path.exists());
}

#[tokio::test]
async fn the_secret_may_come_before_the_pid() {
    let d = dir();
    let e = Endpoint::bind(d.path()).unwrap();
    let parent = e.parent();
    let (path, secret) = (e.path().to_owned(), e.secret().to_owned());
    let accepted = tokio::spawn(e.accept());
    let _c = connect_with(&path, format!("{secret}\n").as_bytes()).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!accepted.is_finished());
    parent.set(our_parent());
    tokio::time::timeout(WAIT, accepted)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn no_connection_by_the_deadline_is_reported_and_the_socket_is_gone() {
    let d = dir();
    let e = quick(Endpoint::bind(d.path()).unwrap());
    let path = e.path().to_owned();
    let started = Instant::now();
    let end = tokio::time::timeout(WAIT, e.accept()).await.unwrap();
    let took = started.elapsed();
    assert_eq!(end.err(), Some(End::NeverConnected));
    assert!(took >= Duration::from_millis(550), "{took:?}");
    assert!(took < Duration::from_secs(3), "{took:?}");
    assert!(!path.exists());
}

async fn still_listening(mut accepted: std::pin::Pin<&mut impl Future>) {
    std::future::poll_fn(|cx| {
        assert!(
            accepted.as_mut().poll(cx).is_pending(),
            "listener expired early"
        );
        std::task::Poll::Ready(())
    })
    .await;
}

/// Arm the bind timer, then leave the listener unpolled until both the
/// registration and that timer are ready. Only the PID deadline is current.
async fn delayed_listener(
    parent: endpoint::ParentPid,
    mut accepted: std::pin::Pin<&mut impl Future>,
) {
    still_listening(accepted.as_mut()).await;
    tokio::time::advance(Duration::from_millis(400)).await;
    parent.set(our_parent());
    tokio::time::advance(Duration::from_millis(400)).await;
    still_listening(accepted).await;
}

#[tokio::test(start_paused = true)]
async fn the_deadline_runs_from_the_pid_once_it_is_given() {
    let d = dir();
    let e = quick(Endpoint::bind(d.path()).unwrap());
    let (path, secret) = (e.path().to_owned(), e.secret().to_owned());
    let parent = e.parent();
    let mut accepted = std::pin::pin!(e.accept());
    delayed_listener(parent, accepted.as_mut()).await;
    // A blocking task keeps Tokio from auto-advancing past the remaining
    // 200 ms while the OS makes the connection. Bound real I/O separately.
    let (release, gate) = std::sync::mpsc::channel();
    let mut watchdog = tokio::task::spawn_blocking(move || gate.recv_timeout(WAIT));
    tokio::select! {
        _ = &mut watchdog => panic!("local connection exceeded the real time limit"),
        () = async {
            let _peer = connect_with(&path, format!("{secret}\n").as_bytes()).await;
            accepted.await.unwrap();
        } => {}
    }
    release.send(()).unwrap();
    watchdog.await.unwrap().unwrap();
    assert!(!path.exists());
}

#[tokio::test(start_paused = true)]
async fn a_late_poll_cannot_move_the_pid_deadline() {
    let d = dir();
    let e = quick(Endpoint::bind(d.path()).unwrap());
    let path = e.path().to_owned();
    let started = tokio::time::Instant::now();
    let parent = e.parent();
    let mut accepted = std::pin::pin!(e.accept());
    delayed_listener(parent, accepted.as_mut()).await;
    let end = tokio::time::timeout(WAIT, accepted).await.unwrap();
    assert_eq!(end.err(), Some(End::NeverConnected));
    assert_eq!(started.elapsed(), Duration::from_millis(1000));
    assert!(!path.exists());
}

#[tokio::test(start_paused = true)]
async fn a_pid_at_the_bind_deadline_cannot_revive_the_listener() {
    let d = dir();
    let e = quick(Endpoint::bind(d.path()).unwrap());
    let (path, parent) = (e.path().to_owned(), e.parent());
    let mut accepted = std::pin::pin!(e.accept());
    still_listening(accepted.as_mut()).await;
    tokio::time::advance(Duration::from_millis(600)).await;
    parent.set(our_parent());
    let now = tokio::time::Instant::now();
    let end = tokio::time::timeout(WAIT, accepted).await.unwrap();
    assert_eq!(end.err(), Some(End::NeverConnected));
    assert_eq!(now.elapsed(), Duration::ZERO);
    assert!(!path.exists());
}

#[tokio::test(start_paused = true)]
async fn the_deadline_runs_from_the_pid_even_when_it_came_before_accept() {
    let d = dir();
    let e = quick(Endpoint::bind(d.path()).unwrap());
    let path = e.path().to_owned();
    tokio::time::advance(Duration::from_millis(400)).await;
    e.parent().set(our_parent());
    let started = tokio::time::Instant::now();
    tokio::time::advance(Duration::from_millis(400)).await;
    let end = tokio::time::timeout(WAIT, e.accept()).await.unwrap();
    assert_eq!(end.err(), Some(End::NeverConnected));
    assert_eq!(started.elapsed(), Duration::from_millis(600));
    assert!(!path.exists());
}

#[tokio::test]
async fn a_slow_stranger_does_not_hold_up_the_run() {
    let d = dir();
    let e = Endpoint::bind(d.path())
        .unwrap()
        .with_bounds(Duration::from_secs(3), Duration::from_secs(2));
    e.parent().set(our_parent());
    let (path, secret) = (e.path().to_owned(), e.secret().to_owned());
    let accepted = tokio::spawn(e.accept());
    // Connects first and sends half a line, then nothing.
    let mut slow = connect_with(&path, b"abc").await;
    let started = Instant::now();
    let _c = connect_with(&path, format!("{secret}\n").as_bytes()).await;
    tokio::time::timeout(WAIT, accepted)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "{:?}",
        started.elapsed()
    );
    assert!(closed(&mut slow).await);
}

#[tokio::test]
async fn serve_runs_the_server_on_the_connection_and_reports_its_close() {
    let d = dir();
    let e = Endpoint::bind(d.path()).unwrap();
    e.parent().set(our_parent());
    let (path, secret) = (e.path().to_owned(), e.secret().to_owned());
    let host = FakeHost::new(AgentKind::Lead, SubagentCapability::ReadOnly);
    let server = Server::new(Arc::new(host), RunRef("r".into()), Bounds::default());
    let served = tokio::spawn(e.serve(server));
    let mut c = connect_with(&path, format!("{secret}\n").as_bytes()).await;
    c.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n")
        .await
        .unwrap();
    let (r, mut w) = c.into_split();
    let mut line = String::new();
    BufReader::new(r).read_line(&mut line).await.unwrap();
    let v: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(
        v,
        serde_json::json!({"jsonrpc": "2.0", "id": 1, "result": {}})
    );
    w.shutdown().await.unwrap();
    drop(w);
    let end = tokio::time::timeout(WAIT, served).await.unwrap().unwrap();
    assert_eq!(end, End::Closed);
}

#[tokio::test]
async fn serve_reports_a_run_that_never_connected() {
    let d = dir();
    let e = quick(Endpoint::bind(d.path()).unwrap());
    let host = FakeHost::new(AgentKind::Lead, SubagentCapability::ReadOnly);
    let server = Server::new(Arc::new(host), RunRef("r".into()), Bounds::default());
    let end = tokio::time::timeout(WAIT, e.serve(server)).await.unwrap();
    assert_eq!(end, End::NeverConnected);
}

#[test]
fn the_bounds_are_the_agreed_ones() {
    assert_eq!(endpoint::DEADLINE, Duration::from_secs(10));
    assert_eq!(endpoint::ATTEMPT_TIME, Duration::from_secs(5));
    assert_eq!(endpoint::SECRET_LINE_MAX, 128);
}

// ---- the --mcp-config file (M6-host): the secret on no command line ---------------------

/// The file's folder and the file, with their modes.
fn modes(config: &Path) -> (u32, u32) {
    let m = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    (m(config.parent().unwrap()), m(config))
}

#[tokio::test]
async fn the_config_file_holds_the_secret_0600_in_a_fresh_0700_folder() {
    let d = dir();
    let mut e = Endpoint::bind(d.path()).unwrap();
    let config = e.write_config("/usr/bin/armctl").unwrap();
    assert!(config.is_absolute());
    assert_eq!(config.parent().unwrap().parent().unwrap(), d.path());
    assert_eq!(modes(&config), (0o700, 0o600));
    let file: serde_json::Value = serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
    let server = &file["mcpServers"]["armageddon"];
    assert_eq!(server["env"][SECRET_ENV], e.secret());
    assert_eq!(server["args"][2], e.path().to_str().unwrap());
    drop(e);
    assert!(!config.exists());
    assert!(!config.parent().unwrap().exists());
}

#[tokio::test]
async fn the_config_file_goes_once_armctl_mcp_connects() {
    let d = dir();
    let mut e = Endpoint::bind(d.path()).unwrap();
    let config = e.write_config("/usr/bin/armctl").unwrap();
    e.parent().set(our_parent());
    let (path, secret) = (e.path().to_owned(), e.secret().to_owned());
    let accepted = tokio::spawn(e.accept());
    let _c = connect_with(&path, format!("{secret}\n").as_bytes()).await;
    let _s = tokio::time::timeout(WAIT, accepted)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(!config.exists());
    assert!(!config.parent().unwrap().exists());
}

#[tokio::test]
async fn the_config_file_goes_at_the_deadline() {
    let d = dir();
    let mut e = quick(Endpoint::bind(d.path()).unwrap());
    let config = e.write_config("/usr/bin/armctl").unwrap();
    let end = tokio::time::timeout(WAIT, e.accept()).await.unwrap();
    assert_eq!(end.err(), Some(End::NeverConnected));
    assert!(!config.exists());
    assert!(!config.parent().unwrap().exists());
}

#[tokio::test(start_paused = true)]
async fn a_pid_at_the_bind_deadline_before_the_first_poll_is_also_late() {
    let d = dir();
    let e = quick(Endpoint::bind(d.path()).unwrap());
    let path = e.path().to_owned();
    tokio::time::advance(Duration::from_millis(600)).await;
    e.parent().set(our_parent());
    let now = tokio::time::Instant::now();
    let end = tokio::time::timeout(WAIT, e.accept()).await.unwrap();
    assert_eq!(end.err(), Some(End::NeverConnected));
    assert_eq!(now.elapsed(), Duration::ZERO);
    assert!(!path.exists());
}

#[tokio::test]
async fn debug_format_never_reveals_endpoint_secret() {
    let d = dir();
    let e = Endpoint::bind(d.path()).unwrap();
    let secret = e.secret().to_owned();
    let dbg = format!("{e:?} {e:#?}");
    assert!(!dbg.contains(&secret), "secret leaked in Debug: {dbg}");
    assert!(dbg.contains("[redacted]"), "{dbg}");
}

#[tokio::test]
async fn concurrent_auth_attempts_are_capped_at_sixteen() {
    let d = dir();
    let e = Endpoint::bind(d.path())
        .unwrap()
        .with_bounds(Duration::from_secs(5), Duration::from_secs(5));
    e.parent().set(our_parent());
    let (path, secret) = (e.path().to_owned(), e.secret().to_owned());
    let mut accepted = tokio::spawn(e.accept());

    // Hold 16 silent connections open at the cap.
    let mut held = Vec::new();
    for _ in 0..16 {
        held.push(UnixStream::connect(&path).await.unwrap());
    }
    // Give the accept loop a moment to register all 16.
    tokio::time::sleep(Duration::from_millis(50)).await;
    // A 17th connection carrying the valid secret must wait while all 16 slots are full.
    let _good = connect_with(&path, format!("{secret}\n").as_bytes()).await;
    assert!(
        tokio::time::timeout(Duration::from_millis(150), &mut accepted)
            .await
            .is_err(),
        "17th concurrent auth attempt must not be accepted while 16 slots are full"
    );

    // Releasing one slot admits the queued valid connection promptly.
    drop(held.pop());
    let stream = tokio::time::timeout(WAIT, accepted).await.unwrap().unwrap();
    assert!(stream.is_ok(), "{stream:?}");
}
