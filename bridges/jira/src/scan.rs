//! One scan of one scope over one window (SPEC §11).
//!
//! Every edit and comment bumps an issue's `updated`, so the issues updated at or after the
//! window's start hold every event in the window. JQL reads absolute times in the person's
//! own time zone, so the search goes back a number of minutes from now instead.

use armageddon_bridge::sdk::Scanned;
use armageddon_proto::{ErrorCode, Timestamp, Window};

use crate::bridge::{ASSIGNED, PROJECT_PREFIX, Session, WATCHING};
use crate::client;
use crate::events::{self, Found, IssueView, Origin};
use crate::model::{self, Issue};
use crate::settings;

/// The fields events read: never all of them, as a site can have hundreds.
pub const FIELDS: &str = "summary,status,priority,issuetype,assignee,reporter,creator,project,\
                          parent,labels,duedate,created,updated,description";

const MAX_MESSAGE: usize = 200;
/// For the clocks of this machine and of Jira, and for Jira's search index.
const MARGIN_MINUTES: i64 = 2;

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

pub async fn scan(session: &Session, scope: &str, window: Window, now: Timestamp) -> ScanResult {
    let Some(filter) = scope_jql(scope) else {
        return ScanResult {
            found: Found::default(),
            missed: vec![format!("{scope} is not a scope of this bridge")],
            stopped: None,
        };
    };
    let back = minutes_back(window.from(), now);
    let jql = format!("{filter} AND updated >= -{back}m ORDER BY created ASC, key ASC");
    let mut run = Run {
        session,
        scope,
        window,
        found: Found::default(),
        missed: Vec::new(),
    };
    let stopped = run.issues(&jql).await.err();
    ScanResult {
        found: run.found,
        missed: run.missed,
        stopped,
    }
}

struct Run<'a> {
    session: &'a Session,
    scope: &'a str,
    window: Window,
    found: Found,
    missed: Vec<String>,
}

impl Run<'_> {
    async fn issues(&mut self, jql: &str) -> Result<(), client::Error> {
        let changed = self.session.jira.search(jql, FIELDS).await?;
        if !changed.complete {
            self.missed.push(format!(
                "more than {} issues changed in the window",
                changed.items.len()
            ));
        }
        for issue in &changed.items {
            self.issue(issue).await?;
        }
        Ok(())
    }

    async fn issue(&mut self, issue: &Issue) -> Result<(), client::Error> {
        if !model::is_issue_key(&issue.key) {
            self.missed.push(format!(
                "Jira gave an issue key the bridge can't use: {}",
                issue.key
            ));
            return Ok(());
        }
        let session = self.session;
        let (jira, key, from) = (&session.jira, issue.key.as_str(), self.window.from());
        let view = IssueView::new(
            issue,
            &session.config.site,
            &session.me,
            Origin::Scope(self.scope),
        );
        events::created_event(&view, self.window, &mut self.found);
        match jira.changelog_since(key, from).await {
            Ok(histories) => {
                if !histories.complete {
                    self.missed
                        .push(format!("{key} has too many edits to read"));
                }
                let found = &mut self.found;
                events::history_events(&view, &histories.items, self.window, found);
                events::created_assignment(&view, &histories.items, self.window, found);
            }
            Err(e) => self.soft(e, key)?,
        }
        match jira.comments_since(key, from).await {
            Ok(comments) => {
                if !comments.complete {
                    self.missed
                        .push(format!("{key} has too many comments to read"));
                }
                events::comment_events(&view, &comments.items, self.window, &mut self.found);
            }
            Err(e) => self.soft(e, key)?,
        }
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
}
