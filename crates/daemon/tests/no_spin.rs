//! A bridge that exits at once, again and again, at SPEC §7.2's real schedule
//! (1 s, 2 s, …), doesn't spin. Alone in its own test binary, so the CPU time it
//! measures is this test's.
//!
//! The CPU is measured over the backoff's wait alone, where spinning would show and nothing
//! else runs: a start's fork and exec cost what a busy host makes them cost, so they're left
//! out. The count of starts catches a restart without backoff.

// Test helpers state what they expect with unwrap and panic, as tests do; clippy.toml's
// test allowance covers #[test] functions only, not the helpers beside them.
#![allow(clippy::unwrap_used, clippy::panic, clippy::unreachable)]

use std::sync::Arc;
use std::time::{Duration, Instant};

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

/// The supervisor's lines for `id` that are `event`.
fn lines(sup: &Supervisor, id: &BridgeId, event: fn(&DaemonEvent) -> bool) -> Vec<DaemonEvent> {
    sup.log_since(id, 0, 100)
        .into_iter()
        .filter_map(|line| match line {
            LogLine::Daemon(DaemonLine {
                event: Event::Known(e),
                ..
            }) if event(&e) => Some(e),
            _ => None,
        })
        .collect()
}

fn started(e: &DaemonEvent) -> bool {
    matches!(e, DaemonEvent::Started)
}

fn scheduled(e: &DaemonEvent) -> bool {
    matches!(e, DaemonEvent::RestartScheduled { .. })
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
    let begun = Instant::now();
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
    // The second restart scheduled, 2 s after the second start ended: from here the
    // supervisor only waits.
    let restart_at = loop {
        let lines = lines(&sup, &id, scheduled);
        if let Some(DaemonEvent::RestartScheduled { at }) = lines.get(1) {
            break jiff::Timestamp::from(*at);
        }
        assert!(
            begun.elapsed() < Duration::from_secs(30),
            "no second restart scheduled"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    // Started at 0 s and after 1 s: never sooner, however slow the host.
    let second = begun.elapsed();
    assert!(
        second >= Duration::from_millis(900),
        "the second restart was scheduled after {second:?}: no backoff"
    );
    let from = cpu();
    let waiting = Instant::now();
    // Each reading finished before the restart's time is one the third start's spawn can't be
    // in: the supervisor sleeps till then at least.
    let mut until = None;
    loop {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let reading = cpu();
        if jiff::Timestamp::now() >= restart_at {
            break;
        }
        until = Some((reading, waiting.elapsed()));
    }
    let Some((to, window)) = until else {
        panic!("no reading before the restart at {restart_at}");
    };
    let used = to - from;
    // The third start comes, and no fourth this soon.
    while lines(&sup, &id, started).len() < 3 {
        assert!(begun.elapsed() < Duration::from_secs(30), "no third start");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let starts = lines(&sup, &id, started).len();
    let after = begun.elapsed();
    sup.stop(&id, StopReason::Shutdown).await.unwrap();
    // Starts at 0 s, after 1 s and after 1 + 2 s: the fourth would be 4 s after the third.
    assert_eq!(starts, 3, "{starts} starts in {after:?}");
    assert!(
        window >= Duration::from_millis(500),
        "a window of {window:?}"
    );
    assert!(
        used < Duration::from_millis(20),
        "{used:?} of CPU in {window:?} of the backoff's wait"
    );
    eprintln!("{used:?} of CPU in {window:?} of the backoff's wait");
}
