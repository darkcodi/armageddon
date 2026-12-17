//! The command-mode supervisor against real child processes (SPEC §7.2), with the
//! grace period and the backoff shrunk. Elapsed times are checked with bounds, never
//! equality.

// Test helpers state what they expect with unwrap and panic, as tests do; clippy.toml's
// test allowance covers #[test] functions only, not the helpers beside them.
#![allow(clippy::unwrap_used, clippy::panic, clippy::unreachable)]

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use armageddon_core::bridge_run::backoff::Backoff;
use armageddon_core::bridge_run::env::inherited;
use armageddon_core::bridge_run::log::{
    BridgeLine, DaemonEvent, Event, LogLine, MAX_BYTES, MAX_LINE, MAX_LINES,
};
use armageddon_core::clock::{Clock, SystemClock};
use armageddon_core::secrets::SecretValue;
use armageddon_core::token::{REDACTED, Token};
use armageddon_proto::local_api::LogLevel;
use armageddon_proto::local_api::bridges::{Exit, SpawnFailure, StopReason};
use armageddond::supervisor::{
    BridgeCommand, BridgeId, Launch, RunState, Supervisor, SupervisorConfig, SupervisorError,
    Timing,
};
use tokio::sync::watch;

const TOKEN: &str = "armb_q8Hk2vXyZ0123456789abcdefghijklmnopqrstuv";
const URL: &str = "http://127.0.0.1:47999";

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// Grace 300 ms; backoff 20 ms doubling to 160 ms, reset after 500 ms of running.
fn quick() -> Timing {
    Timing {
        grace: ms(300),
        backoff: Backoff::new(ms(20), ms(160), ms(500)),
    }
}

/// A restart schedule slow enough that a test sees one run only.
fn one_run() -> Timing {
    Timing {
        grace: ms(300),
        backoff: Backoff::new(
            Duration::from_secs(60),
            Duration::from_secs(60),
            Duration::from_secs(600),
        ),
    }
}

fn kv(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

struct Fixture {
    dir: tempfile::TempDir,
    sup: Supervisor,
}

fn fixture(timing: Timing) -> Fixture {
    with_clock(timing, Arc::new(SystemClock))
}

fn with_clock(timing: Timing, clock: Arc<dyn Clock>) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let sup = Supervisor::new(SupervisorConfig {
        daemon_url: URL.to_owned(),
        state_root: dir.path().join("bridges"),
        records: dir.path().join("run/groups"),
        inherited_env: kv(&[("PATH", "/usr/bin:/bin"), ("HOME", "/home/test")]),
        timing,
        clock,
        changes: Arc::new(armageddond::changes::Changes::new()),
    });
    Fixture { dir, sup }
}

fn id(s: &str) -> BridgeId {
    BridgeId::try_from(s).unwrap()
}

fn sh(bridge: &str, script: &str) -> Launch {
    Launch {
        id: id(bridge),
        command: BridgeCommand {
            program: "/bin/sh".to_owned(),
            args: vec!["-c".to_owned(), script.to_owned()],
            env: Vec::new(),
            cwd: None,
        },
        token: Token::new(TOKEN),
        secrets: Vec::new(),
    }
}

async fn until(
    rx: &mut watch::Receiver<RunState>,
    what: &str,
    pred: impl Fn(&RunState) -> bool,
) -> RunState {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        {
            let s = rx.borrow_and_update();
            if pred(&s) {
                return s.clone();
            }
        }
        if tokio::time::timeout_at(deadline, rx.changed())
            .await
            .is_err()
        {
            panic!("timed out waiting for {what}; state {:?}", *rx.borrow());
        }
    }
}

/// Waits until the log satisfies `pred`, and returns it.
async fn log_until(
    sup: &Supervisor,
    bridge: &str,
    pred: impl Fn(&[LogLine]) -> bool,
) -> Vec<LogLine> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let log = sup.log_since(&id(bridge), 0, usize::MAX);
        if pred(&log) {
            return log;
        }
        assert!(
            Instant::now() < deadline,
            "timed out; log: {:?}",
            log.iter().rev().take(5).collect::<Vec<_>>()
        );
        tokio::time::sleep(ms(10)).await;
    }
}

/// The bridge's own lines, stdout and stderr.
fn bridge_lines(log: &[LogLine]) -> Vec<&BridgeLine> {
    log.iter()
        .filter_map(|l| match l {
            LogLine::Stdout(b) | LogLine::Stderr(b) => Some(b),
            LogLine::Daemon(_) => None,
        })
        .collect()
}

fn out(log: &[LogLine]) -> Vec<&str> {
    bridge_lines(log).iter().map(|l| l.text.as_str()).collect()
}

/// The supervisor's own events, with when each was logged.
fn events(log: &[LogLine]) -> Vec<(jiff::Timestamp, &DaemonEvent)> {
    log.iter()
        .filter_map(|l| match l {
            LogLine::Daemon(d) => match &d.event {
                Event::Known(e) => Some((d.at.as_jiff(), e)),
                Event::Other(_) => None,
            },
            _ => None,
        })
        .collect()
}

fn started(log: &[LogLine]) -> usize {
    events(log)
        .iter()
        .filter(|(_, e)| matches!(e, DaemonEvent::Started))
        .count()
}

/// Exited, and to start again by itself.
fn backing_off(s: &RunState) -> bool {
    matches!(
        s,
        RunState::Exited {
            restart_at: Some(_),
            ..
        }
    )
}

/// Exited, and waiting for the person.
fn waiting(s: &RunState) -> bool {
    matches!(
        s,
        RunState::Exited {
            restart_at: None,
            ..
        }
    )
}

/// Whether a process is gone: no such process, within 2 s (a killed grandchild may be
/// a zombie for a moment until whoever inherited it reaps it).
#[allow(unsafe_code)]
async fn gone(pid: i32) -> bool {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        // SAFETY: kill(2) with signal 0 only checks; it takes no pointers.
        let rc = unsafe { libc::kill(pid, 0) };
        if rc != 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
            return true;
        }
        if Instant::now() > deadline {
            return false;
        }
        tokio::time::sleep(ms(20)).await;
    }
}

// The environment ------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn a_bridge_sees_exactly_its_environment() {
    let dir = tempfile::tempdir().unwrap();
    let polluted = kv(&[
        ("PATH", "/usr/bin:/bin"),
        ("HOME", "/home/test"),
        ("LANG", "en_GB.UTF-8"),
        ("https_proxy", "http://proxy:3128"),
        ("ANTHROPIC_API_KEY", "sk-ant-secret"),
        ("NOTIFY_SOCKET", "/run/user/1000/systemd/notify"),
        ("ARMAGEDDON_TOKEN", "the-daemon's-own"),
    ]);
    let sup = Supervisor::new(SupervisorConfig {
        daemon_url: URL.to_owned(),
        state_root: dir.path().join("bridges"),
        records: dir.path().join("run/groups"),
        inherited_env: inherited(polluted),
        timing: one_run(),
        clock: Arc::new(SystemClock),
        changes: Arc::new(armageddond::changes::Changes::new()),
    });
    let mut launch = sh("slack", "");
    launch.command.program = "/usr/bin/env".to_owned();
    launch.command.args = Vec::new();
    launch.command.env = kv(&[("SLACK_WORKSPACE", "acme"), ("LANG", "C.UTF-8")]);
    let mut rx = sup.start(launch).unwrap();
    until(&mut rx, "the exit", backing_off).await;

    let state_dir = dir.path().join("bridges/slack");
    let seen: BTreeMap<String, String> = out(&sup.log_since(&id("slack"), 0, 100))
        .iter()
        .map(|l| {
            let (k, v) = l.split_once('=').unwrap();
            (k.to_owned(), v.to_owned())
        })
        .collect();
    let expected: BTreeMap<String, String> = kv(&[
        ("ARMAGEDDON_BRIDGE_ID", "slack"),
        ("ARMAGEDDON_PROTOCOL", "1"),
        ("ARMAGEDDON_STATE_DIR", state_dir.to_str().unwrap()),
        ("ARMAGEDDON_TOKEN", REDACTED), // masked in the log, as everywhere
        ("ARMAGEDDON_URL", URL),
        ("HOME", "/home/test"),
        ("LANG", "C.UTF-8"), // the registration's extras win over inherited
        ("PATH", "/usr/bin:/bin"),
        ("SLACK_WORKSPACE", "acme"),
        ("https_proxy", "http://proxy:3128"),
    ])
    .into_iter()
    .collect();
    assert_eq!(seen, expected);
    let mode = std::fs::metadata(&state_dir).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o700);
    sup.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_bridge_runs_in_its_state_folder_with_stdin_closed() {
    let f = fixture(one_run());
    let mut rx = f
        .sup
        .start(sh(
            "jira",
            r#"echo "cwd=$(pwd -P)"; if read -r x; then echo "stdin=$x"; else echo stdin=eof; fi"#,
        ))
        .unwrap();
    until(&mut rx, "the exit", backing_off).await;
    let state_dir = f.dir.path().join("bridges/jira").canonicalize().unwrap();
    let log = f.sup.log_since(&id("jira"), 0, 100);
    assert_eq!(
        out(&log),
        [format!("cwd={}", state_dir.display()).as_str(), "stdin=eof"]
    );

    // A registered working folder wins.
    let mut launch = sh("jira", r#"echo "cwd=$(pwd -P)""#);
    let cwd = f.dir.path().canonicalize().unwrap();
    launch.command.cwd = Some(cwd.clone());
    f.sup.restart(launch, StopReason::Restart).await.unwrap();
    let log = log_until(&f.sup, "jira", |l| out(l).len() == 3).await;
    assert_eq!(out(&log)[2], format!("cwd={}", cwd.display()));
    f.sup.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_registration_may_not_set_armageddon_variables() {
    let f = fixture(one_run());
    let mut launch = sh("slack", "exit 0");
    launch.command.env = kv(&[("ARMAGEDDON_TOKEN", "mine")]);
    assert!(
        matches!(f.sup.start(launch), Err(SupervisorError::ReservedVariable(n)) if n == "ARMAGEDDON_TOKEN")
    );
    assert!(f.sup.status(&id("slack")).is_none());
}

#[test]
fn bridge_ids_follow_the_spec_grammar() {
    for ok in ["slack", "a", "jira-2", "0abc", &"a".repeat(40)] {
        assert!(BridgeId::try_from(ok).is_ok(), "{ok}");
    }
    for bad in [
        "",
        "..",
        "a/b",
        "-slack",
        "Slack",
        "a_b",
        "a.b",
        &"a".repeat(41),
    ] {
        assert!(BridgeId::try_from(bad).is_err(), "{bad}");
    }
}

// The log ----------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn the_log_keeps_the_last_ten_thousand_lines() {
    let f = fixture(one_run());
    let mut rx = f.sup.start(sh("slack", "seq 1 12000")).unwrap();
    until(&mut rx, "the exit", backing_off).await;
    let log = f.sup.log_since(&id("slack"), 0, usize::MAX);
    assert_eq!(log.len(), MAX_LINES);
    let lines = out(&log);
    // "started" was the oldest line and is gone; the exit and the restart's time are the
    // newest. The rest are the bridge's last lines, in order.
    let kept: Vec<&DaemonEvent> = events(&log).into_iter().map(|(_, e)| e).collect();
    assert!(
        matches!(
            kept[..],
            [
                DaemonEvent::Exited { .. },
                DaemonEvent::RestartScheduled { .. }
            ]
        ),
        "{kept:?}"
    );
    assert_eq!(lines.len(), MAX_LINES - 2);
    let first: usize = 12000 - lines.len() + 1;
    let want: Vec<String> = (first..=12000).map(|i| i.to_string()).collect();
    assert_eq!(lines, want.iter().map(String::as_str).collect::<Vec<_>>());
    f.sup.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_log_keeps_at_most_five_mebibytes() {
    let f = fixture(one_run());
    // 6,144 lines of 1,023 bytes: 6 MiB of text.
    let mut rx = f
        .sup
        .start(sh("slack", r#"yes "$(printf '%01023d' 7)" | head -n 6144"#))
        .unwrap();
    until(&mut rx, "the exit", backing_off).await;
    let log = f.sup.log_since(&id("slack"), 0, usize::MAX);
    let bytes: usize = out(&log).iter().map(|l| l.len()).sum();
    assert!(bytes <= MAX_BYTES, "{bytes}");
    assert!(bytes > MAX_BYTES - 2048, "{bytes}");
    assert!(out(&log).iter().all(|l| l.len() == 1023));
    f.sup.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_long_line_is_cut_and_marked() {
    let f = fixture(one_run());
    let mut rx = f
        .sup
        .start(sh(
            "slack",
            "head -c 102400 /dev/zero | tr '\\0' a; echo; echo next",
        ))
        .unwrap();
    until(&mut rx, "the exit", backing_off).await;
    let log = f.sup.log_since(&id("slack"), 0, 100);
    let lines: Vec<&BridgeLine> = log
        .iter()
        .filter_map(|l| match l {
            LogLine::Stdout(b) => Some(b),
            _ => None,
        })
        .collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0].text.len(), MAX_LINE);
    assert!(lines[0].cut);
    assert_eq!(lines[1].text, "next");
    assert!(!lines[1].cut);
    f.sup.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_token_never_reaches_the_log() {
    let f = fixture(one_run());
    let script = r#"
        echo "$ARMAGEDDON_TOKEN"
        echo "auth: Bearer $ARMAGEDDON_TOKEN, twice: $ARMAGEDDON_TOKEN"
        echo "on stderr $ARMAGEDDON_TOKEN" >&2
        head -c 16380 /dev/zero | tr '\0' x; echo "$ARMAGEDDON_TOKEN and the rest"
        printf 'no newline at the end %s' "$ARMAGEDDON_TOKEN"
    "#;
    let mut rx = f.sup.start(sh("slack", script)).unwrap();
    until(&mut rx, "the exit", backing_off).await;
    let log = f.sup.log_since(&id("slack"), 0, 100);
    let printed = format!("{log:?}");
    assert!(
        !printed.contains(TOKEN) && !printed.contains("q8Hk2v"),
        "{printed}"
    );
    let texts = out(&log);
    assert!(texts.contains(&REDACTED));
    assert!(texts.contains(&"auth: Bearer armb_[redacted], twice: armb_[redacted]"));
    assert!(texts.contains(&"on stderr armb_[redacted]"));
    assert!(texts.contains(&"no newline at the end armb_[redacted]"));
    assert!(log.iter().any(|l| matches!(l, LogLine::Stderr(_))));
    f.sup.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_log_survives_a_restart() {
    let f = fixture(quick());
    f.sup.start(sh("slack", "echo run; exit 1")).unwrap();
    let log = log_until(&f.sup, "slack", |l| out(l).len() >= 3).await;
    f.sup
        .stop(&id("slack"), StopReason::Disabled)
        .await
        .unwrap();
    assert_eq!(out(&log)[..3], ["run", "run", "run"]);
    assert!(log.windows(2).all(|w| w[0].seq() < w[1].seq()));
    assert!(started(&log) >= 3);
}

// Stopping ---------------------------------------------------------------------

/// The pids a script echoed.
fn pids(log: &[LogLine]) -> Vec<i32> {
    out(log).iter().filter_map(|l| l.parse().ok()).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bridge_that_ignores_sigterm_is_killed_with_its_children() {
    let f = fixture(quick());
    let script = "trap '' TERM; sleep 1000 & echo $!; sleep 1000 & echo $!; echo $$; wait";
    f.sup.start(sh("slack", script)).unwrap();
    let log = log_until(&f.sup, "slack", |l| pids(l).len() == 3).await;
    let t = Instant::now();
    f.sup
        .stop(&id("slack"), StopReason::Disabled)
        .await
        .unwrap();
    let took = t.elapsed();
    assert!(took >= ms(300), "{took:?}");
    assert!(took < ms(1300), "{took:?}");
    for pid in pids(&log) {
        assert!(gone(pid).await, "pid {pid} survived");
    }
    assert_eq!(f.sup.status(&id("slack")), Some(RunState::Stopped));
    // Why it stopped, that it was killed, and how it ended.
    let log = f.sup.log_since(&id("slack"), 0, 100);
    let tail: Vec<&DaemonEvent> = events(&log).into_iter().map(|(_, e)| e).collect();
    assert!(
        matches!(
            tail[..],
            [
                DaemonEvent::Started,
                DaemonEvent::Stopping {
                    reason: StopReason::Disabled
                },
                DaemonEvent::Killed { after_seconds: 0 },
                DaemonEvent::Exited {
                    exit: Exit::Signal { signal: 9 },
                    ..
                },
            ]
        ),
        "{tail:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_child_that_ignores_sigterm_is_killed_after_its_parent_exits() {
    let f = fixture(quick());
    // The leader dies on SIGTERM at once; its child ignores it.
    let script = "(trap '' TERM; echo $(sh -c 'echo $PPID'); exec sleep 1000) & sleep 1000";
    f.sup.start(sh("slack", script)).unwrap();
    let log = log_until(&f.sup, "slack", |l| pids(l).len() == 1).await;
    let t = Instant::now();
    f.sup
        .stop(&id("slack"), StopReason::Disabled)
        .await
        .unwrap();
    let took = t.elapsed();
    assert!(took >= ms(300), "{took:?}");
    assert!(took < ms(1300), "{took:?}");
    assert!(gone(pids(&log)[0]).await);
}

/// One thread, so both stops are asked before the run wakes to read why.
#[tokio::test(flavor = "current_thread")]
async fn of_two_stops_at_once_the_first_reason_is_the_one_logged() {
    let f = fixture(quick());
    f.sup.start(sh("slack", STUBBORN)).unwrap();
    log_until(&f.sup, "slack", |l| ready(l) == 1).await;
    let slack = id("slack");
    let (a, b) = tokio::join!(
        f.sup.stop(&slack, StopReason::Disabled),
        f.sup.stop(&slack, StopReason::Update),
    );
    a.unwrap();
    b.unwrap();
    let log = f.sup.log_since(&id("slack"), 0, 100);
    let reasons: Vec<StopReason> = events(&log)
        .into_iter()
        .filter_map(|(_, e)| match e {
            DaemonEvent::Stopping { reason } => Some(*reason),
            _ => None,
        })
        .collect();
    assert_eq!(reasons, [StopReason::Disabled]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cooperative_bridge_stops_at_once() {
    let f = fixture(Timing {
        grace: Duration::from_secs(5),
        ..quick()
    });
    f.sup
        .start(sh("slack", "echo $$; exec sleep 1000"))
        .unwrap();
    let log = log_until(&f.sup, "slack", |l| pids(l).len() == 1).await;
    let t = Instant::now();
    f.sup.stop(&id("slack"), StopReason::Update).await.unwrap();
    assert!(t.elapsed() < Duration::from_secs(1), "{:?}", t.elapsed());
    assert!(gone(pids(&log)[0]).await);
    // Ended by its SIGTERM: no kill, and the run's length logged.
    let log = f.sup.log_since(&id("slack"), 0, 100);
    let tail: Vec<&DaemonEvent> = events(&log).into_iter().map(|(_, e)| e).collect();
    assert!(
        matches!(
            tail[..],
            [
                DaemonEvent::Started,
                DaemonEvent::Stopping {
                    reason: StopReason::Update
                },
                DaemonEvent::Exited {
                    exit: Exit::Signal { signal: 15 },
                    ran_ms: 1..,
                },
            ]
        ),
        "{tail:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn shutdown_stops_every_bridge_at_once() {
    let f = fixture(quick());
    for name in ["one", "two", "three"] {
        f.sup
            .start(sh(name, "trap '' TERM; echo $$; sleep 1000"))
            .unwrap();
    }
    for name in ["one", "two", "three"] {
        log_until(&f.sup, name, |l| pids(l).len() == 1).await;
    }
    let t = Instant::now();
    f.sup.shutdown().await;
    let took = t.elapsed();
    assert!(took >= ms(300), "{took:?}");
    assert!(
        took < ms(1300),
        "three bridges in turn would take 900 ms or more: {took:?}"
    );
    for name in ["one", "two", "three"] {
        assert_eq!(f.sup.status(&id(name)), Some(RunState::Stopped));
        let log = f.sup.log_since(&id(name), 0, 100);
        assert!(
            events(&log).iter().any(|(_, e)| matches!(
                e,
                DaemonEvent::Stopping {
                    reason: StopReason::Shutdown
                }
            )),
            "{log:?}"
        );
    }
}

// Restarts ---------------------------------------------------------------------

/// Each announced restart time minus the time the supervisor scheduled it, in ms.
fn delays(log: &[LogLine]) -> Vec<i64> {
    events(log)
        .iter()
        .filter_map(|(logged, e)| match e {
            DaemonEvent::RestartScheduled { at } => {
                let ms = at.as_jiff().duration_since(*logged).as_secs_f64() * 1000.0;
                Some(ms.round() as i64)
            }
            _ => None,
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn restarts_back_off_to_the_cap() {
    // Keep the production reset interval outside the ten-second observation window.
    // A slow exit should not turn this into the separate long-run reset test.
    let f = fixture(Timing {
        backoff: Backoff::new(ms(20), ms(160), Duration::from_secs(600)),
        ..quick()
    });
    f.sup.start(sh("slack", "exit 1")).unwrap();
    let log = log_until(&f.sup, "slack", |l| delays(l).len() >= 6).await;
    f.sup
        .stop(&id("slack"), StopReason::Disabled)
        .await
        .unwrap();
    assert_eq!(delays(&log)[..6], [20, 40, 80, 160, 160, 160]);

    // Each start comes no sooner than the time announced before it.
    let mut announced: Option<jiff::Timestamp> = None;
    let mut checked = 0;
    for (logged, e) in events(&log) {
        match e {
            DaemonEvent::RestartScheduled { at } => announced = Some(at.as_jiff()),
            DaemonEvent::Started => {
                if let Some(at) = announced.take() {
                    assert!(logged >= at, "started at {logged}, before {at}");
                    checked += 1;
                }
            }
            _ => {}
        }
    }
    assert!(checked >= 5, "{checked}");
    assert_eq!(f.sup.status(&id("slack")), Some(RunState::Stopped));
    // Stopped while backing off or running: said so in the log, and never started again.
    let log = f.sup.log_since(&id("slack"), 0, usize::MAX);
    let last_start = events(&log)
        .iter()
        .rposition(|(_, e)| matches!(e, DaemonEvent::Started))
        .unwrap();
    assert!(
        events(&log)[last_start..].iter().any(|(_, e)| matches!(
            e,
            DaemonEvent::Stopping {
                reason: StopReason::Disabled
            }
        )),
        "{log:?}"
    );
    tokio::time::sleep(ms(400)).await;
    assert_eq!(f.sup.log_since(&id("slack"), 0, usize::MAX), log);
}

#[tokio::test(start_paused = true)]
async fn a_long_run_resets_the_backoff() {
    // Make two separate reads of the wall clock observably different, as happens
    // under load. The actual delays still run on the monotonic clock.
    #[derive(Default)]
    struct Step(std::sync::atomic::AtomicI64);
    impl Clock for Step {
        fn now(&self) -> jiff::Timestamp {
            let ms = self.0.fetch_add(2, std::sync::atomic::Ordering::Relaxed);
            jiff::Timestamp::from_millisecond(ms).unwrap()
        }
    }
    let f = with_clock(quick(), Arc::new(Step::default()));
    // The fourth run lasts 600 ms, past the 500 ms reset; the others exit at once.
    let script = r#"f="$ARMAGEDDON_STATE_DIR/runs"; n=$(( $(cat "$f" 2>/dev/null || echo 0) + 1 )); echo $n > "$f"
                    if [ $n -eq 4 ]; then sleep 0.6; fi; exit 1"#;
    f.sup.start(sh("slack", script)).unwrap();
    // Process launch and reaping can themselves take over 500 ms on a busy
    // host. Run the supervisor clock in real time only for the long child.
    // Keep the executor runnable during real I/O to prevent auto-advance.
    let deadline = Instant::now() + Duration::from_secs(10);
    for n in 1..=5 {
        if n == 4 {
            tokio::time::resume();
            log_until(&f.sup, "slack", |l| delays(l).len() >= n).await;
            tokio::time::pause();
        } else {
            if n > 1 {
                tokio::time::advance(ms(161)).await;
            }
            while delays(&f.sup.log_since(&id("slack"), 0, 100)).len() < n {
                assert!(Instant::now() < deadline, "waiting for exit {n}");
                tokio::task::yield_now().await;
            }
        }
    }
    let log = f.sup.log_since(&id("slack"), 0, 100);
    f.sup
        .stop(&id("slack"), StopReason::Disabled)
        .await
        .unwrap();
    assert_eq!(delays(&log)[..5], [20, 40, 80, 20, 40]);
}

#[tokio::test(flavor = "multi_thread")]
async fn exit_78_is_never_restarted() {
    let f = fixture(quick());
    let mut rx = f
        .sup
        .start(sh(
            "confluence",
            "echo 'bad config: no such site' >&2; exit 78",
        ))
        .unwrap();
    let state = until(&mut rx, "exit 78", waiting).await;
    assert!(
        matches!(
            state,
            RunState::Exited {
                exit: Exit::Code { code: 78 },
                restart_at: None,
                ..
            }
        ),
        "{state:?}"
    );
    // Its last lines, for the person to read why.
    let tail = f.sup.tail(&id("confluence"), 20);
    assert!(
        tail.iter()
            .any(|l| matches!(l, LogLine::Stderr(b) if b.text == "bad config: no such site")),
        "{tail:?}"
    );

    tokio::time::sleep(ms(5 * 160)).await;
    let log = f.sup.log_since(&id("confluence"), 0, 100);
    assert_eq!(started(&log), 1);
    assert!(
        !events(&log)
            .iter()
            .any(|(_, e)| matches!(e, DaemonEvent::RestartScheduled { .. }))
    );
    assert!(f.sup.status(&id("confluence")).is_some_and(|s| waiting(&s)));

    // Started again on purpose (its settings changed), it runs again.
    let mut rx = f.sup.start(sh("confluence", "exit 78")).unwrap();
    until(&mut rx, "exit 78 again", waiting).await;
    assert_eq!(started(&f.sup.log_since(&id("confluence"), 0, 100)), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_program_that_cannot_start_waits_for_the_person() {
    let f = fixture(quick());
    let dir = tempfile::tempdir().unwrap();
    let not_executable = dir.path().join("bridge");
    std::fs::write(&not_executable, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&not_executable, std::fs::Permissions::from_mode(0o644)).unwrap();
    for (bridge, program, failure) in [
        (
            "missing",
            "/nonexistent/bridge".to_owned(),
            SpawnFailure::NotFound,
        ),
        (
            "denied",
            not_executable.to_str().unwrap().to_owned(),
            SpawnFailure::PermissionDenied,
        ),
        // A NUL can't be in a path: refused before any exec.
        ("other", "/bin/sh\0x".to_owned(), SpawnFailure::Other),
    ] {
        let mut launch = sh(bridge, "");
        launch.command.program = program;
        let mut rx = f.sup.start(launch).unwrap();
        let s = until(&mut rx, "a failed spawn", waiting).await;
        assert!(
            matches!(&s, RunState::Exited { exit: Exit::SpawnFailed { failure: got }, .. } if *got == failure),
            "{bridge}: {s:?}"
        );
        tokio::time::sleep(ms(200)).await;
        let log = f.sup.log_since(&id(bridge), 0, 100);
        let logged: Vec<&DaemonEvent> = events(&log).into_iter().map(|(_, e)| e).collect();
        assert!(
            matches!(
                logged[..],
                [DaemonEvent::SpawnFailed { failure: got, os_error }]
                    if *got == failure && !os_error.is_empty()
            ),
            "{bridge}: {logged:?}"
        );
    }
    f.sup.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bridge_line_keeps_its_level() {
    let f = fixture(one_run());
    let mut rx = f
        .sup
        .start(sh(
            "slack",
            "echo 'WARN: rate limited'; echo 'level=error msg=\"gone\"' >&2; echo plain",
        ))
        .unwrap();
    until(&mut rx, "the exit", backing_off).await;
    let log = f.sup.log_since(&id("slack"), 0, 100);
    // Two streams, two readers: their lines' order between them isn't fixed.
    let mut lines: Vec<(&str, Option<LogLevel>)> = bridge_lines(&log)
        .iter()
        .map(|l| (l.text.as_str(), l.level))
        .collect();
    lines.sort();
    assert_eq!(
        lines,
        [
            ("msg=\"gone\"", Some(LogLevel::Error)),
            ("plain", None),
            ("rate limited", Some(LogLevel::Warn)),
        ]
    );
    f.sup.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn starting_a_running_bridge_is_refused() {
    let f = fixture(quick());
    f.sup.start(sh("slack", "exec sleep 1000")).unwrap();
    assert!(matches!(
        f.sup.start(sh("slack", "exit 0")),
        Err(SupervisorError::AlreadyRunning(_))
    ));
    f.sup.remove(&id("slack")).await;
    assert!(f.sup.status(&id("slack")).is_none());
    assert!(matches!(
        f.sup.stop(&id("slack"), StopReason::Disabled).await,
        Err(SupervisorError::Unknown(_))
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restart_with_a_new_token_masks_each_run_with_its_own() {
    let f = fixture(quick());
    let other = "armb_ZZZZ2vXyZ0123456789abcdefghijklmnopqrWXYZ";
    let script = r#"echo "$ARMAGEDDON_TOKEN"; printf '%s\n' "$ARMAGEDDON_TOKEN" | tail -c 5; exec sleep 1000"#;
    f.sup.start(sh("slack", script)).unwrap();
    log_until(&f.sup, "slack", |l| out(l).len() == 2).await;
    let mut launch = sh("slack", script);
    launch.token = Token::new(other);
    f.sup.restart(launch, StopReason::Regenerate).await.unwrap();
    let log = log_until(&f.sup, "slack", |l| out(l).len() == 4).await;
    f.sup
        .stop(&id("slack"), StopReason::Disabled)
        .await
        .unwrap();
    // The new process got the new token: its last four characters.
    assert_eq!(out(&log), [REDACTED, "stuv", REDACTED, "WXYZ"]);
    let printed = format!("{log:?}");
    assert!(!printed.contains(TOKEN) && !printed.contains(other));
}

// One run at a time --------------------------------------------------------------

/// Ignores SIGTERM, so a stop lasts the whole grace period. It says `ready` and its pid once
/// its trap is set: a stop sent before that kills it at once, so tests wait for the line,
/// never for the supervisor's own "started", which comes before the shell has run anything.
const STUBBORN: &str = "trap '' TERM; echo ready $$; while :; do sleep 0.05; done";

/// How many runs have said `ready`.
fn ready(log: &[LogLine]) -> usize {
    run_pids_in(log).len()
}

fn run_pids_in(log: &[LogLine]) -> Vec<i32> {
    out(log)
        .iter()
        .filter_map(|t| t.strip_prefix("ready ")?.parse().ok())
        .collect()
}

/// The pids of every run that has said `ready`.
fn run_pids(sup: &Supervisor, bridge: &str) -> Vec<i32> {
    run_pids_in(&sup.log_since(&id(bridge), 0, usize::MAX))
}

#[allow(unsafe_code)]
fn alive(pid: i32) -> bool {
    // SAFETY: kill(2) with signal 0 only checks; it takes no pointers.
    unsafe { libc::kill(pid, 0) == 0 }
}

/// Samples, every 10 ms until dropped, the most runs of `bridge` alive at once.
struct Watcher {
    most: Arc<std::sync::atomic::AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}

impl Watcher {
    fn new(sup: Arc<Supervisor>, bridge: &'static str) -> Self {
        let most = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let m = most.clone();
        let task = tokio::spawn(async move {
            loop {
                let n = run_pids(&sup, bridge)
                    .into_iter()
                    .filter(|p| alive(*p))
                    .count();
                m.fetch_max(n, std::sync::atomic::Ordering::SeqCst);
                tokio::time::sleep(ms(10)).await;
            }
        });
        Self { most, task }
    }

    fn most(&self) -> usize {
        self.most.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn shared(grace: Duration) -> (tempfile::TempDir, Arc<Supervisor>) {
    let Fixture { dir, sup } = fixture(Timing { grace, ..quick() });
    (dir, Arc::new(sup))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_start_during_a_stop_is_refused_until_the_run_has_ended() {
    let (_dir, sup) = shared(ms(1500));
    sup.start(sh("slack", STUBBORN)).unwrap();
    log_until(&sup, "slack", |l| ready(l) == 1).await;
    let watcher = Watcher::new(sup.clone(), "slack");

    let stopping = tokio::spawn({
        let sup = sup.clone();
        async move { sup.stop(&id("slack"), StopReason::Disabled).await }
    });
    tokio::time::sleep(ms(200)).await;
    let early = sup.start(sh("slack", STUBBORN));
    assert!(
        matches!(early, Err(SupervisorError::Stopping(_))),
        "{early:?}"
    );

    stopping.await.unwrap().unwrap();
    sup.start(sh("slack", STUBBORN)).unwrap();
    log_until(&sup, "slack", |l| ready(l) == 2).await;
    tokio::time::sleep(ms(100)).await;
    assert_eq!(
        watcher.most(),
        1,
        "two runs of one bridge were alive at once"
    );
    let pids = run_pids(&sup, "slack");
    assert!(!alive(pids[0]) && alive(pids[1]), "{pids:?}");
    sup.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn two_restarts_at_once_leave_one_run() {
    let (_dir, sup) = shared(ms(600));
    sup.start(sh("slack", STUBBORN)).unwrap();
    log_until(&sup, "slack", |l| ready(l) == 1).await;
    let watcher = Watcher::new(sup.clone(), "slack");

    let (a, b) = tokio::join!(
        sup.restart(sh("slack", STUBBORN), StopReason::Restart),
        sup.restart(sh("slack", STUBBORN), StopReason::Restart)
    );
    assert!(a.is_ok() || b.is_ok(), "{a:?} {b:?}");
    // The previous run alone already has matching Started and ready counts.
    // Wait for the replacement to install its trap, even if its task has yet to run.
    log_until(&sup, "slack", |l| started(l) > 1 && ready(l) == started(l)).await;
    tokio::time::sleep(ms(200)).await;
    let pids = run_pids(&sup, "slack");
    assert_eq!(pids.iter().filter(|p| alive(**p)).count(), 1, "{pids:?}");
    assert_eq!(
        watcher.most(),
        1,
        "two runs of one bridge were alive at once"
    );
    sup.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dropped_stop_still_counts_the_run_as_alive() {
    let (_dir, sup) = shared(ms(1500));
    let mut rx = sup.start(sh("slack", STUBBORN)).unwrap();
    log_until(&sup, "slack", |l| ready(l) == 1).await;

    // A caller gives up on the stop (a cancelled request, say).
    assert!(
        tokio::time::timeout(ms(200), sup.stop(&id("slack"), StopReason::Disabled))
            .await
            .is_err()
    );
    let early = sup.start(sh("slack", STUBBORN));
    assert!(
        matches!(early, Err(SupervisorError::Stopping(_))),
        "{early:?}"
    );

    // The stop carries on without it, and then the bridge may start again.
    until(&mut rx, "the stop", |s| *s == RunState::Stopped).await;
    sup.start(sh("slack", STUBBORN)).unwrap();
    log_until(&sup, "slack", |l| ready(l) == 2).await;
    let pids = run_pids(&sup, "slack");
    assert!(!alive(pids[0]) && alive(pids[1]), "{pids:?}");
    sup.shutdown().await;
}

#[tokio::test]
async fn a_just_started_bridge_reads_starting() {
    // current_thread: the run task can't have run before status is read.
    let f = fixture(quick());
    f.sup.start(sh("slack", "exec sleep 1000")).unwrap();
    assert!(
        matches!(f.sup.status(&id("slack")), Some(RunState::Starting { .. })),
        "{:?}",
        f.sup.status(&id("slack"))
    );
    f.sup.shutdown().await;
}

#[tokio::test]
async fn a_symlink_planted_as_the_state_folder_is_refused() {
    use std::os::unix::fs::PermissionsExt;
    let f = fixture(quick());
    let target = tempfile::tempdir().unwrap();
    std::fs::set_permissions(target.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::create_dir_all(f.dir.path().join("bridges")).unwrap();
    std::os::unix::fs::symlink(target.path(), f.dir.path().join("bridges/slack")).unwrap();
    assert!(matches!(
        f.sup.start(sh("slack", "exit 0")),
        Err(SupervisorError::StateDir(_))
    ));
    let mode = std::fs::metadata(target.path())
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o755, "the link's target was left alone");
}

#[test]
fn a_launch_prints_its_variables_names_and_never_their_values() {
    let launch = Launch {
        id: BridgeId::try_from("confluence").unwrap(),
        command: BridgeCommand {
            program: "/usr/bin/confluence-bridge".into(),
            args: vec!["--site".into()],
            env: vec![
                (
                    "CONFLUENCE_TOKEN".into(),
                    "hunter2-confluence-api-key".into(),
                ),
                ("CONFLUENCE_USER".into(), "zed@acme.dev".into()),
            ],
            cwd: None,
        },
        token: Token::generate().unwrap(),
        secrets: vec![SecretValue::new("hunter2-confluence-api-key")],
    };
    let printed = format!("{launch:?} {launch:#?}");
    assert!(printed.contains("CONFLUENCE_TOKEN") && printed.contains("CONFLUENCE_USER"));
    assert!(printed.contains("/usr/bin/confluence-bridge"));
    for secret in [
        "hunter2-confluence-api-key",
        "zed@acme.dev",
        launch.token.expose(),
    ] {
        assert!(!printed.contains(secret), "{printed}");
    }
}
