//! The process ends soon after the daemon stops, even with a keyring call held.

#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

use std::time::{Duration, Instant};

use armageddond::daemon::run_on;

#[test]
fn a_blocking_call_still_held_doesnt_hold_the_runtime_s_end() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let started = Instant::now();
    let answer = run_on(
        runtime,
        async {
            // A keyring call held by a dialog nobody answers; its waiter gives up.
            let held = tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_secs(60)));
            let _ = tokio::time::timeout(Duration::from_millis(100), held).await;
            7
        },
        Duration::from_secs(1),
    );
    assert_eq!(answer, 7);
    // The bound, and a margin.
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
}
