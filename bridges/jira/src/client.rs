//! The Jira Cloud REST API (v3), as far as the bridge uses it.
//!
//! A classic API token works at the site. A token with scopes works only through Atlassian's
//! gateway, at `/ex/jira/<cloudId>/`, so a token the site refuses is tried there too.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use armageddon_proto::{Secret, Timestamp};
use reqwest::header::{HeaderMap, RETRY_AFTER};
use reqwest::{Method, StatusCode, Url};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::model::{
    self, ChangelogPage, Comment, CommentPage, History, Issue, Project, SearchPage, Transition,
    TransitionsPage,
};

/// Atlassian's gateway for API tokens with scopes.
pub const GATEWAY: &str = "https://api.atlassian.com/";

const TIMEOUT: Duration = Duration::from_secs(45);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const USER_AGENT: &str = concat!("armageddon-jira-bridge/", env!("CARGO_PKG_VERSION"));
const MAX_CLOUD_ID: usize = 64;
const PER_PAGE: u64 = 100;
const MAX_SEARCH_PAGES: u32 = 10;
const MAX_CHANGELOG_PAGES: u32 = 10;
const MAX_COMMENT_PAGES: u32 = 10;
/// How much further an import reads any of these: it goes back months, and nobody waits for it.
const FURTHER: u32 = 3;
const MAX_WHY_CHARS: usize = 300;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Jira refused the email and token")]
    Unauthorized,
    #[error("Jira rate-limited the bridge")]
    RateLimited { retry_after: Option<Duration> },
    #[error("Jira answered HTTP {status} for {path}")]
    Status { status: u16, path: String },
    #[error("Jira can't be reached: {0}")]
    Network(String),
    /// A write was sent, and no answer came: it may have happened.
    #[error("Jira did not answer: {0}")]
    NoAnswer(String),
    /// Jira refused a write as it was sent (HTTP 400), and said why.
    #[error("Jira refused it: {why}")]
    Refused { why: String },
    #[error("Jira's answer for {path} can't be read: {why}")]
    Decode { path: String, why: String },
}

/// A Jira user, as `GET /myself` gives it.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct User {
    pub account_id: String,
    pub display_name: String,
    #[serde(default)]
    pub account_type: Option<String>,
}

/// A list read page by page. `complete` is false when the page limit cut it.
#[derive(Debug)]
pub struct Paged<T> {
    pub items: Vec<T>,
    pub complete: bool,
    /// Nothing is left out, also not what is older than was asked for.
    pub whole: bool,
}

impl<T> Paged<T> {
    fn complete(items: Vec<T>, whole: bool) -> Self {
        Self {
            items,
            complete: true,
            whole,
        }
    }

    fn cut(items: Vec<T>) -> Self {
        Self {
            items,
            complete: false,
            whole: false,
        }
    }
}

/// Where the bridge reaches Jira's API.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    /// At the site, with a classic API token.
    Site,
    /// Through Atlassian's gateway, with a token with scopes.
    Gateway,
}

#[derive(Clone)]
pub struct Jira {
    http: reqwest::Client,
    api: Url,
    route: Route,
    email: String,
    token: Secret,
    budget: Arc<Budget>,
    /// It works for an import, and lets everything else go first.
    background: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TenantInfo {
    cloud_id: String,
}

impl Jira {
    /// Signs in at the site, else through the gateway, and says who the token belongs to.
    pub async fn connect(
        site: &Url,
        gateway: &Url,
        email: &str,
        token: Secret,
        budget_per_min: u32,
    ) -> Result<(Self, User), Error> {
        let http = reqwest::Client::builder()
            .timeout(TIMEOUT)
            .connect_timeout(CONNECT_TIMEOUT)
            // The token must never go to the host of a redirect.
            .redirect(reqwest::redirect::Policy::none())
            .https_only(site.scheme() == "https" && gateway.scheme() == "https")
            .user_agent(USER_AGENT)
            .build()
            .map_err(|e| Error::Network(chain(&e)))?;
        let budget = Arc::new(Budget::new(budget_per_min));
        let at_site = Self {
            http: http.clone(),
            api: join(site, "rest/api/3/")?,
            route: Route::Site,
            email: email.to_owned(),
            token: token.clone(),
            budget: budget.clone(),
            background: false,
        };
        match at_site.myself().await {
            Ok(me) => return Ok((at_site, me)),
            Err(Error::Unauthorized) => {}
            Err(e) => return Err(e),
        }
        let cloud_id = match cloud_id(&http, site).await {
            Ok(id) => id,
            // A site with no cloud id has no gateway to try.
            Err(Error::Status { .. } | Error::Decode { .. }) => return Err(Error::Unauthorized),
            Err(e) => return Err(e),
        };
        let through_gateway = Self {
            http,
            api: join(gateway, &format!("ex/jira/{cloud_id}/rest/api/3/"))?,
            route: Route::Gateway,
            email: email.to_owned(),
            token,
            budget,
            background: false,
        };
        let me = through_gateway.myself().await?;
        Ok((through_gateway, me))
    }

    /// The same Jira for an import: on the same request budget, but only on what the scans and
    /// the person leave of it. It reads longer lists.
    pub fn in_background(&self) -> Self {
        Self {
            background: true,
            ..self.clone()
        }
    }

    fn pages(&self, live: u32) -> u32 {
        if self.background {
            live * FURTHER
        } else {
            live
        }
    }

    pub fn route(&self) -> Route {
        self.route
    }

    pub async fn myself(&self) -> Result<User, Error> {
        self.get("myself", &[]).await
    }

    /// One issue, with only `fields`. The key must be checked: it goes into the path.
    pub async fn issue(&self, key: &str, fields: &str) -> Result<Issue, Error> {
        let query = [("fields", fields.to_owned())];
        self.get(&format!("issue/{key}"), &query).await
    }

    /// The project, if the person can see it. The key must be checked: it goes into the path.
    pub async fn project(&self, key: &str) -> Result<Project, Error> {
        self.get(&format!("project/{key}"), &[]).await
    }

    /// The issues that match `jql`, in its order, with only `fields`.
    pub async fn search(&self, jql: &str, fields: &str) -> Result<Paged<Issue>, Error> {
        self.search_pages(jql, fields, PER_PAGE, self.pages(MAX_SEARCH_PAGES))
            .await
    }

    /// The first `limit` issues that match `jql`, at most one page of them.
    pub async fn search_first(
        &self,
        jql: &str,
        fields: &str,
        limit: u64,
    ) -> Result<Vec<Issue>, Error> {
        let limit = limit.clamp(1, PER_PAGE);
        let mut found = self.search_pages(jql, fields, limit, 1).await?.items;
        found.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
        Ok(found)
    }

    async fn search_pages(
        &self,
        jql: &str,
        fields: &str,
        per_page: u64,
        pages: u32,
    ) -> Result<Paged<Issue>, Error> {
        let mut issues = Vec::new();
        let mut token: Option<String> = None;
        for _ in 0..pages {
            let mut query = vec![
                ("jql", jql.to_owned()),
                ("fields", fields.to_owned()),
                ("maxResults", per_page.to_string()),
            ];
            if let Some(token) = token.take() {
                query.push(("nextPageToken", token));
            }
            let page: SearchPage = self.get("search/jql", &query).await?;
            let last = page.is_last == Some(true);
            issues.extend(page.issues);
            match page.next_page_token.filter(|_| !last) {
                Some(next) => token = Some(next),
                None => return Ok(Paged::complete(issues, true)),
            }
        }
        Ok(Paged::cut(issues))
    }

    /// The issue's edits made at or after `since`, oldest first, and maybe a few before it.
    /// Jira pages them oldest first, so the bridge reads the pages from the last one back.
    pub async fn changelog_since(
        &self,
        key: &str,
        since: Timestamp,
    ) -> Result<Paged<History>, Error> {
        let path = format!("issue/{key}/changelog");
        let first: ChangelogPage = self.get(&path, &page_query(0, PER_PAGE)).await?;
        let read = first.start_at + first.values.len() as u64;
        if read >= first.total || first.values.is_empty() {
            return Ok(Paged::complete(first.values, true));
        }
        let mut histories: Vec<History> = Vec::new();
        let mut end = first.total;
        for _ in 0..self.pages(MAX_CHANGELOG_PAGES) {
            let start = end.saturating_sub(PER_PAGE);
            if start == 0
                && first.start_at == 0
                && let Ok(keep) = usize::try_from(end)
                && keep <= first.values.len()
            {
                let mut values = first.values;
                values.truncate(keep);
                values.append(&mut histories);
                return Ok(Paged::complete(values, true));
            }
            let page: ChangelogPage = self.get(&path, &page_query(start, end - start)).await?;
            let older = page
                .values
                .first()
                .and_then(|h| model::time(&h.created))
                .is_some_and(|t| t < since);
            let empty = page.values.is_empty();
            let mut values = page.values;
            values.append(&mut histories);
            histories = values;
            if start == 0 || older || empty {
                return Ok(Paged::complete(histories, start == 0));
            }
            end = start;
        }
        Ok(Paged::cut(histories))
    }

    /// The issue's comments made at or after `since`, newest first, and maybe one before it.
    pub async fn comments_since(
        &self,
        key: &str,
        since: Timestamp,
    ) -> Result<Paged<Comment>, Error> {
        let path = format!("issue/{key}/comment");
        let mut comments = Vec::new();
        let mut start = 0;
        for _ in 0..self.pages(MAX_COMMENT_PAGES) {
            let mut query = page_query(start, PER_PAGE);
            query.push(("orderBy", "-created".to_owned()));
            let page: CommentPage = self.get(&path, &query).await?;
            let count = page.comments.len() as u64;
            let older = page
                .comments
                .last()
                .and_then(|c| model::time(&c.created))
                .is_some_and(|t| t < since);
            let read = page.start_at + count;
            comments.extend(page.comments);
            let whole = count == 0 || read >= page.total;
            if older || whole {
                return Ok(Paged::complete(comments, whole));
            }
            start = read;
        }
        Ok(Paged::cut(comments))
    }

    /// A comment on the issue. `body` is a document in Atlassian Document Format.
    pub async fn add_comment(&self, key: &str, body: &Value) -> Result<Comment, Error> {
        let path = format!("issue/{key}/comment");
        let answer = self
            .send(Method::POST, &path, &[], Some(&json!({ "body": body })))
            .await?;
        decode(&answer, &path)
    }

    /// The moves the person may make on the issue now, with the fields of their screens.
    pub async fn transitions(&self, key: &str) -> Result<Vec<Transition>, Error> {
        let query = [("expand", "transitions.fields".to_owned())];
        let page: TransitionsPage = self
            .get(&format!("issue/{key}/transitions"), &query)
            .await?;
        Ok(page.transitions)
    }

    /// Makes the move `id`, with a comment if its screen takes one.
    pub async fn transition(
        &self,
        key: &str,
        id: &str,
        comment: Option<&Value>,
    ) -> Result<(), Error> {
        let mut body = json!({ "transition": { "id": id } });
        if let Some(comment) = comment {
            body["update"] = json!({ "comment": [{ "add": { "body": comment } }] });
        }
        let path = format!("issue/{key}/transitions");
        self.send(Method::POST, &path, &[], Some(&body)).await?;
        Ok(())
    }

    pub async fn assign(&self, key: &str, account_id: &str) -> Result<(), Error> {
        let path = format!("issue/{key}/assignee");
        let body = json!({ "accountId": account_id });
        self.send(Method::PUT, &path, &[], Some(&body)).await?;
        Ok(())
    }

    async fn get<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, String)],
    ) -> Result<T, Error> {
        let answer = self.send(Method::GET, path, query, None).await?;
        decode(&answer, path)
    }

    /// Sends a call, and gives the body of its answer. A call with a body is a write.
    async fn send(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, String)],
        body: Option<&Value>,
    ) -> Result<Vec<u8>, Error> {
        let mut url = join(&self.api, path)?;
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        let mut request = self
            .http
            .request(method, url)
            .basic_auth(&self.email, Some(self.token.expose()));
        if let Some(body) = body {
            request = request
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body.to_string());
        }
        if self.background {
            self.budget.take_spare().await;
        } else {
            self.budget.take().await;
        }
        answer(request, path, body.is_some()).await
    }
}

/// The site's cloud id. The site gives it to anyone, so the request carries no token.
async fn cloud_id(http: &reqwest::Client, site: &Url) -> Result<String, Error> {
    let path = "_edge/tenant_info";
    let answer = answer(http.get(join(site, path)?), path, false).await?;
    let info: TenantInfo = decode(&answer, path)?;
    let id = info.cloud_id;
    // The id goes into an API path.
    let good = !id.is_empty()
        && id.len() <= MAX_CLOUD_ID
        && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-');
    if !good {
        return Err(Error::Decode {
            path: path.to_owned(),
            why: "not a cloud id".to_owned(),
        });
    }
    Ok(id)
}

fn page_query(start: u64, count: u64) -> Vec<(&'static str, String)> {
    vec![
        ("startAt", start.to_string()),
        ("maxResults", count.to_string()),
    ]
}

fn join(base: &Url, path: &str) -> Result<Url, Error> {
    base.join(path).map_err(|e| Error::Network(e.to_string()))
}

/// The body of the answer to a call. For a write, a lost answer means it may have happened.
async fn answer(
    request: reqwest::RequestBuilder,
    path: &str,
    write: bool,
) -> Result<Vec<u8>, Error> {
    let lost = |e: reqwest::Error, sent: bool| {
        let why = chain(&e.without_url());
        if write && sent {
            Error::NoAnswer(why)
        } else {
            Error::Network(why)
        }
    };
    // Past the connect, Jira may have got the write and done it.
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
    let body = response.bytes().await.map_err(|e| lost(e, true))?;
    Ok(body.to_vec())
}

fn decode<T: DeserializeOwned>(body: &[u8], path: &str) -> Result<T, Error> {
    serde_json::from_slice(body).map_err(|e| Error::Decode {
        path: path.to_owned(),
        why: e.to_string(),
    })
}

/// Jira's own words for a refused write, on one line.
fn why(body: &[u8]) -> String {
    #[derive(Deserialize, Default)]
    #[serde(rename_all = "camelCase")]
    struct Refusal {
        #[serde(default)]
        error_messages: Vec<String>,
        #[serde(default)]
        errors: serde_json::Map<String, Value>,
    }
    let refusal: Refusal = serde_json::from_slice(body).unwrap_or_default();
    let mut parts = refusal.error_messages;
    for (field, message) in refusal.errors {
        match message {
            Value::String(message) => parts.push(format!("{field}: {message}")),
            other => parts.push(format!("{field}: {other}")),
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

/// A token bucket: `per_min` requests a minute, with bursts of up to 10 seconds' worth.
/// Uses single-lock reservation so concurrent callers get staggered slots without a retry herd.
struct Budget {
    per_min: f64,
    capacity: f64,
    state: Mutex<(f64, Instant)>,
    /// Held by the one import request that waits for its turn.
    spare: tokio::sync::Mutex<()>,
}

impl Budget {
    fn new(per_min: u32) -> Self {
        Self::at(per_min, Instant::now())
    }

    fn at(per_min: u32, now: Instant) -> Self {
        let per_min = f64::from(per_min.max(1));
        let capacity = (per_min / 6.0).max(1.0);
        Self {
            per_min,
            capacity,
            state: Mutex::new((capacity, now)),
            spare: tokio::sync::Mutex::default(),
        }
    }

    /// What there is now, which the caller can take from. Below zero, it is promised already.
    fn refilled(&self, now: Instant) -> MutexGuard<'_, (f64, Instant)> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let refill = now.saturating_duration_since(state.1).as_secs_f64() * self.per_min / 60.0;
        state.0 = (state.0 + refill).min(self.capacity);
        state.1 = now;
        state
    }

    /// Takes one request for an import if that leaves half a burst to everything else, or says
    /// when it can. It promises itself nothing meanwhile, so nobody waits for an import.
    fn reserve_spare(&self, now: Instant) -> Result<(), Duration> {
        let least = (self.capacity / 2.0 + 1.0).min(self.capacity);
        let mut state = self.refilled(now);
        if state.0 >= least {
            state.0 -= 1.0;
            return Ok(());
        }
        let wait = Duration::from_secs_f64((least - state.0) * 60.0 / self.per_min);
        Err(wait.max(Duration::from_millis(1)))
    }

    fn reserve(&self, now: Instant) -> Duration {
        let mut state = self.refilled(now);
        state.0 -= 1.0;
        if state.0 >= 0.0 {
            Duration::ZERO
        } else {
            Duration::from_secs_f64(-state.0 * 60.0 / self.per_min)
        }
    }

    async fn take(&self) {
        let wait = self.reserve(Instant::now());
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
    }

    async fn take_spare(&self) {
        let _turn = self.spare.lock().await;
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

    #[test]
    fn budget_reserves_burst_then_staggered_slots_without_herd() {
        let start = Instant::now();
        // 60 req/min => 1 req/s, capacity = 10 tokens (10s burst).
        let budget = Budget::at(60, start);
        for _ in 0..10 {
            assert_eq!(budget.reserve(start), Duration::ZERO);
        }
        // Concurrent callers past the burst get strictly staggered 1s, 2s, 3s waits.
        assert_eq!(budget.reserve(start), Duration::from_secs(1));
        assert_eq!(budget.reserve(start), Duration::from_secs(2));
        assert_eq!(budget.reserve(start), Duration::from_secs(3));

        // 1.5s later, 1.5 tokens refilled (-3 + 1.5 = -1.5), next caller reserves -2.5 => 2.5s.
        let later = start + Duration::from_millis(1500);
        assert_eq!(budget.reserve(later), Duration::from_millis(2500));

        // Long idle refills up to capacity (10), never beyond.
        let idle = later + Duration::from_secs(60);
        for _ in 0..10 {
            assert_eq!(budget.reserve(idle), Duration::ZERO);
        }
        assert_eq!(budget.reserve(idle), Duration::from_secs(1));
    }

    #[test]
    fn an_import_takes_only_what_the_scans_leave() {
        let start = Instant::now();
        let budget = Budget::at(60, start);
        for _ in 0..5 {
            assert_eq!(budget.reserve_spare(start), Ok(()));
        }
        // Half a burst is left. It waits, and a scan gets that at once.
        assert_eq!(
            budget.reserve_spare(start),
            Err(Duration::from_millis(1000))
        );
        for _ in 0..5 {
            assert_eq!(budget.reserve(start), Duration::ZERO);
        }
        assert_eq!(budget.reserve(start), Duration::from_secs(1));
        // It goes on once that is paid for and half a burst is there again.
        assert_eq!(budget.reserve_spare(start), Err(Duration::from_secs(7)));
        let later = start + Duration::from_secs(7);
        assert_eq!(budget.reserve_spare(later), Ok(()));

        // The smallest budget has room for one request, for whoever comes.
        let least = Budget::at(1, start);
        assert_eq!(least.reserve_spare(start), Ok(()));
        assert!(least.reserve_spare(start).is_err());
    }
}
