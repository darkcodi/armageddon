//! `armctl bridges`: the bridges, a line each.

use std::process::ExitCode;

use armageddon_proto::local_api::CallFailure;
use serde_json::Value;

use crate::client::{Failure, Target, one_line, print_json, when};

#[derive(Debug, clap::Args)]
pub struct Args {
    #[command(flatten)]
    target: Target,
}

pub fn run(args: Args, before: &Target) -> ExitCode {
    let target = args.target.clone().or(before);
    match list(&target) {
        Ok(()) => ExitCode::SUCCESS,
        Err(failure) => failure.report(),
    }
}

fn list(target: &Target) -> Result<(), Failure> {
    let raw = target.connect()?.bridges()?;
    if target.json {
        print_json(&raw);
        return Ok(());
    }
    let bridges = raw["bridges"].as_array().cloned().unwrap_or_default();
    if bridges.is_empty() {
        outln!("no bridges");
    }
    for bridge in &bridges {
        outln!("{}", line(bridge));
    }
    Ok(())
}

/// Id, state, name, why when the status says (on one line of at most 100 characters), its
/// scopes when any are stale or broken, and when it was last heard from, to the second.
fn line(b: &Value) -> String {
    let text = |v: &Value| v.as_str().unwrap_or("?").to_owned();
    let mut line = format!(
        "{:<20} {:<15} {}",
        text(&b["id"]),
        text(&b["status"]["state"]).replace('_', " "),
        text(&b["name"])
    );
    if let Some(message) = why(&b["status"]).map(|m| one_line(&m, 100))
        && !message.is_empty()
    {
        line.push_str(": ");
        line.push_str(&message);
    }
    let c = &b["coverage"];
    let (stale, broken) = (
        c["stale"].as_u64().unwrap_or(0),
        c["broken"].as_u64().unwrap_or(0),
    );
    if stale + broken > 0 {
        let fresh = c["fresh"].as_u64().unwrap_or(0);
        line.push_str(&format!(
            "  ({fresh} fresh, {stale} stale, {broken} broken)"
        ));
    }
    match &b["last_seen_at"] {
        Value::Null => line.push_str("  never heard"),
        at => {
            line.push_str("  last heard ");
            line.push_str(&when(at));
        }
    }
    line
}

/// The bridge's message, the failed check, a refused hello or the keyring.
/// A future failure tag is arbitrary text. Never copy it to the terminal.
fn why(status: &Value) -> Option<String> {
    if let Some(message) = status["message"].as_str() {
        return Some(message.to_owned());
    }
    if !status["failure"].is_null() {
        return Some(
            serde_json::from_value::<CallFailure>(status["failure"].clone())
                .map_or_else(|_| "health check failed".to_owned(), CallFailure::words),
        );
    }
    if let Some(problem) = status["hello_refused"]["problems"].get(0) {
        let path = problem["path"].as_str().unwrap_or_default();
        let message = problem["message"].as_str().unwrap_or_default();
        return Some(match path {
            "" => format!("hello refused: {message}"),
            path => format!("hello refused: {path}: {message}"),
        });
    }
    let words = match status["keyring"].as_str()? {
        "absent" => "there is no keyring",
        "no_answer" => "the keyring didn't answer",
        "refused" => "the keyring refused",
        "unreadable" => "the keyring's item doesn't read back",
        "failed" => "the keyring failed",
        other => return Some(format!("the keyring: {other}")),
    };
    Some(words.to_owned())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn a_line_shows_coverage_only_when_something_is_behind() {
        let mut b = json!({"id": "slack", "name": "Slack", "status": {"state": "needs_settings"},
                           "coverage": {"fresh": 4, "stale": 0, "broken": 0, "archived": 0}});
        assert_eq!(
            super::line(&b),
            format!(
                "{:<20} {:<15} Slack  never heard",
                "slack", "needs settings"
            )
        );
        b["coverage"]["stale"] = json!(1);
        assert!(super::line(&b).ends_with("(4 fresh, 1 stale, 0 broken)  never heard"));
    }

    #[test]
    fn a_status_s_message_follows_the_name_on_one_line() {
        let mut b = json!({"id": "gitlab", "name": "GitLab",
                           "status": {"state": "degraded", "message": "Rate-limited"},
                           "coverage": {"fresh": 2, "stale": 0, "broken": 0, "archived": 0}});
        assert_eq!(
            super::line(&b),
            format!(
                "{:<20} {:<15} GitLab: Rate-limited  never heard",
                "gitlab", "degraded"
            )
        );
        b["status"]["message"] = json!(format!("two\nlines\x1b[31m {}", "x".repeat(200)));
        let line = super::line(&b);
        let message = line
            .split_once("GitLab: ")
            .unwrap()
            .1
            .strip_suffix("  never heard")
            .unwrap();
        assert!(message.starts_with("two lines"), "{line}");
        assert!(!message.chars().any(char::is_control), "{line:?}");
        assert_eq!(message.chars().count(), 100, "{line}");
    }

    #[test]
    fn a_refused_hello_or_the_keyring_says_why_after_the_name() {
        let coverage = json!({"fresh": 0, "stale": 0, "broken": 0, "archived": 0});
        let mut b = json!({"id": "jira", "name": "Jira", "coverage": coverage,
                           "status": {"state": "exited", "since": "2026-12-16T10:00:00Z",
                                      "hello_refused": {"at": "2026-12-16T09:59:59Z",
                                          "problems": [
                                              {"path": "scopes[1].id", "message": "dms is\ndeclared twice"},
                                              {"path": "base_url", "message": "elsewhere"}]}}});
        assert_eq!(
            super::line(&b),
            format!(
                "{:<20} {:<15} Jira: hello refused: scopes[1].id: dms is declared twice  never heard",
                "jira", "exited"
            )
        );
        b["status"]["hello_refused"]["problems"] =
            json!([{"path": "", "message": "not JSON at line 1"}]);
        assert!(super::line(&b).ends_with("Jira: hello refused: not JSON at line 1  never heard"));

        b["status"] = json!({"state": "blocked", "since": "2026-12-16T10:00:00Z",
                             "reason": "keyring_unavailable", "keyring": "absent"});
        assert_eq!(
            super::line(&b),
            format!(
                "{:<20} {:<15} Jira: there is no keyring  never heard",
                "jira", "blocked"
            )
        );
        for (keyring, words) in [
            ("no_answer", "the keyring didn't answer"),
            ("refused", "the keyring refused"),
            ("unreadable", "the keyring's item doesn't read back"),
            ("failed", "the keyring failed"),
            ("newer", "the keyring: newer"),
        ] {
            b["status"]["keyring"] = json!(keyring);
            assert!(
                super::line(&b).ends_with(&format!("Jira: {words}  never heard")),
                "{keyring}"
            );
        }
        // A token missing says nothing more than its state.
        b["status"] = json!({"state": "blocked", "since": "2026-12-16T10:00:00Z",
                             "reason": "token_missing"});
        assert_eq!(
            super::line(&b),
            format!("{:<20} {:<15} Jira  never heard", "jira", "blocked")
        );
    }

    #[test]
    fn a_line_ends_with_when_it_was_last_heard_from_to_the_second() {
        let mut b = json!({"id": "hook", "name": "Hook", "status": {"state": "ok"},
                           "coverage": {"fresh": 1, "stale": 0, "broken": 0, "archived": 0},
                           "last_seen_at": "2026-12-16T10:33:36.418204Z"});
        assert_eq!(
            super::line(&b),
            format!(
                "{:<20} {:<15} Hook  last heard 2026-12-16T10:33:36Z",
                "hook", "ok"
            )
        );
        b["last_seen_at"] = json!(null);
        assert!(super::line(&b).ends_with("Hook  never heard"));
    }

    #[test]
    fn an_unreachable_bridge_says_why_after_the_name() {
        let mut b = json!({"id": "hook", "name": "Hook",
                       "status": {"state": "unreachable", "since": "2026-12-16T10:00:00Z",
                                  "failures": 3},
                       "coverage": {"fresh": 1, "stale": 0, "broken": 0, "archived": 0}});
        let prefix = format!("{:<20} {:<15} Hook", "hook", "unreachable");
        assert_eq!(super::line(&b), format!("{prefix}  never heard"));
        for (failure, words) in [
            (json!({"kind":"unauthorized"}), "it refused the token"),
            (json!({"kind":"status","status":503}), "it answered 503"),
            (json!({"kind":"connect"}), "nothing answers on its port"),
            (json!({"kind":"timeout"}), "it didn't answer in time"),
            (json!({"kind":"network"}), "the connection broke"),
            (json!({"kind":"malformed"}), "its answer wasn't valid"),
            (json!({"kind":"too_large"}), "its answer was too large"),
            (
                json!({"kind":"future\n\x1b[31m\u{202e}armb_private"}),
                "health check failed",
            ),
        ] {
            b["status"]["failure"] = failure;
            assert_eq!(super::line(&b), format!("{prefix}: {words}  never heard"));
        }
    }
}
