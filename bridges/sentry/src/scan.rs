//! One scan of one scope over one window (SPEC §11).
//!
//! Sentry can't search issues by when they changed, and it has no feed of activity across
//! issues. A new event moves an issue's `lastSeen`, so a project scope finds its new, regressed
//! and escalating issues by that. Comments, assignments and resolutions move nothing, so the
//! `assigned` scope reads the activity of each issue assigned to the person.

use std::collections::HashSet;

use armageddon_bridge::sdk::Scanned;
use armageddon_proto::{ErrorCode, Window};

use crate::bridge::{ASSIGNED, PROJECT_PREFIX, Session};
use crate::client::{self, ACTIVITY_LIMIT, IssueSearch, Project};
use crate::events::{self, Found, IssueView, Origin};
use crate::model::Issue;

const MAX_MESSAGE: usize = 200;
const PROJECT_PAGES: u32 = 5;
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
    let mut run = Run {
        session,
        scope,
        window,
        found: Found::default(),
        missed: Vec::new(),
        read: HashSet::new(),
    };
    let done = if scope == ASSIGNED {
        run.assigned().await
    } else {
        let project = scope
            .strip_prefix(PROJECT_PREFIX)
            .and_then(|slug| session.projects.iter().find(|p| p.slug == slug));
        match project {
            Some(project) => run.project(project).await,
            None => {
                run.missed
                    .push(format!("{scope} is not a scope of this bridge"));
                Ok(())
            }
        }
    };
    ScanResult {
        found: run.found,
        missed: run.missed,
        stopped: done.err(),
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

impl Run<'_> {
    fn org(&self) -> &str {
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
        };
        let seen = session.sentry.issues(self.org(), &search).await?;
        if !seen.complete {
            self.missed.push(format!(
                "more than {} issues of {} had events in the window",
                seen.items.len(),
                project.slug
            ));
        }
        for issue in &seen.items {
            self.issue(issue, needs_activity(issue)).await?;
        }
        Ok(())
    }

    async fn assigned(&mut self) -> Result<(), client::Error> {
        let session = self.session;
        let lists = [
            ("is:unresolved", RETENTION, ASSIGNED_OPEN, "open"),
            (
                "is:resolved",
                RESOLVED_PERIOD,
                ASSIGNED_RESOLVED,
                "resolved",
            ),
        ];
        for (status, period, limit, what) in lists {
            let search = IssueSearch {
                query: format!("{ASSIGNED_QUERY} {status}"),
                sort: "date",
                stats_period: period,
                projects: OWN_PROJECTS,
                environments: &[],
                per_page: limit,
                max_pages: 1,
            };
            let issues = session.sentry.issues(self.org(), &search).await?;
            if !issues.complete {
                self.missed.push(format!(
                    "more than {limit} {what} issues are assigned to you: read the {limit} seen last"
                ));
            }
            for issue in &issues.items {
                self.issue(issue, true).await?;
            }
        }
        Ok(())
    }

    async fn issue(&mut self, issue: &Issue, with_activity: bool) -> Result<(), client::Error> {
        if !self.read.insert(issue.id.clone()) {
            return Ok(());
        }
        let session = self.session;
        let view = IssueView::new(issue, &session.me, Origin::Scope(self.scope));
        events::first_seen_event(&view, Some(self.window), &mut self.found);
        if !with_activity {
            return Ok(());
        }
        let activities = match session.sentry.activities(self.org(), &issue.id).await {
            Ok(activities) => activities,
            Err(e) => return self.soft(e, &issue.short_id),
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
        events::activity_events(&view, &activities, self.window, &mut self.found);
        Ok(())
    }

    /// An error on one issue leaves the rest of the scan to do. One that every call would get
    /// stops it.
    fn soft(&mut self, error: client::Error, what: &str) -> Result<(), client::Error> {
        match error {
            client::Error::Status { .. } | client::Error::Decode { .. } => {
                self.missed.push(format!("{what}: {error}"));
                Ok(())
            }
            other => Err(other),
        }
    }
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
