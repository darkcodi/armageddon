//! A fake `claude` that answers the bridge's mod command, and Slack texts for it.

#![allow(dead_code)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use armageddon_proto::actions::ActionRequest;
use armageddon_proto::{Event, Timestamp, Window};
use serde_json::{Value, json};
use slack_bridge::actions::{self, Acting};
use slack_bridge::bridge::{Channel, Session};
use slack_bridge::claude::Claude;
use slack_bridge::requests::{self, Reading};
use slack_bridge::scan::{ScanResult, scan};
use slack_bridge::settings::Config;
use slack_bridge::slack::Profile;
use tempfile::TempDir;

pub const CHANNEL: &str = "C0PAY00001";
pub const REQUEST: &str = "req_01JFAX7Z9Y8X7W6V5U4T3S2R01";
pub const ME: &str = "U07ZZZ0WARD";
/// 2026-12-15T09:58:00Z and 2026-12-15T10:00:00Z.
pub const FROM: &str = "2026-12-15T09:58:00Z";
pub const TO: &str = "2026-12-15T10:00:00Z";
pub const AFTER: &str = "1797328679";
pub const BEFORE: &str = "1797328801";
pub const ROOT: &str = "1797320000.000200";
pub const MINE: &str = "1797320400.000600";
pub const DANA: &str = "1797328750.000300";
pub const KEY: &str = "act_01JFAX7Z9Y8X7W6V5U4T3S2R01";

/// It answers each call of the mod's command from `answer.<run>.<call>` (or
/// `failed.<run>.<call>`), as the mod does. A call with neither file is lost. A file
/// `mod.<run>` is the mod's whole answer instead, e.g. Slack that is not connected.
pub const SCRIPT: &str = r#"#!/bin/sh
dir=$(dirname "$0")
echo run >> "$dir/runs"
n=$(wc -l < "$dir/runs" | tr -d ' ')
printf '%s\n' "$@" > "$dir/args.$n"
cat > "$dir/prompt.$n"
if [ -f "$dir/raw.$n" ]; then
  cat "$dir/raw.$n"
  exit 0
fi
count=$(grep -o '"tool":"' "$dir/prompt.$n" | wc -l | tr -d ' ')
answer='{"results":['
k=0
while [ "$k" -lt "$count" ]; do
  k=$((k + 1))
  [ "$k" -gt 1 ] && answer="$answer,"
  if [ -f "$dir/answer.$n.$k" ]; then
    answer="$answer{\"result\":{\"content\":[{\"type\":\"text\",\"text\":$(cat "$dir/answer.$n.$k")}],\"isError\":false}}"
  elif [ -f "$dir/failed.$n.$k" ]; then
    answer="$answer{\"result\":{\"content\":[{\"type\":\"text\",\"text\":$(cat "$dir/failed.$n.$k")}],\"isError\":true}}"
  else
    answer="$answer{\"lost\":\"the fake has no answer\"}"
  fi
done
answer="$answer]}"
[ -f "$dir/mod.$n" ] && answer=$(cat "$dir/mod.$n")
quoted=$(printf '%s' "$answer" | sed -e 's/\\/\\\\/g' -e 's/"/\\"/g')
printf '{"type":"result","subtype":"success","is_error":false,"num_turns":0,"modelUsage":{},"total_cost_usd":0,"result":"armageddon-slack: %s"}\n' "$quoted"
"#;

/// Writes a program that a test can start at once. Only `cp` ever has it open for writing. This
/// process would share its own handle with whatever another test starts at that moment, and the
/// system doesn't run a program that is still open.
pub fn program(path: &Path, text: &str) {
    let draft = path.with_extension("draft");
    std::fs::write(&draft, text).unwrap();
    std::fs::set_permissions(&draft, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut copy = std::process::Command::new("/bin/cp");
    assert!(
        copy.arg("-p")
            .arg(&draft)
            .arg(path)
            .status()
            .unwrap()
            .success()
    );
}

pub struct Fake {
    pub dir: TempDir,
}

impl Fake {
    pub fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        program(&dir.path().join("claude"), SCRIPT);
        std::fs::create_dir(dir.path().join("work")).unwrap();
        Self { dir }
    }

    pub fn file(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// The connector's answer to call `call` of run `run`, as the tool's text.
    pub fn answer(&self, run: usize, call: usize, body: &Value) {
        let text = serde_json::to_string(&body.to_string()).unwrap();
        std::fs::write(self.file(&format!("answer.{run}.{call}")), text).unwrap();
    }

    pub fn fail(&self, run: usize, call: usize, text: &str) {
        let text = serde_json::to_string(text).unwrap();
        std::fs::write(self.file(&format!("failed.{run}.{call}")), text).unwrap();
    }

    /// The mod's whole answer in run `run`.
    pub fn answer_mod(&self, run: usize, answer: &Value) {
        std::fs::write(self.file(&format!("mod.{run}")), answer.to_string()).unwrap();
    }

    /// Raw JSON output from `claude` in run `run`, e.g. a login error report.
    pub fn raw_report(&self, run: usize, report: &Value) {
        std::fs::write(self.file(&format!("raw.{run}")), report.to_string()).unwrap();
    }

    /// The calls of a run, as (tool, input).
    pub fn calls(&self, run: usize) -> Vec<(String, Value)> {
        let prompt = std::fs::read_to_string(self.file(&format!("prompt.{run}"))).unwrap();
        let json = prompt.strip_prefix("/armageddon-slack ").unwrap();
        let asked: Value = serde_json::from_str(json).unwrap();
        asked["calls"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| (c["tool"].as_str().unwrap().to_owned(), c["input"].clone()))
            .collect()
    }

    pub async fn act(&self, action: &ActionRequest) -> Acting {
        actions::act(&self.session(), action, &self.file("actions")).await
    }

    pub fn runs(&self) -> usize {
        std::fs::read_to_string(self.file("runs"))
            .unwrap_or_default()
            .lines()
            .count()
    }

    pub fn session(&self) -> Session {
        let claude = Claude::new(self.file("claude"), self.file("work"), self.file("mod"));
        let me = Profile {
            id: ME.into(),
            username: Some("zzz".into()),
            real_name: Some("Zed Ward".into()),
        };
        let channels = vec![Channel {
            id: CHANNEL.into(),
            name: "pay-team".into(),
        }];
        let config = Config {
            channels: vec![CHANNEL.into()],
            watch_dms: true,
            watch_mentions: true,
            interval_minutes: 2,
            claude_path: None,
        };
        Session::new(claude, me, channels, config)
    }

    pub async fn scan(&self, scope: &str) -> ScanResult {
        scan(&self.session(), scope, window()).await
    }

    pub async fn request(&self, kind: &str, params: Value) -> Reading {
        let call = serde_json::from_value(json!({
            "request_id": REQUEST, "kind": kind, "params": params, "deadline": TO,
        }))
        .unwrap();
        requests::read(&self.session(), &call).await
    }
}

pub fn action(kind: &str, payload: Value, preconditions: Value) -> ActionRequest {
    serde_json::from_value(json!({
        "idempotency_key": KEY, "kind": kind, "payload": payload,
        "preconditions": preconditions, "deadline": TO,
    }))
    .unwrap()
}

pub fn window() -> Window {
    Window::new(
        Timestamp::parse(FROM).unwrap(),
        Timestamp::parse(TO).unwrap(),
    )
    .unwrap()
}

pub fn history(body: &str) -> Value {
    json!({"messages": format!("Channel: #pay-team ({CHANNEL})\n\n{body}"),
           "pagination_info": "There are no more messages available.\n"})
}

pub fn search(records: &[String], cursor: Option<&str>) -> Value {
    let mut body = format!(
        "# Search Results for: \n\n## Messages ({} results)\n",
        records.len()
    );
    for (i, record) in records.iter().enumerate() {
        body.push_str(&format!(
            "### Result {} of {}\n{record}\n---\n\n",
            i + 1,
            records.len()
        ));
    }
    let pagination = match cursor {
        Some(cursor) => format!("For the next page of results use cursor `{cursor}`\n"),
        None => "End of results - No more pages available.\n".to_owned(),
    };
    json!({"results": body, "pagination_info": pagination})
}

pub fn hit(channel: &str, from: &str, ts: &str, root: Option<&str>, text: &str) -> String {
    let p = ts.replace('.', "");
    let thread = root.map_or(String::new(), |r| format!("?thread_ts={r}&cid={channel}"));
    format!(
        "Channel: #pay-team (ID: {channel})\nFrom: {from}\nTime: 2026-12-15 01:59:00 PST\n\
         Message_ts: {ts}\n\
         Permalink: [link](https://acme.slack.com/archives/{channel}/p{p}{thread})\n\
         Text: \n> {text}\n"
    )
}

pub fn values(events: &[Event]) -> Vec<Value> {
    events
        .iter()
        .map(|e| serde_json::to_value(e).unwrap())
        .collect()
}

/// Sam asks, Zed (me) answers, Dana answers after.
pub fn thread() -> Value {
    json!({"messages": format!(
        "Channel: #pay-team ({CHANNEL})\n\n\
         === THREAD PARENT MESSAGE ===\n\
         From: sam <sam@example.com> (U0SAM00001)\n\
         Time: 2026-12-14 23:33:20 PST\n\
         Message TS: {ROOT}\n\
         > Who takes the release?\n\n\
         === THREAD REPLIES (2 of 2 replies) ===\n\n\
         --- Reply 1 of 2 ---\n\
         From: zzz <zed@example.com> ({ME})\n\
         Time: 2026-12-14 23:40:00 PST\n\
         Message TS: {MINE}\n\
         > I can, after lunch\n\n\
         --- Reply 2 of 2 ---\n\
         From: dana <dana@example.com> (U0DANA0001)\n\
         Time: 2026-12-15 01:59:10 PST\n\
         Message TS: {DANA}\n\
         > thanks, PAY-42 is ready\n"),
        "pagination_info": "There are no more messages in this thread.\n"})
}

pub fn alone(ts: &str, text: &str) -> Value {
    json!({"messages": format!(
        "Channel: #pay-team ({CHANNEL})\n\n\
         === THREAD PARENT MESSAGE ===\n\
         From: dana <dana@example.com> (U0DANA0001)\n\
         Time: 2026-12-15 01:59:10 PST\n\
         Message TS: {ts}\n\
         > {text}\n\n\
         No thread messsages\n"),
        "pagination_info": "There are no more messages in this thread.\n"})
}

pub fn dana() -> &'static str {
    "Dana Kim <dana@example.com> (ID: U0DANA0001)"
}

pub fn thread_call(ts: &str) -> (String, Value) {
    (
        "slack_read_thread".to_owned(),
        json!({"channel_id": CHANNEL, "message_ts": ts, "limit": 1000}),
    )
}
