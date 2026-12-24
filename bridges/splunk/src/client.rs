//! The Splunk REST API, as far as the bridge uses it.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use armageddon_proto::{Secret, Timestamp};
use reqwest::header::{CONTENT_TYPE, HeaderMap, RETRY_AFTER};
use reqwest::{Method, StatusCode, Url};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

const TIMEOUT: Duration = Duration::from_secs(30);
/// A search over a few minutes of logs takes seconds, but a busy Splunk queues it first.
const SEARCH_TIMEOUT: Duration = Duration::from_secs(120);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const USER_AGENT: &str = concat!("armageddon-splunk-bridge/", env!("CARGO_PKG_VERSION"));

/// The fields of a log line: its time and text, Splunk's address for it, and its source.
pub const LINE_FIELDS: [&str; 8] = [
    "_time",
    "_raw",
    "_bkt",
    "_cd",
    "index",
    "host",
    "source",
    "sourcetype",
];

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Splunk refused the token")]
    Unauthorized,
    #[error("Splunk rate-limited the bridge")]
    RateLimited { retry_after: Option<Duration> },
    #[error("Splunk refused the search: {0}")]
    Rejected(String),
    #[error("Splunk answered HTTP {status} for {path}")]
    Status { status: u16, path: String },
    #[error("Splunk can't be reached: {0}")]
    Network(String),
    /// It was reached, but took too long. A search over less time can be faster.
    #[error("Splunk didn't answer within {} seconds", .0.as_secs())]
    Timeout(Duration),
    #[error("Splunk's answer for {path} can't be read: {why}")]
    Decode { path: String, why: String },
}

/// The user the token belongs to, as `authentication/current-context` gives it.
#[derive(Clone, Debug, Deserialize)]
pub struct User {
    pub username: String,
    #[serde(default)]
    pub realname: Option<String>,
}

/// A note Splunk adds to an answer: its type (`INFO`, `WARN`, `ERROR`, `FATAL`) and text.
#[derive(Clone, Debug, Deserialize)]
pub struct Message {
    #[serde(rename = "type", default)]
    pub kind: String,
    #[serde(default)]
    pub text: String,
}

impl Message {
    /// Whether it says that something in the search went wrong.
    pub fn is_problem(&self) -> bool {
        matches!(self.kind.as_str(), "WARN" | "ERROR" | "FATAL")
    }
}

/// Every field of a line: Splunk leaves out its own `_` fields unless they are asked by name.
pub const ALL_FIELDS: [&str; 5] = ["*", "_time", "_raw", "_bkt", "_cd"];

/// What a search found: each row as Splunk gives it, its columns, and Splunk's notes on it.
#[derive(Debug, Default, Deserialize)]
pub struct Results {
    #[serde(default)]
    pub results: Vec<Map<String, Value>>,
    #[serde(default)]
    pub fields: Vec<Value>,
    #[serde(default)]
    pub messages: Vec<Message>,
}

impl Results {
    /// The columns in Splunk's order. Splunk gives each as `{"name": ...}`.
    pub fn field_names(&self) -> Vec<&str> {
        self.fields
            .iter()
            .filter_map(|field| match field {
                Value::String(name) => Some(name.as_str()),
                other => other.get("name").and_then(Value::as_str),
            })
            .collect()
    }
}

/// A search to run over `[earliest, latest)`, for at most `count` rows of `fields`.
#[derive(Clone, Copy, Debug)]
pub struct Search<'a> {
    pub spl: &'a str,
    pub earliest: Timestamp,
    pub latest: Timestamp,
    pub count: usize,
    pub fields: &'a [&'a str],
}

/// Splunk wraps each answer about its objects in a feed of entries.
#[derive(Debug, Deserialize)]
struct Feed<T> {
    entry: Vec<Entry<T>>,
}

/// One page of fired alerts, newest first.
#[derive(Debug, Default, Deserialize)]
pub struct FiredPage {
    #[serde(default)]
    pub entry: Vec<Fired>,
}

/// One firing of an alert: Splunk names it by the alert's job and the trigger time.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct Fired {
    pub name: String,
    #[serde(default)]
    pub acl: Acl,
    #[serde(default)]
    pub content: FiredContent,
}

/// Who owns a Splunk object, and in which app it lives.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct Acl {
    #[serde(default)]
    pub app: String,
    #[serde(default)]
    pub owner: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct FiredContent {
    #[serde(default)]
    pub savedsearch_name: String,
    #[serde(default)]
    pub sid: String,
    /// Splunk gives these as numbers or as text.
    #[serde(default)]
    pub severity: Option<Value>,
    #[serde(default)]
    pub trigger_time: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct Entry<T> {
    content: T,
}

#[derive(Debug, Default, Deserialize)]
struct SavedSearchFeed {
    #[serde(default)]
    entry: Vec<Value>,
}

#[derive(Debug, Default, Deserialize)]
struct Messages {
    #[serde(default)]
    messages: Vec<Message>,
}

#[derive(Clone)]
pub struct Splunk {
    http: reqwest::Client,
    api: Url,
    token: Secret,
    budget: Arc<Budget>,
    /// Its calls wait until the budget has enough left for the others.
    patient: bool,
}

impl Splunk {
    pub fn new(base_url: &Url, token: Secret, budget_per_min: u32) -> Result<Self, Error> {
        let api = format!("{}/", base_url.as_str().trim_end_matches('/'));
        let api = Url::parse(&api).map_err(|e| Error::Network(e.to_string()))?;
        let http = reqwest::Client::builder()
            .timeout(TIMEOUT)
            .connect_timeout(CONNECT_TIMEOUT)
            // The token must never go to the host of a redirect.
            .redirect(reqwest::redirect::Policy::none())
            .https_only(api.scheme() == "https")
            .user_agent(USER_AGENT)
            .build()
            .map_err(|e| Error::Network(chain(&e)))?;
        Ok(Self {
            http,
            api,
            token,
            budget: Arc::new(Budget::new(budget_per_min)),
            patient: false,
        })
    }

    /// The same Splunk and the same budget, for work that takes only what the live scans leave.
    pub fn patient(&self) -> Self {
        Self {
            patient: true,
            ..self.clone()
        }
    }

    pub async fn current_user(&self) -> Result<User, Error> {
        let path = "services/authentication/current-context";
        let feed: Feed<User> = self.send(Method::GET, path, &[], None, TIMEOUT).await?;
        feed.entry
            .into_iter()
            .next()
            .map(|entry| entry.content)
            .ok_or_else(|| Error::Decode {
                path: path.to_owned(),
                why: "no entry".to_owned(),
            })
    }

    /// Runs a search and waits for its rows. Splunk keeps no job for it afterwards.
    pub async fn search(&self, search: &Search<'_>) -> Result<Results, Error> {
        let mut form = vec![
            ("search", command(search.spl)),
            ("earliest_time", epoch(search.earliest)),
            ("latest_time", epoch(search.latest)),
            ("exec_mode", "oneshot".to_owned()),
            ("count", search.count.to_string()),
        ];
        for field in search.fields {
            form.push(("f", (*field).to_owned()));
        }
        let path = "services/search/jobs";
        self.send(Method::POST, path, &[], Some(&form), SEARCH_TIMEOUT)
            .await
    }

    /// Up to `count` fired alerts from `offset`, newest first, of every alert the user sees.
    pub async fn fired_alerts(&self, offset: usize, count: usize) -> Result<FiredPage, Error> {
        let query = [
            ("count", count.to_string()),
            ("offset", offset.to_string()),
            ("sort_key", "trigger_time".to_owned()),
            ("sort_dir", "desc".to_owned()),
        ];
        let path = "servicesNS/-/-/alerts/fired_alerts/-";
        self.send(Method::GET, path, &query, None, TIMEOUT).await
    }

    /// Whether a saved search in `app` with `name` exists (read-only `GET`).
    pub async fn saved_search_exists(&self, app: &str, name: &str) -> Result<bool, Error> {
        let mut url = self.api.clone();
        url.path_segments_mut()
            .map_err(|()| Error::Network("Splunk URL can't take a path".to_owned()))?
            .pop_if_empty()
            .extend(["servicesNS", "-", app, "saved", "searches", name]);
        let path = "servicesNS/-/saved/searches";
        match self
            .send_url::<SavedSearchFeed>(Method::GET, url, path, &[], None, TIMEOUT)
            .await
        {
            Ok(feed) => Ok(!feed.entry.is_empty()),
            Err(Error::Status { status: 404, .. }) => Ok(false),
            Err(other) => Err(other),
        }
    }

    async fn send<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, String)],
        form: Option<&[(&str, String)]>,
        timeout: Duration,
    ) -> Result<T, Error> {
        let url = self
            .api
            .join(path)
            .map_err(|e| Error::Network(e.to_string()))?;
        self.send_url(method, url, path, query, form, timeout).await
    }

    async fn send_url<T: DeserializeOwned>(
        &self,
        method: Method,
        mut url: Url,
        path: &str,
        query: &[(&str, String)],
        form: Option<&[(&str, String)]>,
        timeout: Duration,
    ) -> Result<T, Error> {
        {
            let mut pairs = url.query_pairs_mut();
            for (key, value) in query {
                pairs.append_pair(key, value);
            }
            pairs.append_pair("output_mode", "json");
        }
        let mut request = self
            .http
            .request(method, url)
            .bearer_auth(self.token.expose())
            .timeout(timeout);
        if let Some(form) = form {
            request = request
                .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(encode(form));
        }
        if self.patient {
            self.budget.take_spare().await;
        } else {
            self.budget.take().await;
        }
        let response = request.send().await.map_err(|e| unanswered(e, timeout))?;
        let status = response.status();
        if status == StatusCode::UNAUTHORIZED {
            return Err(Error::Unauthorized);
        }
        if status == StatusCode::TOO_MANY_REQUESTS {
            return Err(Error::RateLimited {
                retry_after: retry_after(response.headers()),
            });
        }
        let body = response.bytes().await.map_err(|e| unanswered(e, timeout))?;
        if status == StatusCode::BAD_REQUEST {
            // Splunk says why it can't run a search, e.g. that the SPL doesn't parse.
            let said = serde_json::from_slice::<Messages>(&body).unwrap_or_default();
            let texts: Vec<&str> = said
                .messages
                .iter()
                .map(|m| m.text.trim())
                .filter(|t| !t.is_empty())
                .collect();
            if !texts.is_empty() {
                return Err(Error::Rejected(texts.join(" ")));
            }
        }
        if !status.is_success() {
            return Err(Error::Status {
                status: status.as_u16(),
                path: path.to_owned(),
            });
        }
        serde_json::from_slice(&body).map_err(|e| Error::Decode {
            path: path.to_owned(),
            why: e.to_string(),
        })
    }
}

/// The SPL as Splunk runs it: a search starts with a command, `search` unless one is given.
pub fn command(spl: &str) -> String {
    let spl = spl.trim();
    let first: String = spl
        .chars()
        .take_while(char::is_ascii_alphabetic)
        .collect::<String>()
        .to_ascii_lowercase();
    let rest = spl.get(first.len()..).unwrap_or_default();
    let starts_with_search = first == "search" && rest.starts_with(char::is_whitespace);
    if spl.starts_with('|') || starts_with_search {
        spl.to_owned()
    } else {
        format!("search {spl}")
    }
}

/// Seconds since 1970 with milliseconds, as Splunk's time arguments take them.
pub fn epoch(at: Timestamp) -> String {
    let ms = at.as_jiff().as_millisecond();
    format!("{}.{:03}", ms.div_euclid(1000), ms.rem_euclid(1000))
}

/// A form body, as `application/x-www-form-urlencoded` asks.
fn encode(form: &[(&str, String)]) -> String {
    let mut body = String::new();
    for (i, (key, value)) in form.iter().enumerate() {
        if i > 0 {
            body.push('&');
        }
        push_encoded(&mut body, key);
        body.push('=');
        push_encoded(&mut body, value);
    }
    body
}

fn push_encoded(out: &mut String, text: &str) {
    for b in text.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => {
                out.push(char::from(b));
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
}

/// A reservation-based token bucket (GCRA): `per_min` requests a minute, with bursts of up to
/// 10 seconds' worth. Each caller atomically reserves its own staggered slot without re-locking.
struct Budget {
    epoch: Instant,
    interval: Duration,
    burst_allowance: Duration,
    next: Mutex<Duration>,
}

impl Budget {
    fn new(per_min: u32) -> Self {
        let per_min = f64::from(per_min.max(1));
        let capacity = (per_min / 6.0).max(1.0);
        let interval = Duration::from_secs_f64(60.0 / per_min);
        let burst_allowance = interval.mul_f64((capacity - 1.0).max(0.0));
        Self {
            epoch: Instant::now(),
            interval,
            burst_allowance,
            next: Mutex::new(Duration::ZERO),
        }
    }

    fn reserve_at(&self, elapsed: Duration) -> Duration {
        let mut next = self.next.lock().unwrap_or_else(PoisonError::into_inner);
        let slot = (*next).max(elapsed);
        *next = slot.saturating_add(self.interval);
        slot.saturating_sub(elapsed.saturating_add(self.burst_allowance))
    }

    async fn take(&self) {
        let wait = self.reserve_at(Instant::now().saturating_duration_since(self.epoch));
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
    }

    /// A slot, if half a burst stays for others after it. Else how long that takes, if nobody
    /// else comes.
    fn reserve_spare_at(&self, elapsed: Duration) -> Result<(), Duration> {
        let mut next = self.next.lock().unwrap_or_else(PoisonError::into_inner);
        let slot = (*next).max(elapsed);
        let wait = slot.saturating_sub(elapsed.saturating_add(self.burst_allowance / 2));
        if wait.is_zero() {
            *next = slot.saturating_add(self.interval);
            return Ok(());
        }
        Err(wait.max(Duration::from_millis(1)))
    }

    async fn take_spare(&self) {
        while let Err(wait) =
            self.reserve_spare_at(Instant::now().saturating_duration_since(self.epoch))
        {
            tokio::time::sleep(wait).await;
        }
    }
}

fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let seconds = headers
        .get(RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse()
        .ok()?;
    Some(Duration::from_secs(seconds))
}

fn unanswered(error: reqwest::Error, timeout: Duration) -> Error {
    if error.is_timeout() && !error.is_connect() {
        Error::Timeout(timeout)
    } else {
        Error::Network(chain(&error.without_url()))
    }
}

/// reqwest's own message is vague: the cause is in its sources.
fn chain(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_search_starts_with_a_command() {
        assert_eq!(command(" index=app "), "search index=app");
        assert_eq!(command("Search index=app"), "Search index=app");
        assert_eq!(command("searchable"), "search searchable");
        assert_eq!(command("| tstats count"), "| tstats count");
    }

    #[tokio::test]
    async fn a_splunk_that_takes_too_long_is_not_out_of_reach() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let ask = async |url: &str| {
            let url = Url::parse(url).unwrap();
            let splunk = Splunk::new(&url, Secret::new("token"), 600).unwrap();
            let short = Duration::from_millis(50);
            let answer = splunk.send::<Results>(Method::POST, "jobs", &[], None, short);
            answer.await.unwrap_err()
        };
        // It takes the call, and says nothing.
        assert!(matches!(ask(&url).await, Error::Timeout(_)));
        drop(listener);
        assert!(matches!(ask(&url).await, Error::Network(_)));
    }

    #[test]
    fn times_are_seconds_with_milliseconds() {
        let at = |s: &str| Timestamp::parse(s).unwrap();
        assert_eq!(epoch(at("2026-12-15T10:00:00Z")), "1797328800.000");
        assert_eq!(epoch(at("2026-12-15T10:00:00.25Z")), "1797328800.250");
    }

    #[test]
    fn a_form_is_encoded_like_a_query() {
        let form = [
            (
                "search",
                "search index=app | stats count by host".to_owned(),
            ),
            ("f", "_raw".to_owned()),
        ];
        assert_eq!(
            encode(&form),
            "search=search+index%3Dapp+%7C+stats+count+by+host&f=_raw"
        );
        assert_eq!(encode(&[("q", "é\"&".to_owned())]), "q=%C3%A9%22%26");
    }

    #[test]
    fn budget_allows_burst_and_staggers_reservations() {
        // 120 req/min -> 0.5s interval, 20-request burst (10s worth).
        let budget = Budget::new(120);
        for _ in 0..20 {
            assert_eq!(budget.reserve_at(Duration::ZERO), Duration::ZERO);
        }
        assert_eq!(
            budget.reserve_at(Duration::ZERO),
            Duration::from_millis(500)
        );
        assert_eq!(
            budget.reserve_at(Duration::ZERO),
            Duration::from_millis(1000)
        );
        assert_eq!(
            budget.reserve_at(Duration::ZERO),
            Duration::from_millis(1500)
        );

        // After idle time exceeding burst window, full burst recovers.
        let later = Duration::from_secs(30);
        for _ in 0..20 {
            assert_eq!(budget.reserve_at(later), Duration::ZERO);
        }
        assert_eq!(budget.reserve_at(later), Duration::from_millis(500));

        // 1 req/min -> 1-request burst, then 60s spacing.
        let slow = Budget::new(1);
        assert_eq!(slow.reserve_at(Duration::ZERO), Duration::ZERO);
        assert_eq!(slow.reserve_at(Duration::ZERO), Duration::from_secs(60));
        assert_eq!(slow.reserve_at(Duration::ZERO), Duration::from_secs(120));
    }

    #[test]
    fn patient_work_leaves_half_a_burst_for_the_live_scans() {
        // 2 a second, in bursts of 20.
        let budget = Budget::new(120);
        let spare = (0..100).take_while(|_| budget.reserve_spare_at(Duration::ZERO).is_ok());
        assert_eq!(spare.count(), 10);
        let wait = budget.reserve_spare_at(Duration::ZERO).unwrap_err();
        assert_eq!(wait, Duration::from_millis(250));
        // A live scan has the rest at once, and patient work waits until it is there again.
        for i in 0..10 {
            assert_eq!(
                budget.reserve_at(Duration::ZERO),
                Duration::ZERO,
                "live {i}"
            );
        }
        let later = Duration::from_secs(5);
        assert!(budget.reserve_spare_at(later).is_err());
        assert_eq!(budget.reserve_spare_at(later * 2), Ok(()));
        // The smallest budget has no half to leave.
        let slow = Budget::new(1);
        assert_eq!(slow.reserve_spare_at(Duration::ZERO), Ok(()));
        let wait = slow.reserve_spare_at(Duration::ZERO).unwrap_err();
        assert_eq!(wait, Duration::from_secs(60));
    }

    #[tokio::test]
    async fn budget_take_staggers_concurrent_callers_without_thundering_herd() {
        let budget = std::sync::Arc::new(Budget {
            epoch: Instant::now(),
            interval: Duration::from_millis(15),
            burst_allowance: Duration::from_millis(15), // 2 immediate slots
            next: Mutex::new(Duration::ZERO),
        });
        let start = Instant::now();
        let mut handles = Vec::new();
        for _ in 0..5 {
            let b = budget.clone();
            handles.push(tokio::spawn(async move {
                b.take().await;
                start.elapsed()
            }));
        }
        let mut completed = Vec::new();
        for handle in handles {
            completed.push(handle.await.unwrap());
        }
        completed.sort();
        // 2 burst + 3 staggered slots at ~15ms, ~30ms, ~45ms -> last finishes at >= 40ms.
        assert!(
            completed[4] >= Duration::from_millis(40),
            "expected staggered completion >= 40ms, got {completed:?}"
        );
    }
}
