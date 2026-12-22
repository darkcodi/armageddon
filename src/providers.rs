//! Offline demo capabilities and comparison of historical delivery metadata.
//! All live provider operations run in the managed bridges.
use crate::domain::{Connection, Delivery, Source, Time};
use armageddon_proto::{SettingsGet, SettingsPut, error::Problem};
use serde_json::{Map, Value};

pub(crate) const SLACK_MCP: &str = "https://mcp.slack.com";
pub(crate) const RECONNECT: &str =
    "Disconnect this token bridge and add Slack again through Claude Code.";

pub fn capabilities(source: Source) -> (Vec<String>, Vec<String>) {
    let tickets = &["ticket.comment", "ticket.transition", "ticket.assign"];
    let (actions, reads): (&[&str], &[&str]) = match source {
        Source::GitLab => (
            &["change.comment", "change.approve"],
            &["object", "thread", "change.diff", "pipeline", "search"],
        ),
        Source::Slack => (
            &["message.reply", "message.send", "message.react"],
            &["thread", "search"],
        ),
        Source::Jira | Source::Sentry => (tickets, &["object", "thread", "search"]),
        Source::Splunk => (&[], &["object", "thread", "search", "x.splunk.query"]),
        Source::Protocol | Source::Archived => (&[], &[]),
    };
    let owned = |a: &[&str]| a.iter().map(|s| s.to_string()).collect();
    (owned(actions), owned(reads))
}

// Only preflight checks can produce this outcome. A failed write with
// an uncertain receipt must keep its unconfirmed status.
pub const OUTDATED: &str = "Outdated · ";
pub fn outdated(why: &str) -> String {
    format!("{OUTDATED}{why}")
}

fn s<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or_default()
}
/// A channel (C), a private group (G) or a DM (D).
pub(crate) fn is_conversation_id(id: &str) -> bool {
    let mut bytes = id.bytes();
    matches!(bytes.next(), Some(b'C' | b'G' | b'D'))
        && (9..=20).contains(&id.len())
        && bytes.all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

// Slack message ids are decimal seconds. Never round two replies in the
// same second together, or compare the numeric part lexicographically.
fn instant(ts: &str) -> Option<(Time, u32)> {
    let (seconds, fraction) = ts.split_once('.')?;
    if fraction.len() > 9 || !fraction.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((
        seconds.parse().ok()?,
        fraction.parse::<u32>().ok()? * 10u32.pow(9 - fraction.len() as u32),
    ))
}

fn activity(state: &Value) -> Option<(Time, u32)> {
    let ts = instant(s(state, "ts"))?;
    Some(if state["edit"].is_null() {
        ts
    } else {
        ts.max(instant(s(state, "edit"))?)
    })
}

pub(crate) fn slack_changed(
    base: &Delivery,
    incoming: &Delivery,
    thread: bool,
) -> Option<&'static str> {
    let a = &base.target;
    let b = &incoming.target;
    let before = &a["state"];
    let after = &b["state"];
    let anchor = activity(before)?;
    if a["ts"] == b["ts"]
        && (activity(after)? > anchor
            || (before["content"].is_string() && before["content"] != after["content"]))
    {
        return Some("The Slack message was edited");
    }
    if thread {
        if activity(after)? > anchor {
            return Some(if b["own"] == true {
                "You already replied in Slack"
            } else {
                "The Slack thread changed"
            });
        }
        let last = instant(s(after, "last"));
        if last > Some(anchor) && last > instant(s(before, "last")) {
            return Some("The Slack thread has a new reply");
        }
    }
    None
}

// Use the same contracts as the child processes for initial setup and edits.

pub fn token_field(source: Source) -> &'static str {
    if source == Source::Jira {
        "api_token"
    } else {
        "token"
    }
}

pub fn schema(source: Source) -> Result<Value, String> {
    Ok(match source {
        Source::GitLab => gitlab_bridge::settings::schema(),
        Source::Slack => slack_bridge::settings::schema(),
        Source::Jira => jira_bridge::settings::schema(),
        Source::Sentry => sentry_bridge::settings::schema(),
        Source::Splunk => splunk_bridge::settings::schema(),
        _ => return Err("Unsupported built-in bridge".into()),
    })
}

pub fn values(settings: &SettingsPut) -> Map<String, Value> {
    settings
        .values
        .iter()
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect()
}

pub fn problems(source: Source, values: &Map<String, Value>) -> Vec<Problem> {
    match source {
        Source::GitLab => gitlab_bridge::settings::validate(values),
        Source::Slack => slack_bridge::settings::validate(values),
        Source::Jira => jira_bridge::settings::validate(values),
        Source::Sentry => sentry_bridge::settings::validate(values),
        Source::Splunk => splunk_bridge::settings::validate(values),
        _ => vec![Problem::new("", "Unknown provider")],
    }
}

pub fn validate(source: Source, values: &Map<String, Value>) -> Result<(), String> {
    let missing = |k: &str| {
        values
            .get(k)
            .and_then(Value::as_str)
            .is_none_or(|s| s.trim().is_empty())
    };
    let empty = |k: &str| {
        values
            .get(k)
            .and_then(Value::as_array)
            .is_none_or(Vec::is_empty)
    };
    match source {
        Source::Slack => {
            if values.get("watch_mentions") != Some(&Value::Bool(true))
                && values.get("watch_dms") != Some(&Value::Bool(true))
                && empty("channels")
            {
                return Err("Choose mentions, direct messages or a Slack channel.".into());
            }
        }
        Source::Jira if missing("site") || missing("email") => {
            return Err("Enter your Jira site and email.".into());
        }
        Source::Sentry if missing("organization") => {
            return Err("Enter the organization slug.".into());
        }
        Source::Splunk if empty("queries") && empty("alert_owners") => {
            return Err("Add a search or an alert owner.".into());
        }
        Source::GitLab | Source::Sentry | Source::Splunk if missing("base_url") => {
            return Err("Enter a workspace address.".into());
        }
        _ => {}
    }
    if let Some(problem) = problems(source, values).first() {
        return Err(format!(
            "{} {}",
            problem.path.replace('_', " "),
            problem.message
        ));
    }
    Ok(())
}

pub fn sentry_address(address: &str) -> (&str, &str) {
    address
        .trim_end_matches('/')
        .rsplit_once('/')
        .filter(|(base, _)| base.contains("://"))
        .unwrap_or((address, ""))
}

pub fn same_destination(c: &Connection, values: &Map<String, Value>) -> bool {
    let matches = |k: &str, v: &str| values.get(k).and_then(Value::as_str) == Some(v);
    match c.source {
        Source::Jira => matches("site", &c.address) && matches("email", &c.username),
        Source::Sentry => {
            let (base, org) = sentry_address(&c.address);
            matches("base_url", base) && matches("organization", org)
        }
        Source::GitLab | Source::Splunk => matches("base_url", &c.address),
        _ => false,
    }
}

// A blank secret only means "keep the saved token" for the original account.
pub fn validate_edit(source: Source, saved: &SettingsGet, put: &SettingsPut) -> Result<(), String> {
    let values = values(put);
    validate(source, &values)?;
    if !source.needs_token() {
        return Ok(());
    }
    let field = token_field(source);
    if let Some((_, secret)) = put.secrets.iter().find(|(k, _)| k.as_str() == field) {
        return check_token(secret.as_ref());
    }
    let same = |key: &str| {
        saved
            .values
            .iter()
            .find(|(k, _)| k.as_str() == key)
            .map(|(_, v)| v)
            == values.get(key)
    };
    if !saved.secrets_set.iter().any(|k| k.as_str() == field)
        || !["site", "email", "base_url", "organization"]
            .into_iter()
            .all(same)
    {
        return Err("Enter a new token for this account.".into());
    }
    Ok(())
}

pub fn check_token(secret: Option<&armageddon_proto::Secret>) -> Result<(), String> {
    let token = secret.ok_or("Enter a token")?.expose();
    if token.is_empty() || token.len() > 16384 || token.chars().any(char::is_control) {
        return Err("Check the token for extra line breaks".into());
    }
    Ok(())
}
