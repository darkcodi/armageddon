//! The texts configure takes from the remote system, cleaned before hello declares them (SPEC
//! §8.1): a scope's label (a channel's or project's name) and the account's names. Anyone able
//! to name a channel chooses its label, so one holding what §8.1 refuses must not keep the
//! bridge from saying hello. The author's own texts are not cleaned: those are refused at start.

use armageddon_proto::limits::MAX_LABEL_CHARS;
use armageddon_proto::text::{Escaped, cleaned, short_text_problem};

use super::bridge::Configured;

/// The most code points a line names; the rest are counted.
const NAMED: usize = 3;

/// Cleans each of `configured`'s remote texts the daemon would refuse, and says, in a line for
/// each, what was removed: never the text itself, which is the remote's. A text that passes is
/// kept as it came. A label left empty takes its scope's id; an account's name left empty is
/// left out.
pub(crate) fn clean(configured: &mut Configured) -> Vec<String> {
    let mut lines = Vec::new();
    for scope in &mut configured.scopes {
        if let Some((text, what)) = cleaned_remote(&scope.label) {
            let (text, then) = if text.is_empty() {
                (scope.id.to_string(), "; its id is its label")
            } else {
                (text, "")
            };
            scope.label = text;
            lines.push(format!("scope {}: its label {what}{then}", scope.id));
        }
    }
    if let Some(account) = &mut configured.account {
        for (name, whose) in [
            (&mut account.name, "the account's name"),
            (&mut account.display_name, "the account's display name"),
        ] {
            let Some((text, what)) = name.as_deref().and_then(cleaned_remote) else {
                continue;
            };
            let then = if text.is_empty() {
                *name = None;
                "; it is left out"
            } else {
                *name = Some(text);
                ""
            };
            lines.push(format!("{whose} {what}{then}"));
        }
    }
    lines
}

/// `text` cleaned, and what cleaning it did, if the daemon would refuse it as it is.
fn cleaned_remote(text: &str) -> Option<(String, String)> {
    short_text_problem(text, MAX_LABEL_CHARS)?;
    let found: Vec<(char, Escaped)> = text
        .chars()
        .filter_map(|c| Some((c, Escaped::of(c)?)))
        .collect();
    // Each kind by what cleaning does to it: what hides first.
    let mut parts: Vec<String> = [Escaped::Hiding, Escaped::Control, Escaped::Break]
        .into_iter()
        .filter_map(|kind| {
            let of: Vec<char> = found
                .iter()
                .filter(|(_, k)| *k == kind)
                .map(|(c, _)| *c)
                .collect();
            held(kind, &of)
        })
        .collect();
    let text_cleaned = cleaned(text, MAX_LABEL_CHARS);
    if cleaned(text, usize::MAX).chars().count() > MAX_LABEL_CHARS {
        parts.push(format!(
            "was {} characters: cut to {MAX_LABEL_CHARS}",
            text.chars().count()
        ));
    }
    Some((text_cleaned, parts.join("; ")))
}

/// The clause for the characters `of`, all of `kind`: one named, several counted and named up
/// to [`NAMED`], then what cleaning did. `None` for none.
fn held(kind: Escaped, of: &[char]) -> Option<String> {
    let (several, one_done, done) = match kind {
        Escaped::Hiding => (
            "characters that hide or reorder what is shown",
            "removed",
            "removed",
        ),
        Escaped::Control => ("control characters", "removed", "removed"),
        Escaped::Break => (
            "line breaks or tabs",
            "made a space",
            "each run made one space",
        ),
    };
    let code = |c: &char| format!("U+{:04X}", u32::from(*c));
    match of {
        [] => None,
        [c] => Some(format!("held {}, {}: {one_done}", code(c), kind.named())),
        _ => {
            let mut named: Vec<char> = Vec::new();
            for c in of {
                if !named.contains(c) {
                    named.push(*c);
                }
            }
            let mut list: Vec<String> = named.iter().take(NAMED).map(code).collect();
            if named.len() > NAMED {
                list.push("…".to_owned());
            }
            Some(format!(
                "held {} {several} ({}): {done}",
                of.len(),
                list.join(", ")
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use armageddon_proto::hello::{Account, Scope};

    use super::*;

    fn scope(id: &str, label: &str) -> Scope {
        Scope {
            id: id.parse().unwrap(),
            label: label.to_owned(),
            kind: "channel".into(),
            interval_seconds: None,
        }
    }

    #[test]
    fn a_label_the_daemon_would_take_is_kept_as_it_came() {
        let mut configured = Configured::ok()
            .scope(scope("c:1", "  general "))
            .scope(scope("c:2", &"g".repeat(100)))
            .scope(scope("c:3", ""));
        let before = configured.clone();
        assert!(clean(&mut configured).is_empty());
        assert_eq!(configured, before);
    }

    #[test]
    fn each_cleaned_text_is_named_by_its_place_and_what_was_removed_never_by_itself() {
        let mut configured = Configured::ok()
            .scope(scope("channel:C1", "DMs \u{202e}gnp.exe"))
            .scope(scope("channel:C2", "\u{202e}\u{200f}\u{7}\u{202e}"))
            .scope(scope("channel:C3", &format!("{}\u{2066}", "l".repeat(140))))
            .scope(scope("channel:C4", "a\u{200b}b\u{200c}c\u{200d}d\u{2060}e"))
            .account(Account {
                id: "U1".parse().unwrap(),
                name: Some("\u{feff}".into()),
                display_name: Some("Dana \u{202e}reveR".into()),
            });
        let lines = clean(&mut configured);
        assert_eq!(
            lines,
            [
                "scope channel:C1: its label held U+202E, which hides or reorders what is \
                 shown: removed",
                "scope channel:C2: its label held 3 characters that hide or reorder what is \
                 shown (U+202E, U+200F): removed; held U+0007, a control character: removed; \
                 its id is its label",
                "scope channel:C3: its label held U+2066, which hides or reorders what is \
                 shown: removed; was 141 characters: cut to 100",
                "scope channel:C4: its label held 4 characters that hide or reorder what is \
                 shown (U+200B, U+200C, U+200D, …): removed",
                "the account's name held U+FEFF, which hides or reorders what is shown: \
                 removed; it is left out",
                "the account's display name held U+202E, which hides or reorders what is \
                 shown: removed",
            ]
        );
        let labels: Vec<&str> = configured.scopes.iter().map(|s| s.label.as_str()).collect();
        let cut = format!("{}…", "l".repeat(99));
        assert_eq!(labels, ["DMs gnp.exe", "channel:C2", cut.as_str(), "abcde"]);
        let account = configured.account.unwrap();
        assert_eq!(account.name, None);
        assert_eq!(account.display_name.as_deref(), Some("Dana reveR"));
    }

    /// A line break or tab is made a space, and said so: it hides nothing. Control characters
    /// are removed, and each kind is counted on its own.
    #[test]
    fn a_line_break_is_said_to_be_made_a_space() {
        let mut configured = Configured::ok()
            .scope(scope("c:1", "pay\nments"))
            .scope(scope("c:2", "a\tb\r\nc\u{7}d\u{1b}e\u{1b}"));
        assert_eq!(
            clean(&mut configured),
            [
                "scope c:1: its label held U+000A, a line break or tab: made a space",
                "scope c:2: its label held 3 control characters (U+0007, U+001B): removed; \
                 held 3 line breaks or tabs (U+0009, U+000D, U+000A): each run made one space",
            ]
        );
        let labels: Vec<&str> = configured.scopes.iter().map(|s| s.label.as_str()).collect();
        assert_eq!(labels, ["pay ments", "a b cde"]);
    }

    #[test]
    fn a_label_only_too_long_says_it_was_cut_and_nothing_else() {
        let mut configured = Configured::ok().scope(scope("c:1", &"x".repeat(101)));
        assert_eq!(
            clean(&mut configured),
            ["scope c:1: its label was 101 characters: cut to 100"]
        );
        assert_eq!(configured.scopes[0].label.chars().count(), 100);
    }
}
