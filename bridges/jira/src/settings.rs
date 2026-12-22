//! The settings form (SPEC §14) and the checks on what the person sets.

use std::net::IpAddr;
use std::ops::RangeInclusive;

use armageddon_bridge::sdk::Settings;
use armageddon_proto::Secret;
use armageddon_proto::error::Problem;
use reqwest::Url;
use serde_json::{Map, Value, json};

pub const SITE: &str = "site";
pub const EMAIL: &str = "email";
pub const TOKEN: &str = "api_token";
pub const PROJECTS: &str = "projects";
pub const INTERVAL: &str = "interval_minutes";
pub const BUDGET: &str = "request_budget_per_min";

const DEFAULT_INTERVAL: u32 = 5;
const DEFAULT_BUDGET: u32 = 240;
const INTERVALS: RangeInclusive<u32> = 1..=60;
const BUDGETS: RangeInclusive<u32> = 1..=1200;
const MAX_PROJECT_KEY: usize = 32;
const MAX_EMAIL: usize = 254;
const CLOUD_DOMAIN: &str = ".atlassian.net";
const SITE_EXAMPLE: &str = "https://example.atlassian.net";

pub fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "site": {
                "type": "string",
                "format": "uri",
                "title": "Jira site",
                "examples": [SITE_EXAMPLE],
                "x-order": 1
            },
            "email": {
                "type": "string",
                "title": "Your email",
                "description": "The email of your Atlassian account",
                "examples": ["you@example.com"],
                "x-order": 2
            },
            "api_token": {
                "type": "string",
                "format": "secret",
                "title": "API token",
                "description": "An Atlassian API token: read:jira-work and read:jira-user to watch, write:jira-work to also comment, move and assign",
                "x-order": 3
            },
            "projects": {
                "type": "array",
                "items": {"type": "string"},
                "uniqueItems": true,
                "title": "Projects to watch",
                "description": "Optional project keys, e.g. PAY. Your issues and the issues you watch are watched in every project",
                "x-order": 4
            },
            "interval_minutes": {
                "type": "integer",
                "minimum": INTERVALS.start(),
                "maximum": INTERVALS.end(),
                "default": DEFAULT_INTERVAL,
                "title": "Scan every",
                "x-unit": "minutes",
                "x-order": 5
            },
            "request_budget_per_min": {
                "type": "integer",
                "minimum": BUDGETS.start(),
                "maximum": BUDGETS.end(),
                "default": DEFAULT_BUDGET,
                "title": "Request budget",
                "x-unit": "per minute",
                "x-order": 6
            }
        }
    })
}

/// The settings the bridge works with, once they are complete and valid.
#[derive(Clone, Debug)]
pub struct Config {
    pub site: Url,
    pub email: String,
    pub token: Secret,
    pub projects: Vec<String>,
    pub interval_minutes: u32,
    pub budget_per_min: u32,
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
        let (Some(site), Some(email), Some(token)) =
            (checked.site, checked.email, settings.secret(TOKEN))
        else {
            return Read::Incomplete("Set the Jira site, your email and an API token".to_owned());
        };
        Read::Ready(Config {
            site,
            email,
            token: token.clone(),
            projects: checked.projects,
            interval_minutes: checked.interval_minutes,
            budget_per_min: checked.budget_per_min,
        })
    }
}

/// Each problem in `values`, at its path. The SDK does not check the schema.
pub fn validate(values: &Map<String, Value>) -> Vec<Problem> {
    check(values).problems
}

struct Checked {
    site: Option<Url>,
    email: Option<String>,
    projects: Vec<String>,
    interval_minutes: u32,
    budget_per_min: u32,
    problems: Vec<Problem>,
}

fn check(values: &Map<String, Value>) -> Checked {
    let mut problems = Vec::new();
    let site = text(values, SITE, parse_site, &mut problems);
    let email = text(values, EMAIL, parse_email, &mut problems);
    let projects = projects(values, &mut problems);
    let interval_minutes = number(values, INTERVAL, INTERVALS, DEFAULT_INTERVAL, &mut problems);
    let budget_per_min = number(values, BUDGET, BUDGETS, DEFAULT_BUDGET, &mut problems);
    Checked {
        site,
        email,
        projects,
        interval_minutes,
        budget_per_min,
        problems,
    }
}

/// An optional text field: absent or blank is `None`, a bad value a problem.
fn text<T>(
    values: &Map<String, Value>,
    name: &str,
    parse: fn(&str) -> Result<T, String>,
    problems: &mut Vec<Problem>,
) -> Option<T> {
    match values.get(name) {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) if text.trim().is_empty() => None,
        Some(Value::String(text)) => match parse(text.trim()) {
            Ok(value) => Some(value),
            Err(why) => {
                problems.push(Problem::new(name, why));
                None
            }
        },
        Some(_) => {
            problems.push(Problem::new(name, "must be a text"));
            None
        }
    }
}

fn parse_site(text: &str) -> Result<Url, String> {
    let url = Url::parse(text).map_err(|e| format!("not a URL: {e}"))?;
    match url.scheme() {
        "https" => {}
        // Plain http only for a test server on this machine.
        "http" if is_loopback(&url) => {}
        _ => return Err("must start with https://".to_owned()),
    }
    let Some(host) = url.host_str() else {
        return Err("must name a host".to_owned());
    };
    if !url.username().is_empty() || url.password().is_some() {
        return Err("must not hold a user name or a password".to_owned());
    }
    // The email and the token go only to Atlassian.
    if !is_loopback(&url) && (!is_cloud_host(host) || url.port().is_some()) {
        return Err(format!("must be a Jira Cloud site, e.g. {SITE_EXAMPLE}"));
    }
    if url.path() != "/" || url.query().is_some() || url.fragment().is_some() {
        return Err(format!("must be the site alone, e.g. {SITE_EXAMPLE}"));
    }
    Ok(url)
}

fn is_cloud_host(host: &str) -> bool {
    host.strip_suffix(CLOUD_DOMAIN).is_some_and(|name| {
        !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

fn is_loopback(url: &Url) -> bool {
    match url.host_str() {
        Some("localhost") => true,
        Some(host) => host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback()),
        None => false,
    }
}

fn parse_email(text: &str) -> Result<String, String> {
    let good = text.len() <= MAX_EMAIL
        && text.split_once('@').is_some_and(|(user, domain)| {
            !user.is_empty() && !domain.is_empty() && !domain.contains('@')
        })
        // Basic auth ends the user name at the first ':'.
        && !text.contains(':')
        && !text.chars().any(|c| c.is_whitespace() || c.is_control());
    if good {
        Ok(text.to_owned())
    } else {
        Err("must be an email address, e.g. you@example.com".to_owned())
    }
}

fn projects(values: &Map<String, Value>, problems: &mut Vec<Problem>) -> Vec<String> {
    let items = match values.get(PROJECTS) {
        None | Some(Value::Null) => return Vec::new(),
        Some(Value::Array(items)) => items,
        Some(_) => {
            problems.push(Problem::new(PROJECTS, "must be a list of project keys"));
            return Vec::new();
        }
    };
    let mut projects: Vec<String> = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let at = format!("{PROJECTS}[{i}]");
        // Jira's keys are upper case, and JQL takes either case.
        let key = item.as_str().map(|k| k.trim().to_ascii_uppercase());
        match key {
            Some(key) if !is_project_key(&key) => {
                problems.push(Problem::new(at, "must be a project key, e.g. PAY"));
            }
            Some(key) if projects.contains(&key) => {
                problems.push(Problem::new(at, "is in the list twice"));
            }
            Some(key) => projects.push(key),
            None => problems.push(Problem::new(at, "must be a text")),
        }
    }
    projects
}

/// A key goes into JQL and into refs, so it is only `[A-Z][A-Z0-9_]+`.
pub fn is_project_key(key: &str) -> bool {
    let mut bytes = key.bytes();
    key.len() >= 2
        && key.len() <= MAX_PROJECT_KEY
        && bytes.next().is_some_and(|b| b.is_ascii_uppercase())
        && bytes.all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

fn number(
    values: &Map<String, Value>,
    name: &str,
    range: RangeInclusive<u32>,
    default: u32,
    problems: &mut Vec<Problem>,
) -> u32 {
    let Some(value) = values.get(name).filter(|v| !v.is_null()) else {
        return default;
    };
    let number = value
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .filter(|n| range.contains(n));
    number.unwrap_or_else(|| {
        problems.push(Problem::new(
            name,
            format!(
                "must be a whole number from {} to {}",
                range.start(),
                range.end()
            ),
        ));
        default
    })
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
    fn empty_settings_are_valid() {
        assert!(paths(json!({})).is_empty());
        assert!(paths(json!({"site": "", "email": " ", "projects": null})).is_empty());
    }

    #[test]
    fn good_settings_are_valid() {
        let good = json!({
            "site": "https://example.atlassian.net/",
            "email": " zed@example.com ",
            "projects": ["PAY", "chk", "OPS_2"],
            "interval_minutes": 10,
            "request_budget_per_min": 300
        });
        assert!(paths(good.clone()).is_empty());
        let checked = check(&values(good));
        assert_eq!(
            checked.site.unwrap().as_str(),
            "https://example.atlassian.net/"
        );
        assert_eq!(checked.email.as_deref(), Some("zed@example.com"));
        assert_eq!(checked.projects, ["PAY", "CHK", "OPS_2"]);
        assert_eq!(checked.interval_minutes, 10);
        assert_eq!(checked.budget_per_min, 300);
    }

    #[test]
    fn the_site_must_be_a_jira_cloud_site_except_on_loopback() {
        for bad in [
            "http://example.atlassian.net",
            "ftp://example.atlassian.net",
            "example.atlassian.net",
            "https://jira.example.com",
            "https://atlassian.net",
            "https://.atlassian.net",
            "https://example.atlassian.net.example.com",
            "https://example.atlassian.net:8443",
            "https://user:pass@example.atlassian.net",
            "https://example.atlassian.net/browse/PAY-42",
            "https://example.atlassian.net/?a=b",
            "https://example.atlassian.net/#top",
        ] {
            assert_eq!(paths(json!({"site": bad})), ["site"], "{bad}");
        }
        for good in [
            "https://example.atlassian.net",
            "HTTPS://Example-2.Atlassian.NET/",
            "http://127.0.0.1:8080",
            "http://localhost:8080",
            "http://[::1]:8080",
        ] {
            assert!(paths(json!({"site": good})).is_empty(), "{good}");
        }
    }

    #[test]
    fn the_email_must_be_one_address() {
        for bad in [
            "zed",
            "@example.com",
            "zed@",
            "zed@a@b",
            "zed:x@example.com",
            "zed @example.com",
        ] {
            assert_eq!(paths(json!({"email": bad})), ["email"], "{bad}");
        }
    }

    #[test]
    fn wrong_types_are_problems_at_their_paths() {
        let bad = json!({
            "site": 12345,
            "email": ["zed@example.com"],
            "projects": "PAY",
            "interval_minutes": "five",
            "request_budget_per_min": 1.5
        });
        assert_eq!(
            paths(bad),
            [
                "site",
                "email",
                "projects",
                "interval_minutes",
                "request_budget_per_min"
            ]
        );
    }

    #[test]
    fn numbers_out_of_range_are_problems() {
        assert_eq!(check(&values(json!({}))).budget_per_min, 240);
        assert!(paths(json!({"request_budget_per_min": 1200})).is_empty());
        assert_eq!(
            paths(json!({"interval_minutes": 0, "request_budget_per_min": 1201})),
            ["interval_minutes", "request_budget_per_min"]
        );
    }

    #[test]
    fn bad_and_repeated_projects_are_problems() {
        let bad = json!({"projects": ["PAY", "P", "pay", "PAY-1", "2PAY", "P\"Y", 7]});
        assert_eq!(
            paths(bad),
            [
                "projects[1]",
                "projects[2]",
                "projects[3]",
                "projects[4]",
                "projects[5]",
                "projects[6]"
            ]
        );
    }
}
