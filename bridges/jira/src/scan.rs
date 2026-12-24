//! One scan of one scope over one window (SPEC §11).
//!
//! Every edit and comment bumps an issue's `updated`, so the issues updated at or after the
//! window's start hold every event in the window. JQL reads absolute times in the person's
//! own time zone, so the search goes back a number of minutes from now instead.
//!
//! An import asks for windows of weeks, months ago ([`history`]). Whatever changed since then is
//! found too, so its search leaves out the issues that were created later, and goes further.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use armageddon_bridge::sdk::{Past, Scanned};
use armageddon_proto::{ErrorCode, Timestamp, Window};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use crate::bridge::{ASSIGNED, PROJECT_PREFIX, Session, WATCHING};
use crate::client::{self, Jira, Paged};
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
/// Why an import has read only a part. It says no number, so that gaps side by side are one.
const TOO_MANY: &str = "too many issues changed since then to read them in time";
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
    /// Why an import can have nothing from this place, now or later.
    pub closed: Option<String>,
}

impl ScanResult {
    /// The truth about the window (SPEC §11.2).
    pub fn into_scanned(self) -> Scanned {
        self.report(|error| match error {
            client::Error::Unauthorized => ErrorCode::Unauthorized,
            client::Error::RateLimited { .. } => ErrorCode::RateLimited,
            _ => ErrorCode::UpstreamError,
        })
    }

    /// The same for a window of an import, which is asked for again after an outage, and in
    /// shorter ones after other errors. Neither helps with a project that is out of reach.
    pub fn into_past(self) -> Past {
        if let Some(why) = self.closed {
            return Scanned::failed(ErrorCode::NotFound, short(why)).into();
        }
        self.report(|error| match error {
            client::Error::Unauthorized => ErrorCode::Unauthorized,
            client::Error::RateLimited { .. } => ErrorCode::RateLimited,
            client::Error::Network(_)
            | client::Error::Status {
                status: 502 | 503, ..
            } => ErrorCode::Unavailable,
            _ => ErrorCode::UpstreamError,
        })
        .into()
    }

    fn report(self, code: impl Fn(&client::Error) -> ErrorCode) -> Scanned {
        let ScanResult {
            found,
            mut missed,
            stopped,
            ..
        } = self;
        missed.extend(found.problems);
        let events = found.events;
        if let Some(error) = stopped {
            let code = code(&error);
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

/// The search for the issues of a past window: changed since it began, and created before it
/// ended, which Jira tells only to the minute. The newest come first: they are the likeliest to
/// have an event in the window, should the limit cut the list.
///
/// Jira counts the minutes from when it runs the search, which is up to `time` from now.
fn past_jql(filter: &str, window: Window, now: Timestamp, time: Duration) -> String {
    let late = i64::try_from(time.as_secs().div_ceil(60)).unwrap_or(0);
    let back = minutes_back(window.from(), now) + late;
    let ended = now.as_jiff().as_second() - window.to().as_jiff().as_second();
    let created = match ended.div_euclid(60) - MARGIN_MINUTES {
        minutes @ 1.. => format!(" AND created < -{minutes}m"),
        _ => String::new(),
    };
    format!("{filter} AND updated >= -{back}m{created} ORDER BY created DESC, key DESC")
}

pub async fn scan(
    session: &Arc<Session>,
    scope: &str,
    window: Window,
    now: Timestamp,
) -> ScanResult {
    let ctx = ScanCtx {
        session: Arc::clone(session),
        jira: session.jira.clone(),
        scope: scope.to_owned(),
        window,
        seen: window,
        until: None,
    };
    ctx.run(|filter| {
        let back = minutes_back(window.from(), now);
        format!("{filter} AND updated >= -{back}m ORDER BY created ASC, key ASC")
    })
    .await
}

/// One window of an import, up to weeks long and long ago. It finds what [`scan`] would, on
/// what is left of the request budget, and gives what it has once `time` is up.
pub async fn history(
    session: &Arc<Session>,
    scope: &str,
    window: Window,
    now: Timestamp,
    time: Duration,
) -> ScanResult {
    let ctx = ScanCtx {
        session: Arc::clone(session),
        jira: session.jira.in_background(),
        scope: scope.to_owned(),
        window,
        seen: Window::new(window.from(), now).unwrap_or(window),
        until: Some(tokio::time::Instant::now() + time),
    };
    ctx.run(|filter| past_jql(filter, window, now, time)).await
}

/// One scan, as each of its issues needs it.
struct ScanCtx {
    session: Arc<Session>,
    jira: Jira,
    scope: String,
    window: Window,
    /// From the window's start until now, or a little before: what Jira says has been so since.
    seen: Window,
    /// When an import has to be done with the window. `None` for a live scan.
    until: Option<tokio::time::Instant>,
}

impl ScanCtx {
    fn is_past(&self) -> bool {
        self.until.is_some()
    }

    fn view<'a>(&'a self, issue: &'a Issue) -> IssueView<'a> {
        let (site, me) = (&self.session.config.site, &self.session.me);
        IssueView::new(issue, site, me, Origin::Scope(&self.scope))
    }

    /// Whether the issue can have an event in the window. Jira's list is a few minutes wider.
    fn concerns(&self, issue: &Issue) -> bool {
        let updated = issue.fields.updated.as_deref().and_then(model::time);
        model::time(&issue.fields.created).is_none_or(|at| at < self.window.to())
            && updated.is_none_or(|at| at >= self.window.from())
    }

    /// Why Jira finds nothing in a project, if it is for good. Its search says only that there
    /// is nothing, or that it doesn't know the project.
    async fn closed(&self, found: &Result<Paged<Issue>, client::Error>) -> Option<String> {
        let key = self.scope.strip_prefix(PROJECT_PREFIX)?;
        match found {
            Ok(found) if found.items.is_empty() => {}
            Err(client::Error::Status { status: 400, .. }) => {}
            _ => return None,
        }
        match self.jira.project(key).await {
            Ok(project) if project.archived => Some(format!(
                "{key} is archived, and Jira's search leaves it out."
            )),
            Err(client::Error::Status { status: 404, .. }) => Some(format!(
                "Jira doesn't show you {key}. You may have lost access to it."
            )),
            _ => None,
        }
    }

    async fn run(self, jql: impl Fn(&str) -> String) -> ScanResult {
        let mut result = ScanResult {
            found: Found::default(),
            missed: Vec::new(),
            stopped: None,
            closed: None,
        };
        let Some(filter) = scope_jql(&self.scope) else {
            let why = format!("{} is not a scope of this bridge", self.scope);
            result.missed.push(why);
            return result;
        };
        let search = async {
            let found = self.jira.search(&jql(&filter), FIELDS).await;
            let closed = if self.is_past() {
                self.closed(&found).await
            } else {
                None
            };
            (found, closed)
        };
        let changed = tokio::select! {
            biased;
            (found, closed) = search => {
                result.closed = closed;
                found
            }
            () = time_up(self.until) => {
                result.missed.push(TOO_MANY.to_owned());
                return result;
            }
        };
        match changed {
            Ok(changed) => scan_issues(Arc::new(self), changed, result).await,
            Err(error) => {
                result.stopped = Some(error);
                result
            }
        }
    }
}

/// Never, without a limit.
async fn time_up(until: Option<tokio::time::Instant>) {
    match until {
        Some(until) => tokio::time::sleep_until(until).await,
        None => std::future::pending().await,
    }
}

async fn scan_issues(
    ctx: Arc<ScanCtx>,
    mut changed: Paged<Issue>,
    mut result: ScanResult,
) -> ScanResult {
    let mut missed = Vec::new();
    if !changed.complete {
        let when = if ctx.is_past() {
            "since then"
        } else {
            "in the window"
        };
        missed.push(format!(
            "more than {} issues changed {when}",
            changed.items.len()
        ));
    }
    if ctx.is_past() {
        changed.items.retain(|issue| ctx.concerns(issue));
    }

    let issues: Vec<Arc<Issue>> = changed.items.into_iter().map(Arc::new).collect();
    let mut slots: Vec<Option<IssueOutcome>> = issues.iter().map(|_| None).collect();
    let mut join_set: JoinSet<(usize, IssueOutcome)> = JoinSet::new();
    let sem = Arc::new(Semaphore::new(CONCURRENCY));
    let mut stopped: Option<client::Error> = None;
    let mut late = false;
    let time_up = time_up(ctx.until);
    tokio::pin!(time_up);

    for (index, issue) in issues.iter().cloned().enumerate() {
        if stopped.is_some() || late {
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
                () = &mut time_up, if !late => {
                    late = true;
                    break None;
                }
                permit = sem.clone().acquire_owned() => {
                    break permit.ok();
                }
            }
        };
        let Some(permit) = permit else {
            break;
        };
        let ctx = Arc::clone(&ctx);
        join_set.spawn(async move {
            let _permit = permit;
            let outcome = scan_issue(&ctx, &issue).await;
            (index, outcome)
        });
    }

    if stopped.is_some() || late {
        join_set.abort_all();
    }
    loop {
        let joined = tokio::select! {
            biased;
            joined = join_set.join_next() => joined,
            () = &mut time_up, if !late => {
                late = true;
                join_set.abort_all();
                continue;
            }
        };
        let Some(joined) = joined else {
            break;
        };
        let was_stopped = stopped.is_some();
        record_joined(joined, &mut slots, &mut missed, &mut stopped);
        if !was_stopped && stopped.is_some() {
            join_set.abort_all();
        }
    }

    if late {
        missed.insert(0, TOO_MANY.to_owned());
    }
    let found = &mut result.found;
    for (issue, outcome) in issues.iter().zip(slots) {
        if let Some(outcome) = outcome {
            found.events.extend(outcome.found.events);
            found.problems.extend(outcome.found.problems);
            missed.extend(outcome.missed);
        } else if ctx.is_past() && model::is_issue_key(&issue.key) {
            // The list alone says when it was created.
            events::created_event(&ctx.view(issue), ctx.window, found);
        }
    }
    result.missed = missed;
    result.stopped = stopped;
    result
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

async fn scan_issue(ctx: &ScanCtx, issue: &Issue) -> IssueOutcome {
    let (session, window) = (&ctx.session, ctx.window);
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
    let view = ctx.view(issue);
    events::created_event(&view, window, &mut found);

    let key = issue.key.as_str();
    let from = window.from();
    // Nothing happened to it before.
    let born = model::time(&issue.fields.created).unwrap_or(from);
    let cache_key = cache_key(issue, ctx.seen);
    if let Some(ck) = &cache_key
        && let Some((histories, comments)) = session.cache.get(ck, from.max(born))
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

    let jira = &ctx.jira;
    let (changelog_res, comments_res) = tokio::join!(
        jira.changelog_since(key, from),
        jira.comments_since(key, from)
    );

    let mut fatal: Option<client::Error> = None;
    let mut complete_histories: Option<Vec<History>> = None;
    let mut complete_comments: Option<Vec<Comment>> = None;
    // The next window of an import is an older one, and most lists have all of it already.
    let mut whole = ctx.is_past();

    match changelog_res {
        Ok(histories) => {
            if !histories.complete {
                missed.push(format!("{key} has too many edits to read"));
            }
            events::history_events(&view, &histories.items, window, &mut found);
            events::created_assignment(&view, &histories.items, window, &mut found);
            whole &= histories.whole;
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
            whole &= comments.whole;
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
        let since = if whole { from.min(born) } else { from };
        session
            .cache
            .insert(ck, since, Arc::new(histories), Arc::new(comments));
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
    fn a_past_search_has_two_ends_and_time_to_run() {
        let now = at("2026-12-15T10:00:00Z");
        let nine = Duration::from_secs(9 * 60);
        let jql = |from: &str, to: &str| {
            let window = Window::new(at(from), at(to)).unwrap();
            past_jql("project = \"PAY\"", window, now, nine)
        };
        assert_eq!(
            jql("2026-12-13T10:00:00Z", "2026-12-14T09:59:30Z"),
            "project = \"PAY\" AND updated >= -2891m AND created < -1438m \
             ORDER BY created DESC, key DESC"
        );
        // An issue created in the last minutes would be cut off otherwise.
        for to in ["2026-12-15T09:57:01Z", "2026-12-15T10:00:00Z"] {
            assert_eq!(
                jql("2026-12-15T09:00:00Z", to),
                "project = \"PAY\" AND updated >= -71m ORDER BY created DESC, key DESC"
            );
        }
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
