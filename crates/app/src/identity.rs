//! Who something came from, drawn the same everywhere (DESIGN §Colour, Identity): a source's
//! monogram and a person's initials, each on one of the 8 identity colours, chosen by hash so a
//! name keeps its colour across runs and machines.
//!
//! The mock draws the frames with `docs/design/mock/identity.rs`; `tests/identity.rs` checks this
//! port agrees with it on every name the frames and fixtures use.

/// FNV-1a, 32 bit.
pub fn fnv1a(s: &str) -> u32 {
    s.bytes().fold(0x811c_9dc5, |h: u32, b| {
        (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
    })
}

/// A bridge's name as people write it. Until bridges carry their own (M4-bridges' manifest), the
/// bridges we ship are spelled here, and any other name stands as it is.
pub fn source_display_name(name: &str) -> String {
    match name {
        "slack" => "Slack",
        "jira" => "Jira",
        "gitlab" => "GitLab",
        "splunk" => "Splunk",
        "confluence" => "Confluence",
        "pagerduty" => "PagerDuty",
        "sentry" => "Sentry",
        "github" => "GitHub",
        "armageddon" => "Armageddon",
        other => other,
    }
    .to_string()
}

/// The first two letters of the display name. The second is a capital only when the name has an
/// inner capital, and then it is that capital: GitLab → GL, Slack → Sl.
pub fn monogram(display: &str) -> String {
    let mut chars = display.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let first = first.to_uppercase();
    match chars.clone().find(|c| c.is_uppercase()) {
        Some(inner) => first.chain([inner]).collect(),
        None => first
            .chain(chars.next().into_iter().flat_map(char::to_lowercase))
            .collect(),
    }
}

/// The first letters of a person's first two words, as capitals: Priya Nair → PN.
pub fn initials(full_name: &str) -> String {
    full_name
        .split_whitespace()
        .filter_map(|w| w.chars().next())
        .take(2)
        .flat_map(char::to_uppercase)
        .collect()
}

/// Which of the 8 identity colours a source gets.
pub fn source_colour(name: &str) -> usize {
    slot(&format!("s/{}", name.to_lowercase()))
}

/// Which of the 8 identity colours a person gets, by their handle.
pub fn person_colour(handle: &str) -> usize {
    slot(&format!("p/{}", handle.to_lowercase()))
}

fn slot(key: &str) -> usize {
    (fnv1a(key) % 8) as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fnv1a_matches_its_reference_values() {
        assert_eq!(fnv1a(""), 0x811c_9dc5);
        assert_eq!(fnv1a("a"), 0xe40c_292c);
        assert_eq!(fnv1a("foobar"), 0xbf9c_f968);
    }

    #[test]
    fn monograms_follow_inner_capitals() {
        assert_eq!(monogram("GitLab"), "GL");
        assert_eq!(monogram("PagerDuty"), "PD");
        assert_eq!(monogram("Slack"), "Sl");
        assert_eq!(monogram("jira"), "Ji");
        assert_eq!(monogram("X"), "X");
        assert_eq!(monogram(""), "");
    }

    #[test]
    fn initials_take_two_words() {
        assert_eq!(initials("Priya Nair"), "PN");
        assert_eq!(initials("ana maria souza"), "AM");
        assert_eq!(initials("Cher"), "C");
        assert_eq!(initials("  "), "");
    }
}
