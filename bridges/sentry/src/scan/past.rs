//! One past window of one scope, for an import (SPEC §11.5).
//!
//! Sentry gives an issue as it is now, and finds it by its last event. So the issues of an old
//! window are all that had events since it began, and whether one was resolved or came back in
//! it, only its activity tells. An import reads that of every issue that can have any. What had
//! happened by then never changes, so the next window doesn't read it again.
//!
//! The `assigned` scope is, as in a live scan, what is assigned to the person now: all that
//! happened to it in the window, also before it was theirs.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use armageddon_bridge::sdk::{Past, Scanned};
use armageddon_proto::{ErrorCode, Timestamp, Window};

use super::{
    ASSIGNED_QUERY, OWN_PROJECTS, RETENTION, Run, ScanResult, Watch, read_activities, scan,
};
use crate::bridge::Session;
use crate::client::{self, IssueSearch, Paged, Sentry};
use crate::events::search_time;
use crate::model::{Activity, Issue};

/// What [`RETENTION`] says, as a time.
const KEPT: Duration = Duration::from_secs(90 * 24 * 60 * 60);
/// Fewer than a live scan has, which can run beside it.
const CONCURRENCY: usize = 4;
/// More than this isn't remembered, and is read again for the next window.
const MOST_REMEMBERED: usize = 50_000;

/// How much one past window may take.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Of 100 issues each.
    pub pages: u32,
    /// No call starts after this. One takes up to a minute, and the SDK ends the scan after ten.
    pub time: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            pages: 50,
            time: Duration::from_secs(480),
        }
    }
}

/// What was read of a past window.
#[derive(Debug)]
pub struct PastResult {
    pub read: ScanResult,
    /// Sentry didn't answer, or was too busy to: a shorter window is no help.
    pub away: bool,
    /// Where what Sentry keeps begins, if that is after the window's start.
    pub since: Option<Timestamp>,
}

impl PastResult {
    /// The truth about the window. The code says whether a shorter one can help (SPEC §11.5).
    pub fn into_past(self) -> Past {
        let mut scanned = self.read.into_scanned();
        if self.away
            && let Scanned::Partial(_, error) | Scanned::Failed(error) = &mut scanned
        {
            error.code = ErrorCode::Unavailable;
        }
        let past = Past::from(scanned);
        match self.since {
            Some(since) => past.since(since, "Sentry keeps 90 days"),
            None => past,
        }
    }
}

/// The activity of the issues that an import has read, for its next windows.
#[derive(Debug, Default)]
pub struct Memory(Mutex<Known>);

#[derive(Debug, Default)]
struct Known {
    /// By issue, with the time that it was read: everything before that is in it.
    issues: HashMap<String, (Timestamp, Arc<Vec<Activity>>)>,
    activities: usize,
}

impl Memory {
    fn get(&self, issue: &str, window: Window) -> Option<Arc<Vec<Activity>>> {
        let known = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let (at, activities) = known.issues.get(issue)?;
        (*at >= window.to()).then(|| activities.clone())
    }

    fn keep(&self, issue: &str, at: Timestamp, activities: &Arc<Vec<Activity>>) {
        let mut known = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if known.activities + activities.len() > MOST_REMEMBERED {
            return;
        }
        known.activities += activities.len();
        let entry = (at, activities.clone());
        if let Some((_, old)) = known.issues.insert(issue.to_owned(), entry) {
            known.activities -= old.len();
        }
    }
}

pub async fn history(
    session: &Session,
    memory: &Memory,
    scope: &str,
    window: Window,
    now: Timestamp,
    limits: Limits,
) -> PastResult {
    let Some(watch) = Watch::of(session, scope) else {
        return PastResult {
            read: scan(session, scope, window).await,
            away: false,
            since: None,
        };
    };
    let kept = now.as_jiff().checked_sub(KEPT).map(Timestamp::from);
    let since = kept.ok().filter(|kept| *kept > window.from());
    let from = since.unwrap_or(window.from());
    let Some(window) = Window::new(from, window.to())
        .ok()
        .filter(|window| window.from() < window.to())
    else {
        let read = Run::new(session, scope, window).result(None);
        return PastResult {
            read,
            away: false,
            since,
        };
    };
    let mut run = Run::new(session, scope, window);
    let done = run.read_past(watch, memory, now, limits).await;
    let away = done.as_ref().map_or_else(is_away, |away| *away);
    PastResult {
        read: run.result(done.err()),
        away,
        since,
    }
}

fn is_away(error: &client::Error) -> bool {
    matches!(
        error,
        client::Error::Network(_)
            | client::Error::Status {
                status: 502..=504,
                ..
            }
    )
}

impl Run<'_> {
    /// Whether Sentry was away for some of it.
    async fn read_past(
        &mut self,
        watch: Watch<'_>,
        memory: &Memory,
        now: Timestamp,
        limits: Limits,
    ) -> Result<bool, client::Error> {
        let until = Instant::now() + limits.time;
        let sentry = self.session.sentry.patient();
        let listed = self.issues(&sentry, watch, limits.pages, until).await?;
        if !listed.complete {
            let since = self.window.from().as_jiff().strftime("%b %-d");
            let what = match watch {
                Watch::Assigned => "are assigned to you".to_owned(),
                Watch::Project(project) => format!("of {} had events since {since}", project.slug),
            };
            let count = listed.items.len();
            self.missed.push(format!("more than {count} issues {what}"));
        }
        let mut issues = listed.items;
        issues.retain(|issue| self.read.insert(issue.id.clone()));

        let mut activities: Vec<Option<Arc<Vec<Activity>>>> = issues
            .iter()
            .map(|issue| memory.get(&issue.id, self.window))
            .collect();
        let asked = issues.iter().zip(&activities).enumerate();
        let asked = asked.filter(|(_, (issue, known))| known.is_none() && can_tell(issue));
        let asked: Vec<(usize, String)> =
            asked.map(|(i, (issue, _))| (i, issue.id.clone())).collect();
        let mut left = asked.len();
        let (mut missed, mut away) = (Vec::new(), false);
        let keep = |i: usize, result| {
            left -= 1;
            let (Some(issue), Some(slot)) = (issues.get(i), activities.get_mut(i)) else {
                return;
            };
            match result {
                Ok(read) => {
                    let read = Arc::new(read);
                    memory.keep(&issue.id, now, &read);
                    *slot = Some(read);
                }
                Err(e) => {
                    away |= is_away(&e);
                    missed.push(format!("{}: {e}", issue.short_id));
                }
            }
        };
        let stopped =
            read_activities(&sentry, self.org(), asked, CONCURRENCY, Some(until), keep).await;
        for (issue, activities) in issues.iter().zip(&activities) {
            self.tell(issue, activities.as_deref().map(Vec::as_slice));
        }
        missed.sort();
        self.missed.extend(missed);
        if left > 0 {
            self.missed
                .push(format!("the activity of {left} issues is still to be read"));
        }
        stopped.map_or(Ok(away), Err)
    }

    /// The issues that something can have happened to in the window. The latest new one is first.
    async fn issues(
        &self,
        sentry: &Sentry,
        watch: Watch<'_>,
        max_pages: u32,
        until: Instant,
    ) -> Result<Paged<Issue>, client::Error> {
        // Whole seconds, and all of the last one.
        let end = self.window.to().as_jiff();
        let end = end.checked_add(Duration::from_nanos(999_999_999));
        let end = search_time(end.map_or(self.window.to(), Timestamp::from));
        let before = format!("firstSeen:<{end}");
        let ids: Vec<String>;
        let (query, projects, environments) = match watch {
            // What a person does to an issue doesn't move its last event.
            Watch::Assigned => (format!("{ASSIGNED_QUERY} {before}"), OWN_PROJECTS, &[][..]),
            Watch::Project(project) => {
                ids = vec![project.id.clone()];
                let since = search_time(self.window.from());
                (
                    format!("lastSeen:>={since} {before}"),
                    ids.as_slice(),
                    self.session.config.environments.as_slice(),
                )
            }
        };
        let search = IssueSearch {
            query,
            // By first event, which never changes, so a new event during paging skips nothing.
            sort: "new",
            stats_period: RETENTION,
            projects,
            environments,
            per_page: 100,
            max_pages,
            until: Some(until),
        };
        sentry.issues(self.org(), &search).await
    }
}

/// Whether an issue can have more to tell than its first event. One that is still new was never
/// resolved, so it never came back either.
fn can_tell(issue: &Issue) -> bool {
    issue.status != "unresolved"
        || issue.substatus.as_deref() != Some("new")
        || issue.assigned_to.is_some()
        || issue.num_comments != Some(0)
}
