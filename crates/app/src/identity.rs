//! Who something came from, drawn the same everywhere (DESIGN §Colour, Identity): a source's
//! monogram and a person's initials, each on one of the 8 identity colours, chosen by hash so a
//! name keeps its colour across runs and machines.
//!
//! The mock draws the frames with `docs/design/mock/identity.rs`; `tests/identity.rs` checks this
//! port agrees with it on every name the frames and fixtures use.

use armageddon_proto::BridgeId;
use armageddon_proto::local_api::Bridge;
use armageddon_proto::local_api::bridges::HelloFacts;

/// FNV-1a, 32 bit.
pub fn fnv1a(s: &str) -> u32 {
    s.bytes().fold(0x811c_9dc5, |h: u32, b| {
        (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
    })
}

/// Resolves a bridge's human-facing display name from its `hello` metadata and registration:
/// `hello.display_name` -> `bridge.name` -> `hello.name` -> capitalized/raw `bridge.id` fallback.
pub fn bridge_display_name(bridge: &Bridge) -> String {
    if let Some(display) = bridge
        .hello
        .as_ref()
        .and_then(|h| h.display_name.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return display.to_owned();
    }
    if !bridge.name.trim().is_empty() {
        return source_display_name(bridge.name.trim());
    }
    if let Some(hello_name) = bridge
        .hello
        .as_ref()
        .map(|h| h.name.trim())
        .filter(|s| !s.is_empty())
    {
        return source_display_name(hello_name);
    }
    source_display_name(bridge.id.as_str())
}

/// Resolves a bridge's display name from `hello` metadata alone:
/// `hello.display_name` -> `hello.name` -> capitalized/raw `hello.system`.
pub fn hello_display_name(hello: &HelloFacts) -> String {
    if let Some(display) = hello
        .display_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return display.to_owned();
    }
    if !hello.name.trim().is_empty() {
        return source_display_name(hello.name.trim());
    }
    source_display_name(hello.system.as_str())
}

/// Resolves a bridge's display name by id against `bridges`, falling back to
/// [`source_display_name`] when the bridge isn't known.
pub fn display_name_for(id: &BridgeId, bridges: &[Bridge]) -> String {
    bridges
        .iter()
        .find(|b| &b.id == id)
        .map_or_else(|| source_display_name(id.as_str()), bridge_display_name)
}

/// Returns `hello.icon` only when that slug is present in the app's embedded icon assets;
/// callers fall back to a monogram or generic icon when `None`.
pub fn bridge_icon(hello: Option<&HelloFacts>) -> Option<&str> {
    let slug = hello?.icon.as_deref()?;
    crate::assets::Assets::has_icon(slug).then_some(slug)
}

/// Fallback display name when only a raw name or slug is known (no `Bridge` or `HelloFacts`):
/// preserves strings that already contain an uppercase character and capitalizes all-lowercase
/// slugs (`"linear"` → `"Linear"`).
pub fn source_display_name(name: &str) -> String {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    if name.chars().any(char::is_uppercase) {
        name.to_owned()
    } else {
        first.to_uppercase().chain(chars).collect()
    }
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

    fn sample_bridge(
        id: &str,
        name: &str,
        system: &str,
        hello_name: &str,
        display_name: Option<&str>,
        icon: Option<&str>,
    ) -> Bridge {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "name": name,
            "mode": { "mode": "url", "base_url": "http://127.0.0.1:9999" },
            "enabled": true,
            "registered_at": "2026-12-15T09:00:00Z",
            "status": { "state": "ok", "since": "2026-12-15T09:00:00Z" },
            "coverage": { "fresh": 0, "stale": 0, "broken": 0, "archived": 0 },
            "hello": {
                "at": "2026-12-15T09:00:00Z",
                "protocol": "1.0",
                "name": hello_name,
                "version": "1.0.0",
                "display_name": display_name,
                "icon": icon,
                "system": system,
                "scopes": [],
                "event_kinds": [],
                "action_kinds": [],
                "request_kinds": [],
                "has_settings": false
            }
        }))
        .unwrap()
    }

    #[test]
    fn unknown_bridge_uses_hello_display_name_and_icon_with_clean_fallbacks() {
        let linear = sample_bridge(
            "linear-team",
            "linear-team",
            "linear",
            "linear-bridge",
            Some("Linear"),
            Some("layers"),
        );
        assert_eq!(bridge_display_name(&linear), "Linear");
        assert_eq!(
            display_name_for(&linear.id, std::slice::from_ref(&linear)),
            "Linear"
        );
        assert_eq!(bridge_icon(linear.hello.as_ref()), Some("layers"));
        assert_eq!(hello_display_name(linear.hello.as_ref().unwrap()), "Linear");

        // Unknown icon falls back to None (caller uses monogram / generic icon).
        let bad_icon = sample_bridge(
            "custom",
            "Custom Tracker",
            "custom",
            "custom-bridge",
            None,
            Some("nonexistent-icon-slug"),
        );
        assert_eq!(bridge_display_name(&bad_icon), "Custom Tracker");
        assert_eq!(bridge_icon(bad_icon.hello.as_ref()), None);

        // Blank bridge.name falls back to hello.name, and raw lowercase slug capitalizes.
        let bare = sample_bridge("acme", "", "acme", "Acme Ops", None, None);
        assert_eq!(bridge_display_name(&bare), "Acme Ops");
        assert_eq!(source_display_name("linear"), "Linear");
        assert_eq!(source_display_name("Linear"), "Linear");
        assert_eq!(source_display_name(""), "");
    }
}
