//! What frame `inbox` shows, by hand. M3 replaces this with fixture files.

/// A workstream in the sidebar, by state.
#[derive(Clone, Copy)]
pub enum WsState {
    NeedsYou,
    Doing,
    Waiting,
    Next,
}

pub const WORKSTREAMS: &[(WsState, &str)] = &[
    (WsState::NeedsYou, "PAY-42 Refund rounding"),
    (WsState::NeedsYou, "Review: pay/api!118 retry budget"),
    (WsState::NeedsYou, "Checkout latency after v2.31.0"),
    (WsState::Doing, "Billing: move to minor units"),
    (WsState::Waiting, "OPS-7 Rotate staging certificates"),
    (WsState::Next, "PAY-57 Refund webhook retries"),
];

/// One row of the Inbox list.
#[derive(Clone)]
pub enum Row {
    Countdown {
        title: String,
        sub: String,
        left: String,
    },
    Group(String),
    Card {
        title: String,
        sub: String,
        age: String,
    },
}

impl Row {
    fn card(title: &str, sub: &str, age: &str) -> Self {
        Row::Card {
            title: title.into(),
            sub: sub.into(),
            age: age.into(),
        }
    }
}

pub fn rows() -> Vec<Row> {
    vec![
        Row::Countdown {
            title: "React 👀 to Priya's deploy message".into(),
            sub: "#infra-deploys".into(),
            left: "0:18".into(),
        },
        Row::Group("Checkout latency after v2.31.0".into()),
        Row::card(
            "Allow a Splunk search",
            "Investigator is waiting for you",
            "3 min",
        ),
        Row::card(
            "Post in #checkout-oncall",
            "Alert firing for 22 min",
            "9 min",
        ),
        Row::Group("PAY-42 Refund rounding".into()),
        Row::card(
            "Reply to Dana",
            "#team-payments · Dana waiting 2 h",
            "6 min",
        ),
        Row::card(
            "Move PAY-42 to In Review",
            "Jira · release is Thursday",
            "6 min",
        ),
        Row::Group("Review: pay/api!118 retry budget".into()),
        Row::card(
            "Comment on src/client.rs:118",
            "pay/api!118 · Sam waiting 26 h",
            "38 min",
        ),
        Row::Group("Suggestions".into()),
        Row::card(
            "Start a workstream for PAY-57?",
            "Assigned to you by Dana",
            "20 min",
        ),
        Row::card(
            "Stop showing naming-only findings?",
            "You dismissed 5 this week",
            "1 h",
        ),
        Row::card(
            "Finish setting up Confluence",
            "Needs a base URL and a token",
            "2 d",
        ),
    ]
}

/// The row selected in the frame ("Reply to Dana").
pub const SELECTED: usize = 5;

/// The preview's messages: (handle, time, text).
pub const CONTEXT: &[(&str, &str, &str)] = &[
    ("sam", "09:12", "Release is Thursday, anything blocking?"),
    (
        "dana",
        "09:21",
        "@zzz can you look at PAY-42 before the release?",
    ),
];
pub const REPLY: &str = "Yes, I'm on PAY-42 now. The rounding fix is in pay/api!123 and I'll \
                         have it reviewed by Wednesday end of day.";

/// Display name and initials for a handle, as `mockgen.rs` has them.
pub fn person(handle: &str) -> (&str, String) {
    let full = match handle {
        "zzz" => "Zed Ward",
        "dana" => "Dana Kim",
        "sam" => "Sam Patel",
        "priya" => "Priya Nair",
        other => other,
    };
    let initials = full
        .split_whitespace()
        .filter_map(|w| w.chars().next())
        .take(2)
        .collect::<String>()
        .to_uppercase();
    (full, initials)
}

/// FNV-1a, 32 bit, as `mockgen.rs`: `p/<handle>` and `s/<bridge>` pick one of
/// the eight identity colours, so the app and the mock agree.
pub fn fnv1a(s: &str) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for b in s.bytes() {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

pub fn identity_index(handle: &str) -> usize {
    (fnv1a(&format!("p/{}", handle.to_lowercase())) % 8) as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fnv1a_matches_the_reference_vectors() {
        assert_eq!(fnv1a(""), 0x811c_9dc5);
        assert_eq!(fnv1a("a"), 0xe40c_292c);
        assert_eq!(fnv1a("foobar"), 0xbf9c_f968);
    }

    #[test]
    fn initials_come_from_the_display_name() {
        assert_eq!(person("dana"), ("Dana Kim", "DK".to_string()));
        assert_eq!(person("zzz").1, "ZW");
    }
}
