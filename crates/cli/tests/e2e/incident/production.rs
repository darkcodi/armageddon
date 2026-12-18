//! Production investigates: the daemon as a process of its own with `Config::Production`, on
//! the system clock, finds `claude` on its PATH (the fake) and runs the mocks as command
//! bridges. A fresh serious Splunk alert on the saved search starts an investigation that
//! sends exactly one search, and nothing reaches Slack until the person approves.
//!
//! The child reads only its own folder: secrets in a file, its own HOME, TMPDIR,
//! XDG_RUNTIME_DIR and socket, and a port of its own; never the person's keyring or daemon.
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Instant;

use armageddon_mock::executions;
use armageddon_proto::local_api::{
    AgentSession, Inbox, SessionState,
    agents::{
        asks::{AskRow, AskState},
        incident::{
            ApplyIncidentSettings, GetIncidentSettings, IncidentChange, IncidentConfig,
            IncidentSettings, IncidentSourceState, IncidentUnit,
        },
        settings::{AgentSettings, PutAgentSettings},
        transcript::EntryWhat,
    },
};
use serde_json::Value;

use super::*;
use crate::harness::{DEADLINE, alive, armctl, signal};
use crate::killed::Process;
use crate::m4;

/// The scan interval the mock declares: short, so the real clock moves the story on, and
/// long enough that a busy host answers and searches before the next scan is due, so the
/// report counts no unscanned tail.
const EVERY: &str = "15s";
/// The latest second of a minute Splunk is registered at, so its hello and the watch it
/// starts come before the next whole minute.
const LATEST: i64 = 50;
/// The longest wait on the real clock: up to two minutes to the alert, then its scan.
const LONG: Duration = Duration::from_secs(180);

/// The child daemon on its own folder, and the bridges it started. Dropping it ends both,
/// each by its PID: the daemon's, and each mock's from its state folder's lock, only when that
/// process's command line names this folder.
struct Child {
    root: tempfile::TempDir,
    env: Vec<(OsString, OsString)>,
    daemon: Option<Process>,
}

impl Child {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let dir = |name: &str| {
            let dir = root.path().join(name);
            std::fs::create_dir(&dir).unwrap();
            std::fs::set_permissions(&dir, std::os::unix::fs::PermissionsExt::from_mode(0o700))
                .unwrap();
            dir
        };
        let (bin, home, tmp, xdg, config) = (
            dir("bin"),
            dir("home"),
            dir("tmp"),
            dir("xdg"),
            dir("config"),
        );
        dir("run");
        // Only the fake is on PATH as `claude`, as an installed Claude Code would be.
        std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_armctl-fake-claude"), bin.join("claude"))
            .unwrap();
        let mut path = OsString::from(&bin);
        path.push(":/usr/bin:/bin");
        let env = vec![
            ("PATH".into(), path),
            ("HOME".into(), home.into()),
            ("TMPDIR".into(), tmp.into()),
            ("XDG_RUNTIME_DIR".into(), xdg.into()),
            ("CLAUDE_CONFIG_DIR".into(), config.into()),
            (
                "FAKE_CLAUDE_SCRIPT".into(),
                root.path().join("script.json").into(),
            ),
            ("FAKE_CLAUDE_LOG".into(), root.path().join("log").into()),
        ];
        std::fs::write(root.path().join("script.json"), triage().to_string()).unwrap();
        Self {
            root,
            env,
            daemon: None,
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    fn state(&self, bridge: &str) -> PathBuf {
        self.path("data/bridges").join(bridge)
    }

    async fn start(&mut self) -> Api {
        assert!(self.daemon.is_none());
        self.daemon = Some(Process::start_with(self.root.path(), &self.env));
        Api::connect(&self.path("run/api.sock")).await
    }

    /// SIGTERM, as for an upgrade: the daemon stops its bridges and exits 0.
    fn terminate(&mut self) {
        let mut daemon = self.daemon.take().unwrap();
        let bridges = holders(self);
        signal(daemon.proc.pid(), "TERM");
        let deadline = Instant::now() + DEADLINE;
        let ended = loop {
            if let Some(status) = daemon.proc.0.try_wait().unwrap() {
                break status;
            }
            assert!(
                Instant::now() < deadline,
                "the daemon still runs {DEADLINE:?} after SIGTERM"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        assert!(ended.success(), "{ended:?}");
        for pid in bridges.into_iter().flatten() {
            assert!(!alive(pid), "bridge {pid} outlived the daemon's SIGTERM");
        }
    }

    /// SIGKILL, and every bridge with it, as a machine that lost power.
    fn kill(&mut self) {
        let mut daemon = self.daemon.take().unwrap();
        signal(daemon.proc.pid(), "KILL");
        daemon.proc.0.wait().unwrap();
        self.end_bridges();
    }

    fn end_bridges(&self) {
        let Ok(dirs) = std::fs::read_dir(self.path("data/bridges")) else {
            return;
        };
        let root = self.root.path().to_string_lossy().into_owned();
        for dir in dirs.flatten() {
            let Ok(text) = std::fs::read_to_string(dir.path().join("lock")) else {
                continue;
            };
            let Ok(pid) = text.trim().parse::<u32>() else {
                continue;
            };
            let Ok(out) = std::process::Command::new("ps")
                .args(["-o", "command=", "-p", &pid.to_string()])
                .output()
            else {
                continue;
            };
            if String::from_utf8_lossy(&out.stdout).contains(&root) {
                let _ = std::process::Command::new("kill")
                    .args(["-KILL", &pid.to_string()])
                    .status();
                let deadline = Instant::now() + DEADLINE;
                while Instant::now() < deadline
                    && std::process::Command::new("kill")
                        .args(["-0", &pid.to_string()])
                        .stderr(std::process::Stdio::null())
                        .status()
                        .is_ok_and(|s| s.success())
                {
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        }
    }

    fn db(&self) -> rusqlite::Connection {
        rusqlite::Connection::open_with_flags(
            self.path("data/armageddon.db"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap()
    }

    fn count(&self, table: &str) -> u32 {
        self.db()
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
            .unwrap()
    }

    /// Registers command bridge `id` to play `story`, from a file in this folder. A Splunk
    /// story's world starts unshifted, so its times are the clock's to the second.
    async fn mock(&self, api: &mut Api, id: &str, story: &str, now: Option<jiff::Timestamp>) {
        let file = self.path(&format!("{id}.toml"));
        std::fs::write(&file, story).unwrap();
        armageddon_mock::Scenario::parse(story).unwrap();
        if let Some(now) = now {
            unshifted(&self.state(id), now);
        }
        api.ok(
            "bridges.register",
            json!({"id": id, "name": id, "mode": {"mode": "command", "program": armctl(),
                   "args": ["bridge", "mock", "--scenario", file]}}),
        )
        .await;
    }
}

/// The mock's own state, `mock/world.json` in its state folder (crates/mock/src/world.rs),
/// written before its first start: the story's times stay the clock's, unshifted, so its
/// samples sit on the clock's minute grid as the investigator's window requires. Without it,
/// the mock moves the story by its start time in whole seconds.
fn unshifted(state: &Path, now: jiff::Timestamp) {
    let world = state.join("mock");
    std::fs::create_dir_all(&world).unwrap();
    std::fs::write(
        world.join("world.json"),
        json!({"started_at": now.to_string(), "shift_seconds": 0, "played": false}).to_string(),
    )
    .unwrap();
}

/// What the started mock kept of [`unshifted`]'s world: a change to the mock's format fails
/// here, by name, rather than as a window the samples miss.
fn kept_unshifted(state: &Path) {
    let file = state.join("mock/world.json");
    let world: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(
        world["shift_seconds"],
        json!(0),
        "{} no longer keeps the story unshifted: {world}",
        file.display()
    );
}

impl Drop for Child {
    fn drop(&mut self) {
        if let Some(daemon) = self.daemon.take() {
            drop(daemon);
        }
        self.end_bridges();
    }
}

/// Triage's answer for the two measured samples, should it see them. The alert itself goes to
/// incident intake, not to triage.
fn triage() -> Value {
    let verdicts = ["e1", "e2"].map(|event| {
        json!({"event":event,"kind":"update","needs_you":false,
        "playbook":"none","why_now":"A measured latency sample."})
    });
    json!({"inference":[{"emit":{"type":"result","subtype":"success",
        "is_error":false,"total_cost_usd":0.001,"structured_output":{"verdicts":verdicts}}}]})
}

/// Splunk on the real clock, from `now`. The investigator's window counts coverage from the
/// watch's start, rounded up to `first`, the next whole minute, and needs a minute of it. The
/// post needs samples on that minute grid on both sides of the alert, so the alert fires a
/// minute after `first`, with the second sample's value.
fn splunk(now: jiff::Timestamp, first: jiff::Timestamp) -> String {
    let alert = first + jiff::SignedDuration::from_mins(1);
    let sample = |n: i64| first + jiff::SignedDuration::from_mins(n);
    let mut story = format!(
        r#"now = "{now}"
history = "1h"

[bridge]
name = "splunk-bridge"
version = "1.0.4"
system = "splunk"
account = {{ id = "zzz", name = "zzz" }}
event_kinds = ["query.result", "alert.fired", "alert.resolved", "query.threshold_breached"]
requests = [{{ kind = "search", label = "Run a search" }}]

[settings]
schema = {{ type = "object", properties = {{ base_url = {{ type = "string", title = "Splunk URL", format = "uri" }} }} }}
values = {{ base_url = "https://splunk.acme.dev" }}

[[scope]]
id = "{SCOPE}"
label = "checkout-p95"
kind = "saved search"
every = "{EVERY}"
history = [{{ until = "{now}" }}]

[locations]
checkout-p95 = {{ ref = "{SUBJECT}", label = "checkout-p95", url = "https://splunk.acme.dev/en-US/app/search/alert?s=checkout-p95" }}

[[event]]
id = "{ALERT}"
kind = "alert.fired"
in = ["{SCOPE}"]
at = "{alert}"
subject = "{SUBJECT}"
subject_title = "checkout-p95"
title = "checkout-p95 above 800 ms"
text = "p95 latency on /checkout rose from 420 ms to 910 ms."
text_format = "plain"
location = "checkout-p95"
fields = {{ severity = "high", alert_name = "checkout-p95", value = 910, threshold = 800 }}
"#
    );
    for (id, n, value) in [(1, 0, 420.0), (2, 1, 910.0)] {
        story.push_str(&format!(
            r#"
[[event]]
id = "splunk:sample:{id}"
kind = "query.result"
in = ["{SCOPE}"]
at = "{at}"
subject = "{SUBJECT}"
title = "{QUERY}"
fields = {{ metric = "Checkout p95", unit = "ms", span_seconds = 60, value = {value} }}
"#,
            at = sample(n)
        ));
    }
    story
}

/// Waits up to `limit` for `f` to find what it looks for, on a connection of its own.
async fn until<T>(
    socket: &Path,
    limit: Duration,
    what: &str,
    mut f: impl AsyncFnMut(&mut Api) -> Option<T>,
) -> T {
    let deadline = Instant::now() + limit;
    let mut api = Api::connect(socket).await;
    loop {
        if let Some(found) = f(&mut api).await {
            return found;
        }
        assert!(Instant::now() < deadline, "waited {limit:?} for {what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Ask before Splunk searches, and the saved search with the on-call channel.
async fn configure(api: &mut Api) {
    let get = GetIncidentSettings {
        bridge: "splunk".try_into().unwrap(),
    };
    let mut settings: AgentSettings =
        serde_json::from_value(api.ok("agents.settings_get", json!({})).await).unwrap();
    settings.investigator_ask.push(get.bridge.clone());
    let put = PutAgentSettings { settings };
    api.ok("agents.settings_put", json!(put)).await;
    let before: IncidentSettings =
        serde_json::from_value(api.ok("agents.incident_settings", json!(get)).await).unwrap();
    assert_eq!(before.source, IncidentSourceState::Ready);
    assert!(before.ask);
    let channel = before
        .channels
        .iter()
        .find(|c| c.bridge.as_str() == "slack" && c.scope.as_str() == "channel:C0456")
        .expect("watched checkout on-call channel")
        .clone();
    let apply = ApplyIncidentSettings {
        bridge: get.bridge.clone(),
        revision: before.revision.clone(),
        change: IncidentChange::Set {
            config: IncidentConfig {
                subject: SUBJECT.try_into().unwrap(),
                scope: SCOPE.try_into().unwrap(),
                query: QUERY.to_owned().try_into().unwrap(),
                metric: "Checkout p95".to_owned().try_into().unwrap(),
                unit: IncidentUnit::Milliseconds,
                channel: Some(channel),
            },
            replace: None,
        },
    };
    let after: IncidentSettings =
        serde_json::from_value(api.ok("agents.apply_incident_settings", json!(apply)).await)
            .unwrap();
    assert!(after.saved.is_some());
}

/// A whole minute as the report and the post write it.
fn utc(at: jiff::Timestamp) -> String {
    at.strftime("%Y-%m-%d %H:%M UTC").to_string()
}

fn next_minute(at: jiff::Timestamp) -> jiff::Timestamp {
    let second = at.as_second() + i64::from(at.subsec_nanosecond() > 0);
    jiff::Timestamp::from_second((second.div_euclid(60) + 1) * 60).unwrap()
}

/// The process holding each bridge's state folder.
fn holders(c: &Child) -> [Option<u32>; 2] {
    ["slack", "splunk"].map(|id| {
        std::fs::read_to_string(c.state(id).join("lock"))
            .ok()
            .and_then(|t| t.trim().parse().ok())
    })
}

/// Both bridges' hellos in, each from a process other than the one `before` names for it.
async fn hellos(c: &Child, before: [Option<u32>; 2]) {
    until(
        &c.path("run/api.sock"),
        DEADLINE,
        "both mocks' hellos",
        async |api| {
            let now = holders(c);
            if now
                .iter()
                .zip(&before)
                .any(|(n, b)| n.is_none() || (b.is_some() && n == b))
            {
                return None;
            }
            let list = api.ok("bridges.list", json!({})).await;
            let ok = |id: &str| {
                list["bridges"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|b| b["id"] == id && b["status"]["state"] == "ok")
            };
            (ok("splunk") && ok("slack")).then_some(())
        },
    )
    .await;
}

fn watched(c: &Child) -> jiff::Timestamp {
    let since: i64 = c
        .db()
        .query_row(
            "SELECT since FROM incident_watches WHERE bridge_id='splunk' AND scope=?1",
            [SCOPE],
            |r| r.get(0),
        )
        .unwrap();
    jiff::Timestamp::from_nanosecond(since.into()).unwrap()
}

/// Both mocks registered, their hellos in, and the search saved with Ask on and the on-call
/// channel, all before the alert. Returns `first`, the first sample's whole minute.
async fn ready(c: &Child, api: &mut Api) -> jiff::Timestamp {
    api.ok("first_run.done", json!({})).await;
    let slack = include_str!("../../../../../fixtures/scenarios/slack.toml");
    c.mock(api, "slack", slack, None).await;
    let second = jiff::Timestamp::now().as_second().rem_euclid(60);
    if second > LATEST {
        tokio::time::sleep(Duration::from_secs((61 - second).unsigned_abs())).await;
    }
    let now = jiff::Timestamp::from_second(jiff::Timestamp::now().as_second()).unwrap();
    let mut first = next_minute(now);
    c.mock(api, "splunk", &splunk(now, first), Some(now)).await;
    hellos(c, [None, None]).await;
    kept_unshifted(&c.state("splunk"));
    // A hello later than the cut: the story moves on a minute, once.
    let since = watched(c);
    if since > first {
        first = next_minute(since);
        std::fs::write(c.path("splunk.toml"), splunk(now, first)).unwrap();
        let before = holders(c);
        api.ok("bridges.restart", json!({"id":"splunk"})).await;
        hellos(c, [None, before[1]]).await;
    }
    let since = watched(c);
    assert!(
        since <= first,
        "Splunk's scope is watched from {since}, so its window starts after {first}, the first sample"
    );
    until(
        &c.path("run/api.sock"),
        DEADLINE,
        "the watched saved search and on-call channel",
        async |api| {
            let s: IncidentSettings = serde_json::from_value(
                api.ok("agents.incident_settings", json!({"bridge":"splunk"}))
                    .await,
            )
            .unwrap();
            (s.source == IncidentSourceState::Ready
                && s.channels
                    .iter()
                    .any(|c| c.scope.as_str() == "channel:C0456"))
            .then_some(())
        },
    )
    .await;
    configure(api).await;
    let alert = first + jiff::SignedDuration::from_mins(1);
    assert!(
        jiff::Timestamp::now() < alert,
        "the search saved before the alert at {alert}, so it is a fresh observation"
    );
    first
}

/// The one investigation's session, once intake has started it.
async fn session(c: &Child) -> String {
    let deadline = Instant::now() + LONG;
    loop {
        let found: Option<String> = c
            .db()
            .query_row("SELECT session_id FROM incident_sessions", [], |r| r.get(0))
            .ok();
        if let Some(id) = found {
            assert_eq!(c.count("incident_sessions"), 1);
            return id;
        }
        assert!(
            Instant::now() < deadline,
            "no investigation within {LONG:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn done(c: &Child, id: &str) -> AgentSession {
    until(
        &c.path("run/api.sock"),
        LONG,
        "the completed search",
        async |api| {
            let view: AgentSession =
                serde_json::from_value(api.ok("agents.get", json!({"session":id})).await).unwrap();
            match &view.head.state {
                SessionState::Done { .. } => Some(view),
                SessionState::Queued { .. }
                | SessionState::Working { .. }
                | SessionState::NeedsYou { .. } => None,
                other => panic!("unexpected investigation state {other:?}"),
            }
        },
    )
    .await
}

async fn permission(c: &Child) -> AskRow {
    until(
        &c.path("run/api.sock"),
        LONG,
        "the search permission",
        async |api| {
            let snapshot = api.ok("subscribe", json!({"topic":"inbox"})).await;
            let inbox: Inbox = serde_json::from_value(snapshot["snapshot"].clone()).unwrap();
            let [row] = inbox.asks.as_slice() else {
                assert!(inbox.asks.is_empty());
                return None;
            };
            assert!(row.needs_you && row.state == AskState::Waiting);
            Some(row.clone())
        },
    )
    .await
}

async fn allow(api: &mut Api, row: &AskRow) {
    api.ok(
        "agents.answer_permission",
        json!({"ask":row.id,"choice":{"choice":"allow_once"}}),
    )
    .await;
}

/// No search left, and no action anywhere.
fn quiet(c: &Child, searches: u32) {
    assert_eq!(c.count("requests"), searches);
    assert_eq!(c.count("actions"), 0);
    for id in ["splunk", "slack"] {
        assert!(executions(&c.state(id)).unwrap().is_empty(), "{id}");
    }
}

fn searched(c: &Child) {
    let (kind, bridge, state): (String, String, String) = c
        .db()
        .query_row("SELECT kind, bridge_id, state FROM requests", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .unwrap();
    assert_eq!((kind.as_str(), bridge.as_str()), ("search", "splunk"));
    assert_eq!(c.count("requests"), 1, "{state}");
    assert_eq!(c.count("incident_reads"), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn production_investigates_across_a_stop_and_a_kill_and_posts_only_once_approved() {
    let mut c = Child::new();
    let mut api = c.start().await;
    let first = ready(&c, &mut api).await;
    let id = session(&c).await;
    let row = permission(&c).await;
    assert_eq!(row.session.as_str(), id);
    quiet(&c, 0);

    // Stopped by SIGTERM while the permission waits, as for an upgrade: the next start asks
    // the same.
    drop(api);
    let before = holders(&c);
    c.terminate();
    let api = c.start().await;
    hellos(&c, before).await;
    let kept = permission(&c).await;
    assert_eq!(
        (kept.id.as_str(), kept.session.as_str()),
        (row.id.as_str(), id.as_str())
    );
    quiet(&c, 0);

    // Killed while the permission waits, with every bridge, as a machine that lost power.
    drop(api);
    let before = holders(&c);
    c.kill();
    let mut api = c.start().await;
    let restarted = jiff::Timestamp::now();
    hellos(&c, before).await;
    let again = permission(&c).await;
    assert_eq!(
        (again.id.as_str(), again.session.as_str()),
        (row.id.as_str(), id.as_str())
    );
    quiet(&c, 0);

    // As a person answering a moment later: Splunk scanned again since the restart.
    until(
        &c.path("run/api.sock"),
        DEADLINE,
        "a Splunk scan after the restart",
        async |api| {
            let report = api
                .ok("coverage", json!({"bridge":"splunk","scope":SCOPE}))
                .await;
            let to = report["scopes"][0]["timeline"].as_array()?.last()?["to"].clone();
            (crate::harness::time(&to)? >= restarted).then_some(())
        },
    )
    .await;
    allow(&mut api, &again).await;
    let view = done(&c, &id).await;
    assert!(view.head.automatic_incident);
    // Every scan came in, so neither the report nor the post claims a gap.
    let (sample, alert) = (utc(first), utc(first + jiff::SignedDuration::from_mins(1)));
    let words: Vec<_> = view
        .entries
        .iter()
        .filter_map(|e| match &e.what {
            EntryWhat::Words { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        words,
        [format!(
            "Splunk reported an alert at {alert}. Current status is unknown. Observed 2 samples \
             for Checkout p95 (ms). Latest sample was 910 at {alert}."
        )]
    );
    searched(&c);
    let post = until(
        &c.path("run/api.sock"),
        LONG,
        "the on-call card",
        async |api| {
            let snapshot = api.ok("subscribe", json!({"topic":"inbox"})).await;
            let inbox: Inbox = serde_json::from_value(snapshot["snapshot"].clone()).unwrap();
            let [row] = inbox.rows.as_slice() else {
                assert!(inbox.rows.is_empty());
                return None;
            };
            Some(row.clone())
        },
    )
    .await;
    assert!(post.needs_you);
    let card = m4::get(&mut api, post.id.as_str()).await;
    assert_eq!(
        card["action"]["payload"]["to"], "slack:channel:C0456",
        "{card}"
    );
    // The samples' times drop the date the alert's gives, unless the window crossed midnight.
    let prepared: jiff::Timestamp = card["action"]["packet"]["prepared_at"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let day = |at: jiff::Timestamp| at.as_second().div_euclid(86_400);
    let local = |at: &str| {
        if day(first) == day(prepared) {
            at.split_once(' ').unwrap().1.to_owned()
        } else {
            at.to_owned()
        }
    };
    assert_eq!(
        card["action"]["payload"]["text"],
        format!(
            "Splunk reported an alert at {alert} (value 910, threshold 800). Current status is \
             unknown. Samples for Checkout p95 measured 420 ms at {} and 910 ms at {}.",
            local(&sample),
            local(&alert)
        ),
        "{card}"
    );
    quiet(&c, 1);

    let (_, key) = m4::approve(&mut api, post.id.as_str()).await;
    let deadline = Instant::now() + DEADLINE;
    let sent = loop {
        let sent = executions(&c.state("slack")).unwrap();
        if !sent.is_empty() {
            break sent;
        }
        assert!(
            Instant::now() < deadline,
            "waited {DEADLINE:?} for the approved post"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(sent, [(key, 1)].into_iter().collect());
    assert!(executions(&c.state("splunk")).unwrap().is_empty());
    assert_eq!(c.count("requests"), 1);
}
