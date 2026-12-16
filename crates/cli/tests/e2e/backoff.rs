//! A command bridge killed three times running comes back after 1 s, then 2 s, then 4 s (SPEC
//! §7.2), its status saying so meanwhile, and its log holding the daemon's lines.
//!
//! §7.2 resets the delay only after 10 minutes of running, and the daemon also starts it from
//! 1 s when the person starts the bridge. A hello resets nothing: each kill here comes right
//! after the hello, and the delay still climbs.

use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};

use crate::harness::{E2e, signal, time};

/// How far the restart may come after its time: the supervisor's wake, a spawn and a hello.
const LATE: SignedDuration = SignedDuration::from_millis(1500);

#[tokio::test(flavor = "multi_thread")]
async fn a_killed_command_bridge_comes_back_after_1_2_then_4_seconds() {
    let mut e2e = E2e::start().await;
    let mut api = e2e.api().await;
    e2e.command_mock(&mut api, "slack", "slack").await;
    let id = "slack".try_into().unwrap();
    let mut started_after = Timestamp::UNIX_EPOCH;
    let mut exits = Vec::new();
    for delay in [1, 2, 4] {
        let delay = SignedDuration::from_secs(delay);
        // Its hello, from a process started after the last exit.
        let started = e2e
            .until("bridges", "the bridge said hello", async |api| {
                let b = api.ok("bridges.get", json!({"id": "slack"})).await;
                let started = time(&b["process_started_at"])?;
                (b["status"]["state"] == "ok" && started > started_after).then_some(started)
            })
            .await;
        let pid = e2e.running().bridge_pid(&id).expect("it runs");
        signal(pid, "KILL");

        let exited = e2e
            .until("bridges", "the status says it exited", async |api| {
                let b = api.ok("bridges.get", json!({"id": "slack"})).await;
                (b["status"]["state"] == "exited").then_some(b["status"].clone())
            })
            .await;
        assert_eq!(
            exited["exit"],
            json!({"kind": "signal", "signal": 9}),
            "{exited}"
        );
        assert_eq!(time(&exited["started_at"]), Some(started), "{exited}");
        let since = time(&exited["since"]).unwrap();
        let restart_at = time(&exited["restart_at"]).expect("a restart is scheduled");
        assert_eq!(restart_at.duration_since(since), delay, "{exited}");

        started_after = since;
        let again = e2e
            .until("bridges", "it started again", async |api| {
                let b = api.ok("bridges.get", json!({"id": "slack"})).await;
                time(&b["process_started_at"]).filter(|at| *at > since)
            })
            .await;
        let after = again.duration_since(since);
        assert!(
            after >= delay && after < delay + LATE,
            "back {after:?} after the exit, for a delay of {delay:?}"
        );
        exits.push((since, delay));
    }

    // The log has the daemon's lines: each exit, its signal, and when it starts again.
    let log = api
        .ok("bridges.log", json!({"id": "slack", "limit": 1000}))
        .await;
    let daemon: Vec<&Value> = log["lines"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|l| l["stream"] == "daemon")
        .collect();
    let mut scheduled = Vec::new();
    for pair in daemon.windows(2) {
        let (exit, next) = (pair[0], pair[1]);
        if exit["event"]["kind"] == "exited" {
            assert_eq!(
                exit["event"]["exit"],
                json!({"kind": "signal", "signal": 9}),
                "{exit}"
            );
            assert_eq!(next["event"]["kind"], "restart_scheduled", "{next}");
            let at = time(&exit["at"]).unwrap();
            let restart = time(&next["event"]["at"]).unwrap();
            scheduled.push((at, restart.duration_since(at)));
        }
    }
    // A line's `at` is when it was written, a few microseconds after the exit it tells.
    let delays: Vec<i128> = scheduled.iter().map(|s| to_50_ms(s.1)).collect();
    assert_eq!(delays, [1000, 2000, 4000], "{daemon:?}");
    let starts = daemon
        .iter()
        .filter(|l| l["event"]["kind"] == "started")
        .count();
    assert_eq!(starts, 4, "{daemon:?}");
    assert_eq!(scheduled.len(), exits.len());
    e2e.stop().await;
}

/// `d` in milliseconds, to the nearest 50: a few microseconds either side of a whole second
/// read as that second.
fn to_50_ms(d: SignedDuration) -> i128 {
    (d.as_millis() + 25).div_euclid(50) * 50
}

#[test]
fn a_delay_reads_to_the_nearest_50_ms() {
    let micros = SignedDuration::from_micros;
    assert_eq!(to_50_ms(micros(999_999)), 1000);
    assert_eq!(to_50_ms(micros(1_000_012)), 1000);
    assert_eq!(to_50_ms(micros(2_024_000)), 2000);
    assert_eq!(to_50_ms(micros(3_976_000)), 4000);
}
