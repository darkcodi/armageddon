//! The Inbox list's words (DESIGN §Layout, Inbox list; §Behaviour, Source health; frames
//! `inbox`, `inbox-quiet`, `inbox-empty-degraded`): a row's age and quiet line, and what an
//! empty Inbox says. Each is the app's words over the daemon's facts; the only text a source
//! wrote is a place's label, a bridge's needs message, and an agent's `why_now`, drawn as text.

use armageddon_proto::local_api::Bridge;
use armageddon_proto::local_api::activity::Lag;
use armageddon_proto::local_api::bridges::BridgeStatus;
use armageddon_proto::local_api::inbox::{Behind, Summary};
use armageddon_proto::local_api::proposals::{Cause, ProposalBrief, What};
use jiff::tz::TimeZone;
use jiff::{Timestamp, ToSpan as _};

use crate::identity;
use crate::inbox::look;
use crate::inbox::title::first_name;

/// A span as the list says one: "3 min", "2 h", "26 h", "2 d". Coarser than a bridge's
/// durations: a row has room for one unit. Rounds down; under a minute is "now".
pub fn span(secs: i64) -> String {
    match secs {
        ..60 => "now".to_owned(),
        60..3600 => format!("{} min", secs / 60),
        3600..172_800 => format!("{} h", secs / 3600),
        _ => format!("{} d", secs / 86_400),
    }
}

/// A row's age: how long ago the proposal was made.
pub fn age(brief: &ProposalBrief, now: Timestamp) -> String {
    span(now.as_second() - brief.created_at.as_jiff().as_second())
}

/// "You dismissed 5 this week": today, this week (from Monday), or since a day.
fn since_words(since: Timestamp, now: Timestamp, tz: &TimeZone) -> String {
    let today = now.to_zoned_datetime(tz.clone()).date();
    let day = since.to_zoned_datetime(tz.clone()).date();
    let monday = today
        .checked_sub((today.weekday().to_monday_zero_offset() as i64).days())
        .unwrap_or(today);
    if day >= today {
        "today".to_owned()
    } else if day >= monday {
        "this week".to_owned()
    } else {
        format!(
            "since {}",
            since.to_zoned_datetime(tz.clone()).strftime("%-d %b")
        )
    }
}

/// What the cause says, or `None` with no cause.
pub fn cause(
    brief: &ProposalBrief,
    bridges: &[Bridge],
    now: Timestamp,
    tz: &TimeZone,
) -> Option<String> {
    Some(cause_words(brief.cause.as_ref()?, bridges, now, tz))
}

/// What a cause says: "Dana waiting 2 h", "Alert firing for 22 min".
pub fn cause_words(cause: &Cause, bridges: &[Bridge], now: Timestamp, tz: &TimeZone) -> String {
    let ago = |at: &armageddon_proto::Timestamp| span(now.as_second() - at.as_jiff().as_second());
    match cause {
        Cause::Asked { by, at } | Cause::ReviewRequested { by, at } => {
            format!("{} waiting {}", first_name(by), ago(at))
        }
        Cause::AlertFiring { since } => format!("Alert firing for {}", ago(since)),
        Cause::Assigned { by, .. } => format!("Assigned to you by {}", first_name(by)),
        Cause::DismissedOften { count, since } => {
            format!(
                "You dismissed {count} {}",
                since_words(since.as_jiff(), now, tz)
            )
        }
        Cause::NeedsSettings { bridge } => bridges
            .iter()
            .find(|b| &b.id == bridge)
            .and_then(|b| match &b.status {
                BridgeStatus::NeedsSettings { message, .. } => message.clone(),
                _ => None,
            })
            .unwrap_or_else(|| "Needs settings".to_owned()),
    }
}

/// The quiet line under a row's title: where it lands (unless the title says it) and why it is
/// here. With neither, the source and the agent's reason: "Jira · Release is Thursday".
pub fn quiet_line(
    brief: &ProposalBrief,
    title: &str,
    bridges: &[Bridge],
    now: Timestamp,
    tz: &TimeZone,
) -> String {
    row_line(brief, title, bridges, now, tz, false)
}

pub(super) fn row_line(
    brief: &ProposalBrief,
    title: &str,
    bridges: &[Bridge],
    now: Timestamp,
    tz: &TimeZone,
    in_focus: bool,
) -> String {
    use armageddon_proto::{events::Severity, local_api::BreakThrough};
    let mut parts: Vec<String> = Vec::new();
    if let Some(place) = &brief.place
        && super::title::channel(brief, None).is_none()
        && !title.contains(place.label.as_str())
    {
        parts.push(place.label.clone());
    }
    if in_focus
        && matches!(
            brief.breaks_through,
            Some(BreakThrough::Alert {
                severity: Severity::High | Severity::Critical
            })
        )
        && let Some(Cause::AlertFiring { since }) = &brief.cause
    {
        let age = span(now.as_second() - since.as_jiff().as_second());
        parts.push(format!("Urgent · alert firing for {age}"));
    } else {
        parts.extend(cause(brief, bridges, now, tz));
    }
    if parts.is_empty() {
        if let What::Action(a) = &brief.what {
            parts.push(identity::source_display_name(a.bridge.as_str()));
        }
        parts.extend(brief.why_now.clone());
    }
    parts.join(" · ")
}

/// A count as the empty Inbox's title says it: "Two", up to nine, then digits.
fn number(n: usize) -> String {
    const WORDS: [&str; 10] = [
        "No", "One", "Two", "Three", "Four", "Five", "Six", "Seven", "Eight", "Nine",
    ];
    WORDS
        .get(n)
        .map_or_else(|| n.to_string(), |w| (*w).to_owned())
}

/// A bridge's name, as the list and the sidebar's foot say it.
pub fn name(id: &armageddon_proto::BridgeId, bridges: &[Bridge]) -> String {
    bridges.iter().find(|b| &b.id == id).map_or_else(
        || identity::source_display_name(id.as_str()),
        |b| identity::source_display_name(&b.name),
    )
}

/// The sources behind, from the summary's `behind` (DESIGN, Source health): a source is a
/// bridge, so one each, its worst. Failing first, then degraded, then stale by its stalest
/// scope; the bridges in that order too. The empty Inbox and the sidebar's foot both count
/// these.
pub fn sources_behind(behind: &[Behind]) -> Vec<&Behind> {
    let rank = |b: &Behind| -> (u8, i64) {
        match b.lag {
            Lag::Failed => (0, 0),
            Lag::Failing => (1, 0),
            Lag::Degraded => (2, 0),
            Lag::Stale => (3, b.complete_until.unwrap_or(b.since).as_jiff().as_second()),
        }
    };
    let mut worst: Vec<&Behind> = Vec::new();
    for b in behind {
        match worst.iter_mut().find(|w| w.bridge == b.bridge) {
            Some(w) if rank(b) < rank(w) => *w = b,
            Some(_) => {}
            None => worst.push(b),
        }
    }
    worst.sort_by_key(|b| rank(b));
    worst
}

/// [`sources_behind`], by name: what the sidebar's foot counts.
pub fn sources_behind_named(behind: &[Behind], bridges: &[Bridge]) -> Vec<String> {
    sources_behind(behind)
        .into_iter()
        .map(|b| name(&b.bridge, bridges))
        .collect()
}

/// The empty Inbox's title while sources are behind: "GitLab is behind", "Two sources are
/// behind".
pub fn behind_title(behind: &[Behind], bridges: &[Bridge]) -> String {
    match sources_behind(behind).as_slice() {
        [one] => format!("{} is behind", name(&one.bridge, bridges)),
        many => format!("{} sources are behind", number(many.len())),
    }
}

/// How one source is behind: "GitLab is rate-limited", "Splunk is 25 min stale". A degraded
/// bridge's own word for it is taken when it is one or two words ("Rate-limited"); a longer
/// message is the bridge's sentence, not a state, and reads as "working partly".
fn lag(b: &Behind, bridges: &[Bridge], now: Timestamp) -> String {
    let who = name(&b.bridge, bridges);
    match b.lag {
        Lag::Degraded => {
            let message = bridges
                .iter()
                .find(|x| x.id == b.bridge)
                .and_then(|x| match &x.status {
                    BridgeStatus::Degraded { message, .. } => message.clone(),
                    _ => None,
                });
            match message.filter(|m| (1..=2).contains(&m.split_whitespace().count())) {
                Some(m) => format!("{who} is {}", lower_first(&m)),
                None => format!("{who} is working partly"),
            }
        }
        Lag::Stale => {
            let from = b.complete_until.unwrap_or(b.since);
            format!(
                "{who} is {} stale",
                span(now.as_second() - from.as_jiff().as_second())
            )
        }
        Lag::Failing => format!("{who} is failing"),
        Lag::Failed => format!("{who} has stopped"),
    }
}

/// How `bridge` is behind, when it is: "GitLab is rate-limited". A pin's byline says it in
/// place of the bridge's name.
pub fn source_behind(
    bridge: &armageddon_proto::BridgeId,
    behind: &[Behind],
    bridges: &[Bridge],
    now: Timestamp,
) -> Option<String> {
    sources_behind(behind)
        .into_iter()
        .find(|b| b.bridge == *bridge)
        .map(|b| lag(b, bridges, now))
}

/// `s` with its first letter small: a state's word inside a sentence.
fn lower_first(s: &str) -> String {
    let mut chars = s.chars();
    chars
        .next()
        .map(|c| c.to_lowercase().chain(chars).collect())
        .unwrap_or_default()
}

/// The daemon's diagnostic may contain internal details. Only use typed facts.
pub fn refused(error: &crate::api::client::CallError) -> String {
    use crate::api::client::CallError;
    use armageddon_proto::local_api::{ApiErrorCode, wire::BridgeChange};
    match error {
        CallError::Api(e) => match e.bridge_change() {
            Some(BridgeChange::Removed) => "The bridge was removed",
            Some(BridgeChange::Removing) => "The bridge is being removed",
            Some(BridgeChange::SenderChanged) => {
                "The sending account changed. This decision can’t be restored."
            }
            Some(BridgeChange::UpgradeReview) => {
                "Review the sending account in Settings after this upgrade."
            }
            _ if e.code == ApiErrorCode::Conflict => "This decision changed. Review it again.",
            _ if e.code == ApiErrorCode::Forbidden => "You don’t have permission to do that",
            _ => crate::api::words::code(&e.code),
        }
        .to_owned(),
        CallError::Offline | CallError::Disconnected => "Armageddon isn't answering".to_owned(),
        CallError::NotAllowed => "Armageddon doesn't allow this here".to_owned(),
        other => crate::api::words::call_error(other).to_owned(),
    }
}

/// What the empty Inbox says under its title while sources are behind: "GitLab is
/// rate-limited and Splunk is 25 min stale. Something may be missing."
pub fn behind_line(behind: &[Behind], bridges: &[Bridge], now: Timestamp) -> String {
    let each: Vec<String> = sources_behind(behind)
        .into_iter()
        .map(|b| lag(b, bridges, now))
        .collect();
    let joined = match each.as_slice() {
        [] => String::new(),
        [one] => one.clone(),
        [init @ .., last] => format!("{} and {last}", init.join(", ")),
    };
    format!("{joined}. Something may be missing.")
}

/// What the quiet Inbox says under "Nothing needs you": "Watching 5 sources · checked 2 min
/// ago".
pub fn watching(summary: &Summary, now: Timestamp, tz: &TimeZone) -> String {
    let n = summary.watching.bridges;
    if n == 0 {
        return "No sources yet".to_owned();
    }
    let sources = if n == 1 {
        "1 source".to_owned()
    } else {
        format!("{n} sources")
    };
    match summary.watching.checked_at {
        Some(at) => format!(
            "Watching {sources} · checked {}",
            look::ago(at.as_jiff(), now, tz)
        ),
        None => format!("Watching {sources}"),
    }
}

/// The last row when the Inbox holds more than it sends: "34 older".
pub fn more(n: u32) -> String {
    format!("{n} older")
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    fn now() -> Timestamp {
        "2026-12-15T11:24:00Z".parse().unwrap()
    }

    fn golden(path: &str) -> serde_json::Value {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures")
            .join(path);
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
    }

    fn summary() -> Summary {
        let snapshot =
            golden("local_api/topics/inbox.json")["response"]["result"]["snapshot"].clone();
        serde_json::from_value(snapshot).unwrap()
    }

    fn bridges() -> Vec<Bridge> {
        serde_json::from_value(golden("app/inbox.json")["bridges"].clone()).unwrap()
    }

    #[test]
    fn a_mismatched_channel_name_stays_out_of_both_row_lines() {
        let mut row: ProposalBrief = serde_json::from_value(
            golden("local_api/topics/inbox.json")["response"]["result"]["snapshot"]["rows"][1]
                .take(),
        )
        .unwrap();
        row.place.as_mut().unwrap().r#ref = Some("slack:channel:C0457".parse().unwrap());
        let bridges = bridges();
        let title = crate::inbox::list::row_title(&row, &bridges);
        assert_eq!(title, "Post in slack:channel:C0456");
        assert_eq!(
            quiet_line(&row, &title, &bridges, now(), &TimeZone::UTC),
            "Alert firing for 22 min"
        );
    }

    /// Every row of the frame `inbox`, from the local API's rows and the card's own titles.
    #[test]
    fn each_rows_quiet_line_and_age_are_the_frames() {
        let snapshot =
            golden("local_api/topics/inbox.json")["response"]["result"]["snapshot"].clone();
        let rows: Vec<ProposalBrief> = serde_json::from_value(snapshot["rows"].clone()).unwrap();
        let bridges = bridges();
        let got: Vec<(String, String, String)> = rows
            .iter()
            .map(|brief| {
                let proposal = armageddon_proto::local_api::proposals::Proposal {
                    brief: brief.clone(),
                    action: None,
                };
                let title = crate::inbox::title::title(&proposal, None);
                let line = quiet_line(brief, &title, &bridges, now(), &TimeZone::UTC);
                (title, age(brief, now()), line)
            })
            .collect();
        let want = [
            ("React 👀 to Priya", "now", "#infra-deploys"),
            (
                "Post in #checkout-oncall",
                "9 min",
                "Alert firing for 22 min",
            ),
            (
                "Reply to Dana",
                "6 min",
                "#team-payments · Dana waiting 2 h",
            ),
            (
                "Move PAY-42 to In Review",
                "6 min",
                "Jira · Release is Thursday",
            ),
            (
                "Comment on src/client.rs:118",
                "38 min",
                "pay/api!118 · Sam waiting 26 h",
            ),
            (
                "Start a workstream for PAY-57?",
                "20 min",
                "Assigned to you by Dana",
            ),
            (
                "Hide findings like these?",
                "1 h",
                "You dismissed 5 this week",
            ),
            (
                "Finish setting up Confluence",
                "2 d",
                "Needs a base URL and a token",
            ),
        ];
        let want: Vec<(String, String, String)> = want
            .iter()
            .map(|(a, b, c)| ((*a).to_owned(), (*b).to_owned(), (*c).to_owned()))
            .collect();
        assert_eq!(got, want);
    }

    #[test]
    fn spans_take_one_unit() {
        let said: Vec<String> = [0, 59, 60, 3599, 3600, 7200 + 600, 26 * 3600, 48 * 3600]
            .into_iter()
            .map(span)
            .collect();
        assert_eq!(
            said,
            ["now", "now", "1 min", "59 min", "1 h", "2 h", "26 h", "2 d"]
        );
    }

    fn behind(bridge: &str, lag: Lag, scope: Option<&str>, until: &str) -> Behind {
        Behind {
            bridge: bridge.parse().unwrap(),
            lag,
            scope: scope.map(|s| s.parse().unwrap()),
            complete_until: (lag == Lag::Stale).then(|| until.parse().unwrap()),
            since: until.parse().unwrap(),
        }
    }

    /// QA's GitLab: two stale scopes and the bridge degraded. One source, named once, at its
    /// worst; the sidebar's foot says the same.
    #[test]
    fn a_source_is_a_bridge_named_once_at_its_worst() {
        let three = [
            behind(
                "gitlab",
                Lag::Stale,
                Some("mr:pay/api"),
                "2026-12-15T10:25:00Z",
            ),
            behind(
                "gitlab",
                Lag::Stale,
                Some("issues:pay"),
                "2026-12-15T10:24:00Z",
            ),
            behind("gitlab", Lag::Degraded, None, "2026-12-15T10:35:00Z"),
        ];
        assert_eq!(behind_title(&three, &bridges()), "GitLab is behind");
        assert_eq!(
            behind_line(&three, &bridges(), now()),
            "GitLab is rate-limited. Something may be missing."
        );
        let named = sources_behind_named(&three, &bridges());
        assert_eq!(named, ["GitLab"]);
        assert_eq!(
            crate::bridges::words::health_line(&named).as_deref(),
            Some("GitLab is behind")
        );
    }

    /// Two bridges, one stale and one failing: two sources, the failing one first.
    #[test]
    fn two_bridges_are_two_sources_the_failing_first() {
        let two = [
            behind(
                "splunk",
                Lag::Stale,
                Some("saved:checkout-p95"),
                "2026-12-15T10:59:00Z",
            ),
            behind("jira", Lag::Failing, None, "2026-12-15T11:00:00Z"),
        ];
        assert_eq!(behind_title(&two, &bridges()), "Two sources are behind");
        assert_eq!(
            behind_line(&two, &bridges(), now()),
            "Jira is failing and Splunk is 25 min stale. Something may be missing."
        );
        assert_eq!(
            crate::bridges::words::health_line(&sources_behind_named(&two, &bridges())).as_deref(),
            Some("2 sources are behind")
        );
    }

    /// One bridge with two stale scopes reads as its stalest.
    #[test]
    fn a_bridge_stale_twice_reads_its_stalest() {
        let two = [
            behind(
                "splunk",
                Lag::Stale,
                Some("saved:a"),
                "2026-12-15T11:14:00Z",
            ),
            behind(
                "splunk",
                Lag::Stale,
                Some("saved:b"),
                "2026-12-15T10:24:00Z",
            ),
        ];
        assert_eq!(
            behind_line(&two, &bridges(), now()),
            "Splunk is 1 h stale. Something may be missing."
        );
    }

    /// Frame `inbox-empty-degraded`.
    #[test]
    fn behind_says_who_and_how() {
        let s = summary();
        assert_eq!(
            behind_title(&s.behind, &bridges()),
            "Two sources are behind"
        );
        assert_eq!(
            behind_line(&s.behind, &bridges(), now()),
            "GitLab is rate-limited and Splunk is 25 min stale. Something may be missing."
        );
        assert_eq!(behind_title(&s.behind[..1], &bridges()), "GitLab is behind");
        let mut three = s.behind.clone();
        three.push(Behind {
            bridge: "jira".parse().unwrap(),
            lag: Lag::Failed,
            scope: None,
            complete_until: None,
            since: s.behind[0].since,
        });
        assert_eq!(
            behind_line(&three, &bridges(), now()),
            "Jira has stopped, GitLab is rate-limited and Splunk is 25 min stale. Something may \
             be missing.",
            "the worst first"
        );
    }

    /// A degraded bridge's long message isn't put inside the sentence.
    #[test]
    fn a_long_degraded_message_reads_as_working_partly() {
        let mut bridges = bridges();
        if let BridgeStatus::Degraded { message, .. } = &mut bridges[2].status {
            *message = Some("The API answered 503 three times".to_owned());
        }
        let s = summary();
        assert_eq!(
            lag(&s.behind[0], &bridges, now()),
            "GitLab is working partly"
        );
    }

    /// Frame `inbox-quiet`.
    #[test]
    fn quiet_says_what_is_watched() {
        let s = summary();
        assert_eq!(
            watching(&s, now(), &TimeZone::UTC),
            "Watching 5 sources · checked 2 min ago"
        );
        assert_eq!(
            watching(&Summary::default(), now(), &TimeZone::UTC),
            "No sources yet"
        );
    }

    #[test]
    fn dismissed_counts_say_when_from() {
        let tz = TimeZone::UTC;
        let at = |s: &str| s.parse::<Timestamp>().unwrap();
        // Tuesday 15 Dec.
        assert_eq!(since_words(at("2026-12-15T08:00:00Z"), now(), &tz), "today");
        assert_eq!(
            since_words(at("2026-12-14T00:00:00Z"), now(), &tz),
            "this week"
        );
        assert_eq!(
            since_words(at("2026-12-13T00:00:00Z"), now(), &tz),
            "since 13 Dec"
        );
    }

    #[test]
    fn proposal_refusals_use_only_reasons_valid_for_the_code() {
        use crate::api::client::CallError;
        use armageddon_proto::local_api::{ApiError, ApiErrorCode, wire::BridgeChange};
        for (change, text) in [
            (BridgeChange::Removed, "The bridge was removed"),
            (BridgeChange::Removing, "The bridge is being removed"),
            (
                BridgeChange::SenderChanged,
                "The sending account changed. This decision can’t be restored.",
            ),
            (
                BridgeChange::UpgradeReview,
                "Review the sending account in Settings after this upgrade.",
            ),
            (
                BridgeChange::Other("diagnostic-canary".into()),
                "This decision changed. Review it again.",
            ),
        ] {
            let mut error = ApiError::new(ApiErrorCode::Conflict, "diagnostic-canary");
            error.details.bridge_change = Some(change);
            assert_eq!(refused(&CallError::Api(error.clone())), text);
            error.code = ApiErrorCode::Forbidden;
            assert_eq!(
                refused(&CallError::Api(error)),
                "You don’t have permission to do that"
            );
        }
    }
}
