//! One scan of one scope over one window (SPEC §11).
//!
//! Every edit and comment bumps an issue's `updated`, so the issues updated at or after the
//! window's start hold every event in the window. JQL reads absolute times in the person's
//! own time zone, so the search goes back a number of minutes from now instead.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use armageddon_bridge::sdk::Scanned;
use armageddon_proto::{ErrorCode, Timestamp, Window};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use crate::bridge::{ASSIGNED, PROJECT_PREFIX, Session, WATCHING};
use crate::client;
use crate::events::{self, Found, IssueView, Origin};
use crate::model::{self, Comment, History, Issue};
use crate::settings;

/// The fields events read: never all of them, as a site can have hundreds.
pub const FIELDS: &str = "summary,status,priority,issuetype,assignee,reporter,creator,project,\
                          parent,labels,duedate,created,updated,description";

const MAX_MESSAGE: usize = 200;
/// For the clocks of this machine and of Jira, and for Jira's search index.
const MARGIN_MINUTES: i64 = 2;
/// Maximum number of changed issues scanned concurrently within one scan.
const CONCURRENCY: usize = 8;
/// Maximum cached `(issue_key, updated)` entries per session.
const MAX_CACHE_ENTRIES: usize = 512;
/// How long a cached `(histories, comments)` entry remains reusable.
const CACHE_TTL: Duration = Duration::from_secs(10 * 60);
/// Minimum age of `issue.updated` before `window.to()` to allow caching (avoids same-second writes).
const CACHE_FRESH_GUARD: Duration = Duration::from_secs(2);

/// Bounded, short-TTL in-memory cache of completed `(histories, comments)` per `(issue_key, updated)`.
#[derive(Default)]
pub struct ScanCache {
    inner: Mutex<CacheState>,
}

#[derive(Default)]
struct CacheState {
    entries: HashMap<(String, String), CacheEntry>,
    next_seq: u64,
}

struct CacheEntry {
    covered_since: Timestamp,
    histories: Arc<Vec<History>>,
    comments: Arc<Vec<Comment>>,
    inserted_at: Instant,
    last_used: u64,
}

type CachedIssueData = (Arc<Vec<History>>, Arc<Vec<Comment>>);

impl ScanCache {
    pub fn new() -> Self {
        Self::default()
    }

    fn get(&self, key: &(String, String), window_from: Timestamp) -> Option<CachedIssueData> {
        self.get_at(key, window_from, Instant::now())
    }

    fn get_at(
        &self,
        key: &(String, String),
        window_from: Timestamp,
        now: Instant,
    ) -> Option<CachedIssueData> {
        let mut state = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let expired = state
            .entries
            .get(key)
            .is_some_and(|e| now.saturating_duration_since(e.inserted_at) >= CACHE_TTL);
        if expired {
            state.entries.remove(key);
            return None;
        }
        let seq = state.next_seq.wrapping_add(1);
        let entry = state.entries.get_mut(key)?;
        if entry.covered_since <= window_from {
            entry.last_used = seq;
            let hit = (Arc::clone(&entry.histories), Arc::clone(&entry.comments));
            state.next_seq = seq;
            Some(hit)
        } else {
            None
        }
    }

    fn insert(
        &self,
        key: (String, String),
        covered_since: Timestamp,
        histories: Arc<Vec<History>>,
        comments: Arc<Vec<Comment>>,
    ) {
        self.insert_at(key, covered_since, histories, comments, Instant::now());
    }

    fn insert_at(
        &self,
        key: (String, String),
        covered_since: Timestamp,
        histories: Arc<Vec<History>>,
        comments: Arc<Vec<Comment>>,
        now: Instant,
    ) {
        let mut state = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        state.next_seq = state.next_seq.wrapping_add(1);
        let seq = state.next_seq;
        if let Some(existing) = state.entries.get_mut(&key) {
            let unexpired = now.saturating_duration_since(existing.inserted_at) < CACHE_TTL;
            if unexpired && existing.covered_since <= covered_since {
                existing.last_used = seq;
                return;
            }
            *existing = CacheEntry {
                covered_since,
                histories,
                comments,
                inserted_at: now,
                last_used: seq,
            };
            return;
        }
        if state.entries.len() >= MAX_CACHE_ENTRIES {
            state
                .entries
                .retain(|_, e| now.saturating_duration_since(e.inserted_at) < CACHE_TTL);
        }
        if state.entries.len() >= MAX_CACHE_ENTRIES
            && let Some(oldest_key) = state
                .entries
                .iter()
                .min_by_key(|(_, e)| e.last_used)
                .map(|(k, _)| k.clone())
        {
            state.entries.remove(&oldest_key);
        }
        state.entries.insert(
            key,
            CacheEntry {
                covered_since,
                histories,
                comments,
                inserted_at: now,
                last_used: seq,
            },
        );
    }
}

/// Cache key `(issue_key, updated)` when `issue.updated` is parseable and at least 2s before
/// `window.to()`, avoiding caching same-second writes.
fn cache_key(issue: &Issue, window: Window) -> Option<(String, String)> {
    let updated = issue.fields.updated.as_deref()?;
    let updated_at = model::time(updated)?;
    let guarded = updated_at.as_jiff().checked_add(CACHE_FRESH_GUARD).ok()?;
    if guarded <= window.to().as_jiff() {
        Some((issue.key.clone(), updated.to_owned()))
    } else {
        None
    }
}

/// What a scan found, what it could not read, and the error that stopped it, if one did.
#[derive(Debug)]
pub struct ScanResult {
    pub found: Found,
    pub missed: Vec<String>,
    pub stopped: Option<client::Error>,
}

impl ScanResult {
    /// The truth about the window (SPEC §11.2).
    pub fn into_scanned(self) -> Scanned {
        let ScanResult {
            found,
            mut missed,
            stopped,
        } = self;
        missed.extend(found.problems);
        let events = found.events;
        if let Some(error) = stopped {
            let code = match error {
                client::Error::Unauthorized => ErrorCode::Unauthorized,
                client::Error::RateLimited { .. } => ErrorCode::RateLimited,
                _ => ErrorCode::UpstreamError,
            };
            let message = short(error.to_string());
            return if events.is_empty() {
                Scanned::failed(code, message)
            } else {
                Scanned::partial(events, code, message)
            };
        }
        match missed.as_slice() {
            [] => Scanned::complete(events),
            [only] => Scanned::partial(events, ErrorCode::UpstreamError, short(only.clone())),
            [first, rest @ ..] => Scanned::partial(
                events,
                ErrorCode::UpstreamError,
                short(format!("{first} (and {} more)", rest.len())),
            ),
        }
    }
}

/// The JQL that picks a scope's issues, or `None` for a scope the bridge doesn't have.
pub fn scope_jql(scope: &str) -> Option<String> {
    match scope {
        ASSIGNED => Some("assignee = currentUser()".to_owned()),
        WATCHING => Some("watcher = currentUser()".to_owned()),
        other => other
            .strip_prefix(PROJECT_PREFIX)
            .filter(|key| settings::is_project_key(key))
            .map(|key| format!("project = \"{key}\"")),
    }
}

/// Whole minutes from `from` back from `now`, rounded up, with the margin.
fn minutes_back(from: Timestamp, now: Timestamp) -> i64 {
    let seconds = now.as_jiff().as_second() - from.as_jiff().as_second();
    (seconds.max(0) + 59) / 60 + MARGIN_MINUTES
}

pub async fn scan(
    session: &Arc<Session>,
    scope: &str,
    window: Window,
    now: Timestamp,
) -> ScanResult {
    let Some(filter) = scope_jql(scope) else {
        return ScanResult {
            found: Found::default(),
            missed: vec![format!("{scope} is not a scope of this bridge")],
            stopped: None,
        };
    };
    let back = minutes_back(window.from(), now);
    let jql = format!("{filter} AND updated >= -{back}m ORDER BY created ASC, key ASC");
    let changed = match session.jira.search(&jql, FIELDS).await {
        Ok(changed) => changed,
        Err(error) => {
            return ScanResult {
                found: Found::default(),
                missed: Vec::new(),
                stopped: Some(error),
            };
        }
    };
    let mut missed = Vec::new();
    if !changed.complete {
        missed.push(format!(
            "more than {} issues changed in the window",
            changed.items.len()
        ));
    }

    let total = changed.items.len();
    let mut slots: Vec<Option<IssueOutcome>> = (0..total).map(|_| None).collect();
    let mut join_set: JoinSet<(usize, IssueOutcome)> = JoinSet::new();
    let sem = Arc::new(Semaphore::new(CONCURRENCY));
    let mut stopped: Option<client::Error> = None;

    for (index, issue) in changed.items.into_iter().enumerate() {
        if stopped.is_some() {
            break;
        }
        let permit = loop {
            tokio::select! {
                biased;
                Some(joined) = join_set.join_next(), if !join_set.is_empty() => {
                    record_joined(joined, &mut slots, &mut missed, &mut stopped);
                    if stopped.is_some() {
                        break None;
                    }
                }
                permit = sem.clone().acquire_owned() => {
                    break permit.ok();
                }
            }
        };
        let Some(permit) = permit else {
            break;
        };
        let session = Arc::clone(session);
        let scope = scope.to_owned();
        join_set.spawn(async move {
            let _permit = permit;
            let outcome = scan_issue(&session, &scope, &issue, window).await;
            (index, outcome)
        });
    }

    if stopped.is_some() {
        join_set.abort_all();
    }
    while let Some(joined) = join_set.join_next().await {
        let was_stopped = stopped.is_some();
        record_joined(joined, &mut slots, &mut missed, &mut stopped);
        if !was_stopped && stopped.is_some() {
            join_set.abort_all();
        }
    }

    let mut found = Found::default();
    for outcome in slots.into_iter().flatten() {
        found.events.extend(outcome.found.events);
        found.problems.extend(outcome.found.problems);
        missed.extend(outcome.missed);
    }

    ScanResult {
        found,
        missed,
        stopped,
    }
}

struct IssueOutcome {
    found: Found,
    missed: Vec<String>,
    fatal: Option<client::Error>,
}

fn record_joined(
    joined: Result<(usize, IssueOutcome), tokio::task::JoinError>,
    slots: &mut [Option<IssueOutcome>],
    missed: &mut Vec<String>,
    stopped: &mut Option<client::Error>,
) {
    match joined {
        Ok((index, mut outcome)) => {
            if let Some(err) = outcome.fatal.take()
                && stopped.is_none()
            {
                *stopped = Some(err);
            }
            if let Some(slot) = slots.get_mut(index) {
                *slot = Some(outcome);
            }
        }
        Err(err) if err.is_cancelled() => {}
        Err(err) => {
            missed.push(format!("issue scan task failed: {err}"));
        }
    }
}

async fn scan_issue(session: &Session, scope: &str, issue: &Issue, window: Window) -> IssueOutcome {
    let mut found = Found::default();
    let mut missed = Vec::new();
    if !model::is_issue_key(&issue.key) {
        missed.push(format!(
            "Jira gave an issue key the bridge can't use: {}",
            issue.key
        ));
        return IssueOutcome {
            found,
            missed,
            fatal: None,
        };
    }
    let view = IssueView::new(
        issue,
        &session.config.site,
        &session.me,
        Origin::Scope(scope),
    );
    events::created_event(&view, window, &mut found);

    let key = issue.key.as_str();
    let from = window.from();
    let cache_key = cache_key(issue, window);
    if let Some(ck) = &cache_key
        && let Some((histories, comments)) = session.cache.get(ck, from)
    {
        events::history_events(&view, &histories, window, &mut found);
        events::created_assignment(&view, &histories, window, &mut found);
        events::comment_events(&view, &comments, window, &mut found);
        return IssueOutcome {
            found,
            missed,
            fatal: None,
        };
    }

    let jira = &session.jira;
    let (changelog_res, comments_res) = tokio::join!(
        jira.changelog_since(key, from),
        jira.comments_since(key, from)
    );

    let mut fatal: Option<client::Error> = None;
    let mut complete_histories: Option<Vec<History>> = None;
    let mut complete_comments: Option<Vec<Comment>> = None;

    match changelog_res {
        Ok(histories) => {
            if !histories.complete {
                missed.push(format!("{key} has too many edits to read"));
            }
            events::history_events(&view, &histories.items, window, &mut found);
            events::created_assignment(&view, &histories.items, window, &mut found);
            if histories.complete {
                complete_histories = Some(histories.items);
            }
        }
        Err(e) => {
            if let Err(err) = soft(e, key, &mut missed) {
                fatal = Some(err);
            }
        }
    }

    match comments_res {
        Ok(comments) => {
            if !comments.complete {
                missed.push(format!("{key} has too many comments to read"));
            }
            events::comment_events(&view, &comments.items, window, &mut found);
            if comments.complete {
                complete_comments = Some(comments.items);
            }
        }
        Err(e) => {
            if let Err(err) = soft(e, key, &mut missed)
                && fatal.is_none()
            {
                fatal = Some(err);
            }
        }
    }

    if fatal.is_none()
        && let (Some(ck), Some(histories), Some(comments)) =
            (cache_key, complete_histories, complete_comments)
    {
        session
            .cache
            .insert(ck, from, Arc::new(histories), Arc::new(comments));
    }

    IssueOutcome {
        found,
        missed,
        fatal,
    }
}

/// An error on one issue leaves the rest of the scan to do. One that every call would get
/// stops it.
fn soft(error: client::Error, what: &str, missed: &mut Vec<String>) -> Result<(), client::Error> {
    match error {
        client::Error::Status { .. } | client::Error::Decode { .. } => {
            missed.push(format!("{what}: {error}"));
            Ok(())
        }
        other => Err(other),
    }
}

fn short(text: String) -> String {
    if text.chars().count() <= MAX_MESSAGE {
        return text;
    }
    let mut cut: String = text.chars().take(MAX_MESSAGE - 1).collect();
    cut.push('…');
    cut
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> Timestamp {
        Timestamp::parse(text).unwrap()
    }

    fn issue_with_updated(key: &str, updated: Option<&str>) -> Issue {
        serde_json::from_value(serde_json::json!({
            "key": key,
            "fields": {
                "created": "2026-12-10T08:00:00.000+0000",
                "updated": updated,
            }
        }))
        .unwrap()
    }

    #[test]
    fn the_search_goes_back_whole_minutes_and_the_margin() {
        let now = at("2026-12-15T10:00:00Z");
        assert_eq!(minutes_back(at("2026-12-15T09:50:00Z"), now), 12);
        assert_eq!(minutes_back(at("2026-12-15T09:49:59Z"), now), 13);
        assert_eq!(minutes_back(at("2026-12-15T10:05:00Z"), now), 2);
    }

    #[test]
    fn scopes_become_jql() {
        assert_eq!(
            scope_jql("assigned").as_deref(),
            Some("assignee = currentUser()")
        );
        assert_eq!(
            scope_jql("watching").as_deref(),
            Some("watcher = currentUser()")
        );
        assert_eq!(
            scope_jql("project:PAY").as_deref(),
            Some("project = \"PAY\"")
        );
        for bad in ["project:pay", "project:PAY\" OR x", "mine", "project:"] {
            assert_eq!(scope_jql(bad), None, "{bad}");
        }
    }

    #[test]
    fn cache_key_requires_updated_at_least_two_seconds_before_window_end() {
        let win = Window::new(at("2026-12-15T09:50:00Z"), at("2026-12-15T10:00:00Z")).unwrap();
        let old = issue_with_updated("PAY-1", Some("2026-12-15T09:59:58.000+0000"));
        assert!(cache_key(&old, win).is_some());

        let too_fresh = issue_with_updated("PAY-1", Some("2026-12-15T09:59:59.000+0000"));
        assert!(cache_key(&too_fresh, win).is_none());

        let same_second = issue_with_updated("PAY-1", Some("2026-12-15T10:00:00.000+0000"));
        assert!(cache_key(&same_second, win).is_none());

        let missing = issue_with_updated("PAY-1", None);
        assert!(cache_key(&missing, win).is_none());
    }

    #[test]
    fn scan_cache_respects_covered_since_ttl_and_lru_bound() {
        let cache = ScanCache::new();
        let start = Instant::now();
        let key = (
            "PAY-1".to_owned(),
            "2026-12-15T09:55:00.000+0000".to_owned(),
        );
        cache.insert_at(
            key.clone(),
            at("2026-12-15T09:50:00Z"),
            Arc::new(Vec::new()),
            Arc::new(Vec::new()),
            start,
        );

        // Same or later window.from() hits; earlier window.from() misses.
        assert!(
            cache
                .get_at(&key, at("2026-12-15T09:50:00Z"), start)
                .is_some()
        );
        assert!(
            cache
                .get_at(&key, at("2026-12-15T09:55:00Z"), start)
                .is_some()
        );
        assert!(
            cache
                .get_at(&key, at("2026-12-15T09:49:59Z"), start)
                .is_none()
        );

        // Inserting a later covered_since does not overwrite the broader earlier coverage.
        cache.insert_at(
            key.clone(),
            at("2026-12-15T09:55:00Z"),
            Arc::new(Vec::new()),
            Arc::new(Vec::new()),
            start + Duration::from_secs(1),
        );
        assert!(
            cache
                .get_at(
                    &key,
                    at("2026-12-15T09:50:00Z"),
                    start + Duration::from_secs(2)
                )
                .is_some()
        );

        // Expires once CACHE_TTL has elapsed.
        assert!(
            cache
                .get_at(&key, at("2026-12-15T09:50:00Z"), start + CACHE_TTL)
                .is_none()
        );

        // LRU eviction keeps cache bounded to MAX_CACHE_ENTRIES.
        let t = start + CACHE_TTL + Duration::from_secs(1);
        for i in 0..=MAX_CACHE_ENTRIES {
            let k = (
                format!("PAY-{i}"),
                "2026-12-15T09:55:00.000+0000".to_owned(),
            );
            cache.insert_at(
                k,
                at("2026-12-15T09:50:00Z"),
                Arc::new(Vec::new()),
                Arc::new(Vec::new()),
                t,
            );
            // Touch PAY-0 right after inserting it so PAY-1 becomes the LRU victim.
            if i == 1 {
                let k0 = (
                    "PAY-0".to_owned(),
                    "2026-12-15T09:55:00.000+0000".to_owned(),
                );
                assert!(cache.get_at(&k0, at("2026-12-15T09:50:00Z"), t).is_some());
            }
        }
        let k0 = (
            "PAY-0".to_owned(),
            "2026-12-15T09:55:00.000+0000".to_owned(),
        );
        let k1 = (
            "PAY-1".to_owned(),
            "2026-12-15T09:55:00.000+0000".to_owned(),
        );
        let k_last = (
            format!("PAY-{MAX_CACHE_ENTRIES}"),
            "2026-12-15T09:55:00.000+0000".to_owned(),
        );
        assert!(cache.get_at(&k0, at("2026-12-15T09:50:00Z"), t).is_some());
        assert!(cache.get_at(&k1, at("2026-12-15T09:50:00Z"), t).is_none());
        assert!(
            cache
                .get_at(&k_last, at("2026-12-15T09:50:00Z"), t)
                .is_some()
        );
    }
}
