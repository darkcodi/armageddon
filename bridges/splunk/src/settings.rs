//! The settings form (SPEC §14) and the checks on what the person sets.

use std::net::IpAddr;
use std::ops::RangeInclusive;

use armageddon_bridge::sdk::Settings;
use armageddon_proto::Secret;
use armageddon_proto::error::Problem;
use reqwest::Url;
use serde_json::{Map, Value, json};

use crate::bridge::QUERY_PREFIX;
use crate::spl;

pub const BASE_URL: &str = "base_url";
pub const TOKEN: &str = "token";
pub const QUERIES: &str = "queries";
pub const OWNERS: &str = "alert_owners";
pub const INTERVAL: &str = "interval_minutes";
pub const BUDGET: &str = "request_budget_per_min";

const QUERY_NAME: &str = "name";
const QUERY_SPL: &str = "query";
const QUERY_MAX_LINES: &str = "max_lines";
const QUERY_MIN_COUNT: &str = "min_count";
const QUERY_MAX_COUNT: &str = "max_count";
const QUERY_BUCKET: &str = "bucket_minutes";
const DEFAULT_INTERVAL: u32 = 2;
const DEFAULT_BUDGET: u32 = 120;
const INTERVALS: RangeInclusive<u32> = 1..=60;
const BUDGETS: RangeInclusive<u32> = 1..=1200;
/// Each query is one Splunk search on every scan.
pub const MAX_QUERIES: usize = 10;
const MAX_QUERY_NAME: usize = 64;
pub const MAX_QUERY_CHARS: usize = 4096;
const DEFAULT_MAX_LINES: u32 = 50;
const MAX_LINES: RangeInclusive<u32> = 1..=500;
const COUNTS: RangeInclusive<u32> = 0..=1_000_000;
const DEFAULT_BUCKET: u32 = 5;
const BUCKETS: RangeInclusive<u32> = 1..=60;
/// Each owner is a few fired-alert pages on every scan.
pub const MAX_OWNERS: usize = 10;
const MAX_OWNER: usize = 100;

pub fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "base_url": {
                "type": "string",
                "format": "uri",
                "title": "Splunk URL",
                "description": "The URL of Splunk's REST API, with its port",
                "examples": ["https://acme.splunkcloud.com:8089"],
                "x-order": 1
            },
            "token": {
                "type": "string",
                "format": "secret",
                "title": "Token",
                "description": "A Splunk authentication token",
                "x-order": 2
            },
            "queries": {
                "type": "array",
                "maxItems": MAX_QUERIES,
                "items": {
                    "type": "object",
                    "required": ["name", "query"],
                    "properties": {
                        "name": {
                            "type": "string",
                            "pattern": "^[a-z0-9][a-z0-9-]{0,63}$",
                            "title": "Name"
                        },
                        "query": {
                            "type": "string",
                            "format": "multiline",
                            "maxLength": MAX_QUERY_CHARS,
                            "title": "SPL"
                        },
                        "max_lines": {
                            "type": "integer",
                            "minimum": MAX_LINES.start(),
                            "maximum": MAX_LINES.end(),
                            "default": DEFAULT_MAX_LINES,
                            "title": "Lines per scan",
                            "description": "More lines than this in one scan make it partial"
                        },
                        "min_count": {
                            "type": "integer",
                            "minimum": COUNTS.start(),
                            "maximum": COUNTS.end(),
                            "title": "Fewest lines",
                            "description": "Report a time bucket with fewer lines than this, not each line"
                        },
                        "max_count": {
                            "type": "integer",
                            "minimum": COUNTS.start(),
                            "maximum": COUNTS.end(),
                            "title": "Most lines",
                            "description": "Report a time bucket with more lines than this, not each line"
                        },
                        "bucket_minutes": {
                            "type": "integer",
                            "minimum": BUCKETS.start(),
                            "maximum": BUCKETS.end(),
                            "default": DEFAULT_BUCKET,
                            "title": "Bucket",
                            "x-unit": "minutes"
                        }
                    }
                },
                "title": "Queries to watch",
                "description": "Each one a name and a search for log lines, e.g. {\"name\": \"gw-errors\", \"query\": \"index=app-logs level=ERROR\"}. With min_count or max_count, it reports line counts that break the limit, per bucket: {\"name\": \"gw-quiet\", \"query\": \"index=app-logs\", \"min_count\": 1, \"bucket_minutes\": 10}",
                "x-order": 3
            },
            "alert_owners": {
                "type": "array",
                "items": {
                    "type": "string",
                    "pattern": "^[A-Za-z0-9][A-Za-z0-9._@-]{0,99}$"
                },
                "uniqueItems": true,
                "maxItems": MAX_OWNERS,
                "title": "Alert owners",
                "description": "Splunk users whose alerts to watch, e.g. tf-api-custody-alerting. Splunk lists only alerts with the Add to Triggered Alerts action",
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

/// A search the person watches: its name, which is in its scope id, its SPL, and how many
/// lines one scan reports at most. With limits on its count, it reports counts, not lines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Query {
    pub name: String,
    pub spl: String,
    pub max_lines: u32,
    pub count: Option<Count>,
}

/// The limits on how many lines a query finds in each bucket of time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Count {
    pub min: Option<u32>,
    pub max: Option<u32>,
    pub bucket_minutes: u32,
}

/// A count that breaks a limit, and the limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Breach {
    Below(u32),
    Above(u32),
}

impl Count {
    pub fn breach(&self, lines: u64) -> Option<Breach> {
        if let Some(min) = self.min
            && lines < u64::from(min)
        {
            return Some(Breach::Below(min));
        }
        match self.max {
            Some(max) if lines > u64::from(max) => Some(Breach::Above(max)),
            _ => None,
        }
    }
}

/// The settings the bridge works with, once they are complete and valid.
#[derive(Clone, Debug)]
pub struct Config {
    pub base_url: Url,
    pub token: Secret,
    pub queries: Vec<Query>,
    /// The Splunk users whose fired alerts the bridge watches.
    pub owners: Vec<String>,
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
            return Read::Incomplete("Set the Splunk URL and a token".to_owned());
        };
        Read::Ready(Config {
            base_url,
            token: token.clone(),
            queries: checked.queries,
            owners: checked.owners,
            interval_minutes: checked.interval_minutes,
            budget_per_min: checked.budget_per_min,
        })
    }
}

/// Each problem in `values`, at its path. The SDK does not check the schema.
pub fn validate(values: &Map<String, Value>) -> Vec<Problem> {
    check(values).problems
}

/// Whether a scope finds other events with the new values than with the old ones: a query can be
/// edited, or another one can get its name. How many lines a scan takes makes no difference.
pub fn reads_anew(scope: &str, old: &Map<String, Value>, new: &Map<String, Value>) -> bool {
    let search = |values| {
        let mut queries = check(values).queries.into_iter();
        let query = queries.find(|q| scope.strip_prefix(QUERY_PREFIX) == Some(q.name.as_str()));
        query.map(|q| (q.spl, q.count))
    };
    search(old) != search(new)
}

struct Checked {
    base_url: Option<Url>,
    queries: Vec<Query>,
    owners: Vec<String>,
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
    let queries = queries(values, &mut problems);
    let owners = owners(values, &mut problems);
    let interval_minutes = number(values, INTERVAL, INTERVALS, DEFAULT_INTERVAL, &mut problems);
    let budget_per_min = number(values, BUDGET, BUDGETS, DEFAULT_BUDGET, &mut problems);
    Checked {
        base_url,
        queries,
        owners,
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
    // A proxy can serve the API under a path.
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

fn queries(values: &Map<String, Value>, problems: &mut Vec<Problem>) -> Vec<Query> {
    let items = match values.get(QUERIES) {
        None | Some(Value::Null) => return Vec::new(),
        Some(Value::Array(items)) => items,
        Some(_) => {
            problems.push(Problem::new(QUERIES, "must be a list of queries"));
            return Vec::new();
        }
    };
    if items.len() > MAX_QUERIES {
        problems.push(Problem::new(
            QUERIES,
            format!("must hold at most {MAX_QUERIES} queries"),
        ));
    }
    let mut queries: Vec<Query> = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let at = format!("{QUERIES}[{i}]");
        let Some(fields) = item.as_object() else {
            problems.push(Problem::new(
                at,
                "must be an object with a name and a query",
            ));
            continue;
        };
        let known = [
            QUERY_NAME,
            QUERY_SPL,
            QUERY_MAX_LINES,
            QUERY_MIN_COUNT,
            QUERY_MAX_COUNT,
            QUERY_BUCKET,
        ];
        for key in fields.keys() {
            if !known.contains(&key.as_str()) {
                problems.push(Problem::new(
                    format!("{at}.{key}"),
                    "is not a field of a query",
                ));
            }
        }
        let name = query_name(fields.get(QUERY_NAME), &queries)
            .map_err(|why| problems.push(Problem::new(format!("{at}.{QUERY_NAME}"), why)))
            .ok();
        let spl = query_spl(fields.get(QUERY_SPL))
            .map_err(|why| problems.push(Problem::new(format!("{at}.{QUERY_SPL}"), why)))
            .ok();
        let max_lines = number_at(
            fields,
            QUERY_MAX_LINES,
            &format!("{at}.{QUERY_MAX_LINES}"),
            MAX_LINES,
            DEFAULT_MAX_LINES,
            problems,
        );
        let count = count(fields, &at, problems);
        if let (Some(name), Some(spl)) = (name, spl) {
            queries.push(Query {
                name,
                spl,
                max_lines,
                count,
            });
        }
    }
    queries
}

/// The count limits of the query at `at`, if it has any.
fn count(fields: &Map<String, Value>, at: &str, problems: &mut Vec<Problem>) -> Option<Count> {
    let given = |key: &str| fields.get(key).is_some_and(|v| !v.is_null());
    let limit = |key: &str, problems: &mut Vec<Problem>| {
        given(key).then(|| {
            let path = format!("{at}.{key}");
            number_at(fields, key, &path, COUNTS, 0, problems)
        })
    };
    let min = limit(QUERY_MIN_COUNT, problems);
    let max = limit(QUERY_MAX_COUNT, problems);
    let bucket_path = format!("{at}.{QUERY_BUCKET}");
    let bucket_minutes = number_at(
        fields,
        QUERY_BUCKET,
        &bucket_path,
        BUCKETS,
        DEFAULT_BUCKET,
        problems,
    );
    if min.is_none() && max.is_none() {
        if given(QUERY_BUCKET) {
            problems.push(Problem::new(
                bucket_path,
                "counts only: set min_count or max_count too",
            ));
        }
        return None;
    }
    if given(QUERY_MAX_LINES) {
        problems.push(Problem::new(
            format!("{at}.{QUERY_MAX_LINES}"),
            "a query with min_count or max_count reports counts, not lines",
        ));
    }
    if let (Some(min), Some(max)) = (min, max)
        && min > max
    {
        problems.push(Problem::new(
            format!("{at}.{QUERY_MAX_COUNT}"),
            "must not be less than min_count",
        ));
    }
    Some(Count {
        min,
        max,
        bucket_minutes,
    })
}

fn owners(values: &Map<String, Value>, problems: &mut Vec<Problem>) -> Vec<String> {
    let items = match values.get(OWNERS) {
        None | Some(Value::Null) => return Vec::new(),
        Some(Value::Array(items)) => items,
        Some(_) => {
            problems.push(Problem::new(OWNERS, "must be a list of Splunk users"));
            return Vec::new();
        }
    };
    if items.len() > MAX_OWNERS {
        problems.push(Problem::new(
            OWNERS,
            format!("must hold at most {MAX_OWNERS} users"),
        ));
    }
    let mut owners: Vec<String> = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let at = format!("{OWNERS}[{i}]");
        let Some(owner) = item.as_str().map(str::trim) else {
            problems.push(Problem::new(at, "must be a text"));
            continue;
        };
        if !is_owner(owner) {
            problems.push(Problem::new(
                at,
                format!("must be 1 to {MAX_OWNER} of A-Z, a-z, 0-9, ., _, @ and -"),
            ));
        } else if owners.iter().any(|o| o.eq_ignore_ascii_case(owner)) {
            problems.push(Problem::new(at, "is in the list already"));
        } else {
            owners.push(owner.to_owned());
        }
    }
    owners
}

/// A Splunk user name, as it goes into a scope id.
pub fn is_owner(name: &str) -> bool {
    name.len() <= MAX_OWNER
        && name
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._@-".contains(&b))
}

fn query_name(value: Option<&Value>, earlier: &[Query]) -> Result<String, String> {
    let name = match value {
        None | Some(Value::Null) => return Err("is missing".to_owned()),
        Some(Value::String(name)) => name.trim(),
        Some(_) => return Err("must be a text".to_owned()),
    };
    if !is_query_name(name) {
        return Err(format!(
            "must be 1 to {MAX_QUERY_NAME} of a-z, 0-9 and -, and not start with -"
        ));
    }
    if earlier.iter().any(|q| q.name == name) {
        return Err("is the name of another query".to_owned());
    }
    Ok(name.to_owned())
}

fn query_spl(value: Option<&Value>) -> Result<String, String> {
    let spl = match value {
        None | Some(Value::Null) => return Err("is missing".to_owned()),
        Some(Value::String(spl)) => spl.trim(),
        Some(_) => return Err("must be a text".to_owned()),
    };
    if spl.is_empty() {
        return Err("must not be empty".to_owned());
    }
    if spl.chars().count() > MAX_QUERY_CHARS {
        return Err(format!("must be at most {MAX_QUERY_CHARS} characters"));
    }
    spl::check(spl)?;
    if spl::sets_time_range(spl) {
        return Err("sets its own time range, but each scan sets it".to_owned());
    }
    Ok(spl.to_owned())
}

/// The name goes into a scope id, so it keeps to a few safe characters.
pub fn is_query_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_QUERY_NAME
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn number(
    values: &Map<String, Value>,
    name: &str,
    range: RangeInclusive<u32>,
    default: u32,
    problems: &mut Vec<Problem>,
) -> u32 {
    number_at(values, name, name, range, default, problems)
}

fn number_at(
    values: &Map<String, Value>,
    name: &str,
    path: &str,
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
            path,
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
        assert!(paths(json!({"base_url": "", "queries": null})).is_empty());
    }

    #[test]
    fn good_settings_are_valid() {
        let good = json!({
            "base_url": "https://acme.splunkcloud.com:8089/",
            "queries": [
                {"name": "gw-errors", "query": " index=app level=ERROR "},
                {"name": "2nd", "query": "index=app sourcetype=nginx\n| where status >= 500"}
            ],
            "interval_minutes": 5,
            "request_budget_per_min": 300
        });
        assert!(paths(good.clone()).is_empty());
        let checked = check(&values(good));
        assert_eq!(
            checked.base_url.unwrap().as_str(),
            "https://acme.splunkcloud.com:8089/"
        );
        let names: Vec<&str> = checked.queries.iter().map(|q| q.name.as_str()).collect();
        assert_eq!(names, ["gw-errors", "2nd"]);
        assert_eq!(checked.queries[0].spl, "index=app level=ERROR");
        assert_eq!(checked.queries[0].max_lines, DEFAULT_MAX_LINES);
        assert_eq!(checked.interval_minutes, 5);
        assert_eq!(checked.budget_per_min, 300);
    }

    #[test]
    fn the_defaults_fill_what_is_left_out() {
        let checked = check(&values(json!({})));
        assert!(checked.queries.is_empty());
        assert_eq!(checked.interval_minutes, DEFAULT_INTERVAL);
        assert_eq!(checked.budget_per_min, 120);
        assert!(paths(json!({"request_budget_per_min": 1200})).is_empty());
    }

    #[test]
    fn a_path_prefix_loses_its_trailing_slash() {
        let checked = check(&values(json!({"base_url": "https://example.com/splunk/"})));
        assert_eq!(
            checked.base_url.unwrap().as_str(),
            "https://example.com/splunk"
        );
    }

    #[test]
    fn the_base_url_must_be_https_except_on_loopback() {
        for bad in [
            "http://acme.splunkcloud.com:8089",
            "ftp://acme.splunkcloud.com",
            "acme.splunkcloud.com:8089",
            "https://user:pass@acme.splunkcloud.com:8089",
            "https://acme.splunkcloud.com:8089/?a=b",
            "https://acme.splunkcloud.com:8089/#top",
        ] {
            assert_eq!(paths(json!({"base_url": bad})), ["base_url"], "{bad}");
        }
        for good in [
            "http://127.0.0.1:8089",
            "http://localhost:8089",
            "http://[::1]:8089",
        ] {
            assert!(paths(json!({"base_url": good})).is_empty(), "{good}");
        }
    }

    #[test]
    fn wrong_types_are_problems_at_their_paths() {
        let bad = json!({
            "base_url": 12345,
            "queries": "index=app",
            "interval_minutes": "five",
            "request_budget_per_min": 1.5
        });
        assert_eq!(
            paths(bad),
            [
                "base_url",
                "queries",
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
    }

    #[test]
    fn bad_queries_are_problems_at_their_fields() {
        let long = "x".repeat(MAX_QUERY_CHARS + 1);
        let bad = json!({"queries": [
            {"name": "ok", "query": "index=app"},
            "index=app",
            {"name": "ok", "query": "index=app"},
            {"name": "Bad Name", "query": "index=app"},
            {"name": "-dash", "query": "index=app"},
            {"query": "index=app"},
            {"name": "empty", "query": "  "},
            {"name": "long", "query": long},
            {"name": 7, "query": ["index=app"]},
            {"name": "extra", "query": "index=app", "threshold": 5}
        ]});
        assert_eq!(
            paths(bad),
            [
                "queries[1]",
                "queries[2].name",
                "queries[3].name",
                "queries[4].name",
                "queries[5].name",
                "queries[6].query",
                "queries[7].query",
                "queries[8].name",
                "queries[8].query",
                "queries[9].threshold"
            ]
        );
    }

    #[test]
    fn a_query_only_reads_and_leaves_the_time_range_to_the_scan() {
        let bad = json!({"queries": [
            {"name": "writes", "query": "index=app | collect index=summary"},
            {"name": "macro", "query": "index=app `errors`"},
            {"name": "time", "query": "index=app earliest=-1d"},
            {"name": "lines", "query": "index=app", "max_lines": 0},
            {"name": "ok", "query": "index=app | where level=\"ERROR\"", "max_lines": 500}
        ]});
        assert_eq!(
            paths(bad.clone()),
            [
                "queries[0].query",
                "queries[1].query",
                "queries[2].query",
                "queries[3].max_lines"
            ]
        );
        let problems = validate(&values(bad.clone()));
        assert!(problems[0].message.contains("collect"), "{problems:?}");
        let checked = check(&values(bad));
        let last = checked.queries.last().unwrap();
        assert_eq!((last.name.as_str(), last.max_lines), ("ok", 500));
    }

    #[test]
    fn limits_on_the_count_make_a_count_query() {
        let checked = check(&values(json!({"queries": [
            {"name": "quiet", "query": "index=app", "min_count": 1, "bucket_minutes": 10},
            {"name": "noisy", "query": "index=app", "max_count": 50},
            {"name": "both", "query": "index=app", "min_count": 0, "max_count": 0},
            {"name": "lines", "query": "index=app"}
        ]})));
        assert!(checked.problems.is_empty(), "{:?}", checked.problems);
        let counts: Vec<Option<Count>> = checked.queries.iter().map(|q| q.count).collect();
        assert_eq!(
            counts,
            [
                Some(Count {
                    min: Some(1),
                    max: None,
                    bucket_minutes: 10
                }),
                Some(Count {
                    min: None,
                    max: Some(50),
                    bucket_minutes: DEFAULT_BUCKET
                }),
                Some(Count {
                    min: Some(0),
                    max: Some(0),
                    bucket_minutes: DEFAULT_BUCKET
                }),
                None,
            ]
        );
    }

    #[test]
    fn bad_count_limits_are_problems_at_their_fields() {
        let bad = json!({"queries": [
            {"name": "a", "query": "index=app", "bucket_minutes": 5},
            {"name": "b", "query": "index=app", "min_count": 5, "max_count": 1},
            {"name": "c", "query": "index=app", "max_count": 5, "max_lines": 10},
            {"name": "d", "query": "index=app", "min_count": -1},
            {"name": "e", "query": "index=app", "max_count": 5, "bucket_minutes": 61}
        ]});
        assert_eq!(
            paths(bad),
            [
                "queries[0].bucket_minutes",
                "queries[1].max_count",
                "queries[2].max_lines",
                "queries[3].min_count",
                "queries[4].bucket_minutes",
            ]
        );
    }

    #[test]
    fn a_count_breaks_the_limit_it_crosses() {
        let count = Count {
            min: Some(1),
            max: Some(50),
            bucket_minutes: 5,
        };
        assert_eq!(count.breach(0), Some(Breach::Below(1)));
        assert_eq!(count.breach(1), None);
        assert_eq!(count.breach(50), None);
        assert_eq!(count.breach(51), Some(Breach::Above(50)));
    }

    #[test]
    fn alert_owners_are_splunk_user_names() {
        let checked = check(&values(json!({
            "alert_owners": [" tf-api-custody-alerting ", "zed@example.com"]
        })));
        assert!(checked.problems.is_empty());
        assert_eq!(
            checked.owners,
            ["tf-api-custody-alerting", "zed@example.com"]
        );
        let bad = json!({"alert_owners": ["a b", "-x", "ok", "OK", 7]});
        assert_eq!(
            paths(bad),
            [
                "alert_owners[0]",
                "alert_owners[1]",
                "alert_owners[3]",
                "alert_owners[4]"
            ]
        );
        assert_eq!(paths(json!({"alert_owners": "x"})), ["alert_owners"]);
        let many: Vec<String> = (0..=MAX_OWNERS).map(|i| format!("u{i}")).collect();
        assert_eq!(paths(json!({"alert_owners": many})), ["alert_owners"]);
    }

    #[test]
    fn more_than_ten_queries_is_a_problem() {
        let queries: Vec<Value> = (0..=MAX_QUERIES)
            .map(|i| json!({"name": format!("q{i}"), "query": "index=app"}))
            .collect();
        assert_eq!(paths(json!({"queries": queries})), ["queries"]);
    }

    #[test]
    fn query_names_fit_a_scope_id() {
        assert!(is_query_name("gw-errors"));
        assert!(is_query_name(&"a".repeat(MAX_QUERY_NAME)));
        assert!(!is_query_name(&"a".repeat(MAX_QUERY_NAME + 1)));
        assert!(!is_query_name(""));
        assert!(!is_query_name("gw_errors"));
        assert!(!is_query_name("gw/errors"));
    }
}
