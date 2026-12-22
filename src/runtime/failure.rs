//! Why Claude Code failed, in its own words, for the person to read. The words are
//! untrusted: what is kept is short and has no control characters, keys or variables.
use super::cli;
use armageddon_proto::text::cleaned;
use chrono::{DateTime, Local, TimeZone};
use serde_json::Value;

const MAX_CHARS: usize = 500;
/// How much of a text is looked at. A result may hold megabytes.
const MAX_READ: usize = 16 * 1024;

/// A turn whose result says that it failed. `said` has the most telling text first.
pub(crate) fn turn(said: &[String], subtype: &str) -> String {
    if said.iter().any(|s| s.contains("Not logged in")) {
        return cli::login_error().into();
    }
    // A note for Claude Code's developers, about a turn that was cut short.
    let is_note = |s: &&String| s.trim_start().starts_with("[ede_diagnostic]");
    if let Some(why) = said.iter().filter(|s| !is_note(s)).find_map(|s| plain(s)) {
        return why;
    }
    if said.iter().any(|s| is_note(&s)) {
        return "Claude Code stopped before finishing this turn.".into();
    }
    match cleaned(subtype, 60).as_str() {
        "" | "success" => "Claude Code turn failed.".into(),
        kind => format!("Claude Code turn failed ({kind})"),
    }
}

/// A turn whose process ended without a result. Only stderr can say why.
pub(crate) fn exited(code: Option<i32>, signal: Option<i32>, stderr: &str) -> String {
    if stderr.contains("Not logged in") {
        return cli::login_error().into();
    }
    let how = match (code, signal) {
        (_, Some(signal)) => format!("Claude Code was stopped by signal {signal}"),
        (Some(0), _) => "Claude Code exited".into(),
        (Some(code), _) => format!("Claude Code exited with code {code}"),
        _ => "Claude Code was stopped".into(),
    };
    match complaint(stderr).and_then(|why| plain(&why)) {
        Some(why) => format!("{how}: {why}"),
        None => format!("{how} before finishing this turn."),
    }
}

/// The last lines of stderr about an error, else its last line. Claude Code warns there
/// about every plugin and server that it skips.
fn complaint(stderr: &str) -> Option<String> {
    let text = without_colors(stderr);
    let lines: Vec<_> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.starts_with("Warning:"))
        .collect();
    let ends = |l: &&str| l.is_empty() || l.starts_with("at ");
    let names_it = |l: &&str| {
        let l = l.to_ascii_lowercase();
        l.contains("error") || l.contains("panic")
    };
    lines
        .split(ends)
        .rev()
        .find_map(|part| {
            let from = part.iter().position(names_it)?;
            let from = from.max(part.len().saturating_sub(4));
            Some(part.get(from..)?.join(" "))
        })
        .or_else(|| Some((*lines.iter().rfind(|l| !ends(l))?).to_owned()))
}

fn plain(text: &str) -> Option<String> {
    let text = without_colors(text.get(..text.floor_char_boundary(MAX_READ))?);
    // Without the stack trace that follows some errors.
    let text: Vec<_> = text
        .lines()
        .enumerate()
        .take_while(|(i, l)| *i == 0 || !l.trim_start().starts_with("at "))
        .map(|(_, l)| l)
        .collect();
    let text = cleaned(&without_json(&text.join("\n")), usize::MAX);
    let text = cleaned(&without_secrets(&with_times(&text, &Local)), MAX_CHARS);
    (!text.is_empty()).then_some(text)
}

/// Terminal colors, `\x1b[31m`: without the escape character, `[31m` would be left.
fn without_colors(text: &str) -> String {
    let mut parts = text.split("\u{1b}[");
    let mut out = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        let mut rest = part.trim_start_matches(|c| matches!(c, ' '..='?')).chars();
        rest.next();
        out.push_str(rest.as_str());
    }
    out
}

/// `API Error: 529 {"error":{"message":"Overloaded"}}` as `API Error: 529 Overloaded`.
fn without_json(text: &str) -> String {
    let mut text = text.to_owned();
    // A gateway may wrap the service's answer in its own.
    for _ in 0..3 {
        let Some((before, body)) = text.find('{').and_then(|at| text.split_at_checked(at)) else {
            break;
        };
        let mut values = serde_json::Deserializer::from_str(body).into_iter::<Value>();
        let Some(Ok(value)) = values.next() else {
            break;
        };
        let Some(said) = ["/error/message", "/message", "/error"]
            .iter()
            .find_map(|at| value.pointer(at)?.as_str())
        else {
            break;
        };
        let after = body.get(values.byte_offset()..).unwrap_or_default();
        text = format!("{before}{said}{after}");
    }
    text
}

/// The Unix time at which a limit resets, `limit reached|1766350800`, as a time here.
fn with_times<Tz: TimeZone>(text: &str, zone: &Tz) -> String
where
    Tz::Offset: std::fmt::Display,
{
    let lower = text.to_ascii_lowercase();
    if !lower.contains("limit") && !lower.contains("reset") {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((before, from)) = rest
        .find(|c: char| c.is_ascii_digit())
        .and_then(|at| rest.split_at_checked(at))
    {
        let end = from
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(from.len());
        let (number, after) = from.split_at_checked(end).unwrap_or((from, ""));
        // A whole number, not a part of a name such as `req_1766350800`.
        let whole = !before.ends_with(|c: char| c.is_alphanumeric() || "_-.".contains(c))
            && !after.starts_with(|c: char| c.is_alphanumeric() || "_-".contains(c));
        let time = match number.len() {
            10 => number.parse().ok(),
            13 => number.parse::<i64>().ok().map(|ms| ms / 1000),
            _ => None,
        }
        .filter(|at| whole && (1_600_000_000..4_000_000_000).contains(at))
        .and_then(|at| DateTime::from_timestamp(at, 0))
        .map(|at| at.with_timezone(zone).format("%b %-d, %H:%M").to_string());
        match (time, before.strip_suffix('|')) {
            (Some(time), Some(before)) => {
                out.push_str(before.trim_end());
                out.push_str(" · resets ");
                out.push_str(&time);
            }
            (time, _) => {
                out.push_str(before);
                out.push_str(time.as_deref().unwrap_or(number));
            }
        }
        rest = after;
    }
    out.push_str(rest);
    out
}

/// Hides what looks like a key or a password, and the value in `NAME=value`.
fn without_secrets(text: &str) -> String {
    let mut expected = false;
    let words = text.split(' ').map(|word| {
        let is_token =
            word.len() >= 8 && word.contains(|c: char| c.is_ascii_digit() || "._-".contains(c));
        if std::mem::replace(&mut expected, announces_secret(word)) && is_token {
            return "…".to_owned();
        }
        // Not `task-list`, but a key after it in the same word.
        let key = word.match_indices("sk-").map(|(at, _)| word.split_at(at));
        let mut key = key.filter(|(before, key)| {
            key.len() >= 11 && !before.ends_with(|c: char| c.is_ascii_alphanumeric())
        });
        if let Some((before, _)) = key.next() {
            return format!("{before}sk-…");
        }
        if let Some((name, value)) = word.split_once('=')
            && !value.is_empty()
            && is_variable(name)
        {
            return format!("{name}=…");
        }
        // The address of a proxy, `http://user:password@host`.
        if let Some((scheme, rest)) = word.split_once("://")
            && let Some(at) = rest.split('/').next().and_then(|host| host.rfind('@'))
        {
            return format!("{scheme}://…{}", rest.get(at..).unwrap_or_default());
        }
        word.to_owned()
    });
    words.collect::<Vec<_>>().join(" ")
}

/// `Bearer`, or the name of a header or field such as `'x-api-key':`.
fn announces_secret(word: &str) -> bool {
    let word = word.to_ascii_lowercase();
    let names_one = || {
        ["key", "token", "secret", "password"]
            .iter()
            .any(|name| word.contains(name))
    };
    word.ends_with("bearer") || word.ends_with(':') && names_one()
}

fn is_variable(name: &str) -> bool {
    let name = name.trim_start_matches(|c: char| !c.is_ascii_alphanumeric());
    name.len() >= 2
        && name
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(text: &str) -> String {
        turn(&[text.into()], "success")
    }

    #[test]
    fn a_unix_time_is_shown_as_the_time_here() {
        let zone = chrono::FixedOffset::east_opt(2 * 3600).unwrap();
        for (text, want) in [
            (
                "Claude AI usage limit reached|1766350800",
                "Claude AI usage limit reached · resets Dec 21, 23:00",
            ),
            (
                "Limit reached |1766350800|",
                "Limit reached · resets Dec 21, 23:00|",
            ),
            (
                "Your limit will reset at 1766350800.",
                "Your limit will reset at Dec 21, 23:00.",
            ),
            (
                "Limit reached (1766350800000), 5 of 5",
                "Limit reached (Dec 21, 23:00), 5 of 5",
            ),
            // Not a time.
            (
                "Rate limit of 1000000000 tokens|5",
                "Rate limit of 1000000000 tokens|5",
            ),
            (
                "Rate limit, request req_1766350800 1766350800a 2.1766350800",
                "Rate limit, request req_1766350800 1766350800a 2.1766350800",
            ),
            ("Read 1766350800 bytes", "Read 1766350800 bytes"),
            ("limit", "limit"),
        ] {
            assert_eq!(with_times(text, &zone), want);
        }
    }

    #[test]
    fn an_answer_of_the_service_is_reduced_to_its_message() {
        for (text, want) in [
            (
                r#"API Error: 529 {"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#,
                "API Error: 529 Overloaded",
            ),
            (
                r#"Failed to authenticate. API Error: 401 {"error":{"message":"Invalid bearer token"}} · Please run /login"#,
                "Failed to authenticate. API Error: 401 Invalid bearer token · Please run /login",
            ),
            (
                r#"{"message":"{\"error\":\"model {x} not found\"}"}"#,
                "model {x} not found",
            ),
            (r#"Bad {"code":5}"#, r#"Bad {"code":5}"#),
            ("Unexpected {", "Unexpected {"),
        ] {
            assert_eq!(said(text), want);
        }
    }

    #[test]
    fn keys_and_variables_are_hidden_and_other_words_are_not() {
        for (text, want) in [
            (
                "Key sk-ant-api03-PRIVATE, \"sk-ant-oat01-PRIVATE\"",
                "Key sk-… \"sk-…",
            ),
            (
                "https://proxy.example/ask-claude?key=sk-ant-api03-PRIVATE",
                "https://proxy.example/ask-claude?key=sk-…",
            ),
            (
                "{\"task-id\":7,\"api_key\":\"sk-ant-api03-PRIVATE\"}",
                "{\"task-id\":7,\"api_key\":\"sk-…",
            ),
            (
                "Authorization: Bearer eyJ0.PRIVATE rejected",
                "Authorization: Bearer … rejected",
            ),
            (
                "env HOME=/home/x ANTHROPIC_API_KEY=PRIVATE",
                "env HOME=… ANTHROPIC_API_KEY=…",
            ),
            (
                "Proxy http://me:PRIVATE@proxy.example:3128/x and \"http://me:PRI@VATE@proxy\"",
                "Proxy http://…@proxy.example:3128/x and \"http://…@proxy\"",
            ),
            (
                "headers: { 'x-api-key': 'PRIVATE-1', \"password\": PRIVATE_2 }",
                "headers: { 'x-api-key': … \"password\": … }",
            ),
            (
                "See https://claude.ai/@me?a=1, invalid API key: missing, max tokens: 128000",
                "See https://claude.ai/@me?a=1, invalid API key: missing, max tokens: 128000",
            ),
            (
                "Invalid bearer token in task-list-of-today with --max=5, a=b",
                "Invalid bearer token in task-list-of-today with --max=5, a=b",
            ),
        ] {
            assert_eq!(said(text), want);
        }
    }

    #[test]
    fn a_reason_is_one_short_line() {
        assert_eq!(
            said(
                "\u{1b}[1;31mNo\u{1b}[0m  connection\n\n\u{202e}Retry\u{7}\n    at load (cli.js:1)"
            ),
            "No  connection Retry"
        );
        let long = said(&"я".repeat(40_000));
        assert_eq!(long.chars().count(), MAX_CHARS);
        assert!(long.ends_with('…'));
        assert_eq!(turn(&[], &"x".repeat(900)).chars().count(), 86);
        assert_eq!(turn(&[" \n".into()], "success"), "Claude Code turn failed.");
    }

    #[test]
    fn a_note_for_developers_is_shown_only_as_a_stopped_turn() {
        let note = "[ede_diagnostic] result_type=user stop_reason=tool_use".to_owned();
        assert_eq!(
            turn(std::slice::from_ref(&note), "error_during_execution"),
            "Claude Code stopped before finishing this turn."
        );
        assert_eq!(
            turn(&[note, "Error: aborted".into()], "error_during_execution"),
            "Error: aborted"
        );
    }

    #[test]
    fn a_crash_is_told_by_the_last_error_on_stderr() {
        for (stderr, want) in [
            (
                "",
                "Claude Code exited with code 1 before finishing this turn.",
            ),
            (
                "Warning: skipped\n\n",
                "Claude Code exited with code 1 before finishing this turn.",
            ),
            ("one\ntwo\n\n", "Claude Code exited with code 1: two"),
            (
                "error: unknown option '--x'\n(Did you mean --y?)\n",
                "Claude Code exited with code 1: error: unknown option '--x' (Did you mean --y?)",
            ),
            (
                "cli.js:1\n  throw new Error(m)\n  ^\n\nError: No space left\n    at write (a)\n\nNode.js v22\n",
                "Claude Code exited with code 1: Error: No space left",
            ),
            (
                "Args: \"claude\" \"error\"\n\npanic(main thread): Segmentation fault\noh no: it has crashed.\n\nPlease report it:\nhttps://example.invalid\n",
                "Claude Code exited with code 1: panic(main thread): Segmentation fault oh no: it has crashed.",
            ),
            (
                "error 1\nerror 2\nerror 3\nerror 4\nerror 5\n",
                "Claude Code exited with code 1: error 2 error 3 error 4 error 5",
            ),
        ] {
            assert_eq!(exited(Some(1), None, stderr), want);
        }
        assert_eq!(
            exited(None, Some(6), "Error: x"),
            "Claude Code was stopped by signal 6: Error: x"
        );
        assert_eq!(
            exited(None, None, ""),
            "Claude Code was stopped before finishing this turn."
        );
        assert_eq!(exited(Some(0), None, "Bye"), "Claude Code exited: Bye");
        assert_eq!(
            exited(Some(1), None, "Not logged in · Please run /login"),
            cli::login_error()
        );
    }
}
