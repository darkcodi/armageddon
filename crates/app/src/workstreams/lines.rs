//! A board card's words (frame `board`): its line, its agent's chip, and the Done fold's count.
//! Each is the app's words over the daemon's facts; the only text a source wrote is a failed
//! job's name, drawn as text.

use armageddon_proto::local_api::Bridge;
use armageddon_proto::local_api::proposals::{Cause, WatchFor};
use armageddon_proto::local_api::workstreams::{AgentNow, AgentState, AskOf, DoneCount, Line};
use jiff::Timestamp;
use jiff::ToSpan as _;
use jiff::tz::TimeZone;

use crate::agents::words::{role, visible};
use crate::inbox::title::first_name;
use crate::inbox::words::{cause_words, span};

/// "20 min ago", "just now".
fn ago(at: &armageddon_proto::Timestamp, now: Timestamp) -> String {
    match span(now.as_second() - at.as_jiff().as_second()) {
        s if s == "now" => "just now".to_owned(),
        s => format!("{s} ago"),
    }
}

/// The card's line, or none: none holds, or a newer daemon's kind this app doesn't know.
pub(super) fn line(l: &Line, bridges: &[Bridge], now: Timestamp, tz: &TimeZone) -> Option<String> {
    let words = match l {
        Line::Asks { role: r, of } => format!("{} {}", role(*r), asks(of)),
        Line::Decision { cause } => match cause {
            Cause::Asked { by, .. } => format!("{} is waiting on your reply", first_name(by)),
            Cause::ReviewRequested { by, at } => {
                format!("{} asked {}", first_name(by), ago(at, now))
            }
            other => cause_words(other, bridges, now, tz),
        },
        Line::Fixing { role: r, failed } => format!("{} is fixing {}", role(*r), failed),
        Line::WaitingOn { watch, since } => waiting(watch, since.as_jiff(), now, tz),
        Line::Started { cause } => {
            let how = match cause {
                Cause::Assigned { by, at } => (format!("Assigned by {}", first_name(by)), at),
                Cause::Asked { by, at } => (format!("Asked by {}", first_name(by)), at),
                Cause::ReviewRequested { by, at } => {
                    (format!("Review asked by {}", first_name(by)), at)
                }
                Cause::AlertFiring { since } => ("From an alert".to_owned(), since),
                Cause::DismissedOften { .. } | Cause::NeedsSettings { .. } => return None,
            };
            format!("{} · {}", how.0, ago(how.1, now))
        }
        Line::Other => return None,
    };
    Some(visible(&words))
}

/// What an agent asks for, after its role: "asks to run a search".
fn asks(of: &AskOf) -> String {
    match of {
        AskOf::Question => "asks you a question".into(),
        AskOf::Command => "asks to run a command".into(),
        AskOf::File => "asks to change a file".into(),
        AskOf::Tool => "asks to use a tool".into(),
        AskOf::Request { kind, .. } => format!(
            "asks to {}",
            match kind.as_str() {
                "search" => "run a search",
                "scan" => "run a scan",
                "thread" => "read a thread",
                "object" => "read an item",
                "change.diff" => "read a diff",
                "test.ping" => "test a connection",
                _ => "make a request",
            }
        ),
        AskOf::Other => "is waiting on you".into(),
    }
}

/// "On Priya's reply since yesterday", or with no one named "Waiting on a reply since 08:41".
fn waiting(watch: &WatchFor, since: Timestamp, now: Timestamp, tz: &TimeZone) -> String {
    let kind = watch.kinds.first().map_or("", |k| k.as_str());
    let noun = match kind {
        k if k.starts_with("message.") || k.ends_with(".commented") => "reply",
        "change.approved" => "approval",
        "change.merged" => "merge",
        "change.review_requested" => "review",
        k if k.starts_with("pipeline.") => "pipeline",
        k if k.starts_with("deploy.") => "deploy",
        k if k.starts_with("alert.") => "alert",
        _ => "update",
    };
    let day = |t: Timestamp| t.to_zoned_datetime(tz.clone()).date();
    let today = day(now);
    let when = if day(since) >= today {
        since
            .to_zoned_datetime(tz.clone())
            .strftime("%H:%M")
            .to_string()
    } else if today.checked_sub(1.day()).is_ok_and(|y| day(since) >= y) {
        "yesterday".to_owned()
    } else {
        since
            .to_zoned_datetime(tz.clone())
            .strftime("%-d %b")
            .to_string()
    };
    match &watch.by {
        Some(by) => format!("On {}'s {noun} since {when}", first_name(by)),
        None => {
            let article = if noun.starts_with(['a', 'e', 'i', 'o', 'u']) {
                "an"
            } else {
                "a"
            };
            format!("Waiting on {article} {noun} since {when}")
        }
    }
}

/// The card's agent, at its foot: only what asks something of you or shows it at work.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Chip {
    /// "Coder working", with the spinner.
    Working(String),
    /// Its session waits on you.
    Paused,
    /// Waiting for a slot or the day's budget.
    Queued,
}

pub(super) fn chip(agent: Option<&AgentNow>) -> Option<Chip> {
    let agent = agent?;
    match agent.state {
        AgentState::Working => Some(Chip::Working(format!("{} working", role(agent.role)))),
        AgentState::NeedsYou => Some(Chip::Paused),
        AgentState::Queued => Some(Chip::Queued),
        AgentState::Idle | AgentState::Live | AgentState::Other => None,
    }
}

/// The Done fold's words: this week's count, or "Done" when there's none to give (an older
/// daemon, a count from a week that has ended, or none done).
pub(super) fn done(count: Option<&DoneCount>, now: Timestamp, tz: &TimeZone) -> String {
    let today = now.to_zoned_datetime(tz.clone()).date();
    let monday = today
        .checked_sub((today.weekday().to_monday_zero_offset() as i64).days())
        .unwrap_or(today);
    match count {
        Some(d)
            if d.count > 0 && d.since.as_jiff().to_zoned_datetime(tz.clone()).date() >= monday =>
        {
            format!("{} done this week", d.count)
        }
        _ => "Done".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    const NOW: &str = "2026-12-15T11:24:00Z";

    fn now() -> Timestamp {
        NOW.parse().unwrap()
    }

    fn say(line: Value) -> Option<String> {
        let l: Line = serde_json::from_value(line).unwrap();
        super::line(&l, &[], now(), &TimeZone::UTC)
    }

    fn dana() -> Value {
        json!({"id": "U0DANA", "name": "dana", "display_name": "Dana Kim"})
    }

    /// The frame's five, from the topic's golden.
    #[test]
    fn the_frames_lines() {
        let golden: Value = serde_json::from_str(include_str!(
            "../../../../fixtures/local_api/topics/workstreams.json"
        ))
        .unwrap();
        let heads = &golden["response"]["result"]["snapshot"]["workstreams"];
        let lines: Vec<Option<String>> = heads
            .as_array()
            .unwrap()
            .iter()
            .map(|h| say(h["line"].clone()))
            .collect();
        assert_eq!(
            lines,
            [
                "Investigator asks to run a search",
                "Coder is fixing test_proration",
                "Dana is waiting on your reply",
                "Sam asked 26 h ago",
                "On Priya's reply since yesterday",
            ]
            .map(|s| Some(s.to_owned()))
        );
        let started = &golden["pushes"][0]["data"]["workstream"]["line"];
        assert_eq!(
            say(started.clone()).as_deref(),
            Some("Assigned by Dana · 20 min ago")
        );
    }

    #[test]
    fn every_ask() {
        let ask = |of: Value| say(json!({"line": "asks", "role": "coder", "of": of})).unwrap();
        assert_eq!(ask(json!({"ask": "question"})), "Coder asks you a question");
        assert_eq!(
            ask(json!({"ask": "command"})),
            "Coder asks to run a command"
        );
        assert_eq!(ask(json!({"ask": "file"})), "Coder asks to change a file");
        assert_eq!(ask(json!({"ask": "tool"})), "Coder asks to use a tool");
        assert_eq!(ask(json!({"ask": "telepathy"})), "Coder is waiting on you");
        for (kind, words) in [
            ("search", "run a search"),
            ("scan", "run a scan"),
            ("thread", "read a thread"),
            ("object", "read an item"),
            ("change.diff", "read a diff"),
            ("test.ping", "test a connection"),
            ("x.custom", "make a request"),
        ] {
            assert_eq!(
                ask(json!({"ask": "request", "bridge": "gitlab", "kind": kind})),
                format!("Coder asks to {words}")
            );
        }
    }

    #[test]
    fn decisions_and_starts_by_cause() {
        let decision = |cause: Value| say(json!({"line": "decision", "cause": cause}));
        assert_eq!(
            decision(json!({"cause": "alert_firing", "since": "2026-12-15T11:02:00Z"})).as_deref(),
            Some("Alert firing for 22 min")
        );
        assert_eq!(
            decision(json!({"cause": "assigned", "by": dana(), "at": NOW})).as_deref(),
            Some("Assigned to you by Dana")
        );
        let started = |cause: Value| say(json!({"line": "started", "cause": cause}));
        assert_eq!(
            started(json!({"cause": "asked", "by": dana(), "at": "2026-12-15T09:24:00Z"}))
                .as_deref(),
            Some("Asked by Dana · 2 h ago")
        );
        assert_eq!(
            started(json!({"cause": "review_requested", "by": dana(), "at": NOW})).as_deref(),
            Some("Review asked by Dana · just now")
        );
        assert_eq!(
            started(json!({"cause": "alert_firing", "since": "2026-12-15T11:02:00Z"})).as_deref(),
            Some("From an alert · 22 min ago")
        );
        assert_eq!(
            started(json!({"cause": "dismissed_often", "count": 5, "since": NOW})),
            None
        );
        assert_eq!(
            started(json!({"cause": "needs_settings", "bridge": "jira"})),
            None
        );
        assert_eq!(say(json!({"line": "deploying", "env": "prod"})), None);
    }

    #[test]
    fn waits_by_kind_person_and_day() {
        let wait = |kinds: Value, by: Option<Value>, since: &str| {
            let mut watch = json!({"subject": "gitlab:mr:pay/api!123", "kinds": kinds});
            if let Some(by) = by {
                watch["by"] = by;
            }
            say(json!({"line": "waiting_on", "watch": watch, "since": since})).unwrap()
        };
        let today = "2026-12-15T08:41:00Z";
        assert_eq!(
            wait(json!(["change.approved"]), Some(dana()), today),
            "On Dana's approval since 08:41"
        );
        assert_eq!(
            wait(
                json!(["message.thread_reply"]),
                None,
                "2026-12-14T23:59:00Z"
            ),
            "Waiting on a reply since yesterday"
        );
        assert_eq!(
            wait(json!(["alert.resolved"]), None, "2026-12-13T09:00:00Z"),
            "Waiting on an alert since 13 Dec"
        );
        for (kind, noun) in [
            ("change.commented", "reply"),
            ("change.merged", "merge"),
            ("change.review_requested", "review"),
            ("pipeline.failed", "pipeline"),
            ("deploy.finished", "deploy"),
            ("ticket.transitioned", "update"),
        ] {
            assert_eq!(
                wait(json!([kind]), Some(dana()), today),
                format!("On Dana's {noun} since 08:41")
            );
        }
        assert_eq!(
            wait(json!([]), Some(dana()), today),
            "On Dana's update since 08:41"
        );
    }

    #[test]
    fn a_failed_job_and_a_name_are_shown_as_text() {
        assert_eq!(
            say(json!({"line": "fixing", "role": "coder", "failed": "test\u{202e}x"})).as_deref(),
            Some(visible("Coder is fixing test\u{202e}x").as_str())
        );
        assert_ne!(visible("test\u{202e}x"), "test\u{202e}x");
    }

    #[test]
    fn chips() {
        let agent = |state: &str| -> AgentNow {
            serde_json::from_value(json!({"role": "coder", "state": state})).unwrap()
        };
        assert_eq!(
            chip(Some(&agent("working"))),
            Some(Chip::Working("Coder working".into()))
        );
        assert_eq!(chip(Some(&agent("needs_you"))), Some(Chip::Paused));
        assert_eq!(chip(Some(&agent("queued"))), Some(Chip::Queued));
        for state in ["idle", "live", "sleeping"] {
            assert_eq!(chip(Some(&agent(state))), None, "{state}");
        }
        assert_eq!(chip(None), None);
    }

    #[test]
    fn the_done_fold_counts_only_this_week() {
        let count = |n: u32, since: &str| -> DoneCount {
            serde_json::from_value(json!({"count": n, "since": since})).unwrap()
        };
        let tz = TimeZone::UTC;
        // Tuesday 15 Dec: the week began Monday 14 Dec.
        assert_eq!(
            done(Some(&count(12, "2026-12-14T00:00:00Z")), now(), &tz),
            "12 done this week"
        );
        assert_eq!(
            done(Some(&count(12, "2026-12-07T00:00:00Z")), now(), &tz),
            "Done"
        );
        assert_eq!(
            done(Some(&count(0, "2026-12-14T00:00:00Z")), now(), &tz),
            "Done"
        );
        assert_eq!(done(None, now(), &tz), "Done");
    }
}
