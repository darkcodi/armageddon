//! A bridge that exits at once, again and again, at SPEC §7.2's real schedule
//! (1 s, 2 s, …), doesn't spin. Alone in its own test binary, so the CPU time it
//! measures is this test's.

// Test helpers state what they expect with unwrap and panic, as tests do; clippy.toml's
// test allowance covers #[test] functions only, not the helpers beside them.
#![allow(clippy::unwrap_used, clippy::panic, clippy::unreachable)]

use std::sync::Arc;
use std::time::Duration;

use armageddon_core::bridge_run::log::{DaemonEvent, DaemonLine, Event, LogLine};
use armageddon_core::clock::SystemClock;
use armageddon_core::token::Token;
use armageddon_proto::local_api::bridges::StopReason;
use armageddond::supervisor::{
    BridgeCommand, BridgeId, Launch, Supervisor, SupervisorConfig, Timing,
};

/// CPU seconds this process has used, all threads.
#[allow(unsafe_code)]
fn cpu() -> Duration {
    // SAFETY: an all-zero rusage is a valid value of a plain C struct.
    let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: `ru` is valid for writes of a rusage.
    let rc = unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut ru) };
    assert_eq!(rc, 0);
    let t = |tv: libc::timeval| {
        Duration::from_secs(tv.tv_sec as u64) + Duration::from_micros(tv.tv_usec as u64)
    };
    t(ru.ru_utime) + t(ru.ru_stime)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bridge_that_keeps_exiting_does_not_spin() {
    let dir = tempfile::tempdir().unwrap();
    let sup = Supervisor::new(SupervisorConfig {
        daemon_url: "http://127.0.0.1:47999".to_owned(),
        state_root: dir.path().join("bridges"),
        records: dir.path().join("run/groups"),
        inherited_env: vec![("PATH".to_owned(), "/usr/bin:/bin".to_owned())],
        timing: Timing::default(),
        clock: Arc::new(SystemClock),
        changes: Arc::new(armageddond::changes::Changes::new()),
    });
    let id = BridgeId::try_from("slack").unwrap();
    let before = cpu();
    sup.start(Launch {
        id: id.clone(),
        command: BridgeCommand {
            program: "/bin/sh".to_owned(),
            args: vec!["-c".to_owned(), "exit 1".to_owned()],
            env: Vec::new(),
            cwd: None,
        },
        token: Token::new("armb_q8Hk2vXyZ0123456789abcdefghijklmnopqrstuv"),
        secrets: Vec::new(),
    })
    .unwrap();
    // Starts at 0 s, after 1 s and after 1 + 2 s: three in 3.5 s.
    tokio::time::sleep(Duration::from_millis(3500)).await;
    let used = cpu() - before;
    let starts = sup
        .log_since(&id, 0, 100)
        .iter()
        .filter(|l| {
            matches!(
                l,
                LogLine::Daemon(DaemonLine {
                    event: Event::Known(DaemonEvent::Started),
                    ..
                })
            )
        })
        .count();
    sup.stop(&id, StopReason::Shutdown).await.unwrap();
    assert!((2..=3).contains(&starts), "{starts} starts in 3.5 s");
    assert!(
        used < Duration::from_millis(100),
        "{used:?} of CPU in 3.5 s"
    );
    eprintln!("{starts} starts, {used:?} of CPU in 3.5 s");
}
