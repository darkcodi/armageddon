//! One scan of one scope over one window (SPEC §11).
//!
//! Sentry can't search issues by when they changed, and it has no feed of activity across
//! issues. A new event moves an issue's `lastSeen`, so a project scope finds its new, regressed
//! and escalating issues by that. Comments, assignments and resolutions move nothing, so the
//! `assigned` scope reads the activity of each issue assigned to the person.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use armageddon_bridge::sdk::Scanned;
use armageddon_proto::{ErrorCode, Window};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use crate::bridge::{ASSIGNED, PROJECT_PREFIX, Session};
use crate::client::{self, ACTIVITY_LIMIT, IssueSearch, Project, Sentry};
use crate::events::{self, Found, IssueView, Origin};
use crate::model::{Activity, Issue};

mod past;

pub use past::{Limits, Memory, PastResult, history};

const MAX_MESSAGE: usize = 200;
const PROJECT_PAGES: u32 = 5;
const CONCURRENCY: usize = 8;
/// The open issues assigned to the person whose activity a scan reads, the latest seen first.
pub const ASSIGNED_OPEN: usize = 50;
/// The resolved ones, so a resolution in the window is seen.
pub const ASSIGNED_RESOLVED: usize = 20;
/// Sentry keeps 90 days of events.
pub const RETENTION: &str = "90d";
/// A resolved issue drops out of the `assigned` scope this long after its last event.
const RESOLVED_PERIOD: &str = "14d";
pub const ASSIGNED_QUERY: &str = "assigned:[me,my_teams]";
/// No project means the person's own. Sentry assigns an issue only to its project's members.
pub const OWN_PROJECTS: &[String] = &[];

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

pub async fn scan(session: &Session, scope: &str, window: Window) -> ScanResult {
    let mut run = Run::new(session, scope, window);
    let done = match Watch::of(session, scope) {
        Some(Watch::Assigned) => run.assigned().await,
        Some(Watch::Project(project)) => run.project(project).await,
        None => {
            run.missed
                .push(format!("{scope} is not a scope of this bridge"));
            Ok(())
        }
    };
    run.result(done.err())
}

#[derive(Clone, Copy)]
enum Watch<'a> {
    Assigned,
    Project(&'a Project),
}

impl<'a> Watch<'a> {
    fn of(session: &'a Session, scope: &str) -> Option<Self> {
        if scope == ASSIGNED {
            return Some(Self::Assigned);
        }
        let slug = scope.strip_prefix(PROJECT_PREFIX)?;
        let project = session.projects.iter().find(|p| p.slug == slug)?;
        Some(Self::Project(project))
    }
}

struct Run<'a> {
    session: &'a Session,
    scope: &'a str,
    window: Window,
    found: Found,
    missed: Vec<String>,
    /// The issues already read, as two lists can give the same one.
    read: HashSet<String>,
}

impl<'a> Run<'a> {
    fn new(session: &'a Session, scope: &'a str, window: Window) -> Self {
        Self {
            session,
            scope,
            window,
            found: Found::default(),
            missed: Vec::new(),
            read: HashSet::new(),
        }
    }

    fn result(self, stopped: Option<client::Error>) -> ScanResult {
        ScanResult {
            found: self.found,
            missed: self.missed,
            stopped,
        }
    }

    fn org(&self) -> &'a str {
        &self.session.organization.slug
    }

    async fn project(&mut self, project: &Project) -> Result<(), client::Error> {
        let session = self.session;
        let ids = [project.id.clone()];
        let search = IssueSearch {
            query: format!("lastSeen:>={}", events::search_time(self.window.from())),
            // By first event, which never changes, so a new event during paging skips nothing.
            sort: "new",
            stats_period: RETENTION,
            projects: &ids,
            environments: &session.config.environments,
            per_page: 100,
            max_pages: PROJECT_PAGES,
            until: None,
        };
        let seen = session.sentry.issues(self.org(), &search).await?;
        if !seen.complete {
            self.missed.push(format!(
                "more than {} issues of {} had events in the window",
                seen.items.len(),
                project.slug
            ));
        }
        let mut issues = Vec::new();
        for issue in seen.items {
            if self.read.insert(issue.id.clone()) {
                let with_activity = needs_activity(&issue);
                issues.push((issue, with_activity));
            }
        }
        self.process_issues(&issues).await
    }

    async fn assigned(&mut self) -> Result<(), client::Error> {
        let session = self.session;
        let open_search = IssueSearch {
            query: format!("{ASSIGNED_QUERY} is:unresolved"),
            sort: "date",
            stats_period: RETENTION,
            projects: OWN_PROJECTS,
            environments: &[],
            per_page: ASSIGNED_OPEN,
            max_pages: 1,
            until: None,
        };
        let resolved_search = IssueSearch {
            query: format!("{ASSIGNED_QUERY} is:resolved"),
            sort: "date",
            stats_period: RESOLVED_PERIOD,
            projects: OWN_PROJECTS,
            environments: &[],
            per_page: ASSIGNED_RESOLVED,
            max_pages: 1,
            until: None,
        };
        let (open, resolved) = tokio::join!(
            session.sentry.issues(self.org(), &open_search),
            session.sentry.issues(self.org(), &resolved_search),
        );
        let (open, resolved) = match (open, resolved) {
            (Ok(open), Ok(resolved)) => (open, resolved),
            (Err(e), Ok(_)) | (Ok(_), Err(e)) => return Err(e),
            (Err(e1), Err(e2)) => {
                return Err(if is_soft(&e1) && !is_soft(&e2) {
                    e2
                } else {
                    e1
                });
            }
        };
        if !open.complete {
            self.missed.push(format!(
                "more than {ASSIGNED_OPEN} open issues are assigned to you: read the {ASSIGNED_OPEN} seen last"
            ));
        }
        if !resolved.complete {
            self.missed.push(format!(
                "more than {ASSIGNED_RESOLVED} resolved issues are assigned to you: read the {ASSIGNED_RESOLVED} seen last"
            ));
        }
        let mut issues = Vec::new();
        for issue in open.items.into_iter().chain(resolved.items) {
            if self.read.insert(issue.id.clone()) {
                issues.push((issue, true));
            }
        }
        self.process_issues(&issues).await
    }

    async fn process_issues(&mut self, issues: &[(Issue, bool)]) -> Result<(), client::Error> {
        let asked: Vec<(usize, String)> = issues
            .iter()
            .enumerate()
            .filter(|(_, (_, with_activity))| *with_activity)
            .map(|(idx, (issue, _))| (idx, issue.id.clone()))
            .collect();
        let mut fetched: Vec<Option<Result<Vec<Activity>, client::Error>>> =
            (0..issues.len()).map(|_| None).collect();
        let keep = |idx: usize, result| {
            if let Some(slot) = fetched.get_mut(idx) {
                *slot = Some(result);
            }
        };
        let sentry = &self.session.sentry;
        let fatal = read_activities(sentry, self.org(), asked, CONCURRENCY, None, keep).await;

        // Emit events in deterministic issue order, preserving anything already collected before a
        // fatal error.
        for ((issue, with_activity), result) in issues.iter().zip(fetched) {
            if !*with_activity {
                self.tell(issue, None);
                continue;
            }
            match result {
                Some(Ok(activities)) => self.tell(issue, Some(&activities)),
                Some(Err(e)) => {
                    self.tell(issue, None);
                    self.missed.push(format!("{}: {e}", issue.short_id));
                }
                None => {}
            }
        }
        fatal.map_or(Ok(()), Err)
    }

    /// The events of one issue in the window, with what its activity says if that was read.
    fn tell(&mut self, issue: &Issue, activities: Option<&[Activity]>) {
        let view = IssueView::new(issue, &self.session.me, Origin::Scope(self.scope));
        events::first_seen_event(&view, Some(self.window), &mut self.found);
        let Some(activities) = activities else {
            return;
        };
        // Sentry gives only the newest ones: an oldest one in the window may hide older ones.
        let oldest = activities
            .last()
            .and_then(|a| events::time(&a.date_created));
        if activities.len() >= ACTIVITY_LIMIT && oldest.is_some_and(|t| t >= self.window.from()) {
            self.missed.push(format!(
                "{} has more activity in the window than Sentry gives",
                issue.short_id
            ));
        }
        events::activity_events(&view, activities, self.window, &mut self.found);
    }
}

/// Reads the activity of issues, `most` at a time, and gives each answer to `keep` with the number
/// that came with the issue. None is begun after `until`. An error that every call would get
/// stops it, and is returned.
async fn read_activities(
    sentry: &Sentry,
    org: &str,
    issues: Vec<(usize, String)>,
    most: usize,
    until: Option<Instant>,
    mut keep: impl FnMut(usize, Result<Vec<Activity>, client::Error>),
) -> Option<client::Error> {
    let sem = Arc::new(Semaphore::new(most));
    let stop = Arc::new(AtomicBool::new(false));
    let org: Arc<str> = Arc::from(org);
    let mut join_set = JoinSet::new();

    for (idx, issue_id) in issues {
        let sem = sem.clone();
        let stop = stop.clone();
        let sentry = sentry.clone();
        let org = org.clone();
        join_set.spawn(async move {
            let Ok(_permit) = sem.acquire_owned().await else {
                return None;
            };
            let late = until.is_some_and(|until| Instant::now() >= until);
            if late || stop.load(Ordering::Acquire) {
                return None;
            }
            let result = sentry.activities(&org, &issue_id).await;
            Some((idx, result))
        });
    }

    while let Some(joined) = join_set.join_next().await {
        let fatal = match joined {
            Ok(Some((idx, result))) => match result {
                Err(e) if !is_soft(&e) => e,
                result => {
                    keep(idx, result);
                    continue;
                }
            },
            Ok(None) => continue,
            Err(e) if e.is_cancelled() => continue,
            Err(e) => client::Error::Network(format!("activity fetch failed: {e}")),
        };
        stop.store(true, Ordering::Release);
        join_set.abort_all();
        return Some(fatal);
    }
    None
}

/// An error on one issue leaves the rest of the scan to do. One that every call would get
/// stops it.
fn is_soft(error: &client::Error) -> bool {
    matches!(
        error,
        client::Error::Status { .. } | client::Error::Decode { .. }
    )
}

/// Whether a project issue with events in the window may hold an activity that is an event.
/// A new issue is one by itself, and an ongoing one has nothing to say.
fn needs_activity(issue: &Issue) -> bool {
    issue.status != "unresolved"
        || matches!(issue.substatus.as_deref(), Some("regressed" | "escalating"))
}

fn short(text: String) -> String {
    if text.chars().count() <= MAX_MESSAGE {
        return text;
    }
    let mut cut: String = text.chars().take(MAX_MESSAGE - 1).collect();
    cut.push('…');
    cut
}
