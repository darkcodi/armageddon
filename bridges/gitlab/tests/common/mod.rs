//! A fake GitLab with a few MRs, notes, pushes and pipelines, shared by the tests.

#![allow(dead_code)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use armageddon_bridge::sdk::{Running, Scanned, Sdk};
use armageddon_bridge::testing::{self, FakeClock, FakeDaemon, Lines, Seen, TOKEN};
use armageddon_proto::{Event, Secret, Timestamp, Window};
use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri};
use gitlab_bridge::GitLabBridge;
use gitlab_bridge::bridge::Session;
use gitlab_bridge::client::{GitLab, User};
use gitlab_bridge::scan::ScanCache;
use gitlab_bridge::settings::Config;
use serde_json::{Value, json};
use tempfile::TempDir;

#[derive(Default)]
pub struct World {
    pub calls: Vec<String>,
    /// Each write: its path and its body.
    pub posts: Vec<(String, Value)>,
    /// Answers every call whose path holds the text with this status.
    pub fail: Option<(&'static str, u16)>,
    /// Optional `Retry-After` header (in seconds) returned alongside `fail`.
    pub retry_after: Option<u64>,
    /// When true, `/118/versions` paginates forever so the client truncates it.
    pub truncate_versions: bool,
    /// Where the remark 908 is, instead of line 118.
    pub position: Option<Value>,
    /// Whether the thread of the remark 908 is resolved.
    pub resolved: bool,
}

pub type Shared = Arc<Mutex<World>>;

pub fn user(id: u64, username: &str, name: &str) -> Value {
    json!({"id": id, "username": username, "name": name})
}

pub fn mr_118() -> Value {
    json!({
        "iid": 118, "project_id": 3,
        "title": "Retry budget for the payment client",
        "description": "Retries draw on a shared budget.",
        "state": "opened",
        "created_at": "2026-12-15T08:00:00.000Z",
        "updated_at": "2026-12-15T09:58:00.000Z",
        "author": user(12, "sam", "Sam Patel"),
        "reviewers": [user(42, "zzz", "Zed Ward")],
        "source_branch": "retry-budget", "target_branch": "main", "draft": false,
        "sha": "a41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e",
        "web_url": "https://gitlab.example.com/pay/api/-/merge_requests/118",
        "references": {"full": "pay/api!118"}
    })
}

pub fn mr_120() -> Value {
    json!({
        "iid": 120, "project_id": 3,
        "title": "Billing: move to minor units",
        "description": "Closes PAY-7. Amounts are i64 minor units.",
        "state": "opened",
        "created_at": "2026-12-15T09:57:00.000Z",
        "updated_at": "2026-12-15T09:59:00.000Z",
        "author": user(42, "zzz", "Zed Ward"),
        "reviewers": [],
        "source_branch": "billing-minor-units", "target_branch": "main", "draft": true,
        "sha": "c81e4f0a9b27d36e5f1c0a8b4d92e7f3a6c5b018",
        "web_url": "https://gitlab.example.com/pay/api/-/merge_requests/120",
        "references": {"full": "pay/api!120"}
    })
}

pub fn mr_121() -> Value {
    json!({
        "iid": 121, "project_id": 3,
        "title": "Remove the old retry flag",
        "state": "merged",
        "created_at": "2026-12-15T09:00:00.000Z",
        "updated_at": "2026-12-15T09:54:00.000Z",
        "merged_at": "2026-12-15T09:54:00.000Z",
        "merge_user": user(19, "dana", "Dana Kim"),
        "author": user(42, "zzz", "Zed Ward"),
        "source_branch": "no-flag", "target_branch": "main",
        "sha": "1111111111111111111111111111111111111111",
        "web_url": "https://gitlab.example.com/pay/api/-/merge_requests/121",
        "references": {"full": "pay/api!121"}
    })
}

pub fn note(id: u64, by: Value, at: &str, body: &str) -> Value {
    json!({"id": id, "body": body, "author": by, "created_at": at, "system": false})
}

pub fn system(id: u64, by: Value, at: &str, body: &str) -> Value {
    json!({"id": id, "body": body, "author": by, "created_at": at, "system": true})
}

pub fn discussions_118(page: u32) -> Value {
    let (sam, dana, zzz) = (
        user(12, "sam", "Sam Patel"),
        user(19, "dana", "Dana Kim"),
        user(42, "zzz", "Zed Ward"),
    );
    let mut asked = note(
        902,
        dana.clone(),
        "2026-12-15T09:52:00.000Z",
        "@zzz can you look at PAY-42 before the release?",
    );
    asked["resolvable"] = json!(true);
    let mut inline = note(
        908,
        dana.clone(),
        "2026-12-15T09:56:00.000Z",
        "nit: call it `budget`",
    );
    inline["resolvable"] = json!(true);
    inline["position"] = json!({"new_path": "src/client.rs", "new_line": 118, "old_line": null});
    if page == 1 {
        json!([
            {"id": "d901", "notes": [system(901, sam.clone(), "2026-12-15T09:51:00.000Z", "requested review from @zzz")]},
            {"id": "d902", "notes": [asked, note(903, zzz, "2026-12-15T09:55:00.000Z", "Sure, looking now")]},
            {"id": "d904", "notes": [note(904, dana.clone(), "2026-12-15T09:40:00.000Z", "Before the window")]},
        ])
    } else {
        json!([
            {"id": "d905", "notes": [system(905, dana, "2026-12-15T09:58:00.000Z", "approved this merge request")]},
            {"id": "d906", "notes": [system(906, sam, "2026-12-15T09:53:00.000Z", "added 1 commit\n\n* a41c9e2f - Retry budget")]},
            {"id": "d907", "notes": [system(907, user(23, "priya", "Priya Nair"), "2026-12-15T10:00:00.000Z", "approved this merge request")]},
            {"id": "d908", "notes": [inline]},
        ])
    }
}

/// The newest diff version of !118: one file of each status.
pub fn version_118() -> Value {
    let diff = |from: &str, to: &str, hunk: &str| format!("--- {from}\n+++ {to}\n{hunk}");
    json!({
        "head_commit_sha": "a41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e",
        "base_commit_sha": "0d1e2f3a4b5c6d7e8f9a0b1c2d3e4f5a6b7c8d9e",
        "start_commit_sha": "9a8b7c6d5e4f3a2b1c0d9e8f7a6b5c4d3e2f1a0b",
        "diffs": [
            {"old_path": "src/client.rs", "new_path": "src/client.rs",
             "diff": diff("a/src/client.rs", "b/src/client.rs", "@@ -1 +1 @@\n-old\n+new\n")},
            {"old_path": "src/budget.rs", "new_path": "src/budget.rs", "new_file": true,
             "diff": diff("/dev/null", "b/src/budget.rs", "@@ -0,0 +1 @@\n+pub struct Budget;\n")},
            {"old_path": "src/retry.rs", "new_path": "src/retries.rs", "renamed_file": true,
             "diff": ""},
            {"old_path": "src/flag.rs", "new_path": "src/flag.rs", "deleted_file": true,
             "diff": diff("a/src/flag.rs", "/dev/null", "@@ -1 +0,0 @@\n-pub const OLD: bool = true;\n")},
        ]
    })
}

/// What the fake GitLab answers for `path?query`, and its `X-Next-Page`.
pub fn answer(path: &str, query: &str) -> Option<(Value, &'static str)> {
    let has = |part: &str| query.split('&').any(|q| q == part);
    let body = match path {
        "/api/v4/user" => user(42, "zzz", "Zed Ward"),
        "/api/v4/merge_requests" if has("search=retry") => json!([mr_118(), mr_121()]),
        "/api/v4/projects/pay%2Fapi/merge_requests/118" => {
            let mut mr = mr_118();
            mr["head_pipeline"] = json!({"id": 80, "status": "running"});
            mr
        }
        "/api/v4/projects/pay%2Fapi/merge_requests/120" => {
            let mut mr = mr_120();
            mr["head_pipeline"] = json!({"id": 77, "status": "failed"});
            mr
        }
        "/api/v4/projects/3/merge_requests/118/approvals" => json!({
            "approved_by": [{"user": user(19, "dana", "Dana Kim")}],
            "approvals_required": 2
        }),
        "/api/v4/projects/3/merge_requests/120/approvals" => {
            json!({"approved_by": [], "approvals_required": 1})
        }
        "/api/v4/projects/pay%2Fapi/merge_requests/121" => mr_121(),
        "/api/v4/projects/3/merge_requests/121/approvals" => {
            json!({"approved_by": [{"user": user(42, "zzz", "Zed Ward")}]})
        }
        "/api/v4/projects/3/merge_requests/118/versions/12" if has("unidiff=true") => version_118(),
        "/api/v4/merge_requests" if has("author_id=42") && has("state=opened") => json!([mr_120()]),
        "/api/v4/merge_requests" if has("author_id=42") => json!([mr_120(), mr_121()]),
        "/api/v4/merge_requests" if has("reviewer_id=42") => json!([mr_118()]),
        "/api/v4/projects/pay%2Fapi/merge_requests" => json!([mr_118(), mr_120(), mr_121()]),
        "/api/v4/projects/3/merge_requests/118/discussions" if has("page=2") => {
            return Some((discussions_118(2), ""));
        }
        "/api/v4/projects/3/merge_requests/118/discussions" => {
            return Some((discussions_118(1), "2"));
        }
        "/api/v4/projects/3/merge_requests/120/discussions"
        | "/api/v4/projects/3/merge_requests/121/discussions"
        | "/api/v4/projects/3/merge_requests/118/pipelines"
        | "/api/v4/projects/3/merge_requests/121/pipelines" => json!([]),
        "/api/v4/projects/3/merge_requests/118/versions" => json!([
            {"id": 12, "head_commit_sha": "a41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e", "created_at": "2026-12-15T09:53:00.000Z"},
            {"id": 11, "head_commit_sha": "5e0f2a7c9b4d1e6a3f8c0b2d7e9a4c6f1b3d5e80", "created_at": "2026-12-15T08:00:00.000Z"},
        ]),
        "/api/v4/projects/3/merge_requests/120/versions" => json!([
            {"id": 21, "head_commit_sha": "c81e4f0a9b27d36e5f1c0a8b4d92e7f3a6c5b018", "created_at": "2026-12-15T09:57:00.000Z"},
        ]),
        "/api/v4/projects/3/merge_requests/121/versions" => json!([
            {"id": 31, "head_commit_sha": "1111111111111111111111111111111111111111", "created_at": "2026-12-15T09:00:00.000Z"},
        ]),
        "/api/v4/projects/3/merge_requests/120/pipelines" => json!([
            {"id": 77, "status": "failed", "updated_at": "2026-12-15T09:59:00.000Z"},
            {"id": 76, "status": "success", "updated_at": "2026-12-15T09:30:00.000Z"},
        ]),
        "/api/v4/projects/3/pipelines/77" | "/api/v4/projects/pay%2Fapi/pipelines/77" => json!({
            "id": 77, "status": "failed", "ref": "billing-minor-units",
            "sha": "c81e4f0a9b27d36e5f1c0a8b4d92e7f3a6c5b018",
            "finished_at": "2026-12-15T09:58:30.000Z",
            "web_url": "https://gitlab.example.com/pay/api/-/pipelines/77"
        }),
        "/api/v4/projects/3/pipelines/77/jobs" | "/api/v4/projects/pay%2Fapi/pipelines/77/jobs"
            if has("scope%5B%5D=failed") =>
        {
            json!([{"name": "test_proration"}, {"name": "lint"}, {"name": "lint"}])
        }
        _ => return None,
    };
    Some((body, ""))
}

pub async fn serve(
    State(world): State<Shared>,
    method: Method,
    uri: Uri,
    body: String,
) -> (StatusCode, HeaderMap, String) {
    let path = uri.path().to_owned();
    let query = uri.query().unwrap_or_default().to_owned();
    let (fail, retry_after, truncate_versions, position, resolved) = {
        let mut world = world.lock().unwrap();
        world.calls.push(format!("{method} {path}?{query}"));
        if method == Method::POST || method == Method::PUT {
            let body = serde_json::from_str(&body).unwrap_or(Value::Null);
            world.posts.push((path.clone(), body));
        }
        (
            world.fail,
            world.retry_after,
            world.truncate_versions,
            world.position.clone(),
            world.resolved,
        )
    };
    let mut headers = HeaderMap::new();
    if let Some((part, status)) = fail
        && path.contains(part)
    {
        if let Some(secs) = retry_after {
            headers.insert(
                "retry-after",
                HeaderValue::from_str(&secs.to_string()).unwrap(),
            );
        }
        return (StatusCode::from_u16(status).unwrap(), headers, "{}".into());
    }
    if method == Method::GET
        && truncate_versions
        && path == "/api/v4/projects/3/merge_requests/118/versions"
    {
        let page: u32 = query
            .split('&')
            .find_map(|p| p.strip_prefix("page="))
            .and_then(|p| p.parse().ok())
            .unwrap_or(1);
        let id = 1000_u64.saturating_sub(u64::from(page));
        let body = json!([{
            "id": id,
            "head_commit_sha": "a41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e",
            "created_at": "2026-12-15T09:53:00.000Z"
        }]);
        let next = (page + 1).to_string();
        headers.insert("x-next-page", HeaderValue::from_str(&next).unwrap());
        return (StatusCode::OK, headers, body.to_string());
    }
    if method == Method::POST {
        let body: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
        return match answer_post(&path, &body) {
            Some((status, body)) => (
                StatusCode::from_u16(status).unwrap(),
                headers,
                body.to_string(),
            ),
            None => (StatusCode::NOT_FOUND, headers, "{}".into()),
        };
    }
    if method == Method::PUT {
        let body: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
        let thread = "/api/v4/projects/3/merge_requests/118/discussions/d908";
        let (true, Some(resolved)) = (path == thread, body["resolved"].as_bool()) else {
            return (StatusCode::NOT_FOUND, headers, "{}".into());
        };
        world.lock().unwrap().resolved = resolved;
        let answer = json!({"id": "d908", "notes": []});
        return (StatusCode::OK, headers, answer.to_string());
    }
    match answer(&path, &query) {
        Some((mut body, next)) => {
            if body[3]["id"] == "d908" {
                body[3]["notes"][0]["resolved"] = json!(resolved);
            }
            if let Some(position) = position
                && body[3]["id"] == "d908"
            {
                body[3]["notes"][0]["position"] = position;
            }
            headers.insert("x-next-page", HeaderValue::from_static(next));
            (StatusCode::OK, headers, body.to_string())
        }
        None => (StatusCode::NOT_FOUND, headers, "{}".into()),
    }
}

/// What the fake GitLab answers to a write: the status and the body.
pub fn answer_post(path: &str, body: &Value) -> Option<(u16, Value)> {
    let zzz = user(42, "zzz", "Zed Ward");
    let text = body["body"].as_str().unwrap_or_default();
    let at = "2026-12-15T10:01:00.000Z";
    let mr = "/api/v4/projects/3/merge_requests/118";
    let answer = match path.strip_prefix(mr)? {
        "/notes" => (201, note(950, zzz, at, text)),
        "/discussions/d902/notes" => (201, note(951, zzz, at, text)),
        "/discussions" => (
            201,
            json!({"id": "d952", "notes": [note(952, zzz, at, text)]}),
        ),
        "/approve" if body["sha"] == "a41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e" => {
            (201, json!({"approved_by": [{"user": zzz}]}))
        }
        "/approve" => (
            409,
            json!({"message": "SHA does not match HEAD of source branch"}),
        ),
        _ => return None,
    };
    Some(answer)
}

pub async fn fake_gitlab(world: Shared) -> String {
    let app = Router::new().fallback(serve).with_state(world);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

pub async fn session(world: &Shared) -> Session {
    let base_url = reqwest::Url::parse(&fake_gitlab(world.clone()).await).unwrap();
    Session {
        gitlab: GitLab::new(&base_url, Secret::new("test-gitlab-token"), 600).unwrap(),
        me: User {
            id: 42,
            username: "zzz".into(),
            name: "Zed Ward".into(),
        },
        config: Config {
            base_url,
            token: Secret::new("test-gitlab-token"),
            projects: vec!["pay/api".into()],
            interval_minutes: 2,
            budget_per_min: 600,
        },
        cache: ScanCache::default(),
    }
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

pub fn ids(events: &[Event]) -> Vec<(String, String)> {
    events
        .iter()
        .map(|e| (e.kind.as_str().to_owned(), e.id.as_str().to_owned()))
        .collect()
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

pub const WITHIN: Duration = Duration::from_secs(10);
pub const LATER: &str = "2026-12-15T10:15:00Z";
pub const HEAD_120: &str = "c81e4f0a9b27d36e5f1c0a8b4d92e7f3a6c5b018";
pub const HEAD_118: &str = "a41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e";

/// A configured bridge whose first scans are done.
pub struct Started {
    pub world: Shared,
    pub daemon: FakeDaemon,
    pub base: String,
    pub lines: Lines,
    _running: Running,
    _dir: TempDir,
}

pub async fn start() -> Started {
    let world = Shared::default();
    let gitlab = fake_gitlab(world.clone()).await;
    let daemon = FakeDaemon::accepting().await;
    let dir = tempfile::tempdir().unwrap();
    let clock = FakeClock::manual_at(Timestamp::parse("2026-12-15T10:00:00Z").unwrap());
    let lines = Lines::default();
    let running = Sdk::new(GitLabBridge::new(), testing::env(&daemon.url, dir.path()))
        .clock(clock)
        .log(lines.log())
        .start()
        .await
        .unwrap();
    let base = running
        .base_url()
        .endpoint("")
        .trim_end_matches('/')
        .to_owned();
    let values = json!({
        "base_url": gitlab,
        "projects": ["pay/api"],
        "request_budget_per_min": 600
    });
    let status = put_settings(&base, values, json!({"token": "test-gitlab-token"})).await;
    assert_eq!(status, 200);
    daemon
        .wait_for(WITHIN, |seen| reports(seen).len() >= 3)
        .await;
    Started {
        world,
        daemon,
        base,
        lines,
        _running: running,
        _dir: dir,
    }
}

impl Started {
    /// The outcome pushed for `key` (a request id or an action key), once it is.
    pub async fn outcome(&self, key: &str) -> Value {
        let find = |outcomes: Vec<Value>| {
            outcomes
                .into_iter()
                .find(|o| o["request_id"] == key || o["idempotency_key"] == key)
        };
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
