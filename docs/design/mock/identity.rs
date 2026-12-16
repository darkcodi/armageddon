//! Identity: the monograms, initials and identity colours of sources and people.
//!
//! mockgen draws the frames with it, and the app's test (crates/app/tests/identity.rs) includes
//! this same file to check that the app's own port agrees on every name the frames and fixtures
//! use. Zero dependencies, and it builds under edition 2021 (mockgen) and 2024 (the app).

/// FNV-1a, 32 bit. The app hashes `s/<bridge name>` and `p/<handle>` into the 8 identity colours.
pub fn fnv1a(s: &str) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for b in s.bytes() {
        h ^= b as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

/// Display name and monogram. The monogram is the first two letters of the display name; the
/// second is upper-case only when the display name has an inner capital (GitLab → GL).
pub fn source_names(name: &str) -> (String, String) {
    let display = match name {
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
    .to_string();
    let chars: Vec<char> = display.chars().collect();
    let inner_cap = chars.iter().skip(1).position(|c| c.is_uppercase());
    let mono = match inner_cap {
        Some(i) => format!("{}{}", chars[0].to_ascii_uppercase(), chars[i + 1]),
        None => chars.iter().take(2).enumerate().map(|(i, c)| if i == 0 { c.to_ascii_uppercase() } else { c.to_ascii_lowercase() }).collect(),
    };
    (display, mono)
}

pub fn person(handle: &str) -> (String, String) {
    let full = match handle {
        "zzz" => "Zed Ward",
        "dana" => "Dana Kim",
        "sam" => "Sam Patel",
        "priya" => "Priya Nair",
        "marco" => "Marco Rossi",
        "lee" => "Lee Chen",
        "ana" => "Ana Souza",
        other => other,
    };
    let initials: String = full.split_whitespace().filter_map(|w| w.chars().next()).take(2).collect::<String>().to_uppercase();
    (full.to_string(), initials)
}

/// Which of the 8 identity colours a source gets.
pub fn source_colour(name: &str) -> u32 {
    fnv1a(&format!("s/{}", name.to_lowercase())) % 8
}

/// Which of the 8 identity colours a person gets.
pub fn person_colour(handle: &str) -> u32 {
    fnv1a(&format!("p/{}", handle.to_lowercase())) % 8
}
