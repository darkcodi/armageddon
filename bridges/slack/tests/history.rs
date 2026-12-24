//! Past windows, against a fake `claude` that has a Slack with a few months of messages.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use armageddon_bridge::sdk::{Past, Scanned, Sdk};
use armageddon_bridge::testing::{self, FakeClock, FakeDaemon, Lines, TOKEN};
use armageddon_proto::{ErrorCode, Event, Timestamp, Window};
use common::*;
use serde_json::{Value, json};
use slack_bridge::SlackBridge;
use slack_bridge::bridge::Session;
use slack_bridge::scan::{Limits, history, scan};

const PAY_TEAM: &str = "channel:C0PAY00001";
const DAY: i64 = 24 * 60 * 60;
/// 2026-12-15T10:00:00Z.
const NOW: i64 = 1_797_328_800;

/// It leaves its prompt for the test, and prints what the test answers.
const SCRIPT: &str = r#"#!/bin/sh
dir=$(dirname "$0")
cat > "$dir/part.$$"
mv "$dir/part.$$" "$dir/ask.$$"
while [ ! -f "$dir/reply.$$" ]; do sleep 0.01; done
cat "$dir/reply.$$"
rm "$dir/reply.$$"
"#;

#[derive(Clone, Debug)]
struct Said {
    channel: String,
    ts: String,
    /// Its thread, for a reply.
    root: Option<String>,
    text: String,
}

impl Said {
    fn at(&self) -> f64 {
        self.ts.parse().unwrap()
    }
}

/// What the connector does with one call, in place of a good answer.
type Trouble = dyn FnMut(usize, &str, &Value) -> Option<Value> + Send;

#[derive(Default)]
struct Slack {
    said: Vec<Said>,
    /// Slack shows nothing older.
    shown_from: Option<i64>,
    /// How many replies one page of a thread has.
    thread_page: Option<usize>,
    /// The calls of each run.
    runs: Vec<Vec<(String, Value)>>,
    /// Gets the run, the tool and the input of each call.
    trouble: Option<Box<Trouble>>,
    /// The whole report of a run, by its number, in place of answers.
    reports: BTreeMap<usize, Value>,
    /// Runs whose first call this says yes to wait.
    held: Option<fn(&Value) -> bool>,
}

fn ok(body: &Value) -> Value {
    json!({"result": {"content": [{"type": "text", "text": body.to_string()}], "isError": false}})
}

fn failed(text: &str) -> Value {
    json!({"result": {"content": [{"type": "text", "text": text}], "isError": true}})
}

fn number(input: &Value, key: &str) -> Option<i64> {
    input[key].as_str().map(|text| text.parse().unwrap())
}

impl Slack {
    fn say(&mut self, channel: &str, at: i64, root: Option<&str>, text: &str) -> String {
        let ts = format!("{at}.{:06}", self.said.len() + 1);
        self.said.push(Said {
            channel: channel.into(),
            ts: ts.clone(),
            root: root.map(str::to_owned),
            text: text.into(),
        });
        ts
    }

    /// The messages that `keep` wants between two seconds, neither of them included.
    fn between(
        &self,
        after: Option<i64>,
        before: Option<i64>,
        keep: impl Fn(&Said) -> bool,
    ) -> Vec<&Said> {
        let shown = self.said.iter().filter(|m| {
            self.shown_from.is_none_or(|from| m.at() >= from as f64)
                && after.is_none_or(|after| m.at() > after as f64)
                && before.is_none_or(|before| m.at() < before as f64)
                && keep(m)
        });
        let mut found: Vec<&Said> = shown.collect();
        found.sort_by(|a, b| b.at().total_cmp(&a.at()));
        found
    }

    fn page<'a>(found: &[&'a Said], input: &Value, size: usize) -> (Vec<&'a Said>, Option<String>) {
        let skip = input["cursor"].as_str().map_or(0, |cursor| {
            cursor.strip_prefix("next").unwrap().parse().unwrap()
        });
        let page = found.iter().skip(skip).take(size).copied().collect();
        let next = skip + size;
        (page, (next < found.len()).then(|| format!("next{next}")))
    }

    fn call(&self, tool: &str, input: &Value) -> Value {
        let limit = input["limit"].as_u64().unwrap_or(1) as usize;
        match tool {
            "slack_read_user_profile" => {
                ok(&json!({"result": format!("User ID: {ME}\nUsername: zzz\n")}))
            }
            "slack_search_public_and_private" => {
                let (after, before) = (number(input, "after"), number(input, "before"));
                let is_dm = |m: &Said| m.channel.starts_with('D');
                let found = if input["filters"].is_string() {
                    self.between(after, before, |m| m.root.is_some() && !is_dm(m))
                } else if input["keywords"].is_array() {
                    self.between(after, before, |m| m.text.contains(ME) && !is_dm(m))
                } else {
                    self.between(after, before, is_dm)
                };
                let (page, next) = Self::page(&found, input, limit);
                let hits = page.into_iter();
                let hits = hits.map(|m| hit(&m.channel, dana(), &m.ts, m.root.as_deref(), &m.text));
                ok(&search(&hits.collect::<Vec<_>>(), next.as_deref()))
            }
            "slack_read_channel" => {
                let found = self.between(number(input, "oldest"), number(input, "latest"), |m| {
                    m.channel == CHANNEL && m.root.is_none()
                });
                let (page, next) = Self::page(&found, input, limit);
                let body: String = page
                    .into_iter()
                    .map(|m| {
                        format!(
                            "=== Message from dana <dana@example.com> (U0DANA0001) at 2026-12-15 02:21:00 PST === \n\
                             Message TS: {}\n> {}\n\n",
                            m.ts, m.text
                        )
                    })
                    .collect();
                let mut answer = history_text(&body);
                if let Some(next) = next {
                    answer["pagination_info"] = json!(format!(
                        "There are more messages available. To view the next page, use cursor: `{next}`\n"
                    ));
                }
                ok(&answer)
            }
            "slack_read_thread" => {
                let root = input["message_ts"].as_str().unwrap();
                let mut thread = self.between(None, None, |m| m.root.as_deref() == Some(root));
                thread.reverse();
                let first = self.said.iter().find(|m| m.ts == root).unwrap();
                thread.insert(0, first);
                let (page, next) = Self::page(&thread, input, self.thread_page.unwrap_or(limit));
                let body: String = page
                    .into_iter()
                    .map(|m| {
                        let start = if m.ts == root {
                            "=== THREAD PARENT MESSAGE ==="
                        } else {
                            "--- Reply 1 of 9 ---"
                        };
                        format!(
                            "{start}\nFrom: dana <dana@example.com> (U0DANA0001)\nMessage TS: {}\n> {}\n\n",
                            m.ts, m.text
                        )
                    })
                    .collect();
                let mut answer = history_text(&body);
                answer["pagination_info"] = match next {
                    Some(next) => json!(format!("More replies: use cursor: `{next}`\n")),
                    None => json!("There are no more messages in this thread.\n"),
                };
                ok(&answer)
            }
            other => panic!("{other} is not a read"),
        }
    }

    /// The report of a run, or None while it is held.
    fn run(&mut self, prompt: &str) -> Option<Value> {
        let asked: Value =
            serde_json::from_str(prompt.strip_prefix("/armageddon-slack ").unwrap()).unwrap();
        let calls: Vec<(String, Value)> = asked["calls"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| (c["tool"].as_str().unwrap().to_owned(), c["input"].clone()))
            .collect();
        if self.held.is_some_and(|held| held(&calls[0].1)) {
            return None;
        }
        self.runs.push(calls.clone());
        let run = self.runs.len();
        if let Some(report) = self.reports.get(&run) {
            return Some(report.clone());
        }
        let mut trouble = self.trouble.take();
        let results: Vec<Value> = calls
            .iter()
            .map(|(tool, input)| {
                let trouble = trouble.as_mut().and_then(|t| t(run, tool, input));
                trouble.unwrap_or_else(|| self.call(tool, input))
            })
            .collect();
        self.trouble = trouble;
        let answer = json!({ "results": results });
        Some(
            json!({"type": "result", "subtype": "success", "is_error": false, "num_turns": 0,
                    "modelUsage": {}, "result": format!("armageddon-slack: {answer}")}),
        )
    }
}

/// `common::history`, whose name the bridge's own function has here.
fn history_text(body: &str) -> Value {
    common::history(body)
}

/// Answers each prompt in `dir` until it is dropped.
struct Desk {
    fake: Fake,
    slack: Arc<Mutex<Slack>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Desk {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn answer_all(dir: &Path, slack: &Mutex<Slack>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_str().unwrap().to_owned();
        let Some(id) = name.strip_prefix("ask.") else {
            continue;
        };
        let prompt = std::fs::read_to_string(&path).unwrap();
        let Some(report) = slack.lock().unwrap().run(&prompt) else {
            continue;
        };
        std::fs::remove_file(&path).unwrap();
        let draft = dir.join(format!("draft.{id}"));
        std::fs::write(&draft, format!("{report}\n")).unwrap();
        std::fs::rename(draft, dir.join(format!("reply.{id}"))).unwrap();
    }
}

impl Desk {
    fn new(slack: Slack) -> Self {
        let fake = Fake::new();
        program(&fake.file("claude"), SCRIPT);
        let slack = Arc::new(Mutex::new(slack));
        let (dir, shared) = (fake.dir.path().to_owned(), slack.clone());
        let task = tokio::spawn(async move {
            loop {
                answer_all(&dir, &shared);
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        });
        Self { fake, slack, task }
    }

    fn session(&self) -> Session {
        self.fake.session()
    }

    fn runs(&self) -> Vec<Vec<(String, Value)>> {
        self.slack.lock().unwrap().runs.clone()
    }

    async fn history(&self, scope: &str, window: Window) -> Past {
        self.history_within(scope, window, quick()).await
    }

    async fn history_within(&self, scope: &str, window: Window, limits: Limits) -> Past {
        let result = history(&self.session(), scope, window, at(NOW), limits).await;
        result.into_past()
    }
}

/// No waits that a test would notice.
fn quick() -> Limits {
    Limits {
        pause: Duration::from_millis(1),
        ..Limits::default()
    }
}

fn at(seconds: i64) -> Timestamp {
    slack_bridge::events::ts_time(&format!("{seconds}.000000")).unwrap()
}

fn between(from: i64, to: i64) -> Window {
    Window::new(at(from), at(to)).unwrap()
}

/// The last `days` before now.
fn last(days: i64) -> Window {
    between(NOW - days * DAY, NOW)
}

fn whole(past: Past) -> Vec<Event> {
    assert_eq!(past.since, None);
    match past.scanned {
        Scanned::Complete(events) => events,
        other => panic!("not complete: {other:?}"),
    }
}

fn part(past: Past) -> (Vec<Event>, ErrorCode, String) {
    match past.scanned {
        Scanned::Partial(events, error) => (events, error.code, error.message),
        other => panic!("not partial: {other:?}"),
    }
}

fn ids(events: &[Event]) -> Vec<String> {
    events.iter().map(|e| e.id.as_str().to_owned()).collect()
}

fn by_id(events: &[Event]) -> BTreeMap<String, Value> {
    let events = values(events).into_iter();
    events
        .map(|e| (e["id"].as_str().unwrap().to_owned(), e))
        .collect()
}

/// 120 messages in each of the last `days` days, all in eight hours of it.
fn busy(days: i64) -> Slack {
    let mut slack = Slack::default();
    for day in 1..=days {
        for n in 0..120 {
            let channel = format!("D0PERSON{:02}", n % 7);
            let at = NOW - day * DAY + n * 240;
            slack.say(&channel, at, None, &format!("day {day}, message {n}"));
        }
    }
    slack
}

#[tokio::test]
async fn a_month_of_busy_direct_messages_takes_a_few_runs_for_each_week() {
    let desk = Desk::new(busy(30));
    let mut found = Vec::new();
    let mut to = NOW;
    while to > NOW - 30 * DAY {
        let from = (to - 7 * DAY).max(NOW - 30 * DAY);
        let before = desk.runs().len();
        found.extend(ids(&whole(desk.history("dms", between(from, to)).await)));
        let runs = desk.runs().split_off(before);
        // Every part's first page is in the first run. A live scan gives up after six runs, with
        // 120 messages.
        assert!(runs[0].iter().all(|(_, input)| input["cursor"].is_null()));
        assert!(runs.len() <= 7, "{} runs", runs.len());
        to = from;
    }
    assert_eq!(found.len(), 30 * 120);
    // Nothing is in two windows.
    let all: BTreeSet<String> = found.into_iter().collect();
    assert_eq!(all.len(), 30 * 120);
}

/// Threads older than the window with replies in it, a mention, and messages with no thread.
fn channel() -> Slack {
    let mut slack = Slack::default();
    let root = slack.say(CHANNEL, NOW - 40 * DAY, None, "Who takes the release?");
    slack.say(CHANNEL, NOW - 39 * DAY, Some(&root), "not me");
    slack.say(CHANNEL, NOW - 3 * DAY, Some(&root), "I can, see PAY-42");
    slack.say(
        CHANNEL,
        NOW - 2 * DAY,
        Some(&root),
        "<@U07ZZZ0WARD|zzz> and you?",
    );
    let recent = slack.say(CHANNEL, NOW - 5 * DAY, None, "Deploy is done");
    slack.say(CHANNEL, NOW - 5 * DAY + 60, Some(&recent), "thanks");
    slack.say(CHANNEL, NOW - DAY, None, "<@U07ZZZ0WARD> can you look?");
    slack.say(CHANNEL, NOW - 20 * DAY, None, "too old for the window");
    slack
}

#[tokio::test]
async fn an_import_and_a_live_scan_find_the_same_events() {
    let mut slack = channel();
    slack.say("D0DANA0001", NOW - DAY, None, "got a minute?");
    let desk = Desk::new(slack);
    for (scope, count) in [(PAY_TEAM, 5), ("mentions", 2), ("dms", 1)] {
        let live = scan(&desk.session(), scope, last(7)).await;
        let Scanned::Complete(live) = live.into_scanned() else {
            panic!("the live scan of {scope} is not complete");
        };
        let past = whole(desk.history(scope, last(7)).await);
        assert_eq!(past.len(), count, "{scope}: {:?}", ids(&past));
        assert_eq!(by_id(&past), by_id(&live), "{scope}");
    }
    // The old thread's reply knows its root and what was said before.
    let events = by_id(&whole(desk.history(PAY_TEAM, last(7)).await));
    let reply = events
        .values()
        .find(|e| e["text"] == "I can, see PAY-42")
        .unwrap();
    assert_eq!(reply["subject_title"], "#pay-team: Who takes the release?");
    assert_eq!(reply["context"][1]["text"], "not me");
}

#[tokio::test]
async fn a_message_between_two_windows_is_in_the_later_one() {
    let mut slack = Slack::default();
    let edge = NOW - 7 * DAY;
    slack.said = [(edge - 1, 999_999), (edge, 0), (edge, 1)]
        .iter()
        .map(|(second, micros)| Said {
            channel: "D0DANA0001".into(),
            ts: format!("{second}.{micros:06}"),
            root: None,
            text: "hi".into(),
        })
        .collect();
    let desk = Desk::new(slack);
    let later = whole(desk.history("dms", between(edge, NOW)).await);
    let earlier = whole(desk.history("dms", between(edge - 7 * DAY, edge)).await);
    assert_eq!(later.len(), 2);
    assert_eq!(
        ids(&earlier),
        [format!("slack:msg:D0DANA0001:{}.999999", edge - 1)]
    );
}

#[tokio::test]
async fn a_thread_of_many_pages_is_read_to_its_end() {
    let mut slack = Slack {
        thread_page: Some(20),
        ..Slack::default()
    };
    let root = slack.say(CHANNEL, NOW - 30 * DAY, None, "Standup");
    for n in 0..70 {
        let at = NOW - 6 * DAY + n * 60;
        slack.say(CHANNEL, at, Some(&root), &format!("reply {n}"));
    }
    let desk = Desk::new(slack);
    let events = whole(desk.history(PAY_TEAM, last(7)).await);
    assert_eq!(events.len(), 70);
    let events = by_id(&events);
    let last = events.values().find(|e| e["text"] == "reply 69").unwrap();
    assert_eq!(last["context"][0]["text"], "Standup");
    assert_eq!(
        last["context"].as_array().unwrap().last().unwrap()["text"],
        "reply 68"
    );
}

#[tokio::test]
async fn more_than_fits_is_partial_and_keeps_what_was_read() {
    let desk = Desk::new(busy(7));
    let limits = Limits { runs: 2, ..quick() };
    let past = desk.history_within("dms", last(7), limits).await;
    let (events, code, why) = part(past);
    // Two pages of each of the seven busy parts, and what their neighbours share with them.
    assert!((7 * 40..7 * 41).contains(&events.len()), "{}", events.len());
    assert_eq!(code, ErrorCode::UpstreamError);
    assert_eq!(why, "too much to read at once");
    // A shorter window is done in as many runs.
    let limits = Limits { runs: 6, ..quick() };
    let day = between(NOW - DAY, NOW);
    let events = whole(desk.history_within("dms", day, limits).await);
    assert_eq!(events.len(), 120);
}

#[tokio::test]
async fn an_answer_that_looks_cut_off_is_never_complete() {
    for (pagination, cut) in [
        (json!(""), true),
        (json!("Showing the first 20 of 340 results\n"), true),
        (json!("For the next page use cursor `not a token`\n"), true),
        (json!("End of results - No more pages available.\n"), false),
    ] {
        let mut slack = busy(1);
        let said = pagination.clone();
        slack.trouble = Some(Box::new(move |_, _, input| {
            let first = input["after"] == json!((NOW - DAY - 1).to_string());
            first.then(|| {
                let hits: Vec<String> = (0..20)
                    .map(|n| {
                        let ts = format!("{}.000001", NOW - DAY + n);
                        hit("D0DANA0001", dana(), &ts, None, "hi")
                    })
                    .collect();
                let mut body = search(&hits, None);
                body["pagination_info"] = said.clone();
                ok(&body)
            })
        }));
        let desk = Desk::new(slack);
        let past = desk.history("dms", last(1)).await;
        if cut {
            let (events, _, why) = part(past);
            assert_eq!(events.len(), 20, "{pagination}");
            assert_eq!(
                why, "the search: Slack doesn't say whether there is more",
                "{pagination}"
            );
        } else {
            assert_eq!(whole(past).len(), 20);
        }
    }
}

/// The SDK gives no window that ends later than now, so an old one is all older than this.
#[tokio::test]
async fn before_what_slack_shows_the_past_is_lost_and_not_empty() {
    let mut slack = busy(120);
    slack.said.extend(channel().said);
    slack.shown_from = Some(NOW - 90 * DAY);
    let desk = Desk::new(slack);

    // Part of the window is still there.
    let past = desk
        .history("dms", between(NOW - 93 * DAY, NOW - 86 * DAY))
        .await;
    let Scanned::Complete(events) = past.scanned else {
        panic!("not complete: {:?}", past.scanned);
    };
    assert_eq!(events.len(), 4 * 120);
    assert_eq!(
        past.since,
        Some((at_ts(&events), "Slack shows nothing older".to_owned()))
    );

    // None of it is.
    let old = between(NOW - 100 * DAY, NOW - 93 * DAY);
    let past = desk.history("dms", old).await;
    assert_eq!(past.scanned, Scanned::Complete(Vec::new()));
    assert_eq!(
        past.since,
        Some((old.to(), "Slack shows nothing older".to_owned()))
    );

    // Slack shows older messages after all, so an empty window is only that.
    desk.slack.lock().unwrap().shown_from = None;
    let quiet = between(NOW - 119 * DAY - DAY / 2, NOW - 119 * DAY - DAY / 4);
    assert!(whole(desk.history("dms", quiet).await).is_empty());
    // A recent window isn't in question.
    let before = desk.runs().len();
    whole(desk.history("dms", last(1)).await);
    let asked: Vec<_> = desk.runs().split_off(before).concat();
    assert!(asked.iter().all(|(_, input)| input["after"].is_string()));
}

/// The first moment that an event is from.
fn at_ts(events: &[Event]) -> Timestamp {
    events.iter().map(|e| e.occurred_at).min().unwrap()
}

#[tokio::test]
async fn a_plan_that_hides_messages_is_named_when_slack_names_it() {
    let mut slack = channel();
    slack.shown_from = Some(NOW - 4 * DAY);
    slack.trouble = Some(Box::new(|_, tool, input| {
        (tool == "slack_read_channel" && input["oldest"].is_string()).then(|| {
            let mut body = history_text("");
            body["pagination_info"] = json!("");
            body["is_limited"] = json!(true);
            ok(&body)
        })
    }));
    let desk = Desk::new(slack);
    let past = desk.history(PAY_TEAM, last(7)).await;
    let Scanned::Complete(events) = past.scanned else {
        panic!("not complete: {:?}", past.scanned);
    };
    assert_eq!(events.len(), 2);
    assert_eq!(
        past.since,
        Some((
            at_ts(&events),
            "Slack hides older messages on this workspace's plan".to_owned()
        ))
    );
}

#[tokio::test]
async fn a_rate_limit_is_waited_out_with_fewer_calls() {
    let mut slack = busy(7);
    let mut refused = 0;
    slack.trouble = Some(Box::new(move |run, _, _| {
        refused += 1;
        (run <= 2 && refused > 10).then(|| failed("ratelimited"))
    }));
    let desk = Desk::new(slack);
    assert_eq!(whole(desk.history("dms", last(7)).await).len(), 7 * 120);
    let sizes: Vec<usize> = desk.runs().iter().map(Vec::len).collect();
    assert_eq!(sizes[..3], [21, 12, 6], "{sizes:?}");
}

#[tokio::test]
async fn the_code_says_whether_to_wait_or_to_ask_for_less() {
    let code = |past: Past| match past.scanned {
        Scanned::Failed(error) => error.code,
        other => panic!("not failed: {other:?}"),
    };
    // The limit doesn't end in time.
    let mut slack = busy(1);
    slack.trouble = Some(Box::new(|_, _, _| Some(failed("rate_limited"))));
    let limits = Limits {
        time: Duration::from_millis(1500),
        pause: Duration::from_millis(400),
        ..Limits::default()
    };
    let past = Desk::new(slack)
        .history_within("dms", last(1), limits)
        .await;
    let (events, limited, why) = part(past);
    assert!(events.is_empty());
    assert_eq!(limited, ErrorCode::RateLimited);
    assert_eq!(why, "Slack asks for fewer requests");

    for (report, expected, runs) in [
        (
            json!({"type": "result", "is_error": true, "num_turns": 0,
                   "result": "Not logged in · Please run /login"}),
            ErrorCode::Unauthorized,
            1,
        ),
        (
            json!({"type": "result", "is_error": false, "num_turns": 0, "modelUsage": {},
                   "result": "armageddon-slack: {\"connected\": false, \"message\": \"sign in\"}"}),
            ErrorCode::Unavailable,
            1,
        ),
        (
            json!({"type": "result", "is_error": true, "num_turns": 1, "modelUsage": {},
                   "result": "You've hit your limit · resets 9pm"}),
            ErrorCode::RateLimited,
            1,
        ),
        (
            json!({"type": "result", "is_error": true, "num_turns": 1, "modelUsage": {},
                   "result": "Connection error."}),
            ErrorCode::UpstreamError,
            4,
        ),
    ] {
        let mut slack = busy(1);
        slack.reports = (1..=9).map(|run| (run, report.clone())).collect();
        let desk = Desk::new(slack);
        assert_eq!(code(desk.history("dms", last(1)).await), expected);
        assert_eq!(desk.runs().len(), runs, "{report}");
    }
}

#[tokio::test]
async fn a_run_or_a_call_that_fails_once_is_made_again() {
    let mut slack = busy(1);
    let broken = json!({"type": "result", "is_error": true, "num_turns": 1, "modelUsage": {},
                        "result": "Connection error."});
    slack.reports.insert(1, broken);
    slack.trouble = Some(Box::new(|run, _, _| {
        (run == 2).then(|| json!({"lost": "Error: socket hang up"}))
    }));
    let desk = Desk::new(slack);
    assert_eq!(whole(desk.history("dms", last(1)).await).len(), 120);

    // One that keeps failing is missing. The code says if that is about Slack or the account.
    for (error, expected) in [
        ("thread_not_found", ErrorCode::UpstreamError),
        ("service_unavailable", ErrorCode::Unavailable),
        ("token_revoked", ErrorCode::Unauthorized),
    ] {
        let mut slack = channel();
        slack.trouble = Some(Box::new(move |_, tool, _| {
            (tool == "slack_read_thread").then(|| failed(error))
        }));
        let (events, code, why) = part(Desk::new(slack).history(PAY_TEAM, last(7)).await);
        assert_eq!(events.len(), 2);
        assert_eq!(code, expected);
        assert!(why.contains(error), "{why}");
    }
}

#[tokio::test]
async fn an_unknown_scope_reads_nothing() {
    let desk = Desk::new(Slack::default());
    let (events, _, why) = part(desk.history("channel:nope", last(1)).await);
    assert!(events.is_empty());
    assert_eq!(why, "channel:nope is not a scope of this bridge");
    assert!(desk.runs().is_empty());
}

#[tokio::test]
async fn an_import_lets_a_live_scan_go_first() {
    let mut slack = busy(7);
    slack.said.extend(channel().said);
    // The live scan's run waits, as its window is the only one that starts two minutes ago.
    slack.held = Some(|input| input["after"] == json!((NOW - 121).to_string()));
    slack.say("D0DANA0001", NOW - 60, None, "just now");
    let desk = Desk::new(slack);
    let session = desk.session();
    let live = scan(&session, "dms", between(NOW - 120, NOW));
    let past = async {
        // The live scan begins first: `join!` polls it first.
        history(&session, "dms", last(7), at(NOW), quick()).await
    };
    let release = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(desk.runs().is_empty(), "the import didn't wait");
        desk.slack.lock().unwrap().held = None;
    };
    let (live, past, ()) = tokio::join!(live, past, release);
    let Scanned::Complete(live) = live.into_scanned() else {
        panic!("the live scan is not complete");
    };
    assert_eq!(live.len(), 1);
    assert_eq!(whole(past.into_past()).len(), 7 * 120 + 1);
}

/// The whole way: the SDK's request, beside the live scans of the same scope.
#[tokio::test]
async fn the_sdk_brings_a_past_window_with_its_note() {
    let within = Duration::from_secs(20);
    let mut slack = busy(1);
    slack.shown_from = Some(NOW - 90 * DAY);
    slack.say("D0DANA0001", NOW - 89 * DAY, None, "the oldest one");
    let desk = Desk::new(slack);
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let clock = FakeClock::manual_at(at(NOW));
    let running = Sdk::new(SlackBridge::new(), testing::env(&daemon.url, dir.path()))
        .clock(clock)
        .log(Lines::default().log())
        .start()
        .await
        .unwrap();
    let http = reqwest::Client::new();
    let url = running.base_url().endpoint("/v1/settings");
    let current = http.get(&url).bearer_auth(TOKEN).send().await.unwrap();
    let current: Value = serde_json::from_slice(&current.bytes().await.unwrap()).unwrap();
    let claude = desk.fake.file("claude");
    let settings = json!({
        "base_revision": current["revision"], "secrets": {},
        "values": {"watch_dms": true, "watch_mentions": false, "claude_path": claude},
    });
    let put = http.put(&url).bearer_auth(TOKEN).body(settings.to_string());
    assert_eq!(put.send().await.unwrap().status().as_u16(), 200);
    let reports = || {
        let seen = daemon.of("/v1/scans").into_iter();
        let scans = seen.flat_map(|s| s.body["scans"].as_array().cloned().unwrap());
        scans.collect::<Vec<Value>>()
    };
    daemon.wait_for(within, |_| !reports().is_empty()).await;
    let hello = daemon.of("/v1/hello").pop().unwrap().body;
    assert_eq!(hello["limits"]["history_seconds"], 7 * DAY);

    let id = "req_01JFAX7Z9Y8X7W6V5U4T3S2R77";
    let window = between(NOW - 95 * DAY, NOW - 88 * DAY);
    let call = json!({
        "request_id": id, "kind": "history", "deadline": "2026-12-15T10:11:00Z",
        "params": {"scope": "dms", "window": window},
    });
    let url = running.base_url().endpoint("/v1/requests");
    let ask = http.post(url).bearer_auth(TOKEN).body(call.to_string());
    assert_eq!(ask.send().await.unwrap().status().as_u16(), 202);
    let answered = || reports().into_iter().find(|r| r["request_id"] == id);
    daemon.wait_for(within, |_| answered().is_some()).await;
    let report = answered().unwrap();
    assert_eq!(report["status"], "complete", "{report}");
    assert_eq!(report["events"], 1);
    assert_eq!(report["note"], "Slack shows nothing older");
    assert_eq!(report["window"]["to"], json!(window.to()));
    let first = at(NOW - 89 * DAY).to_string();
    let from = report["window"]["from"].as_str().unwrap();
    assert_eq!(from.get(..19), first.get(..19));
}
