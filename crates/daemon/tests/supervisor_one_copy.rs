//! One copy of each bridge (SPEC §7.2): each running bridge's process is recorded while it
//! runs and its record goes once it is reaped; a bridge that exits 75 because another copy
//! holds its folder says so in its log, then backs off; and a second daemon on a data folder
//! another holds leaves that daemon's bridges alone.

#![allow(
    clippy::unwrap_used,
    clippy::panic,
    clippy::expect_used,
    clippy::unreachable
)]

mod common;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use armageddon_core::bridge_run::backoff::Backoff;
use armageddon_core::bridge_run::log::{DaemonEvent, Event, LogLine};
use armageddon_core::clock::SystemClock;
use armageddon_core::token::Token;
use armageddon_proto::local_api::bridges::{Exit, StopReason};
use armageddond::daemon::Daemon;
use armageddond::supervisor::{
    BridgeCommand, BridgeId, Launch, RunState, Supervisor, SupervisorConfig, Timing,
};
use common::api::{Harness, Options, command, until};
use serde_json::{Value, json};

fn supervisor(root: &Path) -> Supervisor {
    Supervisor::new(SupervisorConfig {
        daemon_url: "http://127.0.0.1:47999".to_owned(),
        state_root: root.join("bridges"),
        records: root.join("run/groups"),
        inherited_env: vec![("PATH".to_owned(), "/usr/bin:/bin".to_owned())],
        timing: Timing {
            grace: Duration::from_millis(300),
            backoff: Backoff::new(
                Duration::from_secs(60),
                Duration::from_secs(60),
                Duration::from_secs(600),
            ),
        },
        clock: Arc::new(SystemClock),
        changes: Arc::new(armageddond::changes::Changes::new()),
    })
}

fn sh(script: &str) -> Launch {
    Launch {
        id: slack(),
        command: BridgeCommand {
            program: "/bin/sh".to_owned(),
            args: vec!["-c".to_owned(), script.to_owned()],
            env: Vec::new(),
            cwd: None,
        },
        token: Token::new("armb_q8Hk2vXyZ0123456789abcdefghijklmnopqrstuv"),
        secrets: Vec::new(),
    }
}

fn slack() -> BridgeId {
    BridgeId::try_from("slack").unwrap()
}

/// The bridge's record, as the daemon wrote it.
fn record(root: &Path) -> Option<Value> {
    let bytes = std::fs::read(root.join("run/groups/slack")).ok()?;
    Some(serde_json::from_slice(&bytes).unwrap())
}

async fn state_until(sup: &Supervisor, what: &str, pred: impl Fn(&RunState) -> bool) -> RunState {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let state = sup.status(&slack()).unwrap();
        if pred(&state) {
            return state;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}: {state:?}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn events(sup: &Supervisor) -> Vec<DaemonEvent> {
    sup.log_since(&slack(), 0, 100)
        .into_iter()
        .filter_map(|line| match line {
            LogLine::Daemon(d) => match d.event {
                Event::Known(e) => Some(e),
                Event::Other(_) => None,
            },
            _ => None,
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_running_bridge_is_recorded_and_its_record_goes_once_it_is_reaped() {
    let root = tempfile::tempdir().unwrap();
    let sup = supervisor(root.path());

    // Stopped.
    sup.start(sh("exec sleep 60")).unwrap();
    let RunState::Running { pid, .. } =
        state_until(&sup, "running", |s| matches!(s, RunState::Running { .. })).await
    else {
        unreachable!()
    };
    let written = record(root.path()).unwrap();
    assert_eq!(
        (&written["bridge"], &written["pid"]),
        (&json!("slack"), &json!(pid))
    );
    assert!(written["start"].as_u64().is_some(), "{written}");
    sup.stop(&slack(), StopReason::Disabled).await.unwrap();
    assert_eq!(record(root.path()), None);

    // Exited unasked, once the test has seen its record (or after 30 s).
    let go = root.path().join("go");
    sup.start(sh(&format!(
        "n=0; while [ ! -e '{}' ] && [ $n -lt 600 ]; do sleep 0.05; n=$((n+1)); done; exit 3",
        go.display()
    )))
    .unwrap();
    state_until(&sup, "running", |s| matches!(s, RunState::Running { .. })).await;
    assert!(record(root.path()).is_some());
    std::fs::write(&go, "").unwrap();
    state_until(&sup, "exited", |s| matches!(s, RunState::Exited { .. })).await;
    assert_eq!(record(root.path()), None);
    sup.stop(&slack(), StopReason::Shutdown).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn an_exit_75_says_another_copy_holds_the_folder_and_backs_off() {
    let root = tempfile::tempdir().unwrap();
    let sup = supervisor(root.path());
    let folder = root.path().join("bridges/slack");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("lock"), "4242\n").unwrap();

    sup.start(sh("exit 75")).unwrap();
    let state = state_until(&sup, "exited", |s| matches!(s, RunState::Exited { .. })).await;
    let RunState::Exited {
        exit, restart_at, ..
    } = state
    else {
        unreachable!()
    };
    assert_eq!(exit, Exit::Code { code: 75 });
    assert!(restart_at.is_some(), "it backs off, as any exit");
    let first = events(&sup);
    let [_started, held, exited, scheduled] = first.as_slice() else {
        panic!("{first:?}");
    };
    assert_eq!(*held, DaemonEvent::StateDirHeld { holder: Some(4242) });
    assert!(
        matches!(
            exited,
            DaemonEvent::Exited {
                exit: Exit::Code { code: 75 },
                ..
            }
        ),
        "{exited:?}"
    );
    assert!(matches!(scheduled, DaemonEvent::RestartScheduled { .. }));
    sup.stop(&slack(), StopReason::Shutdown).await.unwrap();

    // A lock that names no pid: none.
    std::fs::write(folder.join("lock"), "").unwrap();
    sup.start(sh("exit 75")).unwrap();
    state_until(&sup, "exited", |s| matches!(s, RunState::Exited { .. })).await;
    assert!(
        events(&sup).contains(&DaemonEvent::StateDirHeld { holder: None }),
        "{:?}",
        events(&sup)
    );
    sup.stop(&slack(), StopReason::Shutdown).await.unwrap();

    // Any other code says nothing of the folder.
    let other = tempfile::tempdir().unwrap();
    let sup = supervisor(other.path());
    sup.start(sh("exit 74")).unwrap();
    state_until(&sup, "exited", |s| matches!(s, RunState::Exited { .. })).await;
    assert!(
        !events(&sup)
            .iter()
            .any(|e| matches!(e, DaemonEvent::StateDirHeld { .. })),
        "{:?}",
        events(&sup)
    );
    sup.stop(&slack(), StopReason::Shutdown).await.unwrap();
}

/// Ends the daemon's bridge by its pid when the test fails: a failing test doesn't stop the
/// daemon it holds, which still holds its bridge then (so the pid is still that bridge's). A
/// test that passes stops the daemon, which ends it.
struct Ended(u32);

impl Drop for Ended {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            return;
        }
        let _ = std::process::Command::new("kill")
            .args(["-KILL", &self.0.to_string()])
            .stderr(std::process::Stdio::null())
            .status();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_daemon_on_a_held_data_folder_leaves_the_first_s_bridges_alone() {
    let h = Harness::start(Options::default()).await;
    let mut app = h.app().await;
    h.script("slack-bridge", "exec sleep 60");
    app.ok(
        "bridges.register",
        command("slack", "Slack", "slack-bridge", &[], json!([])),
    )
    .await;
    let mut pid = None;
    until("the bridge to run", async || {
        pid = h.daemon().bridge_pid(&slack());
        pid.is_some()
    })
    .await;
    let pid = pid.unwrap();
    let _ended = Ended(pid);

    let refused = Daemon::start(h.config()).await.err().unwrap();
    assert_eq!(refused.exit_code(), 69, "{refused}");
    // Past any grace a reap would have taken.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(h.daemon().bridge_pid(&slack()), Some(pid));
    // The first daemon reaps its bridge at once should it end: `kill -0` finds no zombie.
    let alive = std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(alive.success(), "the first daemon's bridge was ended");
    h.stop_now().await;
}
