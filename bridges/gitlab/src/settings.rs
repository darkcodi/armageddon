//! The settings form (SPEC §14) and the checks on what the person sets.

use std::net::IpAddr;
use std::ops::RangeInclusive;

use armageddon_bridge::sdk::Settings;
use armageddon_proto::Secret;
use armageddon_proto::error::Problem;
use reqwest::Url;
use serde_json::{Map, Value, json};

pub const BASE_URL: &str = "base_url";
pub const TOKEN: &str = "token";
pub const PROJECTS: &str = "projects";
pub const INTERVAL: &str = "interval_minutes";
pub const BUDGET: &str = "request_budget_per_min";

const DEFAULT_INTERVAL: u32 = 2;
const DEFAULT_BUDGET: u32 = 300;
const INTERVALS: RangeInclusive<u32> = 1..=60;
const BUDGETS: RangeInclusive<u32> = 1..=1200;
// "project:" and the path must fit in a scope id of 200 bytes.
const MAX_PROJECT_PATH: usize = 192;

pub fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "base_url": {
                "type": "string",
                "format": "uri",
                "title": "GitLab URL",
                "examples": ["https://gitlab.example.com"],
                "x-order": 1
            },
            "token": {
                "type": "string",
                "format": "secret",
                "title": "Token",
                "description": "A personal access token: read_api to watch, api to also comment and approve",
                "x-order": 2
            },
            "projects": {
                "type": "array",
                "items": {"type": "string"},
                "uniqueItems": true,
                "title": "Projects to watch",
                "description": "Optional, e.g. group/project. Your own MRs and your reviews are watched in every project",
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
            "request_budget_per_min": {
                "type": "integer",
                "minimum": BUDGETS.start(),
                "maximum": BUDGETS.end(),
                "default": DEFAULT_BUDGET,
                "title": "Request budget",
                "x-unit": "per minute",
                "x-order": 5
            }
        }
    })
}

/// The settings the bridge works with, once they are complete and valid.
#[derive(Clone, Debug)]
pub struct Config {
    pub base_url: Url,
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
        let (Some(base_url), Some(token)) = (checked.base_url, settings.secret(TOKEN)) else {
            return Read::Incomplete("Set the GitLab URL and a token".to_owned());
        };
        Read::Ready(Config {
            base_url,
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
    base_url: Option<Url>,
    projects: Vec<String>,
    interval_minutes: u32,
    budget_per_min: u32,
    problems: Vec<Problem>,
}

fn check(values: &Map<String, Value>) -> Checked {
    let mut problems = Vec::new();
    let base_url = match values.get(BASE_URL) {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) if text.trim().is_empty() => None,
        Some(Value::String(text)) => match parse_base_url(text) {
            Ok(url) => Some(url),
            Err(why) => {
                problems.push(Problem::new(BASE_URL, why));
                None
            }
        },
        Some(_) => {
            problems.push(Problem::new(BASE_URL, "must be a text"));
            None
        }
    };
    let projects = projects(values, &mut problems);
    let interval_minutes = number(values, INTERVAL, INTERVALS, DEFAULT_INTERVAL, &mut problems);
    let budget_per_min = number(values, BUDGET, BUDGETS, DEFAULT_BUDGET, &mut problems);
    Checked {
        base_url,
        projects,
        interval_minutes,
        budget_per_min,
        problems,
    }
}

fn parse_base_url(text: &str) -> Result<Url, String> {
    let mut url = Url::parse(text.trim()).map_err(|e| format!("not a URL: {e}"))?;
    match url.scheme() {
        "https" => {}
        // Plain http only for a test server on this machine.
        "http" if is_loopback(&url) => {}
        _ => return Err("must start with https://".to_owned()),
    }
    if url.host_str().is_none() {
        return Err("must name a host".to_owned());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("must not hold a user name or a password".to_owned());
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err("must not have a query or a fragment".to_owned());
    }
    // GitLab can live under a path, e.g. https://example.com/gitlab.
    let path = url.path().trim_end_matches('/').to_owned();
    url.set_path(&path);
    Ok(url)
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

fn projects(values: &Map<String, Value>, problems: &mut Vec<Problem>) -> Vec<String> {
    let items = match values.get(PROJECTS) {
        None | Some(Value::Null) => return Vec::new(),
        Some(Value::Array(items)) => items,
        Some(_) => {
            problems.push(Problem::new(PROJECTS, "must be a list of project paths"));
            return Vec::new();
        }
    };
    let mut projects: Vec<String> = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let at = format!("{PROJECTS}[{i}]");
        match item.as_str().map(str::trim) {
            Some(path) if !is_project_path(path) => problems.push(Problem::new(
                at,
                "must be a project path, e.g. group/project",
            )),
            Some(path) if projects.iter().any(|p| p == path) => {
                problems.push(Problem::new(at, "is in the list twice"));
            }
            Some(path) => projects.push(path.to_owned()),
            None => problems.push(Problem::new(at, "must be a text")),
        }
    }
    projects
}

pub fn is_project_path(path: &str) -> bool {
    let segment = |s: &str| {
        // A path from a ref goes into an API URL: no "." or ".." segments.
        !s.is_empty()
            && !s.bytes().all(|b| b == b'.')
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
    };
    path.len() <= MAX_PROJECT_PATH && path.split('/').count() >= 2 && path.split('/').all(segment)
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
        assert!(paths(json!({"base_url": "", "projects": null})).is_empty());
    }

    #[test]
    fn good_settings_are_valid() {
        let good = json!({
            "base_url": "https://gitlab.example.com/",
            "projects": ["pay/api", "group/sub.group/my_project-2"],
            "interval_minutes": 5,
            "request_budget_per_min": 300
        });
        assert!(paths(good.clone()).is_empty());
        let checked = check(&values(good));
        assert_eq!(
            checked.base_url.unwrap().as_str(),
            "https://gitlab.example.com/"
        );
        assert_eq!(
            checked.projects,
            ["pay/api", "group/sub.group/my_project-2"]
        );
        assert_eq!(checked.interval_minutes, 5);
        assert_eq!(checked.budget_per_min, 300);
    }

    #[test]
    fn a_path_prefix_loses_its_trailing_slash() {
        let checked = check(&values(json!({"base_url": "https://example.com/gitlab/"})));
        assert_eq!(
            checked.base_url.unwrap().as_str(),
            "https://example.com/gitlab"
        );
    }

    #[test]
    fn the_base_url_must_be_https_except_on_loopback() {
        for bad in [
            "http://gitlab.example.com",
            "ftp://gitlab.example.com",
            "gitlab.example.com",
            "https://user:pass@gitlab.example.com",
            "https://gitlab.example.com/?a=b",
            "https://gitlab.example.com/#top",
        ] {
            assert_eq!(paths(json!({"base_url": bad})), ["base_url"], "{bad}");
        }
        for good in [
            "http://127.0.0.1:8080",
            "http://localhost:8080",
            "http://[::1]:8080",
        ] {
            assert!(paths(json!({"base_url": good})).is_empty(), "{good}");
        }
    }

    #[test]
    fn wrong_types_are_problems_at_their_paths() {
        let bad = json!({
            "base_url": 12345,
            "projects": "pay/api",
            "interval_minutes": "five",
            "request_budget_per_min": 1.5
        });
        assert_eq!(
            paths(bad),
            [
                "base_url",
                "projects",
                "interval_minutes",
                "request_budget_per_min"
            ]
        );
    }

    #[test]
    fn numbers_out_of_range_are_problems() {
        assert_eq!(
            paths(json!({"interval_minutes": 0, "request_budget_per_min": 1201})),
            ["interval_minutes", "request_budget_per_min"]
        );
        assert!(paths(json!({"request_budget_per_min": 1200})).is_empty());
        assert_eq!(check(&values(json!({}))).budget_per_min, 300);
    }

    #[test]
    fn bad_and_repeated_projects_are_problems() {
        let bad = json!({"projects": ["pay/api", "nogroup", "pay/api", "a//b", "pay/a b", 7]});
        assert_eq!(
            paths(bad),
            [
                "projects[1]",
                "projects[2]",
                "projects[3]",
                "projects[4]",
                "projects[5]"
            ]
        );
    }
}
