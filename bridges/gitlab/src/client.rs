//! The GitLab REST API (v4), as far as the bridge uses it.

use std::fmt;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use armageddon_proto::{Secret, Timestamp};
use reqwest::header::{HeaderMap, RETRY_AFTER};
use reqwest::{Method, StatusCode, Url};
use serde::Deserialize;
use serde::de::{DeserializeOwned, IgnoredAny};
use serde_json::Value;

use crate::model::{
    Approvals, Discussion, Job, MergeRequest, Note, Pipeline, PipelineSummary, Version,
    VersionDetail,
};

const TIMEOUT: Duration = Duration::from_secs(30);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const USER_AGENT: &str = concat!("armageddon-gitlab-bridge/", env!("CARGO_PKG_VERSION"));
const PER_PAGE: usize = 100;
const MAX_MR_PAGES: u32 = 10;
const MAX_DISCUSSION_PAGES: u32 = 20;
const MAX_JOB_PAGES: u32 = 5;
/// How many of an MR's newest pipelines a scan reads.
pub const MR_PIPELINES: usize = 20;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("GitLab refused the token")]
    Unauthorized,
    #[error("GitLab rate-limited the bridge")]
    RateLimited { retry_after: Option<Duration> },
    #[error("GitLab answered HTTP {status} for {path}")]
    Status { status: u16, path: String },
    #[error("GitLab can't be reached: {0}")]
    Network(String),
    /// A write was sent, and no answer came: it may have happened.
    #[error("GitLab did not answer: {0}")]
    NoAnswer(String),
    #[error("GitLab's answer for {path} can't be read: {why}")]
    Decode { path: String, why: String },
}

/// A GitLab user, as `GET /user` gives it.
#[derive(Clone, Debug, Deserialize)]
pub struct User {
    pub id: u64,
    pub username: String,
    pub name: String,
}

/// A list read page by page. `complete` is false when the page limit cut it.
#[derive(Debug)]
pub struct Paged<T> {
    pub items: Vec<T>,
    pub complete: bool,
}

/// A project in an API path: its id, or its path.
#[derive(Clone, Copy, Debug)]
pub enum Project<'a> {
    Id(u64),
    Path(&'a str),
}

impl fmt::Display for Project<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Id(id) => write!(f, "{id}"),
            // Settings and refs allow only `[A-Za-z0-9_.-/]` in a path.
            Self::Path(path) => f.write_str(&path.replace('/', "%2F")),
        }
    }
}

impl From<u64> for Project<'_> {
    fn from(id: u64) -> Self {
        Self::Id(id)
    }
}

/// Whose merge requests to list.
#[derive(Clone, Copy, Debug)]
pub enum MrFilter<'a> {
    Author(u64),
    Reviewer(u64),
    Project(&'a str),
}

pub struct GitLab {
    http: reqwest::Client,
    api: Url,
    token: Secret,
    budget: Budget,
}

impl GitLab {
    pub fn new(base_url: &Url, token: Secret, budget_per_min: u32) -> Result<Self, Error> {
        let api = format!("{}/api/v4/", base_url.as_str().trim_end_matches('/'));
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
            budget: Budget::new(budget_per_min),
        })
    }

    pub async fn current_user(&self) -> Result<User, Error> {
        Ok(self.get_page("user", &[]).await?.0)
    }

    /// Merge requests updated at or after `updated_after`, oldest first. The order is by
    /// creation, which never changes, so an update during the paging skips nothing.
    pub async fn merge_requests(
        &self,
        filter: MrFilter<'_>,
        updated_after: Option<Timestamp>,
        opened_only: bool,
    ) -> Result<Paged<MergeRequest>, Error> {
        let (path, mut query) = match filter {
            MrFilter::Author(id) => (
                "merge_requests".to_owned(),
                vec![("scope", "all".to_owned()), ("author_id", id.to_string())],
            ),
            MrFilter::Reviewer(id) => (
                "merge_requests".to_owned(),
                vec![("scope", "all".to_owned()), ("reviewer_id", id.to_string())],
            ),
            MrFilter::Project(project) => (
                format!("projects/{}/merge_requests", Project::Path(project)),
                Vec::new(),
            ),
        };
        query.push(("order_by", "created_at".to_owned()));
        query.push(("sort", "asc".to_owned()));
        if let Some(after) = updated_after {
            query.push(("updated_after", after.to_string()));
        }
        if opened_only {
            query.push(("state", "opened".to_owned()));
        }
        self.get_all(&path, &query, MAX_MR_PAGES).await
    }

    /// MRs whose title or description matches `query`, the latest updated first.
    pub async fn search_merge_requests(
        &self,
        filter: Option<MrFilter<'_>>,
        query: &str,
        limit: u32,
    ) -> Result<Vec<MergeRequest>, Error> {
        let per_page = usize::try_from(limit)
            .unwrap_or(PER_PAGE)
            .clamp(1, PER_PAGE);
        let mut params = vec![
            ("search", query.to_owned()),
            ("in", "title,description".to_owned()),
            ("order_by", "updated_at".to_owned()),
            ("sort", "desc".to_owned()),
            ("per_page", per_page.to_string()),
        ];
        let path = match filter {
            Some(MrFilter::Project(project)) => {
                format!("projects/{}/merge_requests", Project::Path(project))
            }
            Some(MrFilter::Author(id)) => {
                params.push(("author_id", id.to_string()));
                "merge_requests".to_owned()
            }
            Some(MrFilter::Reviewer(id)) => {
                params.push(("reviewer_id", id.to_string()));
                "merge_requests".to_owned()
            }
            None => "merge_requests".to_owned(),
        };
        if !matches!(filter, Some(MrFilter::Project(_))) {
            params.push(("scope", "all".to_owned()));
        }
        Ok(self.get_page(&path, &params).await?.0)
    }

    pub async fn merge_request(
        &self,
        project: Project<'_>,
        iid: u64,
    ) -> Result<MergeRequest, Error> {
        let path = format!("projects/{project}/merge_requests/{iid}");
        Ok(self.get_page(&path, &[]).await?.0)
    }

    pub async fn approvals(&self, project: u64, iid: u64) -> Result<Approvals, Error> {
        let path = format!("projects/{project}/merge_requests/{iid}/approvals");
        Ok(self.get_page(&path, &[]).await?.0)
    }

    pub async fn version(&self, project: u64, iid: u64, id: u64) -> Result<VersionDetail, Error> {
        let path = format!("projects/{project}/merge_requests/{iid}/versions/{id}");
        // GitLab 16.5+ adds the file headers that make each diff a unified diff.
        let query = [("unidiff", "true".to_owned())];
        Ok(self.get_page(&path, &query).await?.0)
    }

    pub async fn discussions(&self, project: u64, iid: u64) -> Result<Paged<Discussion>, Error> {
        let path = format!("projects/{project}/merge_requests/{iid}/discussions");
        self.get_all(&path, &[], MAX_DISCUSSION_PAGES).await
    }

    pub async fn versions(&self, project: u64, iid: u64) -> Result<Paged<Version>, Error> {
        let path = format!("projects/{project}/merge_requests/{iid}/versions");
        self.get_all(&path, &[], MAX_DISCUSSION_PAGES).await
    }

    /// The newest pipelines of an MR, newest first.
    pub async fn mr_pipelines(
        &self,
        project: u64,
        iid: u64,
    ) -> Result<Vec<PipelineSummary>, Error> {
        let path = format!("projects/{project}/merge_requests/{iid}/pipelines");
        let query = [("per_page", MR_PIPELINES.to_string())];
        Ok(self.get_page(&path, &query).await?.0)
    }

    pub async fn pipeline(&self, project: Project<'_>, id: u64) -> Result<Pipeline, Error> {
        let path = format!("projects/{project}/pipelines/{id}");
        Ok(self.get_page(&path, &[]).await?.0)
    }

    /// The jobs that failed in the pipeline's last run of each job.
    pub async fn failed_jobs(
        &self,
        project: Project<'_>,
        pipeline: u64,
    ) -> Result<Paged<Job>, Error> {
        let path = format!("projects/{project}/pipelines/{pipeline}/jobs");
        let query = [("scope[]", "failed".to_owned())];
        self.get_all(&path, &query, MAX_JOB_PAGES).await
    }

    /// A comment on the MR, in a thread of its own.
    pub async fn add_note(&self, project: u64, iid: u64, body: &str) -> Result<Note, Error> {
        let path = format!("projects/{project}/merge_requests/{iid}/notes");
        self.post(&path, &serde_json::json!({ "body": body })).await
    }

    /// A reply in a thread. `discussion` is GitLab's own id for it.
    pub async fn reply(
        &self,
        project: u64,
        iid: u64,
        discussion: &str,
        body: &str,
    ) -> Result<Note, Error> {
        let path =
            format!("projects/{project}/merge_requests/{iid}/discussions/{discussion}/notes");
        self.post(&path, &serde_json::json!({ "body": body })).await
    }

    /// A new thread: `thread` holds the body, and the position of an inline comment.
    pub async fn start_thread(
        &self,
        project: u64,
        iid: u64,
        thread: &Value,
    ) -> Result<Discussion, Error> {
        let path = format!("projects/{project}/merge_requests/{iid}/discussions");
        self.post(&path, thread).await
    }

    /// GitLab approves only while the head is still `sha`, and answers 409 if not.
    pub async fn approve(&self, project: u64, iid: u64, sha: &str) -> Result<(), Error> {
        let path = format!("projects/{project}/merge_requests/{iid}/approve");
        let _: IgnoredAny = self.post(&path, &serde_json::json!({ "sha": sha })).await?;
        Ok(())
    }

    async fn get_all<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, String)],
        max_pages: u32,
    ) -> Result<Paged<T>, Error> {
        let mut items = Vec::new();
        let mut page = 1;
        loop {
            let mut paged = query.to_vec();
            paged.push(("per_page", PER_PAGE.to_string()));
            paged.push(("page", page.to_string()));
            let (batch, next): (Vec<T>, Next) = self.get_page(path, &paged).await?;
            let full = batch.len() >= PER_PAGE;
            items.extend(batch);
            let more = match next {
                Next::Page(n) => n > page,
                Next::Last => false,
                // GitLab leaves the header out for very large lists.
                Next::Unknown => full,
            };
            if !more {
                return Ok(Paged {
                    items,
                    complete: true,
                });
            }
            if page >= max_pages {
                return Ok(Paged {
                    items,
                    complete: false,
                });
            }
            page += 1;
        }
    }

    async fn get_page<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, String)],
    ) -> Result<(T, Next), Error> {
        self.send(Method::GET, path, query, None).await
    }

    async fn post<T: DeserializeOwned>(&self, path: &str, body: &Value) -> Result<T, Error> {
        Ok(self.send(Method::POST, path, &[], Some(body)).await?.0)
    }

    async fn send<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, String)],
        body: Option<&Value>,
    ) -> Result<(T, Next), Error> {
        let mut url = self
            .api
            .join(path)
            .map_err(|e| Error::Network(e.to_string()))?;
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        let write = body.is_some();
        let mut request = self
            .http
            .request(method, url)
            .bearer_auth(self.token.expose());
        if let Some(body) = body {
            request = request
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body.to_string());
        }
        self.budget.take().await;
        let response = request.send().await.map_err(|e| {
            let sent = !e.is_connect() && !e.is_builder();
            let why = chain(&e.without_url());
            // Past the connect, GitLab may have got the write and done it.
            if write && sent {
                Error::NoAnswer(why)
            } else {
                Error::Network(why)
            }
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
        if !status.is_success() {
            return Err(Error::Status {
                status: status.as_u16(),
                path: path.to_owned(),
            });
        }
        let next = Next::of(response.headers());
        let body = response.bytes().await.map_err(|e| {
            let why = chain(&e.without_url());
            if write {
                Error::NoAnswer(why)
            } else {
                Error::Network(why)
            }
        })?;
        let value = serde_json::from_slice(&body).map_err(|e| Error::Decode {
            path: path.to_owned(),
            why: e.to_string(),
        })?;
        Ok((value, next))
    }
}

/// What `X-Next-Page` says.
enum Next {
    Page(u32),
    Last,
    Unknown,
}

impl Next {
    fn of(headers: &HeaderMap) -> Self {
        match headers.get("x-next-page").and_then(|v| v.to_str().ok()) {
            None => Self::Unknown,
            Some(text) if text.trim().is_empty() => Self::Last,
            Some(text) => text.trim().parse().map_or(Self::Unknown, Self::Page),
        }
    }
}

/// A token bucket: `per_min` requests a minute, with bursts of up to 10 seconds' worth.
struct Budget {
    per_min: f64,
    capacity: f64,
    state: Mutex<(f64, Instant)>,
}

impl Budget {
    fn new(per_min: u32) -> Self {
        let per_min = f64::from(per_min.max(1));
        let capacity = (per_min / 6.0).max(1.0);
        Self {
            per_min,
            capacity,
            state: Mutex::new((capacity, Instant::now())),
        }
    }

    async fn take(&self) {
        loop {
            let wait = {
                let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                let now = Instant::now();
                let refill = now.duration_since(state.1).as_secs_f64() * self.per_min / 60.0;
                state.0 = (state.0 + refill).min(self.capacity);
                state.1 = now;
                if state.0 >= 1.0 {
                    state.0 -= 1.0;
                    return;
                }
                Duration::from_secs_f64((1.0 - state.0) * 60.0 / self.per_min)
            };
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
