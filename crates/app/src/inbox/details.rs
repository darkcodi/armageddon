//! What a card's Details hold (DESIGN §Behaviour, Details), worded: how many claims weren't
//! checked, who prepared it, whether the summary says anything the preview doesn't.

use armageddon_proto::local_api::proposals::{AgentRole, Packet, Provenance};
use jiff::Timestamp;
use jiff::tz::TimeZone;

use crate::inbox::look::ago;

/// The collapsed row's hint: "1 claim not checked", none when every claim was.
pub fn hint(packet: &Packet) -> Option<String> {
    match packet.checked.iter().filter(|c| !c.verified).count() {
        0 => None,
        1 => Some("1 claim not checked".to_owned()),
        n => Some(format!("{n} claims not checked")),
    }
}

/// Who prepared it, and when: "Drafted by Drafter 6 min ago". Whether *View session* follows.
pub fn origin(packet: &Packet, now: Timestamp, tz: &TimeZone) -> (String, bool) {
    let when = ago(packet.prepared_at.as_jiff(), now, tz);
    match &packet.provenance {
        Provenance::Agent { role, .. } => {
            let (verb, name) = match role {
                AgentRole::Drafter => ("Drafted", "Drafter"),
                AgentRole::Reviewer => ("Found", "Reviewer"),
                AgentRole::Investigator => ("Found", "Investigator"),
                AgentRole::Triage => ("Sorted", "Triage"),
                AgentRole::Summarize => ("Written", "Summarizer"),
                AgentRole::Assistant => ("Prepared", "Assistant"),
                AgentRole::Coder => ("Written", "Coder"),
            };
            (format!("{verb} by {name} {when}"), true)
        }
        Provenance::Playbook { name } => (
            format!("Prepared by the playbook {} {when}", name.as_str()),
            false,
        ),
        Provenance::Dev => (format!("Proposed with dev.propose {when}"), false),
    }
}

/// The summary, when the preview doesn't already say it.
pub fn summary<'a>(packet: &'a Packet, sent: Option<&str>) -> Option<&'a str> {
    let summary = packet.summary.as_deref()?.trim();
    let said = sent.is_some_and(|s| s.trim() == summary || s.contains(summary));
    (!summary.is_empty() && !said).then_some(summary)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn packet(checked: serde_json::Value) -> Packet {
        serde_json::from_value(json!({
            "why_now": "Sam asked for your review 26 h ago",
            "summary": "One real issue.",
            "checked": checked,
            "provenance": {"by": "agent", "role": "reviewer", "session": "ses_01JFN000000000000REVIEWER1"},
            "prepared_at": "2026-12-15T11:20:00Z",
        }))
        .unwrap()
    }

    #[test]
    fn details_are_shut_and_count_what_wasnt_checked() {
        let p = packet(json!([
            {"text": "The loop ends only on success", "verified": true},
            {"text": "A concurrent refill keeping the loop alive"},
        ]));
        assert_eq!(hint(&p).as_deref(), Some("1 claim not checked"));
        let two = packet(json!([{"text": "a"}, {"text": "b"}]));
        assert_eq!(hint(&two).as_deref(), Some("2 claims not checked"));
        let all = packet(json!([{"text": "a", "verified": true}]));
        assert_eq!(hint(&all), None);
        let now: Timestamp = "2026-12-15T11:24:00Z".parse().unwrap();
        assert_eq!(
            origin(&p, now, &TimeZone::UTC),
            ("Found by Reviewer 4 min ago".to_owned(), true)
        );
        assert_eq!(summary(&p, Some("Other words")), Some("One real issue."));
        assert_eq!(
            summary(&p, Some("Here: One real issue.")),
            None,
            "the preview says it"
        );
    }
}
