//! The settings form (SPEC §14) and the checks on what the person sets.

use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};

use armageddon_bridge::sdk::Settings;
use armageddon_proto::error::Problem;
use serde_json::{Map, Value, json};

pub const CHANNELS: &str = "channels";
pub const WATCH_DMS: &str = "watch_dms";
pub const WATCH_MENTIONS: &str = "watch_mentions";
pub const INTERVAL: &str = "interval_minutes";
pub const CLAUDE_PATH: &str = "claude_path";

const DEFAULT_INTERVAL: u32 = 2;
const INTERVALS: RangeInclusive<u32> = 1..=60;
const MAX_CHANNELS: usize = 50;
const MAX_PATH: usize = 1024;

pub fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "channels": {
                "type": "array",
                "items": {"type": "string"},
                "uniqueItems": true,
                "maxItems": MAX_CHANNELS,
                "title": "Channels to watch",
                "description": "Channel ids, e.g. C06NKSERR6V (in Slack: channel details, at the bottom)",
                "x-order": 1
            },
            "watch_dms": {
                "type": "boolean",
                "default": false,
                "title": "Watch my direct messages",
                "x-order": 2
            },
            "watch_mentions": {
                "type": "boolean",
                "default": false,
                "title": "Watch my mentions",
                "x-order": 3
            },
            "interval_minutes": {
                "type": "integer",
                "minimum": INTERVALS.start(),
                "maximum": INTERVALS.end(),
                "default": DEFAULT_INTERVAL,
                "title": "Scan every",
                "x-unit": "minutes",
                "x-order": 4
            },
            "claude_path": {
                "type": "string",
                "title": "Claude Code path",
                "description": "Optional. The bridge looks in PATH, ~/.local/bin, /opt/homebrew/bin and /usr/local/bin",
                "examples": ["/Users/you/.local/bin/claude"],
                "x-order": 5
            }
        }
    })
}

/// The settings the bridge works with, once they are complete and valid.
#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub channels: Vec<String>,
    pub watch_dms: bool,
    pub watch_mentions: bool,
    pub interval_minutes: u32,
    pub claude_path: Option<PathBuf>,
}

#[derive(Debug)]
pub enum Read {
    Ready(Config),
    /// What the person must set first.
    Incomplete(String),
}

impl Config {
    pub fn read(settings: &Settings) -> Read {
        let checked = check(settings.values());
        if let Some(problem) = checked.problems.first() {
            return Read::Incomplete(format!("{}: {}", problem.path, problem.message));
        }
        let config = checked.config;
        if config.channels.is_empty() && !config.watch_dms && !config.watch_mentions {
            return Read::Incomplete(
                "Choose what to watch: channels, your DMs or your mentions".to_owned(),
            );
        }
        Read::Ready(config)
    }
}

/// Each problem in `values`, at its path. The SDK does not check the schema.
pub fn validate(values: &Map<String, Value>) -> Vec<Problem> {
    check(values).problems
}

struct Checked {
    config: Config,
    problems: Vec<Problem>,
}

fn check(values: &Map<String, Value>) -> Checked {
    let mut problems = Vec::new();
    let channels = channels(values, &mut problems);
    let watch_dms = switch(values, WATCH_DMS, &mut problems);
    let watch_mentions = switch(values, WATCH_MENTIONS, &mut problems);
    let interval_minutes = whole(values, INTERVAL, &mut problems);
    let claude_path = claude_path(values, &mut problems);
    Checked {
        config: Config {
            channels,
            watch_dms,
            watch_mentions,
            interval_minutes,
            claude_path,
        },
        problems,
    }
}

fn given<'a>(values: &'a Map<String, Value>, name: &str) -> Option<&'a Value> {
    values.get(name).filter(|v| !v.is_null())
}

fn channels(values: &Map<String, Value>, problems: &mut Vec<Problem>) -> Vec<String> {
    let items = match given(values, CHANNELS) {
        None => return Vec::new(),
        Some(Value::Array(items)) => items,
        Some(_) => {
            problems.push(Problem::new(CHANNELS, "must be a list of channel ids"));
            return Vec::new();
        }
    };
    if items.len() > MAX_CHANNELS {
        problems.push(Problem::new(
            CHANNELS,
            format!("must hold at most {MAX_CHANNELS} channels"),
        ));
        return Vec::new();
    }
    let mut channels: Vec<String> = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let at = format!("{CHANNELS}[{i}]");
        match item.as_str().map(str::trim) {
            Some(id) if !is_channel_id(id) => {
                problems.push(Problem::new(at, "must be a channel id, e.g. C06NKSERR6V"))
            }
            Some(id) if channels.iter().any(|c| c == id) => {
                problems.push(Problem::new(at, "is in the list twice"));
            }
            Some(id) => channels.push(id.to_owned()),
            None => problems.push(Problem::new(at, "must be a text")),
        }
    }
    channels
}

/// A public or private channel id. A DM has a D id, and the DM switch covers it.
pub fn is_channel_id(id: &str) -> bool {
    let mut bytes = id.bytes();
    matches!(bytes.next(), Some(b'C' | b'G'))
        && (9..=20).contains(&id.len())
        && bytes.all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

fn switch(values: &Map<String, Value>, name: &str, problems: &mut Vec<Problem>) -> bool {
    match given(values, name) {
        None => false,
        Some(Value::Bool(on)) => *on,
        Some(_) => {
            problems.push(Problem::new(name, "must be true or false"));
            false
        }
    }
}

fn whole(values: &Map<String, Value>, name: &str, problems: &mut Vec<Problem>) -> u32 {
    let Some(value) = given(values, name) else {
        return DEFAULT_INTERVAL;
    };
    let number = value
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .filter(|n| INTERVALS.contains(n));
    number.unwrap_or_else(|| {
        problems.push(Problem::new(
            name,
            format!(
                "must be a whole number from {} to {}",
                INTERVALS.start(),
                INTERVALS.end()
            ),
        ));
        DEFAULT_INTERVAL
    })
}

fn claude_path(values: &Map<String, Value>, problems: &mut Vec<Problem>) -> Option<PathBuf> {
    match given(values, CLAUDE_PATH) {
        None => None,
        Some(Value::String(text)) if text.trim().is_empty() => None,
        Some(Value::String(text)) => {
            let path = Path::new(text.trim());
            if text.len() > MAX_PATH || text.contains('\0') || !path.is_absolute() {
                problems.push(Problem::new(
                    CLAUDE_PATH,
                    "must be an absolute path, e.g. /Users/you/.local/bin/claude",
                ));
                return None;
            }
            Some(path.to_owned())
        }
        Some(_) => {
            problems.push(Problem::new(CLAUDE_PATH, "must be a text"));
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap()
    }

    fn paths(value: Value) -> Vec<String> {
        validate(&values(value))
            .into_iter()
            .map(|p| p.path)
            .collect()
    }

    #[test]
    fn empty_settings_are_valid_and_watch_nothing() {
        assert!(paths(json!({})).is_empty());
        assert!(paths(json!({"channels": null, "claude_path": " "})).is_empty());
        let config = check(&values(json!({}))).config;
        assert!(config.channels.is_empty() && !config.watch_dms && !config.watch_mentions);
        assert_eq!(config.interval_minutes, 2);
        assert_eq!(config.claude_path, None);
    }

    #[test]
    fn good_settings_are_valid() {
        let good = json!({
            "channels": ["C06NKSERR6V", " G0123456789 "],
            "watch_dms": true,
            "watch_mentions": false,
            "interval_minutes": 5,
            "claude_path": "/opt/homebrew/bin/claude"
        });
        assert!(paths(good.clone()).is_empty());
        let config = check(&values(good)).config;
        assert_eq!(config.channels, ["C06NKSERR6V", "G0123456789"]);
        assert!(config.watch_dms && !config.watch_mentions);
        assert_eq!(config.interval_minutes, 5);
        assert_eq!(
            config.claude_path,
            Some(PathBuf::from("/opt/homebrew/bin/claude"))
        );
    }

    #[test]
    fn wrong_types_are_problems_at_their_paths() {
        let bad = json!({
            "channels": "C06NKSERR6V",
            "watch_dms": "yes",
            "watch_mentions": 1,
            "interval_minutes": "five",
            "claude_path": true
        });
        assert_eq!(
            paths(bad),
            [
                "channels",
                "watch_dms",
                "watch_mentions",
                "interval_minutes",
                "claude_path"
            ]
        );
    }

    #[test]
    fn values_out_of_range_are_problems() {
        let bad = json!({"interval_minutes": 0, "claude_path": "bin/claude"});
        assert_eq!(paths(bad), ["interval_minutes", "claude_path"]);
    }

    #[test]
    fn bad_and_repeated_channels_are_problems() {
        let bad = json!({"channels": [
            "C06NKSERR6V", "c06nkserr6v", "C06NKSERR6V", "D06NKSERR6V", "#general", "C1", 7
        ]});
        assert_eq!(
            paths(bad),
            [
                "channels[1]",
                "channels[2]",
                "channels[3]",
                "channels[4]",
                "channels[5]",
                "channels[6]"
            ]
        );
    }

    #[test]
    fn too_many_channels_are_one_problem() {
        let many: Vec<String> = (0..=MAX_CHANNELS).map(|i| format!("C{i:010}")).collect();
        assert_eq!(paths(json!({"channels": many})), [CHANNELS]);
    }

    #[test]
    fn the_old_model_and_budget_settings_are_ignored() {
        let old = json!({"model": "claude-haiku-5-5", "budget_per_run_usd": 0.05});
        assert!(paths(old).is_empty());
        let schema = schema();
        assert_eq!(schema["properties"].get("model"), None);
        assert_eq!(schema["properties"].get("budget_per_run_usd"), None);
    }
}
