//! The harness's backstop: a failing test ends its own processes, a child it forgot included,
//! and nobody else's. Two tests' daemons run at once; one fails; the other's bridge lives on.

use std::os::unix::process::ExitStatusExt as _;
use std::process::{Command, Stdio};

use serde_json::json;

use crate::harness::{DEADLINE, E2e, alive};

/// `id`'s bridge, once it said hello: its pid.
async fn said_hello(e2e: &E2e) -> u32 {
    let mut api = e2e.api().await;
    e2e.command_mock(&mut api, "slack", "slack").await;
    e2e.until("bridges", "the bridge said hello", async |api| {
        let b = api.ok("bridges.get", json!({"id": "slack"})).await;
        (b["status"]["state"] == "ok").then_some(())
    })
    .await;
    e2e.running()
        .bridge_pid(&"slack".try_into().unwrap())
        .expect("it runs")
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failing_test_ends_its_own_children_and_no_other_s() {
    let failing = E2e::start().await;
    let other = E2e::start().await;
    let failing_bridge = said_hello(&failing).await;
    let other_bridge = said_hello(&other).await;
    // A child the failing test started and forgot: its state folder is under the test's.
    let mut forgotten = Command::new("sleep")
        .arg("600")
        .env(
            "ARMAGEDDON_STATE_DIR",
            failing.path("url-bridges/forgotten"),
        )
        .stdin(Stdio::null())
        .spawn()
        .unwrap();
    assert!(alive(forgotten.id()));

    let failed = tokio::spawn(async move {
        let _held = failing;
        panic!("the failing test fails");
    })
    .await;
    assert!(failed.is_err_and(|e| e.is_panic()));

    assert!(!alive(failing_bridge), "its bridge ended with it");
    // The backstop ended what it forgot: SIGKILL, waited for with the deadline.
    let (ended, exit) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = ended.send(forgotten.wait());
    });
    let exit = exit.recv_timeout(DEADLINE).unwrap().unwrap();
    assert_eq!(exit.signal(), Some(9), "{exit:?}");
    assert!(alive(other_bridge), "the other test's bridge lives on");
    let mut api = other.api().await;
    let b = api.ok("bridges.get", json!({"id": "slack"})).await;
    assert_eq!(b["status"]["state"], "ok", "{b}");
    assert_eq!(
        other.running().bridge_pid(&"slack".try_into().unwrap()),
        Some(other_bridge)
    );
    let mut other = other;
    other.stop().await;
    assert!(!alive(other_bridge));
}
