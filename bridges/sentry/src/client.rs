//! The Sentry web API (`/api/0/`), as far as the bridge uses it.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use armageddon_proto::Secret;
use reqwest::header::{HeaderMap, LINK, RETRY_AFTER};
use reqwest::{Method, StatusCode, Url};
use serde::Deserialize;
use serde::de::{DeserializeOwned, IgnoredAny};
use serde_json::{Map, Value, json};

use crate::model::{Activities, Activity, Issue, IssueEvent};

/// Sentry's issue search across every project can take more than 30 s.
const TIMEOUT: Duration = Duration::from_secs(60);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const USER_AGENT: &str = concat!("armageddon-sentry-bridge/", env!("CARGO_PKG_VERSION"));
const MAX_PER_PAGE: usize = 100;
const MAX_WHY_CHARS: usize = 300;
/// How many of an issue's newest activities Sentry gives, with no way to page further.
pub const ACTIVITY_LIMIT: usize = 100;

/// A list read page by page. `complete` is false when the page limit cut it.
#[derive(Debug)]
pub struct Paged<T> {
    pub items: Vec<T>,
    pub complete: bool,
}

/// One search of the issue list.
#[derive(Debug)]
pub struct IssueSearch<'a> {
    /// In Sentry's own search syntax.
    pub query: String,
    pub sort: &'static str,
    /// Only issues with events in this period, before now.
    pub stats_period: &'static str,
    /// Project ids. `-1` is every project the user can see.
    pub projects: &'a [String],
    pub environments: &'a [String],
    pub per_page: usize,
    pub max_pages: u32,
    /// No page after the first is asked for after this.
    pub until: Option<Instant>,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Sentry refused the token")]
    Unauthorized,
    #[error("Sentry rate-limited the bridge")]
    RateLimited { retry_after: Option<Duration> },
    #[error("Sentry answered HTTP {status} for {path}")]
    Status { status: u16, path: String },
    #[error("Sentry can't be reached: {0}")]
    Network(String),
    #[error("Sentry's answer for {path} can't be read: {why}")]
    Decode { path: String, why: String },
    /// A write went out, and its answer was lost: it may have happened.
    #[error("Sentry did not answer: {0}")]
    NoAnswer(String),
    /// Sentry refused a write with HTTP 400, in its own words.
    #[error("Sentry refused the write: {why}")]
    Refused { why: String },
}

/// The token's user, as `GET /users/me/` gives it.
#[derive(Clone, Debug, Deserialize)]
pub struct User {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub username: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Organization {
    pub id: String,
    pub slug: String,
    #[serde(default)]
    pub name: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Project {
    pub id: String,
    pub slug: String,
    #[serde(default)]
    pub name: String,
}

#[derive(Clone)]
pub struct Sentry {
    http: reqwest::Client,
    api: Url,
    token: Secret,
    budget: Arc<Budget>,
    /// Its calls wait until the budget has enough left for the others.
    patient: bool,
}

impl Sentry {
    pub fn new(base_url: &Url, token: Secret, budget_per_min: u32) -> Result<Self, Error> {
        let api = format!("{}/api/0/", base_url.as_str().trim_end_matches('/'));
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

    /// The same Sentry and the same budget, for work that takes only what the live scans leave.
    pub fn patient(&self) -> Self {
        Self {
            patient: true,
            ..self.clone()
        }
    }

    pub async fn current_user(&self) -> Result<User, Error> {
        self.get("users/me/", &[]).await
    }

    /// `org` is a slug that settings checked, so it is safe in a path.
    pub async fn organization(&self, org: &str) -> Result<Organization, Error> {
        self.get(&format!("organizations/{org}/"), &[]).await
    }

    pub async fn project(&self, org: &str, slug: &str) -> Result<Project, Error> {
        self.get(&format!("projects/{org}/{slug}/"), &[]).await
    }

    /// The issues that match `search`, page by page.
    pub async fn issues(&self, org: &str, search: &IssueSearch<'_>) -> Result<Paged<Issue>, Error> {
        let path = format!("organizations/{org}/issues/");
        let mut query = vec![
            ("query", search.query.clone()),
            ("sort", search.sort.to_owned()),
            ("statsPeriod", search.stats_period.to_owned()),
            ("limit", search.per_page.clamp(1, MAX_PER_PAGE).to_string()),
        ];
        // Each of these costs Sentry one more query for each page.
        for part in ["stats", "lifetime", "filtered", "unhandled"] {
            query.push(("collapse", part.to_owned()));
        }
        for project in search.projects {
            query.push(("project", project.clone()));
        }
        for environment in search.environments {
            query.push(("environment", environment.clone()));
        }
        let mut items = Vec::new();
        let mut cursor: Option<String> = None;
        for page in 0..search.max_pages.max(1) {
            if page > 0 && search.until.is_some_and(|until| Instant::now() >= until) {
                break;
            }
            let mut paged = query.clone();
            if let Some(cursor) = cursor.take() {
                paged.push(("cursor", cursor));
            }
            let (batch, next): (Vec<Issue>, _) =
                self.send(Method::GET, &path, &paged, None).await?;
            items.extend(batch);
            match next {
                Some(next) => cursor = Some(next),
                None => {
                    return Ok(Paged {
                        items,
                        complete: true,
                    });
                }
            }
        }
        Ok(Paged {
            items,
            complete: false,
        })
    }

    /// An issue's newest activities, newest first: Sentry gives up to [`ACTIVITY_LIMIT`].
    pub async fn activities(&self, org: &str, issue: &str) -> Result<Vec<Activity>, Error> {
        let path = format!(
            "organizations/{org}/issues/{}/activities/",
            issue_id(issue)?
        );
        let activities: Activities = self.get(&path, &[]).await?;
        Ok(activities.activity)
    }

    pub async fn issue(&self, org: &str, id: &str) -> Result<Issue, Error> {
        let path = format!("organizations/{org}/issues/{}/", issue_id(id)?);
        self.get(&path, &[]).await
    }

    /// The issue's latest event, with its exception and stack trace.
    pub async fn latest_event(&self, org: &str, issue: &str) -> Result<IssueEvent, Error> {
        let path = format!(
            "organizations/{org}/issues/{}/events/latest/",
            issue_id(issue)?
        );
        self.get(&path, &[]).await
    }

    /// A comment on the issue. Sentry shows it as markdown.
    pub async fn add_comment(&self, org: &str, issue: &str, text: &str) -> Result<Activity, Error> {
        let path = format!("organizations/{org}/issues/{}/comments/", issue_id(issue)?);
        let body = json!({ "text": text });
        Ok(self.send(Method::POST, &path, &[], Some(&body)).await?.0)
    }

    /// Changes the fields in `changes`, such as the status or the assignee.
    pub async fn update_issue(&self, org: &str, issue: &str, changes: &Value) -> Result<(), Error> {
        let path = format!("organizations/{org}/issues/{}/", issue_id(issue)?);
        let _: (IgnoredAny, _) = self.send(Method::PUT, &path, &[], Some(changes)).await?;
        Ok(())
    }

    async fn get<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, String)],
    ) -> Result<T, Error> {
        Ok(self.send(Method::GET, path, query, None).await?.0)
    }

    /// The answer and its next page cursor. A call with a body is a write.
    async fn send<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, String)],
        body: Option<&Value>,
    ) -> Result<(T, Option<String>), Error> {
        let mut url = self
            .api
            .join(path)
            .map_err(|e| Error::Network(e.to_string()))?;
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        let mut request = self
            .http
            .request(method, url)
            .bearer_auth(self.token.expose());
        if let Some(body) = body {
            request = request
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body.to_string());
        }
        let write = body.is_some();
        let lost = |e: reqwest::Error, sent: bool| {
            let why = chain(&e.without_url());
            if write && sent {
                Error::NoAnswer(why)
            } else {
                Error::Network(why)
            }
        };
        if self.patient {
            self.budget.take_spare().await;
        } else {
            self.budget.take().await;
        }
        // Past the connect, Sentry may have got the write and done it.
        let response = request.send().await.map_err(|e| {
            let sent = !e.is_connect() && !e.is_builder();
            lost(e, sent)
        })?;
        let status = response.status();
        if status == StatusCode::UNAUTHORIZED {
            return Err(Error::Unauthorized);
        }
        if status == StatusCode::TOO_MANY_REQUESTS {
            return Err(Error::RateLimited {
                retry_after: retry_after(response.headers()),
            });
        }
        if write && status == StatusCode::BAD_REQUEST {
            let body = response.bytes().await.unwrap_or_default();
            return Err(Error::Refused { why: why(&body) });
        }
        if !status.is_success() {
            return Err(Error::Status {
                status: status.as_u16(),
                path: path.to_owned(),
            });
        }
        let next = next_cursor(response.headers());
        let body = response.bytes().await.map_err(|e| lost(e, true))?;
        let value = serde_json::from_slice(&body).map_err(|e| Error::Decode {
            path: path.to_owned(),
            why: e.to_string(),
        })?;
        Ok((value, next))
    }
}

/// Sentry's own words for a refused write, on one line.
fn why(body: &[u8]) -> String {
    let refusal: Map<String, Value> = serde_json::from_slice(body).unwrap_or_default();
    let mut parts = Vec::new();
    for (field, message) in refusal {
        let messages = match message {
            Value::String(text) => vec![text],
            Value::Array(items) => items
                .into_iter()
                .map(|item| match item {
                    Value::String(text) => text,
                    other => other.to_string(),
                })
                .collect(),
            other => vec![other.to_string()],
        };
        for text in messages {
            if field == "detail" || field == "non_field_errors" {
                parts.push(text);
            } else {
                parts.push(format!("{field}: {text}"));
            }
        }
    }
    let text: String = parts
        .join("; ")
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(MAX_WHY_CHARS)
        .collect();
    if text.trim().is_empty() {
        "HTTP 400".to_owned()
    } else {
        text
    }
}

/// An issue id from Sentry, checked before it goes into a path.
fn issue_id(id: &str) -> Result<&str, Error> {
    if !id.is_empty() && id.len() <= 20 && id.bytes().all(|b| b.is_ascii_digit()) {
        return Ok(id);
    }
    Err(Error::Decode {
        path: "issues".to_owned(),
        why: format!("{id:?} is not an issue id"),
    })
}

/// The cursor of the next page in a `Link` header, when Sentry says it has results.
fn next_cursor(headers: &HeaderMap) -> Option<String> {
    let link = headers.get(LINK)?.to_str().ok()?;
    // A URL can't hold a raw `<`, so each link starts at one.
    link.split('<').skip(1).find_map(|part| {
        let (_, params) = part.split_once('>')?;
        let params: Vec<&str> = params
            .split(';')
            .map(|p| p.trim().trim_end_matches(',').trim())
            .collect();
        let has = |param: &str| params.contains(&param);
        if !has(r#"rel="next""#) || !has(r#"results="true""#) {
            return None;
        }
        params.iter().find_map(|p| {
            let cursor = p.strip_prefix("cursor=\"")?.strip_suffix('"')?;
            (!cursor.is_empty()).then(|| cursor.to_owned())
        })
    })
}

/// A reservation-based token bucket: `per_min` requests a minute, with bursts of up to 10
/// seconds' worth. Each caller locks once to reserve its slot (allowing negative token debt)
/// and sleeps once if needed, avoiding thundering-herd wakeups under concurrency.
struct Budget {
    per_min: f64,
    capacity: f64,
    state: Mutex<(f64, Instant)>,
}

impl Budget {
    fn new(per_min: u32) -> Self {
        Self::new_at(per_min, Instant::now())
    }

    fn new_at(per_min: u32, now: Instant) -> Self {
        let per_min = f64::from(per_min.max(1));
        let capacity = (per_min / 6.0).max(1.0);
        Self {
            per_min,
            capacity,
            state: Mutex::new((capacity, now)),
        }
    }

    fn refilled(&self, now: Instant) -> MutexGuard<'_, (f64, Instant)> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let elapsed = now.saturating_duration_since(state.1);
        let refill = elapsed.as_secs_f64() * self.per_min / 60.0;
        state.0 = (state.0 + refill).min(self.capacity);
        state.1 = now;
        state
    }

    fn reserve(&self, now: Instant) -> Duration {
        let mut state = self.refilled(now);
        state.0 -= 1.0;
        if state.0 >= 0.0 {
            Duration::ZERO
        } else {
            Duration::from_secs_f64((-state.0) * 60.0 / self.per_min)
        }
    }

    async fn take(&self) {
        let wait = self.reserve(Instant::now());
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
    }

    /// A slot, if half a burst stays for others after it. Else how long that takes, if nobody
    /// else comes.
    fn reserve_spare(&self, now: Instant) -> Result<(), Duration> {
        let mut state = self.refilled(now);
        let enough = (self.capacity / 2.0 + 1.0).min(self.capacity);
        if state.0 >= enough {
            state.0 -= 1.0;
            return Ok(());
        }
        let wait = (enough - state.0) * 60.0 / self.per_min;
        Err(Duration::from_secs_f64(wait).max(Duration::from_millis(1)))
    }

    async fn take_spare(&self) {
        while let Err(wait) = self.reserve_spare(Instant::now()) {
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
    use reqwest::header::HeaderValue;

    fn cursor(link: &str) -> Option<String> {
        let mut headers = HeaderMap::new();
        headers.insert(LINK, HeaderValue::from_str(link).unwrap());
        next_cursor(&headers)
    }

    #[test]
    fn the_next_cursor_comes_only_with_results() {
        let base =
            "https://us.sentry.io/api/0/organizations/acme/issues/?query=assigned:[me,my_teams]";
        let link = |results: &str| {
            format!(
                "<{base}&cursor=0:0:1>; rel=\"previous\"; results=\"false\"; cursor=\"0:0:1\", \
                 <{base}&cursor=0:100:0>; rel=\"next\"; results=\"{results}\"; cursor=\"0:100:0\""
            )
        };
        assert_eq!(cursor(&link("true")).as_deref(), Some("0:100:0"));
        assert_eq!(cursor(&link("false")), None);
        assert_eq!(cursor("garbage"), None);
    }

    #[test]
    fn a_refusal_is_in_sentry_words() {
        let why = |body: &str| why(body.as_bytes());
        assert_eq!(
            why(r#"{"detail":"You have already posted that comment."}"#),
            "You have already posted that comment."
        );
        assert_eq!(
            why(r#"{"text":["This field may not be blank."]}"#),
            "text: This field may not be blank."
        );
        assert_eq!(why("<html>"), "HTTP 400");
    }

    #[test]
    fn only_numbers_are_issue_ids() {
        assert!(issue_id("4567").is_ok());
        for bad in ["", "45a", "../x", "PAY-1"] {
            assert!(issue_id(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn budget_reserves_burst_then_spaces_slots_without_thundering_herd() {
        let start = Instant::now();
        // 240 req/min = 4 req/s (250 ms/req), 10 s burst capacity = 40.
        let budget = Budget::new_at(240, start);
        for i in 0..40 {
            assert_eq!(budget.reserve(start), Duration::ZERO, "burst {i}");
        }
        // Concurrent callers past burst each get a distinct future slot (no thundering herd).
        let waits: Vec<u128> = (0..4).map(|_| budget.reserve(start).as_millis()).collect();
        assert_eq!(waits, [250, 500, 750, 1000]);

        // 500 ms later, 2 tokens refilled (-4 -> -2), so the next caller reserves -3 (750 ms).
        let later = start + Duration::from_millis(500);
        assert_eq!(budget.reserve(later).as_millis(), 750);

        // After a long idle period, tokens refill and clamp at capacity (40).
        let after_idle = later + Duration::from_secs(60);
        for i in 0..40 {
            assert_eq!(
                budget.reserve(after_idle),
                Duration::ZERO,
                "refilled burst {i}"
            );
        }
        assert_eq!(budget.reserve(after_idle).as_millis(), 250);
    }

    #[test]
    fn patient_work_leaves_half_a_burst_for_the_live_scans() {
        let start = Instant::now();
        // 4 a second, in bursts of 40.
        let budget = Budget::new_at(240, start);
        let spare = (0..100).take_while(|_| budget.reserve_spare(start).is_ok());
        assert_eq!(spare.count(), 20);
        let wait = budget.reserve_spare(start).unwrap_err();
        assert_eq!(wait.as_millis(), 250);
        // A live scan has the rest at once, and patient work waits until it is there again.
        for i in 0..20 {
            assert_eq!(budget.reserve(start), Duration::ZERO, "live {i}");
        }
        let later = start + Duration::from_secs(5);
        assert_eq!(budget.reserve_spare(later).unwrap_err().as_millis(), 250);
        assert_eq!(
            budget.reserve_spare(later + Duration::from_millis(250)),
            Ok(())
        );
        // The smallest budget has no half to leave.
        let slow = Budget::new_at(1, start);
        assert_eq!(slow.reserve_spare(start), Ok(()));
        assert_eq!(slow.reserve_spare(start).unwrap_err().as_secs(), 60);
    }

    #[tokio::test]
    async fn budget_concurrent_take_throttles_smoothly() {
        // 1200 req/min = 20 req/s (50 ms/req), burst capacity = 200.
        // 204 concurrent callers: 200 pass immediately, 4 space out over 50..200 ms.
        let budget = Arc::new(Budget::new(1200));
        let started = Instant::now();
        let mut tasks = tokio::task::JoinSet::new();
        for _ in 0..204 {
            let budget = budget.clone();
            tasks.spawn(async move {
                budget.take().await;
            });
        }
        while let Some(res) = tasks.join_next().await {
            res.unwrap();
        }
        let elapsed = started.elapsed();
        assert!(
            elapsed >= Duration::from_millis(150),
            "expected post-burst spacing, finished in {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_secs(2),
            "expected smooth throughput without stalls, took {elapsed:?}"
        );
    }
}
