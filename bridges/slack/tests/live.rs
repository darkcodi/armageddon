//! Real runs of Claude Code, the bridge's mod and the claude.ai Slack connector. They
//! only read, and no model turn runs.
//!
//! `cargo test -p slack-bridge --test live -- --ignored --nocapture --test-threads 1`,
//! and set `SLACK_LIVE_CHANNEL` to a channel id to also read that channel.
//! `SLACK_LIVE_MINUTES` widens the scans, 60 minutes by default. `SLACK_LIVE_THREAD` (a
//! message ref) and `SLACK_LIVE_QUERY` are what the requests ask for.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use armageddon_proto::requests::RequestCall;
use armageddon_proto::{Timestamp, Window};
use serde_json::json;
use slack_bridge::bridge::{Session, locate};
use slack_bridge::claude::{self, Call, Claude, Reply};
use slack_bridge::settings::Config;
use slack_bridge::slack;

/// Claude Code with the mod, in folders that live as long as `dir`.
fn live_claude(dir: &std::path::Path) -> Claude {
    let program = locate().expect("no claude found");
    let (workdir, mod_dir) = (dir.join("work"), dir.join("mod"));
    std::fs::create_dir_all(&workdir).unwrap();
    claude::install_mod(&mod_dir).unwrap();
    Claude::new(program, workdir, mod_dir)
}

#[tokio::test]
#[ignore = "runs the real claude"]
async fn a_real_run_reads_the_profile() {
    let workdir = tempfile::tempdir().unwrap();
    let mut calls = vec![Call::new(slack::READ_USER_PROFILE, slack::my_profile())];
    let channel = std::env::var("SLACK_LIVE_CHANNEL").ok();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    if let Some(id) = &channel {
        let input = json!({"channel_id": id, "oldest": (now - 1).to_string(),
                           "latest": now.to_string(), "limit": 1});
        calls.push(Call::new(slack::READ_CHANNEL, input));
    }
    let claude = live_claude(workdir.path());

    let started = Instant::now();
    let ran = claude.run(&calls).await.unwrap();
    println!("{:?}", started.elapsed());

    let Ok(Reply::Ok(text)) = &ran.replies[0] else {
        panic!("no profile: {:?}", ran.replies[0]);
    };
    let me = slack::parse_profile(text).unwrap();
    assert!(slack::is_user_id(&me.id));
    if let Some(id) = &channel {
        let Ok(Reply::Ok(text)) = &ran.replies[1] else {
            panic!("no channel: {:?}", ran.replies[1]);
        };
        let name = slack::parse_channel_name(text, id).unwrap();
        println!("channel {id} is #{name}");
    }
}

/// A session as configure makes it, with my profile.
async fn live_session(workdir: &std::path::Path) -> Session {
    let claude = live_claude(workdir);
    let ran = claude
        .run(&[Call::new(slack::READ_USER_PROFILE, slack::my_profile())])
        .await
        .unwrap();
    let Ok(Reply::Ok(text)) = &ran.replies[0] else {
        panic!("no profile: {:?}", ran.replies[0]);
    };
    let me = slack::parse_profile(text).unwrap();
    let channel = std::env::var("SLACK_LIVE_CHANNEL").ok();
    let config = Config {
        channels: channel.iter().cloned().collect(),
        watch_dms: true,
        watch_mentions: true,
        interval_minutes: 2,
        claude_path: None,
    };
    Session::new(claude, me, Vec::new(), config)
}

/// Counts by kind: no text and no names.
fn kinds(events: &[armageddon_proto::Event]) -> BTreeMap<String, usize> {
    let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
    for event in events {
        let event = serde_json::to_value(event).unwrap();
        *kinds
            .entry(event["kind"].as_str().unwrap().to_owned())
            .or_default() += 1;
        assert!(event["url"].is_string(), "{} has no url", event["id"]);
        assert!(event["subject_title"].is_string());
    }
    kinds
}

/// It prints only counts and kinds: no text and no names.
#[tokio::test]
#[ignore = "runs the real claude a few times"]
async fn real_scans_of_the_last_hour() {
    let minutes: u64 = std::env::var("SLACK_LIVE_MINUTES").map_or(60, |m| m.parse().unwrap());
    let workdir = tempfile::tempdir().unwrap();
    let session = live_session(workdir.path()).await;
    let channel = std::env::var("SLACK_LIVE_CHANNEL").ok();
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let epoch = Timestamp::parse("1970-01-01T00:00:00Z").unwrap().as_jiff();
    let at = |d: Duration| Timestamp::from(epoch.checked_add(d).unwrap());
    let window = Window::new(at(now - Duration::from_secs(minutes * 60)), at(now)).unwrap();

    let mut scopes = vec!["dms".to_owned(), "mentions".to_owned()];
    scopes.extend(channel.iter().map(|id| format!("channel:{id}")));
    for scope in &scopes {
        let started = Instant::now();
        let result = slack_bridge::scan::scan(&session, scope, window).await;
        let kinds = kinds(&result.found.events);
        println!(
            "{scope}: {kinds:?}, {:?}, missed {:?}, problems {:?}, stopped {:?}",
            started.elapsed(),
            result.missed,
            result.found.problems,
            result.stopped
        );
        assert!(result.stopped.is_none());
        assert!(result.missed.is_empty());
        assert!(result.found.problems.is_empty());
    }
}

/// What an import asks for: a week, and one from before a free plan's 90 days.
#[tokio::test]
#[ignore = "runs the real claude many times"]
async fn real_past_windows() {
    let workdir = tempfile::tempdir().unwrap();
    let session = live_session(workdir.path()).await;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let epoch = Timestamp::parse("1970-01-01T00:00:00Z").unwrap().as_jiff();
    let days_ago = |days: u64| {
        let day = Duration::from_secs(24 * 60 * 60);
        let at = now - day * u32::try_from(days).unwrap();
        Timestamp::from(epoch.checked_add(at).unwrap())
    };
    let mut scopes = vec!["dms".to_owned(), "mentions".to_owned()];
    let channel = std::env::var("SLACK_LIVE_CHANNEL").ok();
    scopes.extend(channel.iter().map(|id| format!("channel:{id}")));
    for scope in &scopes {
        for (from, to) in [(7, 0), (100, 93)] {
            let started = Instant::now();
            let window = Window::new(days_ago(from), days_ago(to)).unwrap();
            let limits = slack_bridge::scan::Limits::default();
            let result =
                slack_bridge::scan::history(&session, scope, window, days_ago(0), limits).await;
            println!(
                "{scope}, {from} days ago: {:?}, {:?}, missed {:?}, since {:?}",
                kinds(&result.read.found.events),
                started.elapsed(),
                result.read.missed,
                result.since
            );
            assert!(result.read.stopped.is_none());
            assert!(result.read.missed.is_empty());
        }
    }
}

#[tokio::test]
#[ignore = "runs the real claude a few times"]
async fn real_requests() {
    let workdir = tempfile::tempdir().unwrap();
    let session = live_session(workdir.path()).await;
    let mut asks = Vec::new();
    if let Ok(thread) = std::env::var("SLACK_LIVE_THREAD") {
        asks.push(("thread", json!({"ref": thread})));
    }
    if let Ok(query) = std::env::var("SLACK_LIVE_QUERY") {
        let scope = std::env::var("SLACK_LIVE_CHANNEL")
            .ok()
            .map(|id| format!("channel:{id}"));
        asks.push((
            "search",
            json!({"query": query, "scope": scope, "limit": 10}),
        ));
    }
    for (kind, params) in asks {
        let call: RequestCall = serde_json::from_value(json!({
            "request_id": "req_01JFAX7Z9Y8X7W6V5U4T3S2R01", "kind": kind,
            "params": params, "deadline": "2030-01-01T00:00:00Z",
        }))
        .unwrap();
        let started = Instant::now();
        let reading = slack_bridge::requests::read(&session, &call).await;
        let found = reading.outcome.expect("the request failed");
        println!(
            "{kind}: {:?}, {:?}, problems {:?}",
            kinds(&found.events),
            started.elapsed(),
            found.problems
        );
        assert!(!found.events.is_empty());
        assert!(found.problems.is_empty());
    }
}
