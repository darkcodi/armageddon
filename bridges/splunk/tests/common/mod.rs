//! A fake Splunk with a few log lines, shared by the tests.

#![allow(dead_code)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use armageddon_bridge::sdk::{Running, Scanned, Sdk};
use armageddon_bridge::testing::{self, FakeClock, FakeDaemon, Lines, Seen, TOKEN};
use armageddon_proto::{Event, Secret, Timestamp, Window};
use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use reqwest::Url;
use serde_json::{Value, json};
use splunk_bridge::SplunkBridge;
use splunk_bridge::bridge::Session;
use splunk_bridge::client::{Splunk, User};
use splunk_bridge::settings::{Config, Count, Query};
use tempfile::TempDir;

pub const SPLUNK_TOKEN: &str = "test-splunk-token";
pub const WITHIN: Duration = Duration::from_secs(10);
pub const GW_ERRORS: &str = "index=app level=ERROR";
pub const COUNTS: &str = "index=app | stats count by host";
pub const BROKEN: &str = "index=app | rex field=_raw \"(?<x\"";
pub const LATER: &str = "2026-12-15T10:15:00Z";
pub const CUSTODY: &str = "tf-api-custody-alerting";
pub const SPOT: &str = "tf-api-spot-inf-trading-alerting";
const COUNT_TAIL: &str = " | eval bucket_start=if(isnull(_raw), -1, floor(_time/";

#[derive(Default)]
pub struct World {
    /// Each call: its method, path and query.
    pub calls: Vec<String>,
    /// The form of each search, in order.
    pub searches: Vec<Vec<(String, String)>>,
    /// Answers every call whose path holds the text with this status.
    pub fail: Option<(&'static str, u16)>,
    /// Optional `Retry-After` header sent with `fail`.
    pub retry_after: Option<&'static str>,
    /// A warning Splunk adds to each search's answer.
    pub warning: Option<&'static str>,
    /// Lists this many fired alerts of custody, one a second back from 09:59:59, instead of
    /// the few in `fired()`.
    pub fired_many: Option<usize>,
    /// Artificial delay before answering `/fired_alerts/` (for testing singleflight coalescing).
    pub fired_delay: Option<Duration>,
    /// Extra log lines served alongside `gw_lines()`.
    pub extra_lines: Vec<(f64, Value)>,
}

pub type Shared = Arc<Mutex<World>>;

/// A log line as Splunk gives it, and its time in seconds.
pub fn error_line(at: &str, msg: &str, offset: &str) -> (f64, Value) {
    let raw = format!("{{\"level\":\"ERROR\",\"msg\":\"{msg}\"}}");
    line(at, &raw, "app~8~4E1F", offset, "gw-1")
}

/// A log line as Splunk gives it, and its time in seconds.
fn line(at: &str, raw: &str, bucket: &str, offset: &str, host: &str) -> (f64, Value) {
    line_from(at, raw, bucket, offset, host, json!("/var/log/gw.log"))
}

/// A line whose own `source` field Splunk adds to its `source`, as a list.
fn line_from(
    at: &str,
    raw: &str,
    bucket: &str,
    offset: &str,
    host: &str,
    source: Value,
) -> (f64, Value) {
    let seconds = Timestamp::parse(at).unwrap().as_jiff().as_millisecond() as f64 / 1000.0;
    let time = at.replace('Z', "+00:00");
    let row = json!({
        "_time": time, "_raw": format!("{raw}\n"), "_bkt": bucket, "_cd": offset,
        "_indextime": format!("{}", seconds as i64 + 2), "_serial": "0",
        "index": "app", "host": host, "source": source, "sourcetype": "gw:json",
        "splunk_server": "idx-1"
    });
    (seconds, row)
}

pub fn gw_lines() -> Vec<(f64, Value)> {
    vec![
        line(
            "2026-12-15T09:40:00Z",
            "{\"level\":\"ERROR\",\"msg\":\"too early\"}",
            "app~7~4E1F",
            "7:100",
            "gw-1",
        ),
        line(
            "2026-12-15T09:52:10Z",
            "{\"level\":\"ERROR\",\"msg\":\"kvserver timeout\"}",
            "app~7~4E1F",
            "7:2001",
            "gw-1",
        ),
        line_from(
            "2026-12-15T09:55:00.123Z",
            "{\"level\":\"ERROR\",\"msg\":\"withdrawal stuck\",\"source\":\"gw/src/withdrawals.rs:130\"}",
            "app~8~4E1F",
            "8:31",
            "gw-2",
            json!(["/var/log/gw.log", "gw/src/withdrawals.rs:130"]),
        ),
        line(
            "2026-12-15T09:59:30.5Z",
            "{\"level\":\"ERROR\",\"msg\":\"node proxy 502\"}",
            "app~8~4E1F",
            "8:977",
            "gw-1",
        ),
        info("2026-12-15T09:51:40Z", "kvserver call", "7:1990", "gw-1"),
        info("2026-12-15T09:52:05Z", "kvserver retry", "7:1999", "gw-1"),
        info("2026-12-15T09:52:12Z", "other host", "7:2002", "gw-2"),
        info("2026-12-15T09:52:30Z", "kvserver ok", "7:2010", "gw-1"),
        info("2026-12-15T09:53:20Z", "too late", "7:2050", "gw-1"),
    ]
}

/// A line a watched query for errors doesn't find, around the error at 09:52:10.
fn info(at: &str, msg: &str, offset: &str, host: &str) -> (f64, Value) {
    let raw = format!("{{\"level\":\"INFO\",\"msg\":\"{msg}\"}}");
    line(at, &raw, "app~7~4E1F", offset, host)
}

/// Which lines a search finds, and in which order.
struct Asked {
    keep: Box<dyn Fn(&Value) -> bool>,
    oldest_first: bool,
    head: Option<usize>,
}

fn text(row: &Value, name: &str) -> String {
    row[name].as_str().unwrap_or_default().to_owned()
}

/// The line searches the bridge runs, read back.
fn asked(spl: &str) -> Option<Asked> {
    let mut spl = spl.to_owned();
    let mut head = None;
    if let Some((rest, n)) = spl.clone().rsplit_once(" | head ") {
        head = Some(n.parse().ok()?);
        spl = rest.to_owned();
    }
    let oldest_first = match spl.strip_suffix(" | reverse") {
        Some(rest) => {
            spl = rest.to_owned();
            true
        }
        None => false,
    };
    let keep: Box<dyn Fn(&Value) -> bool> =
        if let Some(rest) = spl.strip_prefix(&format!("search {GW_ERRORS}")) {
            let host = match rest {
                "" => None,
                rest => Some(rest.strip_prefix(" | search host=")?.to_owned()),
            };
            Box::new(move |row| {
                text(row, "_raw").contains("\"ERROR\"")
                    && host.as_ref().is_none_or(|h| text(row, "host") == *h)
            })
        } else if let Some(rest) = spl.strip_prefix("search index=\"app\" | where _bkt=\"") {
            let (bucket, rest) = rest.split_once("\" AND _cd=\"")?;
            let (bucket, offset) = (bucket.to_owned(), rest.strip_suffix('"')?.to_owned());
            Box::new(move |row| text(row, "_bkt") == bucket && text(row, "_cd") == offset)
        } else {
            let rest = spl.strip_prefix("search index=\"app\"")?;
            let terms: Vec<(String, String)> = rest
                .split_whitespace()
                .map(|term| {
                    let (name, value) = term.split_once('=').unwrap();
                    (name.to_owned(), value.trim_matches('"').to_owned())
                })
                .collect();
            Box::new(move |row| {
                terms.iter().all(|(name, value)| match &row[name] {
                    Value::Array(values) => values.iter().any(|v| v == value.as_str()),
                    other => other == value.as_str(),
                })
            })
        };
    Some(Asked {
        keep,
        oldest_first,
        head,
    })
}

fn at_second(seconds: i64) -> Timestamp {
    let epoch = Timestamp::parse("1970-01-01T00:00:00Z").unwrap();
    let by = Duration::from_secs(seconds as u64);
    Timestamp::from(epoch.as_jiff().checked_add(by).unwrap())
}

fn form(body: &str) -> Vec<(String, String)> {
    Url::parse(&format!("http://form.invalid/?{body}"))
        .unwrap()
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

fn value<'a>(form: &'a [(String, String)], key: &str) -> Option<&'a str> {
    form.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

/// A fired alert as Splunk lists it. `trigger` `None` leaves the time to the name.
fn fired_alert(at: &str, alert: &str, owner: &str, severity: u8, trigger: bool) -> Value {
    let seconds = Timestamp::parse(at).unwrap().as_jiff().as_second();
    let sid = sid(at, owner);
    let mut content = json!({
        "savedsearch_name": alert, "sid": sid, "severity": severity,
        "trigger_time_rendered": at.replace('T', " ").replace('Z', " UTC"),
        "alert_type": "number of events", "digest_mode": true
    });
    if trigger {
        content["trigger_time"] = json!(seconds);
    }
    json!({
        "name": format!("{sid}_{seconds}"),
        "acl": {"app": "search", "owner": owner, "sharing": "app"},
        "content": content
    })
}

/// The job of an alert that fired at `at`.
pub fn sid(at: &str, owner: &str) -> String {
    let seconds = Timestamp::parse(at).unwrap().as_jiff().as_second();
    format!(
        "scheduler_{owner}__search__RMD5{seconds:x}_at_{}_7",
        seconds - 30
    )
}

/// The fired alerts Splunk keeps, newest first.
pub fn fired() -> Vec<Value> {
    let spot = "tf-api-spot-inf-trading-alerting";
    vec![
        fired_alert(
            "2026-12-15T10:00:20Z",
            "custody-gw-errors",
            CUSTODY,
            4,
            true,
        ),
        fired_alert(
            "2026-12-15T09:59:10Z",
            "custody-gw-errors",
            CUSTODY,
            4,
            true,
        ),
        fired_alert(
            "2026-12-15T09:57:00Z",
            "spot-fix-api-bork-uat",
            spot,
            4,
            true,
        ),
        fired_alert(
            "2026-12-15T09:55:30Z",
            "custody gw silence",
            CUSTODY,
            5,
            false,
        ),
        fired_alert(
            "2026-12-15T09:45:00Z",
            "custody-gw-errors",
            CUSTODY,
            4,
            true,
        ),
        fired_alert(
            "2026-12-15T09:30:00Z",
            "spot-fix-api-bork-uat",
            spot,
            4,
            true,
        ),
    ]
}

fn fired_page(query: &[(String, String)], many: Option<usize>) -> Value {
    let all: Vec<Value> = match many {
        None => fired(),
        Some(n) => (0..n)
            .map(|i| {
                let at = Timestamp::parse("2026-12-15T09:59:59Z").unwrap();
                let at = at_second(at.as_jiff().as_second() - i as i64);
                fired_alert(&at.to_string(), "custody-gw-errors", CUSTODY, 4, true)
            })
            .collect(),
    };
    let number = |key| value(query, key).and_then(|v| v.parse::<usize>().ok());
    let (offset, count) = (number("offset").unwrap_or(0), number("count").unwrap_or(30));
    let entry: Vec<Value> = all.iter().skip(offset).take(count).cloned().collect();
    json!({
        "links": {}, "origin": "https://splunk.invalid/servicesNS/-/-/alerts/fired_alerts",
        "entry": entry,
        "paging": {"total": all.len(), "perPage": count, "offset": offset}
    })
}

/// A count search: the error lines in each bucket of its time range.
fn counted(spl: &str, form: &[(String, String)]) -> Option<Vec<Value>> {
    let (base, tail) = spl.split_once(COUNT_TAIL)?;
    let span: i64 = tail.split_once(')')?.0.parse().ok()?;
    if base == format!("search {COUNTS}") {
        return Some(vec![json!({"bucket_start": "-1", "count": "2"})]);
    }
    let asked = asked(base)?;
    let number = |key| value(form, key).and_then(|v| v.parse::<f64>().ok());
    let (from, to) = (number("earliest_time")?, number("latest_time")?);
    let mut buckets = std::collections::BTreeMap::new();
    for (at, row) in gw_lines() {
        if at >= from && at < to && (asked.keep)(&row) {
            let start = (at as i64).div_euclid(span) * span;
            *buckets.entry(start).or_insert(0) += 1;
        }
    }
    let rows = buckets
        .into_iter()
        .map(|(start, n)| json!({"bucket_start": start.to_string(), "count": n.to_string()}))
        .collect();
    Some(rows)
}

/// The rows a search finds: the lines in its time range, newest first, only the fields asked.
fn search(
    form: &[(String, String)],
    warning: Option<&str>,
    extra_lines: &[(f64, Value)],
) -> (StatusCode, Value) {
    let spl = value(form, "search").unwrap_or_default();
    let messages: Vec<Value> = warning
        .map(|text| json!({"type": "WARN", "text": text}))
        .into_iter()
        .collect();
    let mut columns = Vec::new();
    let base = spl.rsplit_once(" | head ").map_or(spl, |(base, _)| base);
    let rows: Vec<Value> = if let Some(rows) = counted(spl, form) {
        rows
    } else if let Some(asked) = asked(spl) {
        let number = |key| value(form, key).and_then(|v| v.parse::<f64>().ok());
        let (from, to) = (number("earliest_time"), number("latest_time"));
        let count: usize = value(form, "count")
            .and_then(|v| v.parse().ok())
            .unwrap_or(100);
        let fields: Vec<&str> = form
            .iter()
            .filter(|(k, _)| k == "f")
            .map(|(_, v)| v.as_str())
            .collect();
        let mut lines: Vec<(f64, Value)> = gw_lines()
            .into_iter()
            .chain(extra_lines.iter().cloned())
            .filter(|(at, _)| from.is_none_or(|f| *at >= f) && to.is_none_or(|t| *at < t))
            .filter(|(_, row)| (asked.keep)(row))
            .collect();
        lines.sort_by(|a, b| b.0.total_cmp(&a.0));
        if asked.oldest_first {
            lines.reverse();
        }
        lines
            .into_iter()
            .take(count.min(asked.head.unwrap_or(usize::MAX)))
            .map(|(_, row)| {
                let mut row = row.as_object().cloned().unwrap();
                if !fields.is_empty() && !fields.contains(&"*") {
                    row.retain(|k, _| fields.contains(&k.as_str()));
                }
                Value::Object(row)
            })
            .collect()
    } else if base == format!("search {COUNTS}") {
        columns = vec![json!({"name": "host"}), json!({"name": "count"})];
        vec![
            json!({"host": "gw-1", "count": "12"}),
            json!({"host": "gw-2", "count": "3"}),
        ]
    } else if base == format!("search {BROKEN}") {
        let text = "Error in 'rex' command: Encountered the following error while compiling the regex '(?<x': Regex: missing closing parenthesis.";
        let body = json!({"messages": [{"type": "FATAL", "text": text}]});
        return (StatusCode::BAD_REQUEST, body);
    } else {
        Vec::new()
    };
    let body = json!({
        "preview": false, "init_offset": 0, "messages": messages,
        "fields": columns, "results": rows, "highlighted": {}
    });
    (StatusCode::OK, body)
}

pub async fn serve(
    State(world): State<Shared>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: String,
) -> (StatusCode, HeaderMap, String) {
    let path = uri.path().to_owned();
    let form = form(&body);
    let (fail, retry_after, warning, many, fired_delay, extra_lines) = {
        let mut world = world.lock().unwrap();
        let query = uri.query().unwrap_or_default();
        world.calls.push(format!("{method} {path}?{query}"));
        if method == Method::POST {
            world.searches.push(form.clone());
        }
        (
            world.fail,
            world.retry_after,
            world.warning,
            world.fired_many,
            world.fired_delay,
            world.extra_lines.clone(),
        )
    };
    let query = self::form(uri.query().unwrap_or_default());
    if let Some((part, status)) = fail
        && path.contains(part)
    {
        let mut reply_headers = HeaderMap::new();
        if let Some(value) = retry_after {
            reply_headers.insert(header::RETRY_AFTER, value.parse().unwrap());
        }
        return (
            StatusCode::from_u16(status).unwrap(),
            reply_headers,
            "{}".into(),
        );
    }
    let auth = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok());
    if auth != Some(&format!("Bearer {SPLUNK_TOKEN}")) {
        let body =
            json!({"messages": [{"type": "WARN", "text": "call not properly authenticated"}]});
        return (StatusCode::UNAUTHORIZED, HeaderMap::new(), body.to_string());
    }
    if value(&query, "output_mode") != Some("json") {
        return (StatusCode::OK, HeaderMap::new(), "<feed/>".into());
    }
    match (method, path.as_str()) {
        (Method::GET, "/services/authentication/current-context") => {
            let body = json!({"entry": [{"name": "context", "content": {
                "username": "svc-zzz", "realname": "Zed Ward", "roles": ["user"]
            }}]});
            (StatusCode::OK, HeaderMap::new(), body.to_string())
        }
        (Method::POST, "/services/search/jobs") => {
            let (status, body) = search(&form, warning, &extra_lines);
            (status, HeaderMap::new(), body.to_string())
        }
        (Method::GET, "/servicesNS/-/-/alerts/fired_alerts/-") => {
            let sorted = value(&query, "sort_key") == Some("trigger_time")
                && value(&query, "sort_dir") == Some("desc");
            if !sorted {
                return (StatusCode::BAD_REQUEST, HeaderMap::new(), "{}".into());
            }
            if let Some(delay) = fired_delay {
                tokio::time::sleep(delay).await;
            }
            (
                StatusCode::OK,
                HeaderMap::new(),
                fired_page(&query, many).to_string(),
            )
        }
        (Method::GET, path) if path.starts_with("/servicesNS/-/") => {
            let Some(rest) = path.strip_prefix("/servicesNS/-/") else {
                return (StatusCode::NOT_FOUND, HeaderMap::new(), "{}".into());
            };
            let Some((app, name)) = rest.split_once("/saved/searches/") else {
                return (StatusCode::NOT_FOUND, HeaderMap::new(), "{}".into());
            };
            let known = app == "search"
                && matches!(
                    name,
                    "custody-gw-errors" | "custody%20gw%20silence" | "spot-fix-api-bork-uat"
                );
            if known {
                let body = json!({
                    "entry": [{
                        "name": name,
                        "acl": {"app": app},
                        "content": {}
                    }]
                });
                (StatusCode::OK, HeaderMap::new(), body.to_string())
            } else {
                let body = json!({"messages": [{"type": "ERROR", "text": "Not Found"}]});
                (StatusCode::NOT_FOUND, HeaderMap::new(), body.to_string())
            }
        }
        _ => (StatusCode::NOT_FOUND, HeaderMap::new(), "{}".into()),
    }
}

pub async fn fake_splunk(world: Shared) -> String {
    let app = Router::new().fallback(serve).with_state(world);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

pub fn query(name: &str, spl: &str, max_lines: u32) -> Query {
    Query {
        name: name.into(),
        spl: spl.into(),
        max_lines,
        count: None,
    }
}

pub fn counted_query(name: &str, spl: &str, min: Option<u32>, max: Option<u32>) -> Query {
    Query {
        count: Some(Count {
            min,
            max,
            bucket_minutes: 5,
        }),
        ..query(name, spl, 50)
    }
}

pub async fn session(world: &Shared) -> Session {
    let base_url = Url::parse(&fake_splunk(world.clone()).await).unwrap();
    let token = Secret::new(SPLUNK_TOKEN);
    Session {
        splunk: Splunk::new(&base_url, token.clone(), 600).unwrap(),
        me: User {
            username: "svc-zzz".into(),
            realname: Some("Zed Ward".into()),
        },
        config: Config {
            base_url,
            token,
            queries: vec![
                query("gw-errors", GW_ERRORS, 50),
                query("few", GW_ERRORS, 2),
                query("counts", COUNTS, 50),
                query("broken", BROKEN, 50),
                counted_query("quiet", GW_ERRORS, Some(1), None),
                counted_query("noisy", GW_ERRORS, None, Some(0)),
                counted_query("table-count", COUNTS, None, Some(5)),
            ],
            owners: vec![CUSTODY.to_owned(), SPOT.to_owned()],
            interval_minutes: 2,
            budget_per_min: 600,
        },
        fired_alerts: splunk_bridge::alerts::FiredCache::default(),
    }
}

pub fn searches(world: &Shared) -> Vec<Vec<(String, String)>> {
    world.lock().unwrap().searches.clone()
}

pub fn calls(world: &Shared) -> Vec<String> {
    world.lock().unwrap().calls.clone()
}

pub fn now() -> Timestamp {
    Timestamp::parse("2026-12-15T10:00:00Z").unwrap()
}

pub fn window() -> Window {
    let at = |s: &str| Timestamp::parse(s).unwrap();
    Window::new(at("2026-12-15T09:50:00Z"), at("2026-12-15T10:00:00Z")).unwrap()
}

pub fn complete(scanned: Scanned) -> Vec<Event> {
    match scanned {
        Scanned::Complete(events) => events,
        other => panic!("not complete: {other:?}"),
    }
}

pub fn ids(events: &[Event]) -> Vec<String> {
    events.iter().map(|e| e.id.as_str().to_owned()).collect()
}

pub fn json_of(event: &Event) -> Value {
    serde_json::to_value(event).unwrap()
}

pub fn find(events: &[Event], id: &str) -> Value {
    json_of(events.iter().find(|e| e.id.as_str() == id).unwrap())
}

pub async fn put_settings(base: &str, values: Value, secrets: Value) -> u16 {
    let http = reqwest::Client::new();
    let url = format!("{base}/v1/settings");
    let current = http.get(&url).bearer_auth(TOKEN).send().await.unwrap();
    let current: Value = serde_json::from_slice(&current.bytes().await.unwrap()).unwrap();
    let body = json!({"base_revision": current["revision"], "values": values, "secrets": secrets});
    let response = http
        .put(&url)
        .bearer_auth(TOKEN)
        .header("content-type", "application/json")
        .body(body.to_string())
        .send()
        .await
        .unwrap();
    response.status().as_u16()
}

pub fn reports(seen: &[Seen]) -> Vec<(usize, Value)> {
    seen.iter()
        .enumerate()
        .filter(|(_, s)| s.path == "/v1/scans")
        .flat_map(|(i, s)| {
            let scans = s.body["scans"].as_array().cloned().unwrap_or_default();
            scans.into_iter().map(move |r| (i, r))
        })
        .collect()
}

/// A configured bridge that watches `gw-errors`, whose first scan is done.
pub struct Started {
    pub world: Shared,
    pub daemon: FakeDaemon,
    pub base: String,
    pub clock: FakeClock,
    _running: Running,
    _dir: TempDir,
}

impl Started {
    /// The outcome pushed for a request, once it is.
    pub async fn outcome(&self, request_id: &str) -> Value {
        let find =
            |outcomes: Vec<Value>| outcomes.into_iter().find(|o| o["request_id"] == request_id);
        self.daemon
            .wait_for(WITHIN, |_| find(self.daemon.outcomes()).is_some())
            .await;
        find(self.daemon.outcomes()).unwrap()
    }

    /// `POST` to the bridge: the status and the body.
    pub async fn post(&self, path: &str, body: &Value) -> (u16, Value) {
        let response = reqwest::Client::new()
            .post(format!("{}{path}", self.base))
            .bearer_auth(TOKEN)
            .header("content-type", "application/json")
            .body(body.to_string())
            .send()
            .await
            .unwrap();
        let status = response.status().as_u16();
        let body = response.bytes().await.unwrap();
        (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
    }
}

pub async fn start() -> Started {
    start_with(json!({"queries": [{"name": "gw-errors", "query": GW_ERRORS}]})).await
}

/// A bridge with these settings and the fake Splunk's URL, whose first scan is done.
pub async fn start_with(mut values: Value) -> Started {
    let world = Shared::default();
    let splunk = fake_splunk(world.clone()).await;
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let clock = FakeClock::manual_at(now());
    let running = Sdk::new(SplunkBridge::new(), testing::env(&daemon.url, dir.path()))
        .clock(clock.clone())
        .log(Lines::default().log())
        .start()
        .await
        .unwrap();
    let base = running
        .base_url()
        .endpoint("")
        .trim_end_matches('/')
        .to_owned();
    values["base_url"] = json!(splunk);
    let status = put_settings(&base, values, json!({"token": SPLUNK_TOKEN})).await;
    assert_eq!(status, 200);
    daemon
        .wait_for(WITHIN, |seen| !reports(seen).is_empty())
        .await;
    Started {
        world,
        daemon,
        base,
        clock,
        _running: running,
        _dir: dir,
    }
}
