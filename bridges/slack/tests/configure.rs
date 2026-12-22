//! Configure, against a fake `claude` and the SDK's fake daemon.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use armageddon_bridge::sdk::{Running, Sdk};
use armageddon_bridge::testing::{self, FakeClock, FakeDaemon, Lines, TOKEN};
use armageddon_proto::{BridgeState, Hello, Timestamp};
use serde_json::{Value, json};
use slack_bridge::SlackBridge;
use tempfile::TempDir;

const WAIT: Duration = Duration::from_secs(10);
const NOW: &str = "2026-12-15T10:00:00Z";
const CHANNEL: &str = "C06NKSERR6V";

/// It writes down what it got, then prints the stream it was given. The scans that
/// start once the bridge is ready get no answer.
const SCRIPT: &str = r#"#!/bin/sh
dir=$(dirname "$0")
prompt=$(cat)
if [ -f "$dir/check_out" ]; then
  case "$prompt" in *slack_read_thread*|*slack_read_channel*|*slack_read_user_profile*)
    printf '%s\n' "$prompt" >> "$dir/check_prompts"
    cat "$dir/check_out"
    exit 0
  ;; esac
fi
case "$prompt" in *slack_read_user_profile*) ;; *) exit 1 ;; esac
printf '%s\0' "$@" > "$dir/args"
pwd > "$dir/cwd"
printf '%s\n' "MCP_CONNECTION_NONBLOCKING=$MCP_CONNECTION_NONBLOCKING" "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=$CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC" "CLAUDECODE=${CLAUDECODE-unset}" > "$dir/env"
printf '%s\n' "$prompt" > "$dir/prompt"
echo run >> "$dir/runs"
[ -f "$dir/stderr" ] && cat "$dir/stderr" >&2
[ -f "$dir/out" ] && cat "$dir/out"
exit "$(cat "$dir/exit" 2>/dev/null || echo 0)"
"#;

/// A fake `claude` in its own folder.
struct Fake {
    dir: TempDir,
}

impl Fake {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("claude");
        std::fs::write(&path, SCRIPT).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        Self { dir }
    }

    fn path(&self) -> String {
        self.dir.path().join("claude").to_str().unwrap().to_owned()
    }

    fn file(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn answer(&self, lines: &[Value]) {
        let out: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(self.file("out"), out).unwrap();
        let _ = std::fs::remove_file(self.file("stderr"));
        std::fs::write(self.file("exit"), "0").unwrap();
    }

    fn crash(&self, stderr: &str) {
        let _ = std::fs::remove_file(self.file("out"));
        std::fs::write(self.file("stderr"), stderr).unwrap();
        std::fs::write(self.file("exit"), "1").unwrap();
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.file(name)).unwrap_or_default()
    }

    fn args(&self) -> Vec<String> {
        let args = self.read("args");
        args.strip_suffix('\0')
            .unwrap_or(&args)
            .split('\0')
            .map(str::to_owned)
            .collect()
    }

    fn arg_after(&self, flag: &str) -> String {
        let args = self.args();
        let at = args.iter().position(|a| a == flag).unwrap();
        args[at + 1].clone()
    }

    fn runs(&self) -> usize {
        self.read("runs").lines().count()
    }
}

fn unix(at: &str) -> i64 {
    Timestamp::parse(at).unwrap().as_jiff().as_second()
}

/// Claude Code's report of a run in which the mod answered `answer`.
fn report(answer: Value) -> Value {
    json!({"type": "result", "subtype": "success", "is_error": false, "num_turns": 0,
           "modelUsage": {}, "total_cost_usd": 0, "result": format!("armageddon-slack: {answer}")})
}

fn result(body: &Value, is_error: bool) -> Value {
    json!({"result": {"content": [{"type": "text", "text": body.to_string()}],
                      "isError": is_error}})
}

fn profile() -> Value {
    json!({"result": "User ID: U07ZZZ0WARD\nUsername: zzz\nDisplay Name: zed\nReal Name: Zed Ward\nEmail: zed@example.com\n"})
}

fn channel_input(now: i64) -> Value {
    json!({"channel_id": CHANNEL, "oldest": (now - 1).to_string(),
           "latest": now.to_string(), "limit": 1})
}

/// A run where the connector answers both calls.
fn good_run(channel: Value, refused: bool) -> Vec<Value> {
    vec![report(json!({"results": [
        result(&profile(), false),
        result(&channel, refused),
    ]}))]
}

fn pay_team() -> Value {
    json!({"messages": format!("Channel: #pay-team ({CHANNEL})\n\n"),
           "pagination_info": "There are no more messages available.\n"})
}

async fn start(daemon: &FakeDaemon, dir: &Path, clock: FakeClock) -> Running {
    Sdk::new(SlackBridge::new(), testing::env(&daemon.url, dir))
        .clock(clock)
        .log(Lines::default().log())
        .start()
        .await
        .unwrap()
}

async fn call(method: reqwest::Method, url: String, body: Option<Value>) -> (u16, Value) {
    let mut request = reqwest::Client::new()
        .request(method, url)
        .bearer_auth(TOKEN);
    if let Some(body) = body {
        request = request
            .header("content-type", "application/json")
            .body(body.to_string());
    }
    let response = request.send().await.unwrap();
    let status = response.status().as_u16();
    let bytes = response.bytes().await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// Puts `values` on top of the current revision.
async fn put_settings(running: &Running, values: Value) -> (u16, Value) {
    let url = running.base_url().endpoint("/v1/settings");
    let (_, current) = call(reqwest::Method::GET, url.clone(), None).await;
    let body = json!({
        "base_revision": current["revision"],
        "values": values,
        "secrets": {},
    });
    call(reqwest::Method::PUT, url, Some(body)).await
}

fn hellos(daemon: &FakeDaemon) -> Vec<Hello> {
    daemon
        .of("/v1/hello")
        .into_iter()
        .map(|seen| serde_json::from_value(seen.body).unwrap())
        .collect()
}

async fn wait_for_hello(daemon: &FakeDaemon, done: impl Fn(&Hello) -> bool) -> Hello {
    daemon
        .wait_for(WAIT, |seen| {
            seen.iter()
                .filter(|s| s.path == "/v1/hello")
                .filter_map(|s| serde_json::from_value::<Hello>(s.body.clone()).ok())
                .any(|h| done(&h))
        })
        .await;
    hellos(daemon).into_iter().rfind(|h| done(h)).unwrap()
}

async fn wait_for_message(daemon: &FakeDaemon, message: &str) -> Hello {
    wait_for_hello(daemon, |h| h.message.as_deref() == Some(message)).await
}

/// A started bridge with its fake daemon and fake `claude`.
struct World {
    fake: Fake,
    daemon: FakeDaemon,
    clock: FakeClock,
    running: Running,
    state: TempDir,
}

async fn world() -> World {
    let fake = Fake::new();
    let daemon = FakeDaemon::accepting().await;
    let state = tempfile::tempdir().unwrap();
    let clock = FakeClock::manual_at(Timestamp::parse(NOW).unwrap());
    let running = start(&daemon, state.path(), clock.clone()).await;
    wait_for_hello(&daemon, |_| true).await;
    World {
        fake,
        daemon,
        clock,
        running,
        state,
    }
}

impl World {
    fn settings(&self) -> Value {
        json!({
            "channels": [CHANNEL],
            "watch_dms": true,
            "watch_mentions": true,
            "claude_path": self.fake.path(),
        })
    }
}

#[tokio::test]
async fn unconfigured_it_says_hello_and_asks_what_to_watch() {
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let _running = start(&daemon, dir.path(), FakeClock::default()).await;

    let hello = wait_for_hello(&daemon, |_| true).await;
    assert!(hello.check().is_empty(), "{:?}", hello.check());
    assert_eq!(hello.state, BridgeState::NeedsSettings);
    assert_eq!(
        hello.message.as_deref(),
        Some("Choose what to watch: channels, your DMs or your mentions")
    );
    assert!(hello.scopes.is_empty());
    assert!(hello.settings_schema.is_some());
}

#[tokio::test]
async fn with_claude_and_slack_it_announces_the_account_and_scopes() {
    let w = world().await;
    w.fake.answer(&good_run(pay_team(), false));

    let (status, reply) = put_settings(&w.running, w.settings()).await;
    assert_eq!(status, 200, "{reply}");

    let hello = wait_for_hello(&w.daemon, |h| h.state == BridgeState::Ok).await;
    assert!(hello.check().is_empty(), "{:?}", hello.check());
    let account = hello.account.unwrap();
    assert_eq!(account.id.as_str(), "U07ZZZ0WARD");
    assert_eq!(account.name.as_deref(), Some("zzz"));
    assert_eq!(account.display_name.as_deref(), Some("Zed Ward"));
    let scopes: Vec<(&str, &str, &str, Option<u32>)> = hello
        .scopes
        .iter()
        .map(|s| {
            (
                s.id.as_str(),
                s.label.as_str(),
                s.kind.as_str(),
                s.interval_seconds,
            )
        })
        .collect();
    assert_eq!(
        scopes,
        [
            ("mentions", "Mentions of @zzz", "mentions", Some(120)),
            ("dms", "My direct messages", "dms", Some(120)),
            ("channel:C06NKSERR6V", "#pay-team", "channel", Some(120)),
        ]
    );
    assert_eq!(w.fake.runs(), 1);
}

#[tokio::test]
async fn a_run_loads_only_slack_and_the_mod_and_never_the_persons_settings() {
    let w = world().await;
    w.fake.answer(&good_run(pay_team(), false));
    let (status, _) = put_settings(&w.running, w.settings()).await;
    assert_eq!(status, 200);
    wait_for_hello(&w.daemon, |h| h.state == BridgeState::Ok).await;

    assert_eq!(w.fake.args()[0], "-p");
    assert_eq!(w.fake.arg_after("--output-format"), "json");
    assert_eq!(w.fake.arg_after("--tools"), "");
    assert_eq!(w.fake.arg_after("--setting-sources"), "project");
    let settings: Value = serde_json::from_str(&w.fake.arg_after("--settings")).unwrap();
    assert_eq!(
        settings["allowedMcpServers"],
        json!([{"serverUrl": "https://mcp.slack.com/*"}])
    );
    assert_eq!(
        settings["hooks"]["UserPromptSubmit"][0]["hooks"][0]["command"],
        "exit 2"
    );
    let mod_dir = PathBuf::from(w.fake.arg_after("--plugin-dir"));
    assert_eq!(mod_dir, w.state.path().join("mod"));
    assert!(mod_dir.join(".claude-plugin/plugin.json").is_file());
    assert!(mod_dir.join("hooks/register.js").is_file());
    assert!(!w.fake.args().iter().any(|a| a == "--allowedTools"));

    let now = unix(NOW);
    let calls = json!({"calls": [
        {"tool": "slack_read_user_profile", "input": {"response_format": "detailed"}},
        {"tool": "slack_read_channel", "input": channel_input(now)},
    ]});
    assert_eq!(
        w.fake.read("prompt"),
        format!("/armageddon-slack {calls}\n")
    );
    let cwd = PathBuf::from(w.fake.read("cwd").trim());
    let workdir = w.state.path().join("claude").canonicalize().unwrap();
    assert_eq!(cwd.canonicalize().unwrap(), workdir);
    assert_eq!(
        w.fake.read("env"),
        "MCP_CONNECTION_NONBLOCKING=false\nCLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1\nCLAUDECODE=unset\n"
    );
}

#[tokio::test]
async fn a_channel_it_can_not_read_needs_settings() {
    let w = world().await;
    let refused = json!({"error": "channel_not_found"});
    w.fake.answer(&good_run(refused, true));

    let (status, _) = put_settings(&w.running, w.settings()).await;
    assert_eq!(status, 200);

    let hello = wait_for_message(
        &w.daemon,
        "Can't read channel C06NKSERR6V: check the id, and join the channel if it is private",
    )
    .await;
    assert_eq!(hello.state, BridgeState::NeedsSettings);
    assert!(hello.scopes.is_empty());
    // Permanent channel errors do not schedule a retry timer.
    assert!(!w.clock.sleeps().contains(&Duration::from_secs(60)));
    assert!(!w.clock.sleeps().contains(&Duration::from_secs(600)));
}

#[tokio::test]
async fn a_transient_channel_error_is_an_error_and_retries_in_a_minute() {
    let w = world().await;
    w.fake.answer(&good_run(json!("ratelimited"), true));

    let (status, _) = put_settings(&w.running, w.settings()).await;
    assert_eq!(status, 200);

    let hello = wait_for_hello(&w.daemon, |h| h.state == BridgeState::Error).await;
    assert!(
        hello
            .message
            .as_deref()
            .is_some_and(|m| m.contains("ratelimited") && m.contains("Trying again in a minute")),
        "{hello:?}"
    );
    assert_eq!(w.fake.runs(), 1);

    w.fake.answer(&good_run(pay_team(), false));
    w.clock.advance(Duration::from_secs(60));
    let hello = wait_for_hello(&w.daemon, |h| h.state == BridgeState::Ok).await;
    assert_eq!(hello.account.unwrap().name.as_deref(), Some("zzz"));
    assert_eq!(w.fake.runs(), 2);
}

#[tokio::test]
async fn a_successful_configure_cancels_a_pending_retry_timer() {
    let w = world().await;
    w.fake.crash("Error: transient outage\n");

    let (status, _) = put_settings(&w.running, w.settings()).await;
    assert_eq!(status, 200);
    wait_for_hello(&w.daemon, |h| h.state == BridgeState::Error).await;
    assert_eq!(w.fake.runs(), 1);

    // Ensure the 60s retry task is armed on the fake clock before recovering.
    let armed = tokio::time::timeout(WAIT, async {
        while !w.clock.sleeps().contains(&Duration::from_secs(60)) {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await;
    assert!(armed.is_ok(), "retry timer was never scheduled");

    // Recover before 60s via updated settings.
    w.clock.advance(Duration::from_secs(10));
    w.fake.answer(&good_run(pay_team(), false));
    let mut updated = w.settings();
    updated["watch_dms"] = json!(false);
    let (status, _) = put_settings(&w.running, updated).await;
    assert_eq!(status, 200);
    wait_for_hello(&w.daemon, |h| h.state == BridgeState::Ok).await;
    assert_eq!(w.fake.runs(), 2);
    let ok_hellos = hellos(&w.daemon).len();

    // Advance past the original 60s retry deadline (total elapsed 70s, still < 120s scan interval).
    w.clock.advance(Duration::from_secs(60));
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(w.fake.runs(), 2, "stale retry timer triggered reconfigure");
    assert_eq!(
        hellos(&w.daemon).len(),
        ok_hellos,
        "stale retry timer sent a spurious hello"
    );
}

#[tokio::test]
async fn without_the_slack_connector_it_asks_to_connect_it() {
    let w = world().await;
    w.fake
        .answer(&[report(json!({"connected": false, "reason": "unlisted",
                                   "message": "claude.ai Slack is not listed."}))]);

    let (status, _) = put_settings(&w.running, w.settings()).await;
    assert_eq!(status, 200);

    let hello = wait_for_message(
        &w.daemon,
        "Claude Code can't reach Slack (claude.ai Slack is not listed.): connect Slack in claude.ai (Settings, Connectors)",
    )
    .await;
    assert_eq!(hello.state, BridgeState::NeedsSettings);
}

#[tokio::test]
async fn logged_out_it_asks_to_log_in() {
    let w = world().await;
    w.fake
        .answer(&[json!({"type": "result", "is_error": true, "num_turns": 0,
                           "result": "Not logged in · Please run /login"})]);

    let (status, _) = put_settings(&w.running, w.settings()).await;
    assert_eq!(status, 200);

    let hello = wait_for_message(
        &w.daemon,
        "Claude Code is not logged in: run claude, then /login",
    )
    .await;
    assert_eq!(hello.state, BridgeState::NeedsSettings);
}

#[tokio::test]
async fn without_the_mod_it_asks_to_update_claude_code() {
    let w = world().await;
    let mut blocked = report(json!({}));
    blocked["result"] =
        json!("UserPromptSubmit operation blocked by hook: [exit 2]: No stderr output");
    w.fake.answer(&[blocked]);

    let (status, _) = put_settings(&w.running, w.settings()).await;
    assert_eq!(status, 200);

    let hello = wait_for_message(
        &w.daemon,
        "Claude Code did not run the bridge's mod (UserPromptSubmit operation blocked by hook: [exit 2]: No stderr output): update Claude Code",
    )
    .await;
    assert_eq!(hello.state, BridgeState::NeedsSettings);
}

#[tokio::test]
async fn a_wrong_claude_path_needs_settings() {
    let w = world().await;
    let mut settings = w.settings();
    settings["claude_path"] = json!(w.fake.file("nothing-here").to_str().unwrap());

    let (status, _) = put_settings(&w.running, settings).await;
    assert_eq!(status, 200);

    let hello = wait_for_message(&w.daemon, "No program at the Claude Code path: check it").await;
    assert_eq!(hello.state, BridgeState::NeedsSettings);
    assert_eq!(w.fake.runs(), 0);
}

#[tokio::test]
async fn invalid_settings_are_refused_at_their_path() {
    let w = world().await;

    let (status, reply) = put_settings(
        &w.running,
        json!({
            "channels": [CHANNEL, "general"],
            "interval_minutes": 0,
            "claude_path": "claude"
        }),
    )
    .await;
    assert_eq!(status, 422, "{reply}");
    assert_eq!(reply["error"]["code"], "invalid_settings");
    let paths: Vec<&str> = reply["error"]["problems"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, ["channels[1]", "interval_minutes", "claude_path"]);
}

#[tokio::test]
async fn a_crash_is_an_error_and_configure_tries_again_a_minute_later() {
    let w = world().await;
    w.fake
        .crash("Warning: claude.ai MCP servers blocked\nError: boom\n");

    let (status, _) = put_settings(&w.running, w.settings()).await;
    assert_eq!(status, 200);
    let hello = wait_for_hello(&w.daemon, |h| h.state == BridgeState::Error).await;
    assert_eq!(
        hello.message.as_deref(),
        Some("Claude Code stopped: Error: boom. Trying again in a minute")
    );

    w.fake.answer(&good_run(pay_team(), false));
    w.clock.advance(Duration::from_secs(60));
    let hello = wait_for_hello(&w.daemon, |h| h.state == BridgeState::Ok).await;
    assert_eq!(hello.account.unwrap().name.as_deref(), Some("zzz"));
    assert_eq!(w.fake.runs(), 2);
}

#[tokio::test]
async fn a_lost_call_is_an_error_and_not_a_guess() {
    let w = world().await;
    w.fake.answer(&[report(json!({"results": [
        result(&profile(), false),
        {"lost": "Error: socket hang up"},
    ]}))]);

    let (status, _) = put_settings(&w.running, w.settings()).await;
    assert_eq!(status, 200);
    let hello = wait_for_hello(&w.daemon, |h| h.state == BridgeState::Error).await;
    assert_eq!(
        hello.message.as_deref(),
        Some(
            "Can't read channel C06NKSERR6V: the call failed: Error: socket hang up. Trying again in a minute"
        )
    );
}

#[tokio::test]
async fn hello_declares_descriptions_and_open_preconditions() {
    let w = world().await;
    let hello = hellos(&w.daemon).pop().unwrap();
    assert!(hello.check().is_empty(), "{:?}", hello.check());

    // Action kinds have descriptions and accept both standard and slack.-prefixed preconditions.
    let reply = hello
        .action_kinds
        .iter()
        .find(|a| a.kind.as_str() == "message.reply")
        .unwrap();
    assert!(reply.description.as_deref().is_some_and(|d| !d.is_empty()));
    let reply_pre: Vec<&str> = reply.preconditions.iter().map(|p| p.as_str()).collect();
    for expected in [
        "exists",
        "not_replied_since",
        "slack.exists",
        "slack.not_replied_since",
        "slack.thread_quiet_since",
    ] {
        assert!(reply_pre.contains(&expected), "{reply_pre:?}");
    }

    for kind in ["message.send", "message.react"] {
        let decl = hello
            .action_kinds
            .iter()
            .find(|a| a.kind.as_str() == kind)
            .unwrap();
        assert!(decl.description.as_deref().is_some_and(|d| !d.is_empty()));
        let pre: Vec<&str> = decl.preconditions.iter().map(|p| p.as_str()).collect();
        assert!(pre.contains(&"exists"), "{kind}: {pre:?}");
        assert!(pre.contains(&"slack.exists"), "{kind}: {pre:?}");
        assert!(pre.contains(&"slack.thread_quiet_since"), "{kind}: {pre:?}");
    }

    // Request kinds carry concise descriptions.
    for kind in ["thread", "search"] {
        let decl = hello
            .request_kinds
            .iter()
            .find(|r| r.kind.as_str() == kind)
            .unwrap();
        assert!(decl.description.as_deref().is_some_and(|d| !d.is_empty()));
    }

    // hello.preconditions declares the three open slack.* preconditions.
    let names: Vec<&str> = hello
        .preconditions
        .iter()
        .map(|p| p.name.as_str())
        .collect();
    assert_eq!(
        names,
        [
            "slack.exists",
            "slack.not_replied_since",
            "slack.thread_quiet_since"
        ]
    );

    let exists = &hello.preconditions[0];
    let exists_for: Vec<&str> = exists.for_actions.iter().map(|a| a.as_str()).collect();
    assert_eq!(
        exists_for,
        ["message.reply", "message.send", "message.react"]
    );
    assert_eq!(exists.about, "The Slack channel or message still exists");
    assert!(exists.default);
    assert!(exists.params.is_some());

    let not_replied = &hello.preconditions[1];
    let not_replied_for: Vec<&str> = not_replied.for_actions.iter().map(|a| a.as_str()).collect();
    assert_eq!(not_replied_for, ["message.reply"]);
    assert_eq!(
        not_replied.about,
        "You have not replied in this thread since this time"
    );
    assert!(not_replied.default);
    assert!(not_replied.params.is_some());

    let quiet = &hello.preconditions[2];
    assert!(quiet.for_actions.is_empty());
    assert_eq!(
        quiet.about,
        "No one else has posted in the thread since this time"
    );
    assert!(!quiet.default);
    assert!(quiet.params.is_some());
}

#[tokio::test]
async fn post_check_evaluates_thread_quiet_since_over_http_without_writing() {
    let w = world().await;
    let url = w.running.base_url().endpoint("/v1/check");

    // Empty preconditions -> 200 ok even before configure.
    let (status, body) = call(
        reqwest::Method::POST,
        url.clone(),
        Some(json!({"preconditions": {}})),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["status"], "ok");

    // Unknown precondition -> 200 unsupported even before configure.
    let (status, body) = call(
        reqwest::Method::POST,
        url.clone(),
        Some(json!({"preconditions": {"gitlab.head_sha": "deadbeef"}})),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["status"], "unsupported");
    assert_eq!(body["precondition"], "gitlab.head_sha");

    // Configure the bridge.
    w.fake.answer(&good_run(pay_team(), false));
    let (status, _) = put_settings(&w.running, w.settings()).await;
    assert_eq!(status, 200);
    wait_for_hello(&w.daemon, |h| h.state == BridgeState::Ok).await;

    // Prepare a thread with a root at 07:33:20 and one newer reply at 07:40:00 (from Armageddon).
    let root_ts = "1797320000.000200";
    let reply_ts = "1797320400.000600";
    let thread_ref = format!("slack:msg:{CHANNEL}:{root_ts}");
    let reply_ref = format!("slack:msg:{CHANNEL}:{reply_ts}");
    let thread_body = json!({
        "messages": format!(
            "Channel: #pay-team ({CHANNEL})\n\n\
             === THREAD PARENT MESSAGE ===\n\
             From: sam <sam@example.com> (U0SAM00001)\n\
             Time: 2026-12-14 23:33:20 PST\n\
             Message TS: {root_ts}\n\
             > Who takes the release?\n\n\
             === THREAD REPLIES (1 of 1 replies) ===\n\n\
             --- Reply 1 of 1 ---\n\
             From: zzz <zed@example.com> (U07ZZZ0WARD)\n\
             Time: 2026-12-14 23:40:00 PST\n\
             Message TS: {reply_ts}\n\
             > Armageddon posted reply\n"
        ),
        "pagination_info": "There are no more messages in this thread.\n"
    });
    let search_body = json!({
        "results": format!(
            "# Search Results for: \n\n## Messages (1 results)\n\
             ### Result 1 of 1\n\
             Channel: #pay-team (ID: {CHANNEL})\n\
             From: Sam <sam@example.com> (ID: U0SAM00001)\n\
             Time: 2026-12-14 23:33:20 PST\n\
             Message_ts: {root_ts}\n\
             Permalink: [link](https://acme.slack.com/archives/{CHANNEL}/p1797320000000200)\n\
             Text: \n> Who takes the release?\n---\n\n"
        ),
        "pagination_info": "End of results - No more pages available.\n"
    });
    let check_report = report(json!({"results": [
        result(&thread_body, false),
        result(&search_body, false),
    ]}));
    std::fs::write(w.fake.file("check_out"), format!("{check_report}\n")).unwrap();

    // Without ignore_receipts: fails because reply_ts (07:40:00) > since (07:35:00).
    let (status, body) = call(
        reqwest::Method::POST,
        url.clone(),
        Some(json!({
            "preconditions": {
                "slack.thread_quiet_since": {
                    "thread": thread_ref,
                    "since": "2026-12-15T07:35:00Z"
                }
            }
        })),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["status"], "failed");
    assert_eq!(body["precondition"], "slack.thread_quiet_since");
    assert_eq!(body["found"], "2026-12-15T07:40:00.0006Z");

    // With reply_ref in ignore_receipts: passes!
    let (status, body) = call(
        reqwest::Method::POST,
        url.clone(),
        Some(json!({
            "preconditions": {
                "slack.thread_quiet_since": {
                    "thread": thread_ref,
                    "since": "2026-12-15T07:35:00Z"
                }
            },
            "ignore_receipts": [reply_ref]
        })),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["status"], "ok");

    // Zero writes were performed.
    let prompts = w.fake.read("check_prompts");
    assert!(!prompts.is_empty());
    assert!(!prompts.contains("slack_send_message"), "{prompts}");
    assert!(!prompts.contains("slack_add_reaction"), "{prompts}");
}
