//! Settings → Rules and memory, in the app's words: each row's meta line, the history's lines
//! and the page's notes.

use armageddon_proto::BridgeId;
use armageddon_proto::local_api::Bridge;
use armageddon_proto::local_api::rules::{
    Change, MAX_MEMORY_CHARS, MAX_RULE_NAME_CHARS, Memory, MemoryOrigin, Rule, RuleOrigin,
    RulePart, RuleVersion,
};
use jiff::{Timestamp, tz::TimeZone};

use crate::agents::words::visible;

/// Until the daemon serves the page's calls.
pub(super) const UNSERVED: &str = "Rules and memory aren't available yet.";
/// rules.list failed otherwise.
pub(super) const READ_FAILED: &str = "Couldn't load rules and memory.";
/// No connection that can read.
pub(super) const OFFLINE: &str = "Settings show once Armageddon is running.";
/// The first read, before it answers.
pub(super) const LOADING: &str = "Loading rules and memory…";
/// The note under Rules, and its link's words.
pub(super) const SUGGESTED: &str = "Suggested rules arrive in your ";
pub(super) const INBOX: &str = "Inbox";
/// A connection without Decide, as the other Settings lists say it.
pub(super) const NO_DECIDE: &str = "Connect with Decide permission to manage rules and memory.";
/// At [`MAX_RULES`](armageddon_proto::local_api::rules::MAX_RULES), in place of Add rule.
pub(super) const FULL: &str = "Remove a rule to add another.";
/// A write met another version: the page read again.
pub(super) const CHANGED: &str = "Rules changed elsewhere. This is what they are now.";
/// A write found its item gone: the page read again.
pub(super) const RULE_GONE: &str = "That rule was removed elsewhere.";
pub(super) const MEMORY_GONE: &str = "That memory was removed elsewhere.";
/// A write refused somewhere other than its words: the page read again.
pub(super) const RULE_REFUSED: &str = "Armageddon refused this rule.";
pub(super) const MEMORY_REFUSED: &str = "Armageddon refused this memory.";
/// A write whose answer never came: the page read again.
pub(super) const LOST: &str = "Couldn't confirm the change. This is what Armageddon has now.";
/// The history couldn't be read.
pub(super) const HISTORY_FAILED: &str = "Couldn't load this rule's history.";
/// Under a field whose words the daemon refused.
pub(super) const NO_WORDS: &str = "Write at least one word.";
pub(super) const REFUSED_WORDS: &str = "Armageddon refused these words.";

/// The words' limit, under a field the daemon refused.
pub(super) fn too_long(max: usize) -> String {
    format!("Use at most {max} characters.")
}

/// Why the daemon refused a field's words: what the field holds says which, as the daemon
/// checks the same.
pub(super) fn field_problem(text: &str, memory: bool, full: bool) -> String {
    let max = if memory {
        MAX_MEMORY_CHARS
    } else {
        MAX_RULE_NAME_CHARS
    };
    if text.trim().is_empty() {
        NO_WORDS.to_owned()
    } else if text.chars().count() > max {
        too_long(max)
    } else if full && !memory {
        FULL.to_owned()
    } else {
        REFUSED_WORDS.to_owned()
    }
}

/// A bridge's name, as the bridge list gives it, or its id.
pub(super) fn bridge_name(id: &BridgeId, bridges: &[Bridge]) -> String {
    bridges
        .iter()
        .find(|b| &b.id == id)
        .map(|b| visible(&b.name))
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| id.to_string())
}

/// What a guide's drafts are, in its menu and its meta line.
pub(super) fn drafts(bridge: Option<&BridgeId>, bridges: &[Bridge]) -> String {
    bridge.map_or_else(|| "All drafts".to_owned(), |b| bridge_name(b, bridges))
}

/// "Slack · you said · applied 31 times": where it acts, how it came, how often it acted. What
/// this version can't word is left out.
pub(super) fn rule_meta(rule: &Rule, bridges: &[Bridge]) -> String {
    let place = match &rule.does {
        RulePart::Hide { .. } => Some("Reviews".to_owned()),
        RulePart::Never { bridge, .. } | RulePart::Ask { bridge, .. } => {
            Some(bridge_name(bridge, bridges))
        }
        RulePart::Guide { bridge, .. } => Some(drafts(bridge.as_ref(), bridges)),
        RulePart::Other => None,
    };
    let origin = match rule.origin {
        RuleOrigin::YouSaid { .. } => Some("you said"),
        RuleOrigin::Learned { .. } => Some("learned from your feedback"),
        RuleOrigin::Other => None,
    };
    let applied = match rule.applied {
        0 => "not applied yet".to_owned(),
        1 => "applied once".to_owned(),
        n => format!("applied {n} times"),
    };
    place
        .into_iter()
        .chain(origin.map(str::to_owned))
        .chain([applied])
        .collect::<Vec<_>>()
        .join(" · ")
}

/// "3 Dec", with the year when it isn't this one.
pub(super) fn day(at: Timestamp, now: Timestamp, tz: &TimeZone) -> String {
    let at = at.to_zoned_datetime(tz.clone());
    if at.year() == now.to_zoned_datetime(tz.clone()).year() {
        at.strftime("%-d %b").to_string()
    } else {
        at.strftime("%-d %b %Y").to_string()
    }
}

/// "Learned from 12 of your edits", "You said · 3 Dec", "From #team-payments · 10 Dec"; none
/// for an origin this version doesn't know.
pub(super) fn memory_meta(memory: &Memory, now: Timestamp, tz: &TimeZone) -> Option<String> {
    Some(match &memory.origin {
        MemoryOrigin::Learned { edits: 1 } => "Learned from one of your edits".to_owned(),
        MemoryOrigin::Learned { edits } => format!("Learned from {edits} of your edits"),
        MemoryOrigin::YouSaid { at } => format!("You said · {}", day(at.as_jiff(), now, tz)),
        MemoryOrigin::From { place, at } => format!(
            "From {} · {}",
            visible(&place.label),
            day(at.as_jiff(), now, tz)
        ),
        MemoryOrigin::Other => return None,
    })
}

/// What a version changed: "Edited", "Turned off".
pub(super) fn change(change: &Change) -> Option<&'static str> {
    Some(match change {
        Change::Added => "Added",
        Change::Edited => "Edited",
        Change::Enabled => "Turned on",
        Change::Disabled => "Turned off",
        Change::Removed => "Removed",
        Change::Undone { .. } => "Restored",
        Change::Accepted { .. } => "Accepted from your Inbox",
        Change::Other => return None,
    })
}

/// When a version was made: "4 Dec 16:30", the year added outside this one.
pub(super) fn when(at: Timestamp, now: Timestamp, tz: &TimeZone) -> String {
    format!(
        "{} {}",
        day(at, now, tz),
        at.to_zoned_datetime(tz.clone()).strftime("%H:%M")
    )
}

/// One line of a rule's history: "Keep Slack replies short · Added · 2 Dec 09:10".
pub(super) fn version_line(v: &RuleVersion, now: Timestamp, tz: &TimeZone) -> String {
    [Some(visible(&v.name)), change(&v.change).map(str::to_owned)]
        .into_iter()
        .flatten()
        .chain([when(v.at.as_jiff(), now, tz)])
        .collect::<Vec<_>>()
        .join(" · ")
}

/// The older versions one answer leaves out.
pub(super) fn older(more: u32) -> String {
    format!("{more} older")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    const NOW: &str = "2026-12-15T11:24:00Z";

    fn now() -> Timestamp {
        NOW.parse().unwrap()
    }

    fn list() -> Value {
        let v: Value = serde_json::from_str(include_str!(
            "../../../../../fixtures/local_api/methods/rules.list.json"
        ))
        .unwrap();
        v["response"]["result"].clone()
    }

    fn bridges() -> Vec<Bridge> {
        let v: Value = serde_json::from_str(include_str!(
            "../../../../../fixtures/local_api/topics/bridges.json"
        ))
        .unwrap();
        serde_json::from_value(v["response"]["result"]["snapshot"].clone()).unwrap()
    }

    fn rule(v: Value) -> Rule {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn the_frames_meta_lines() {
        let book = list();
        let bridges = bridges();
        let rules: Vec<String> = book["rules"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| rule_meta(&rule(r.clone()), &bridges))
            .collect();
        assert_eq!(
            rules,
            [
                "Reviews · learned from your feedback · applied 9 times",
                "Slack · you said · applied 31 times",
                "Slack · you said · applied 2 times",
                "Jira · you said · not applied yet",
            ]
        );
        let memories: Vec<Option<String>> = book["memories"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| {
                memory_meta(
                    &serde_json::from_value(m.clone()).unwrap(),
                    now(),
                    &TimeZone::UTC,
                )
            })
            .collect();
        assert_eq!(
            memories,
            [
                "Learned from 12 of your edits",
                "You said · 3 Dec",
                "From #team-payments · 10 Dec",
                "Learned from 4 of your edits",
            ]
            .map(|s| Some(s.to_owned()))
        );
    }

    #[test]
    fn every_part_origin_and_count() {
        let bridges = bridges();
        let mut r = rule(list()["rules"][1].clone());
        r.does = RulePart::Guide {
            bridge: None,
            kind: None,
        };
        r.applied = 1;
        assert_eq!(
            rule_meta(&r, &bridges),
            "All drafts · you said · applied once"
        );
        r.does = RulePart::Guide {
            bridge: Some("confluence9".parse().unwrap()),
            kind: None,
        };
        r.origin = RuleOrigin::Other;
        r.applied = 0;
        assert_eq!(rule_meta(&r, &bridges), "confluence9 · not applied yet");
        r.does = RulePart::Other;
        assert_eq!(rule_meta(&r, &bridges), "not applied yet");
        let mut never = rule(list()["rules"][2].clone());
        never.origin = RuleOrigin::Learned {
            proposal: "prop_01JFP000000000000000FORMAT".parse().unwrap(),
            dismissed: 5,
        };
        assert_eq!(
            rule_meta(&never, &bridges),
            "Slack · learned from your feedback · applied 2 times"
        );
    }

    #[test]
    fn a_name_is_shown_as_text() {
        let bridges = bridges();
        let mut r = rule(list()["rules"][1].clone());
        r.does = RulePart::Guide {
            bridge: Some("slack".parse().unwrap()),
            kind: None,
        };
        let mut odd = bridges.clone();
        for b in &mut odd {
            b.name = format!("Sl\u{202e}ack{}", b.name);
        }
        assert!(!rule_meta(&r, &odd).contains('\u{202e}'));
        for b in &mut odd {
            b.name = "  ".into();
        }
        assert!(rule_meta(&r, &odd).starts_with("slack · "));
    }

    #[test]
    fn memories_by_origin_and_year() {
        let m = |origin: Value| -> Memory {
            serde_json::from_value(json!({
                "id":"mem_01JFM000000000000000SHORTR","text":"x","origin":origin,
                "version":1,"updated_at":NOW
            }))
            .unwrap()
        };
        let tz = TimeZone::UTC;
        let words = |o| memory_meta(&m(o), now(), &tz);
        assert_eq!(
            words(json!({"origin":"learned","edits":1})).unwrap(),
            "Learned from one of your edits"
        );
        assert_eq!(
            words(json!({"origin":"you_said","at":"2025-12-31T23:00:00Z"})).unwrap(),
            "You said · 31 Dec 2025"
        );
        assert_eq!(
            words(json!({"origin":"from","place":{"label":"#pay\u{202e}","ref":"slack:channel:C1"},"at":"2026-01-02T08:00:00Z"}))
                .unwrap(),
            "From #pay\\u{202e} · 2 Jan"
        );
        assert_eq!(words(json!({"origin":"seen_on_tv"})), None);
    }

    #[test]
    fn history_lines_and_changes() {
        let v: Value = serde_json::from_str(include_str!(
            "../../../../../fixtures/local_api/methods/rules.history.json"
        ))
        .unwrap();
        let history: armageddon_proto::local_api::rules::RuleHistory =
            serde_json::from_value(v["response"]["result"].clone()).unwrap();
        let lines: Vec<String> = history
            .versions
            .iter()
            .map(|v| version_line(v, now(), &TimeZone::UTC))
            .collect();
        assert_eq!(
            lines,
            [
                "Keep Slack replies under three sentences · Edited · 4 Dec 16:30",
                "Keep Slack replies short · Added · 2 Dec 09:10",
            ]
        );
        for (c, words) in [
            (json!({"change":"enabled"}), Some("Turned on")),
            (json!({"change":"disabled"}), Some("Turned off")),
            (json!({"change":"removed"}), Some("Removed")),
            (json!({"change":"undone","to":2}), Some("Restored")),
            (
                json!({"change":"accepted","proposal":"prop_01JFP000000000000000FORMAT"}),
                Some("Accepted from your Inbox"),
            ),
            (json!({"change":"merged"}), None),
        ] {
            assert_eq!(change(&serde_json::from_value(c).unwrap()), words);
        }
        let mut odd = history.versions[0].clone();
        odd.change = Change::Other;
        odd.at = "2025-06-01T07:05:00Z".parse().unwrap();
        assert_eq!(
            version_line(&odd, now(), &TimeZone::UTC),
            "Keep Slack replies under three sentences · 1 Jun 2025 07:05"
        );
        assert_eq!(older(3), "3 older");
    }

    #[test]
    fn a_refused_fields_words() {
        assert_eq!(field_problem("  ", false, false), NO_WORDS);
        assert_eq!(
            field_problem(&"x".repeat(121), false, false),
            "Use at most 120 characters."
        );
        assert_eq!(
            field_problem(&"x".repeat(201), true, false),
            "Use at most 200 characters."
        );
        assert_eq!(field_problem(&"x".repeat(150), true, false), REFUSED_WORDS);
        assert_eq!(field_problem("Fine", false, true), FULL);
        assert_eq!(field_problem("Fine", true, true), REFUSED_WORDS);
    }
}
