//! The claude.ai Slack connector: its tools, and the text its tools answer.
//!
//! The connector answers JSON with one text field. The bridge reads only the fields it
//! needs from that text, and drops the rest (emails, phone numbers, titles).

use serde_json::{Value, json};

/// The connector's URL, the only MCP server a run loads.
pub const SERVER_URL: &str = "https://mcp.slack.com/*";

pub const READ_USER_PROFILE: &str = "slack_read_user_profile";
pub const READ_CHANNEL: &str = "slack_read_channel";
pub const READ_THREAD: &str = "slack_read_thread";
pub const SEARCH: &str = "slack_search_public_and_private";
pub const SEND_MESSAGE: &str = "slack_send_message";
pub const ADD_REACTION: &str = "slack_add_reaction";

/// The tools the bridge calls. Its mod refuses every other tool.
pub const TOOLS: [&str; 6] = [
    READ_USER_PROFILE,
    READ_CHANNEL,
    READ_THREAD,
    SEARCH,
    SEND_MESSAGE,
    ADD_REACTION,
];

/// The input that reads my own profile. The concise format leaves out the user ID.
pub fn my_profile() -> Value {
    json!({"response_format": "detailed"})
}

const MAX_NAME: usize = 100;

/// The person the connector acts as.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Profile {
    pub id: String,
    pub username: Option<String>,
    pub real_name: Option<String>,
}

/// Reads the answer of `slack_read_user_profile`.
pub fn parse_profile(text: &str) -> Result<Profile, String> {
    let body = field(text, "result")?;
    let mut id = None;
    let mut username = None;
    let mut real_name = None;
    for line in body.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        match key.trim() {
            "User ID" => id = Some(value.trim().to_owned()),
            "Username" => username = name(value),
            "Real Name" => real_name = name(value),
            _ => {}
        }
    }
    match id {
        Some(id) if is_user_id(&id) => Ok(Profile {
            id,
            username,
            real_name,
        }),
        Some(_) => Err("the profile has a user id of an unknown form".to_owned()),
        None => Err("the profile has no user id".to_owned()),
    }
}

/// The name of a channel, from the header of a `slack_read_channel` answer.
pub fn parse_channel_name(text: &str, channel_id: &str) -> Result<String, String> {
    let body = field(text, "messages")?;
    let header = body.lines().next().unwrap_or_default();
    let parsed = header
        .strip_prefix("Channel: ")
        .and_then(|rest| rest.strip_suffix(')'))
        .and_then(|rest| rest.rsplit_once(" ("));
    match parsed {
        Some((name, id)) if id == channel_id => {
            let name = name.strip_prefix('#').unwrap_or(name);
            Ok(self::name(name).unwrap_or_else(|| channel_id.to_owned()))
        }
        Some(_) => Err("the answer is about another channel".to_owned()),
        None => Err("the answer has no channel header".to_owned()),
    }
}

/// A Slack user id: U, or W on an Enterprise Grid.
/// A channel (C), a private group (G) or a DM (D).
pub fn is_conversation_id(id: &str) -> bool {
    let mut bytes = id.bytes();
    matches!(bytes.next(), Some(b'C' | b'G' | b'D'))
        && (9..=20).contains(&id.len())
        && bytes.all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

pub fn is_user_id(id: &str) -> bool {
    let mut bytes = id.bytes();
    matches!(bytes.next(), Some(b'U' | b'W'))
        && (7..=20).contains(&id.len())
        && bytes.all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

/// One text field of the connector's JSON answer.
fn field(text: &str, name: &str) -> Result<String, String> {
    let value: Value =
        serde_json::from_str(text).map_err(|_| "the answer is not the connector's JSON")?;
    match value.get(name) {
        Some(Value::String(body)) => Ok(body.clone()),
        _ => Err(format!("the answer has no {name} text")),
    }
}

/// A name to show, never an email, and never longer than it needs to be.
fn name(text: &str) -> Option<String> {
    let text = text.trim();
    if text.is_empty() || text.contains('@') {
        return None;
    }
    Some(
        text.chars()
            .filter(|c| !c.is_control())
            .take(MAX_NAME)
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn answer(key: &str, body: &str) -> String {
        json!({ key: body }).to_string()
    }

    #[test]
    fn the_profile_keeps_the_id_and_names_only() {
        let body = "User ID: U07ZZZ0WARD\nUsername: zzz\nDisplay Name: zed\nReal Name: Zed Ward\nTitle: Engineer\nEmail: zed@example.com\nPhone: +1 555\nTimezone: Europe/Lisbon\n";
        let profile = parse_profile(&answer("result", body)).unwrap();
        assert_eq!(
            profile,
            Profile {
                id: "U07ZZZ0WARD".into(),
                username: Some("zzz".into()),
                real_name: Some("Zed Ward".into()),
            }
        );
    }

    #[test]
    fn a_name_that_is_an_email_is_dropped() {
        let body = "User ID: W012345678\nUsername: zed@example.com\nReal Name: \n";
        let profile = parse_profile(&answer("result", body)).unwrap();
        assert_eq!(profile.id, "W012345678");
        assert_eq!(profile.username, None);
        assert_eq!(profile.real_name, None);
    }

    #[test]
    fn a_profile_without_a_good_id_is_an_error() {
        assert!(parse_profile(&answer("result", "Username: zzz\n")).is_err());
        assert!(parse_profile(&answer("result", "User ID: zzz\n")).is_err());
        assert!(parse_profile(&answer("messages", "User ID: U07ZZZ0WARD\n")).is_err());
        assert!(parse_profile("User ID: U07ZZZ0WARD").is_err());
    }

    #[test]
    fn the_channel_name_comes_from_the_header() {
        let text = json!({
            "messages": "Channel: #pay-team (C06NKSERR6V)\n\n",
            "pagination_info": "There are no more messages available.\n"
        })
        .to_string();
        assert_eq!(
            parse_channel_name(&text, "C06NKSERR6V").unwrap(),
            "pay-team"
        );
        assert!(parse_channel_name(&text, "C0OTHER0001").is_err());
        let error = answer("error", "channel_not_found");
        assert!(parse_channel_name(&error, "C06NKSERR6V").is_err());
        let no_header = answer("messages", "=== Message from Zed ===\n");
        assert!(parse_channel_name(&no_header, "C06NKSERR6V").is_err());
    }

    #[test]
    fn user_ids_have_a_known_form() {
        assert!(is_user_id("U07ZZZ0WARD"));
        assert!(is_user_id("W012345678"));
        assert!(!is_user_id("u07zzz0ward"));
        assert!(!is_user_id("C06NKSERR6V"));
        assert!(!is_user_id("U1"));
    }
}
