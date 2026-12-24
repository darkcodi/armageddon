//! The settings form (SPEC §14) and the checks on what the person sets.

use std::collections::BTreeSet;
use std::net::IpAddr;
use std::ops::RangeInclusive;

use armageddon_bridge::sdk::Settings;
use armageddon_proto::Secret;
use armageddon_proto::error::Problem;
use reqwest::Url;
use serde_json::{Map, Value, json};

use crate::bridge::PROJECT_PREFIX;

pub const BASE_URL: &str = "base_url";
pub const ORGANIZATION: &str = "organization";
pub const TOKEN: &str = "token";
pub const PROJECTS: &str = "projects";
pub const ENVIRONMENTS: &str = "environments";
pub const INTERVAL: &str = "interval_minutes";
pub const BUDGET: &str = "request_budget_per_min";

/// Sentry's region hosts, such as us.sentry.io, serve no user endpoints.
const DEFAULT_BASE_URL: &str = "https://sentry.io";
const DEFAULT_INTERVAL: u32 = 5;
const DEFAULT_BUDGET: u32 = 240;
const INTERVALS: RangeInclusive<u32> = 1..=60;
const BUDGETS: RangeInclusive<u32> = 1..=1200;
// Sentry's own limits on slugs and environment names.
const MAX_ORGANIZATION_SLUG: usize = 50;
const MAX_PROJECT_SLUG: usize = 100;
const MAX_ENVIRONMENT: usize = 64;

pub fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "base_url": {
                "type": "string",
                "format": "uri",
                "title": "Sentry URL",
                "description": "https://sentry.io, or the URL of your own Sentry",
                "default": DEFAULT_BASE_URL,
                "examples": [DEFAULT_BASE_URL],
                "x-order": 1
            },
            "organization": {
                "type": "string",
                "title": "Organization",
                "description": "The organization's slug, as in its URL",
                "examples": ["acme"],
                "x-order": 2
            },
            "token": {
                "type": "string",
                "format": "secret",
                "title": "Token",
                "description": "A personal user auth token: org:read, project:read and event:read to watch, event:write to also comment, assign and resolve",
                "x-order": 3
            },
            "projects": {
                "type": "array",
                "items": {"type": "string"},
                "uniqueItems": true,
                "title": "Projects to watch",
                "description": "Optional project slugs, e.g. payments-api. The issues assigned to you are watched in every project",
                "x-order": 4
            },
            "environments": {
                "type": "array",
                "items": {"type": "string"},
                "uniqueItems": true,
                "title": "Environments",
                "description": "Optional, e.g. production. The projects are watched in these environments only",
                "x-order": 5
            },
            "interval_minutes": {
                "type": "integer",
                "minimum": INTERVALS.start(),
                "maximum": INTERVALS.end(),
                "default": DEFAULT_INTERVAL,
                "title": "Scan every",
                "x-unit": "minutes",
                "x-order": 6
            },
            "request_budget_per_min": {
                "type": "integer",
                "minimum": BUDGETS.start(),
                "maximum": BUDGETS.end(),
                "default": DEFAULT_BUDGET,
                "title": "Request budget",
                "x-unit": "per minute",
                "x-order": 7
            }
        }
    })
}

/// The settings the bridge works with, once they are complete and valid.
#[derive(Clone, Debug)]
pub struct Config {
    pub base_url: Url,
    pub organization: String,
    pub token: Secret,
    pub projects: Vec<String>,
    pub environments: Vec<String>,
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
        let (Some(base_url), Some(organization), Some(token)) = (
            checked.base_url,
            checked.organization,
            settings.secret(TOKEN),
        ) else {
            return Read::Incomplete("Set the organization and a token".to_owned());
        };
        Read::Ready(Config {
            base_url,
            organization,
            token: token.clone(),
            projects: checked.projects,
            environments: checked.environments,
            interval_minutes: checked.interval_minutes,
            budget_per_min: checked.budget_per_min,
        })
    }
}

/// Each problem in `values`, at its path. The SDK does not check the schema.
pub fn validate(values: &Map<String, Value>) -> Vec<Problem> {
    check(values).problems
}

/// Whether a scope finds other events with the new values than with the old ones: a project is
/// only watched in the environments that are set.
pub fn reads_anew(scope: &str, old: &Map<String, Value>, new: &Map<String, Value>) -> bool {
    let environments = |values| BTreeSet::from_iter(check(values).environments);
    scope.starts_with(PROJECT_PREFIX) && environments(old) != environments(new)
}

struct Checked {
    base_url: Option<Url>,
    organization: Option<String>,
    projects: Vec<String>,
    environments: Vec<String>,
    interval_minutes: u32,
    budget_per_min: u32,
    problems: Vec<Problem>,
}

fn check(values: &Map<String, Value>) -> Checked {
    let mut problems = Vec::new();
    let base_url =
        text(values, BASE_URL, &mut problems).unwrap_or_else(|| DEFAULT_BASE_URL.to_owned());
    let base_url = parse_base_url(&base_url)
        .map_err(|why| problems.push(Problem::new(BASE_URL, why)))
        .ok();
    let organization = text(values, ORGANIZATION, &mut problems).and_then(|slug| {
        if is_slug(&slug, MAX_ORGANIZATION_SLUG) {
            Some(slug)
        } else {
            let message = "must be the organization's slug, e.g. acme";
            problems.push(Problem::new(ORGANIZATION, message));
            None
        }
    });
    let projects = list(values, PROJECTS, &mut problems, |slug| {
        is_project_slug(slug)
            .then_some(())
            .ok_or("must be a project slug, e.g. payments-api")
    });
    let environments = list(values, ENVIRONMENTS, &mut problems, |name| {
        is_environment(name)
            .then_some(())
            .ok_or("must be an environment name: no spaces or slashes, at most 64 characters")
    });
    let interval_minutes = number(values, INTERVAL, INTERVALS, DEFAULT_INTERVAL, &mut problems);
    let budget_per_min = number(values, BUDGET, BUDGETS, DEFAULT_BUDGET, &mut problems);
    Checked {
        base_url,
        organization,
        projects,
        environments,
        interval_minutes,
        budget_per_min,
        problems,
    }
}

/// The trimmed text at `name`, or `None` when it is not set.
fn text(values: &Map<String, Value>, name: &str, problems: &mut Vec<Problem>) -> Option<String> {
    match values.get(name) {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) if text.trim().is_empty() => None,
        Some(Value::String(text)) => Some(text.trim().to_owned()),
        Some(_) => {
            problems.push(Problem::new(name, "must be a text"));
            None
        }
    }
}

fn parse_base_url(text: &str) -> Result<Url, String> {
    let mut url = Url::parse(text).map_err(|e| format!("not a URL: {e}"))?;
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
    // A self-hosted Sentry can live under a path, e.g. https://example.com/sentry.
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

/// A list of unique texts, each one checked by `fits`.
fn list(
    values: &Map<String, Value>,
    name: &str,
    problems: &mut Vec<Problem>,
    fits: impl Fn(&str) -> Result<(), &'static str>,
) -> Vec<String> {
    let items = match values.get(name) {
        None | Some(Value::Null) => return Vec::new(),
        Some(Value::Array(items)) => items,
        Some(_) => {
            problems.push(Problem::new(name, "must be a list of texts"));
            return Vec::new();
        }
    };
    let mut kept: Vec<String> = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let at = format!("{name}[{i}]");
        let Some(item) = item.as_str().map(str::trim) else {
            problems.push(Problem::new(at, "must be a text"));
            continue;
        };
        if let Err(why) = fits(item) {
            problems.push(Problem::new(at, why));
        } else if kept.iter().any(|k| k == item) {
            problems.push(Problem::new(at, "is in the list twice"));
        } else {
            kept.push(item.to_owned());
        }
    }
    kept
}

/// A slug goes into API paths, so it holds only the characters Sentry allows in one.
fn is_slug(text: &str, max: usize) -> bool {
    !text.is_empty()
        && text.len() <= max
        && !text.bytes().all(|b| b.is_ascii_digit())
        && text
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
}

pub fn is_project_slug(text: &str) -> bool {
    is_slug(text, MAX_PROJECT_SLUG)
}

fn is_environment(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_ENVIRONMENT
        && name != "None"
        && !name
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '/')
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
        let checked = check(&values(json!({"base_url": " "})));
        assert_eq!(checked.base_url.unwrap().as_str(), "https://sentry.io/");
        assert!(paths(json!({"base_url": "", "organization": " ", "projects": null})).is_empty());
    }

    #[test]
    fn good_settings_are_valid() {
        let good = json!({
            "base_url": "https://us.sentry.io/",
            "organization": " acme ",
            "projects": ["payments-api", "web_2"],
            "environments": ["production", "prod-eu"],
            "interval_minutes": 2,
            "request_budget_per_min": 300
        });
        assert!(paths(good.clone()).is_empty());
        let checked = check(&values(good));
        assert_eq!(checked.base_url.unwrap().as_str(), "https://us.sentry.io/");
        assert_eq!(checked.organization.as_deref(), Some("acme"));
        assert_eq!(checked.projects, ["payments-api", "web_2"]);
        assert_eq!(checked.environments, ["production", "prod-eu"]);
        assert_eq!(checked.interval_minutes, 2);
        assert_eq!(checked.budget_per_min, 300);
    }

    #[test]
    fn numbers_have_defaults() {
        let checked = check(&values(json!({})));
        assert_eq!(checked.interval_minutes, 5);
        assert_eq!(checked.budget_per_min, 240);
    }

    #[test]
    fn a_path_prefix_loses_its_trailing_slash() {
        let checked = check(&values(json!({"base_url": "https://example.com/sentry/"})));
        assert_eq!(
            checked.base_url.unwrap().as_str(),
            "https://example.com/sentry"
        );
    }

    #[test]
    fn the_base_url_must_be_https_except_on_loopback() {
        for bad in [
            "http://us.sentry.io",
            "ftp://us.sentry.io",
            "us.sentry.io",
            "https://user:pass@us.sentry.io",
            "https://us.sentry.io/?a=b",
            "https://us.sentry.io/#top",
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
    fn slugs_hold_only_what_sentry_allows() {
        for bad in ["Acme", "acme corp", "a/b", "..", "12345", &"a".repeat(51)] {
            assert_eq!(
                paths(json!({"organization": bad})),
                ["organization"],
                "{bad}"
            );
        }
        for good in ["acme", "acme-2", "my_org", "7eleven"] {
            assert!(paths(json!({"organization": good})).is_empty(), "{good}");
        }
    }

    #[test]
    fn wrong_types_are_problems_at_their_paths() {
        let bad = json!({
            "base_url": 12345,
            "organization": ["acme"],
            "projects": "payments-api",
            "environments": {"name": "production"},
            "interval_minutes": "five",
            "request_budget_per_min": 1.5
        });
        assert_eq!(
            paths(bad),
            [
                "base_url",
                "organization",
                "projects",
                "environments",
                "interval_minutes",
                "request_budget_per_min"
            ]
        );
    }

    #[test]
    fn numbers_out_of_range_are_problems() {
        assert!(paths(json!({"request_budget_per_min": 1200})).is_empty());
        assert_eq!(
            paths(json!({"interval_minutes": 0, "request_budget_per_min": 1201})),
            ["interval_minutes", "request_budget_per_min"]
        );
    }

    #[test]
    fn bad_and_repeated_list_items_are_problems() {
        let bad = json!({
            "projects": ["payments-api", "Payments", "payments-api", "a/b", 7],
            "environments": ["production", "my env", "a/b", "None", &"e".repeat(65), "production"]
        });
        assert_eq!(
            paths(bad),
            [
                "projects[1]",
                "projects[2]",
                "projects[3]",
                "projects[4]",
                "environments[1]",
                "environments[2]",
                "environments[3]",
                "environments[4]",
                "environments[5]"
            ]
        );
    }
}
