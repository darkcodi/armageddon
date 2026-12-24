//! One scan of one scope over one window (SPEC §11).
//!
//! Every event of an MR bumps its `updated_at`, so the MRs updated at or after the window's
//! start hold every MR event in the window. A pipeline that finishes does not, so the
//! pipelines of the person's own MRs are read apart.
//!
//! An import asks for windows of weeks, months ago ([`history`]). Whatever changed since then is
//! in their lists too, so those leave out the MRs that were opened later, and go further.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use armageddon_bridge::sdk::{Past, Scanned};
use armageddon_proto::{ErrorCode, Timestamp, Window};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio::time::timeout_at;

use crate::bridge::{MINE, PROJECT_PREFIX, REVIEWS, Session};
use crate::client::{self, GitLab, MrFilter, User};
use crate::events::{self, Found, MrView, Origin};
use crate::model::{Discussion, MergeRequest, Pipeline, PipelineSummary, Version};

const MAX_MESSAGE: usize = 200;
const CONCURRENCY: usize = 8;
/// Why an import has read only a part. It says no number, so that gaps side by side are one.
const TOO_MANY: &str = "too many merge requests changed since then to read them in time";
const CACHE_MAX_ENTRIES: usize = 512;
const CACHE_TTL: Duration = Duration::from_secs(10 * 60);
const CACHE_SAFETY_MARGIN: Duration = Duration::from_secs(2);

type MrCacheKey = (u64, u64, String);
type PipelineCacheKey = (u64, u64, String, String);

/// Bounded, short-TTL in-memory cache shared across scans on one [`Session`].
///
/// Reuses unchanged MR discussions/versions across overlapping scopes (`mine`, `reviews`,
/// `project:*`) and repeated overlap windows, plus immutable terminal pipeline details.
#[derive(Clone, Default)]
pub struct ScanCache(Arc<Mutex<CacheState>>);

#[derive(Default)]
struct CacheState {
    seq: u64,
    mrs: HashMap<MrCacheKey, CachedMr>,
    pipelines: HashMap<PipelineCacheKey, CachedPipeline>,
}

struct CachedMr {
    discussions: Arc<Vec<Discussion>>,
    versions: Arc<Vec<Version>>,
    versions_has_older: bool,
    /// Earliest timestamp `versions` covers; `None` means all versions of the MR were fetched.
    versions_covered_since: Option<Timestamp>,
    inserted_at: Instant,
    last_used: u64,
}

struct CachedPipeline {
    pipeline: Pipeline,
    /// `Some` once failed jobs were fetched completely (or `Some(vec![])` for succeeded pipelines).
    failed_jobs: Option<Vec<String>>,
    inserted_at: Instant,
    last_used: u64,
}

enum MrCacheHit {
    Full {
        discussions: Arc<Vec<Discussion>>,
        versions: Arc<Vec<Version>>,
        has_older: bool,
    },
    DiscussionsOnly {
        discussions: Arc<Vec<Discussion>>,
    },
}

impl ScanCache {
    fn get_mr(&self, key: &MrCacheKey, needed_since: Timestamp) -> Option<MrCacheHit> {
        let now = Instant::now();
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let expired = state
            .mrs
            .get(key)
            .is_some_and(|e| now.saturating_duration_since(e.inserted_at) > CACHE_TTL);
        if expired {
            state.mrs.remove(key);
            return None;
        }
        state.seq = state.seq.wrapping_add(1);
        let seq = state.seq;
        let entry = state.mrs.get_mut(key)?;
        entry.last_used = seq;
        let covers_window = entry
            .versions_covered_since
            .is_none_or(|covered| covered <= needed_since);
        if covers_window {
            Some(MrCacheHit::Full {
                discussions: entry.discussions.clone(),
                versions: entry.versions.clone(),
                has_older: entry.versions_has_older,
            })
        } else {
            Some(MrCacheHit::DiscussionsOnly {
                discussions: entry.discussions.clone(),
            })
        }
    }

    fn put_mr(
        &self,
        key: MrCacheKey,
        discussions: Arc<Vec<Discussion>>,
        versions: Arc<Vec<Version>>,
        versions_has_older: bool,
        versions_covered_since: Option<Timestamp>,
    ) {
        let now = Instant::now();
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        state.seq = state.seq.wrapping_add(1);
        let seq = state.seq;
        if let Some(existing) = state.mrs.get_mut(&key)
            && now.saturating_duration_since(existing.inserted_at) <= CACHE_TTL
        {
            let existing_is_wider = match (existing.versions_covered_since, versions_covered_since)
            {
                (None, _) => true,
                (Some(old), Some(new)) => old <= new,
                (Some(_), None) => false,
            };
            existing.last_used = seq;
            if !existing_is_wider {
                existing.discussions = discussions;
                existing.versions = versions;
                existing.versions_has_older = versions_has_older;
                existing.versions_covered_since = versions_covered_since;
                existing.inserted_at = now;
            }
            return;
        }
        if !state.mrs.contains_key(&key) && state.mrs.len() >= CACHE_MAX_ENTRIES {
            state
                .mrs
                .retain(|_, e| now.saturating_duration_since(e.inserted_at) <= CACHE_TTL);
            if state.mrs.len() >= CACHE_MAX_ENTRIES
                && let Some(evict) = state
                    .mrs
                    .iter()
                    .min_by_key(|(_, e)| e.last_used)
                    .map(|(k, _)| k.clone())
            {
                state.mrs.remove(&evict);
            }
        }
        state.mrs.insert(
            key,
            CachedMr {
                discussions,
                versions,
                versions_has_older,
                versions_covered_since,
                inserted_at: now,
                last_used: seq,
            },
        );
    }

    fn get_pipeline(&self, key: &PipelineCacheKey) -> Option<(Pipeline, Option<Vec<String>>)> {
        let now = Instant::now();
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let expired = state
            .pipelines
            .get(key)
            .is_some_and(|e| now.saturating_duration_since(e.inserted_at) > CACHE_TTL);
        if expired {
            state.pipelines.remove(key);
            return None;
        }
        state.seq = state.seq.wrapping_add(1);
        let seq = state.seq;
        let entry = state.pipelines.get_mut(key)?;
        entry.last_used = seq;
        Some((entry.pipeline.clone(), entry.failed_jobs.clone()))
    }

    fn put_pipeline(
        &self,
        key: PipelineCacheKey,
        pipeline: Pipeline,
        failed_jobs: Option<Vec<String>>,
    ) {
        let now = Instant::now();
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        state.seq = state.seq.wrapping_add(1);
        let seq = state.seq;
        if let Some(existing) = state.pipelines.get_mut(&key)
            && now.saturating_duration_since(existing.inserted_at) <= CACHE_TTL
        {
            existing.last_used = seq;
            if failed_jobs.is_some() {
                existing.pipeline = pipeline;
                existing.failed_jobs = failed_jobs;
                existing.inserted_at = now;
            }
            return;
        }
        if !state.pipelines.contains_key(&key) && state.pipelines.len() >= CACHE_MAX_ENTRIES {
            state
                .pipelines
                .retain(|_, e| now.saturating_duration_since(e.inserted_at) <= CACHE_TTL);
            if state.pipelines.len() >= CACHE_MAX_ENTRIES
                && let Some(evict) = state
                    .pipelines
                    .iter()
                    .min_by_key(|(_, e)| e.last_used)
                    .map(|(k, _)| k.clone())
            {
                state.pipelines.remove(&evict);
            }
        }
        state.pipelines.insert(
            key,
            CachedPipeline {
                pipeline,
                failed_jobs,
                inserted_at: now,
                last_used: seq,
            },
        );
    }
}

/// Only cache objects whose timestamp is at least 2 seconds before `read_at`, so writes landing
/// in the same second as the read can never race with a cached snapshot.
fn cacheable_at(timestamp: &str, read_at: Timestamp) -> bool {
    let Some(at) = events::time(timestamp) else {
        return false;
    };
    read_at
        .as_jiff()
        .checked_sub(CACHE_SAFETY_MARGIN)
        .is_ok_and(|cutoff| at.as_jiff() <= cutoff)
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
        self.report(|error| match error {
            client::Error::Unauthorized => ErrorCode::Unauthorized,
            client::Error::RateLimited { .. } => ErrorCode::RateLimited,
            _ => ErrorCode::UpstreamError,
        })
    }

    /// The same for a window of an import, which is asked for again after an outage, and in
    /// shorter ones after other errors. Neither helps with a project that is out of reach.
    pub fn into_past(self, scope: &str) -> Past {
        if let Some(client::Error::Status {
            status: 403 | 404, ..
        }) = self.stopped
            && let Some(project) = scope.strip_prefix(PROJECT_PREFIX)
        {
            let why = format!("GitLab doesn't show you {project}. You may have lost access to it.");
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

pub async fn scan(session: &Session, scope: &str, window: Window) -> ScanResult {
    run(session, scope, window, None).await
}

/// One window of an import, up to weeks long and long ago. It finds what [`scan`] would, on
/// what is left of the request budget, and gives what it has once `time` is up.
///
/// Only a pipeline that was over before its MR was opened isn't in it: whether that MR is in
/// the list depends on where the window ends.
pub async fn history(
    session: &Session,
    scope: &str,
    window: Window,
    now: Timestamp,
    time: Duration,
) -> ScanResult {
    let until = tokio::time::Instant::now() + time;
    run(session, scope, window, Some((now, until))).await
}

async fn run(
    session: &Session,
    scope: &str,
    window: Window,
    past: Option<(Timestamp, tokio::time::Instant)>,
) -> ScanResult {
    let me = session.me.id;
    let filter = match scope {
        MINE => MrFilter::Author(me),
        REVIEWS => MrFilter::Reviewer(me),
        other => match other.strip_prefix(PROJECT_PREFIX) {
            Some(project) => MrFilter::Project(project),
            None => {
                return ScanResult {
                    found: Found::default(),
                    missed: vec![format!("{other} is not a scope of this bridge")],
                    stopped: None,
                };
            }
        },
    };
    let gitlab = match past {
        Some(_) => session.gitlab.in_background(),
        None => session.gitlab.clone(),
    };
    let mut run = Run {
        ctx: Arc::new(ScanCtx {
            gitlab,
            me: session.me.clone(),
            cache: session.cache.clone(),
            scope: scope.to_owned(),
            window,
            read_at: past.map_or(window.to(), |(now, _)| now),
            until: past.map(|(_, until)| until),
        }),
        sem: Arc::new(Semaphore::new(CONCURRENCY)),
        found: Found::default(),
        missed: Vec::new(),
    };
    let stopped = run.merge_requests(filter).await.err();
    ScanResult {
        found: run.found,
        missed: run.missed,
        stopped,
    }
}

struct ScanCtx {
    gitlab: GitLab,
    me: User,
    cache: ScanCache,
    scope: String,
    window: Window,
    /// Now, or a little before: what GitLab says has been so since.
    read_at: Timestamp,
    /// When an import has to be done with the window. `None` for a live scan.
    until: Option<tokio::time::Instant>,
}

impl ScanCtx {
    fn is_past(&self) -> bool {
        self.until.is_some()
    }

    /// `None` once the time is up.
    async fn in_time<T>(&self, work: impl Future<Output = T>) -> Option<T> {
        match self.until {
            Some(until) => timeout_at(until, work).await.ok(),
            None => Some(work.await),
        }
    }
}

#[derive(Default)]
struct TaskOutput {
    found: Found,
    missed: Vec<String>,
}

impl TaskOutput {
    fn merge_into(self, found: &mut Found, missed: &mut Vec<String>) {
        found.events.extend(self.found.events);
        found.problems.extend(self.found.problems);
        missed.extend(self.missed);
    }
}

struct Run {
    ctx: Arc<ScanCtx>,
    sem: Arc<Semaphore>,
    found: Found,
    missed: Vec<String>,
}

impl Run {
    async fn merge_requests(&mut self, filter: MrFilter<'_>) -> Result<(), client::Error> {
        let ctx = self.ctx.clone();
        let created_before = ctx.is_past().then(|| ctx.window.to());
        let changed =
            ctx.gitlab
                .merge_requests(filter, Some(ctx.window.from()), created_before, false);
        let lists = async {
            if ctx.scope != MINE {
                return (changed.await, None);
            }
            let open = ctx
                .gitlab
                .merge_requests(filter, None, created_before, true);
            let (changed, open) = tokio::join!(changed, open);
            (changed, Some(open))
        };
        let Some((changed, open)) = ctx.in_time(lists).await else {
            self.missed.push(TOO_MANY.to_owned());
            return Ok(());
        };
        let (changed, open) = (changed?, open.transpose()?);
        if !changed.complete {
            let when = if ctx.is_past() {
                "since then"
            } else {
                "in the window"
            };
            self.missed.push(format!(
                "more than {} merge requests changed {when}",
                changed.items.len()
            ));
        }

        let changed_items = changed.items;
        self.scan_changed_mrs(&changed_items).await?;

        if let Some(open) = open {
            if !open.complete {
                self.missed.push(format!(
                    "more than {} open merge requests",
                    open.items.len()
                ));
            }
            self.pipelines(&open.items, &changed_items).await?;
        }
        Ok(())
    }

    /// Does `work` on every item, a few at a time, and gives what came of each in their order.
    /// An error that every call would get ends it, and so does the end of an import's time:
    /// there is `None` for what wasn't done by then.
    async fn each<T, R, F>(
        &mut self,
        items: Vec<T>,
        work: impl Fn(Arc<ScanCtx>, T) -> F,
    ) -> (Vec<Option<R>>, Option<client::Error>)
    where
        R: Send + 'static,
        F: Future<Output = Result<R, client::Error>> + Send + 'static,
    {
        let mut done: Vec<Option<R>> = items.iter().map(|_| None).collect();
        // Dropped on the way out, it aborts what still runs.
        let mut set: JoinSet<Option<(usize, Result<R, client::Error>)>> = JoinSet::new();
        for (idx, item) in items.into_iter().enumerate() {
            let sem = self.sem.clone();
            let task = work(self.ctx.clone(), item);
            set.spawn(async move {
                let _permit = sem.acquire_owned().await.ok()?;
                Some((idx, task.await))
            });
        }
        while let Some(Some(joined)) = self.ctx.in_time(set.join_next()).await {
            match joined {
                Ok(Some((idx, Ok(out)))) => {
                    if let Some(slot) = done.get_mut(idx) {
                        *slot = Some(out);
                    }
                }
                Ok(Some((_, Err(err)))) => return (done, Some(err)),
                Ok(None) | Err(_) => {}
            }
        }
        let cut = self.ctx.is_past() && done.iter().any(Option::is_none);
        if cut && !self.missed.iter().any(|m| m == TOO_MANY) {
            self.missed.insert(0, TOO_MANY.to_owned());
        }
        (done, None)
    }

    async fn scan_changed_mrs(&mut self, changed: &[MergeRequest]) -> Result<(), client::Error> {
        let work =
            |ctx: Arc<ScanCtx>, mr: MergeRequest| async move { scan_one_mr(&ctx, &mr).await };
        let (outputs, fatal) = self.each(changed.to_vec(), work).await;
        for (mr, out) in changed.iter().zip(outputs) {
            if let Some(out) = out {
                out.merge_into(&mut self.found, &mut self.missed);
            } else if self.ctx.is_past()
                && let Some(view) = MrView::new(mr, &self.ctx.me, Origin::Scope(&self.ctx.scope))
            {
                // The list alone says when it was opened, merged or closed.
                events::mr_events(&view, self.ctx.window, &mut self.found);
            }
        }
        fatal.map_or(Ok(()), Err)
    }

    /// The pipelines that finished in the window, of the person's open MRs and of their MRs
    /// that changed in it.
    async fn pipelines(
        &mut self,
        open: &[MergeRequest],
        changed: &[MergeRequest],
    ) -> Result<(), client::Error> {
        let mut seen = HashSet::new();
        let mrs: Vec<Arc<MergeRequest>> = open
            .iter()
            .chain(changed)
            .filter(|mr| seen.insert((mr.project_id, mr.iid)))
            .cloned()
            .map(Arc::new)
            .collect();

        // Phase 1: list pipelines for every open/changed MR concurrently.
        let list = |ctx: Arc<ScanCtx>, mr| async move { list_mr_pipelines(&ctx, mr).await };
        let (listed, fatal) = self.each(mrs, list).await;
        let mut candidates: Vec<(Arc<MergeRequest>, PipelineSummary)> = Vec::new();
        for item in listed.into_iter().flatten() {
            self.missed.extend(item.missed);
            candidates.extend(item.candidates);
        }
        if let Some(err) = fatal {
            return Err(err);
        }

        // Phase 2: fetch terminal pipeline details (+ failed jobs) concurrently.
        let read = |ctx: Arc<ScanCtx>, (mr, summary): (Arc<MergeRequest>, PipelineSummary)| async move {
            scan_one_pipeline(&ctx, &mr, &summary).await
        };
        let (outputs, fatal) = self.each(candidates, read).await;
        for out in outputs.into_iter().flatten() {
            out.merge_into(&mut self.found, &mut self.missed);
        }
        fatal.map_or(Ok(()), Err)
    }
}

async fn scan_one_mr(ctx: &ScanCtx, mr: &MergeRequest) -> Result<TaskOutput, client::Error> {
    let mut out = TaskOutput::default();
    let Some(view) = MrView::new(mr, &ctx.me, Origin::Scope(&ctx.scope)) else {
        out.missed
            .push(format!("MR {} has no project path", mr.web_url));
        return Ok(out);
    };
    events::mr_events(&view, ctx.window, &mut out.found);
    let what = format!("{}!{}", view.path, mr.iid);
    let cacheable = cacheable_at(&mr.updated_at, ctx.read_at);
    let key = (mr.project_id, mr.iid, mr.updated_at.clone());
    let cached = if cacheable {
        ctx.cache.get_mr(&key, ctx.window.from())
    } else {
        None
    };

    match cached {
        Some(MrCacheHit::Full {
            discussions,
            versions,
            has_older,
        }) => {
            events::discussion_events(&view, &discussions, ctx.window, &mut out.found);
            events::version_events_with_older(
                &view,
                &versions,
                has_older,
                ctx.window,
                &mut out.found,
            );
            Ok(out)
        }
        Some(MrCacheHit::DiscussionsOnly { discussions }) => {
            events::discussion_events(&view, &discussions, ctx.window, &mut out.found);
            match ctx
                .gitlab
                .versions_since(mr.project_id, mr.iid, ctx.window.from())
                .await
            {
                Ok(versions) if versions.complete => {
                    let has_older = versions.has_older;
                    let versions = Arc::new(versions.items);
                    events::version_events_with_older(
                        &view,
                        &versions,
                        has_older,
                        ctx.window,
                        &mut out.found,
                    );
                    if cacheable {
                        ctx.cache.put_mr(
                            key,
                            discussions,
                            versions,
                            has_older,
                            has_older.then_some(ctx.window.from()),
                        );
                    }
                }
                Ok(_) => {
                    out.missed
                        .push(format!("{what} has too many pushes to read"));
                }
                Err(e) if is_soft(&e) => {
                    out.missed.push(format!("{what}: {e}"));
                }
                Err(e) => return Err(e),
            }
            Ok(out)
        }
        None => {
            let (discussions_res, versions_res) = tokio::join!(
                ctx.gitlab.discussions(mr.project_id, mr.iid),
                ctx.gitlab
                    .versions_since(mr.project_id, mr.iid, ctx.window.from()),
            );
            let discussions = match discussions_res {
                Ok(d) => {
                    if !d.complete {
                        out.missed
                            .push(format!("{what} has too many threads to read"));
                    }
                    Some(d)
                }
                Err(e) if is_soft(&e) => {
                    out.missed.push(format!("{what}: {e}"));
                    None
                }
                Err(e) => return Err(e),
            };
            let versions = match versions_res {
                Ok(v) => {
                    if !v.complete {
                        out.missed
                            .push(format!("{what} has too many pushes to read"));
                    }
                    Some(v)
                }
                Err(e) if is_soft(&e) => {
                    out.missed.push(format!("{what}: {e}"));
                    None
                }
                Err(e) => return Err(e),
            };

            let disc_complete = discussions.as_ref().is_some_and(|d| d.complete);
            let vers_complete = versions.as_ref().is_some_and(|v| v.complete);
            let disc_arc = discussions.map(|d| Arc::new(d.items));
            let vers_arc = versions.map(|v| (Arc::new(v.items), v.has_older));

            if let Some(items) = &disc_arc {
                events::discussion_events(&view, items, ctx.window, &mut out.found);
            }
            if vers_complete && let Some((items, has_older)) = &vers_arc {
                events::version_events_with_older(
                    &view,
                    items,
                    *has_older,
                    ctx.window,
                    &mut out.found,
                );
            }
            if cacheable
                && disc_complete
                && vers_complete
                && let (Some(discussions), Some((versions, has_older))) = (disc_arc, vers_arc)
            {
                ctx.cache.put_mr(
                    key,
                    discussions,
                    versions,
                    has_older,
                    has_older.then_some(ctx.window.from()),
                );
            }
            Ok(out)
        }
    }
}

#[derive(Default)]
struct MrPipelinesList {
    candidates: Vec<(Arc<MergeRequest>, PipelineSummary)>,
    missed: Vec<String>,
}

async fn list_mr_pipelines(
    ctx: &ScanCtx,
    mr: Arc<MergeRequest>,
) -> Result<MrPipelinesList, client::Error> {
    let mut out = MrPipelinesList::default();
    let Some(view) = MrView::new(&mr, &ctx.me, Origin::Scope(&ctx.scope)) else {
        return Ok(out);
    };
    let what = format!("{}!{}", view.path, mr.iid);
    let pipelines = match ctx.gitlab.mr_pipelines(mr.project_id, mr.iid).await {
        Ok(pipelines) => pipelines,
        Err(e) if is_soft(&e) => {
            out.missed.push(format!("{what}: {e}"));
            return Ok(out);
        }
        Err(e) => return Err(e),
    };
    let from = ctx.window.from();
    let listed = pipelines.items.len();
    let recent: Vec<PipelineSummary> = pipelines
        .items
        .into_iter()
        .filter(|p| events::time(&p.updated_at).is_some_and(|t| t >= from))
        .collect();
    if !pipelines.complete && recent.len() == listed {
        out.missed
            .push(format!("{what} has too many new pipelines"));
    }
    for summary in recent {
        // One that began after the window can't have finished in it.
        let begun = summary.created_at.as_deref().and_then(events::time);
        let in_time = begun.is_none_or(|t| t < ctx.window.to());
        if in_time && matches!(summary.status.as_str(), "failed" | "success") {
            out.candidates.push((mr.clone(), summary));
        }
    }
    Ok(out)
}

async fn scan_one_pipeline(
    ctx: &ScanCtx,
    mr: &MergeRequest,
    summary: &PipelineSummary,
) -> Result<TaskOutput, client::Error> {
    let mut out = TaskOutput::default();
    let Some(view) = MrView::new(mr, &ctx.me, Origin::Scope(&ctx.scope)) else {
        return Ok(out);
    };
    let what = format!("{}!{}", view.path, mr.iid);
    let summary_cacheable = cacheable_at(&summary.updated_at, ctx.read_at);
    let key = (
        mr.project_id,
        summary.id,
        summary.updated_at.clone(),
        summary.status.clone(),
    );
    let cached = if summary_cacheable {
        ctx.cache.get_pipeline(&key)
    } else {
        None
    };
    let had_cache = cached.is_some();
    let (pipeline, cached_jobs) = match cached {
        Some(hit) => hit,
        None => match ctx.gitlab.pipeline(mr.project_id.into(), summary.id).await {
            Ok(pipeline) => (pipeline, None),
            Err(e) if is_soft(&e) => {
                out.missed.push(format!("{what}: {e}"));
                return Ok(out);
            }
            Err(e) => return Err(e),
        },
    };
    let Some(finished) = pipeline.finished_at.as_deref().and_then(events::time) else {
        return Ok(out);
    };
    let pipeline_cacheable = summary_cacheable
        && pipeline
            .finished_at
            .as_deref()
            .is_some_and(|f| cacheable_at(f, ctx.read_at));
    let early = ctx.is_past() && events::time(&mr.created_at).is_some_and(|t| finished < t);
    if early || !ctx.window.contains(finished) {
        if pipeline_cacheable && !had_cache {
            let jobs = (pipeline.status == "success").then(Vec::new);
            ctx.cache.put_pipeline(key, pipeline, jobs);
        }
        return Ok(out);
    }

    let jobs = if pipeline.status == "failed" {
        match cached_jobs {
            Some(jobs) => jobs,
            None => match ctx
                .gitlab
                .failed_jobs(mr.project_id.into(), pipeline.id)
                .await
            {
                Ok(failed) => {
                    if !failed.complete {
                        out.missed
                            .push(format!("pipeline {} has too many failed jobs", pipeline.id));
                    }
                    let mut jobs: Vec<String> = failed.items.into_iter().map(|j| j.name).collect();
                    jobs.sort();
                    jobs.dedup();
                    if pipeline_cacheable && failed.complete {
                        ctx.cache
                            .put_pipeline(key, pipeline.clone(), Some(jobs.clone()));
                    }
                    jobs
                }
                Err(e) if is_soft(&e) => {
                    out.missed.push(format!("{what}: {e}"));
                    return Ok(out);
                }
                Err(e) => return Err(e),
            },
        }
    } else {
        if pipeline_cacheable && !had_cache {
            ctx.cache
                .put_pipeline(key, pipeline.clone(), Some(Vec::new()));
        }
        Vec::new()
    };
    events::pipeline_event(&view, &pipeline, &jobs, finished, &mut out.found);
    Ok(out)
}

/// An error on one MR leaves the rest of the scan to do. One that every call would get stops it.
fn is_soft(error: &client::Error) -> bool {
    matches!(
        error,
        client::Error::Status { .. } | client::Error::Decode { .. }
    )
}

fn short(text: String) -> String {
    if text.chars().count() <= MAX_MESSAGE {
        return text;
    }
    let mut cut: String = text.chars().take(MAX_MESSAGE - 1).collect();
    cut.push('…');
    cut
}
