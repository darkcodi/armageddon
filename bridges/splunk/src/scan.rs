//! One scan of one scope over one window (SPEC §11): a watched query's lines or counts, or an
//! owner's fired alerts.
//!
//! A query for lines runs over exactly the window, by the lines' own time. Splunk may index a
//! line a little late: the SDK starts each window a while before the last one ended, for that.

use armageddon_bridge::sdk::Scanned;
use armageddon_proto::{ErrorCode, Timestamp, Window};

use crate::bridge::{OWNER_PREFIX, QUERY_PREFIX, Session};
use crate::client::{self, LINE_FIELDS, Search, Splunk};
use crate::events::{self, Found, NotLine, Origin, Subject};
use crate::settings::Query;
use crate::{alerts, counts};

mod past;

pub use past::{Limits, Memory, PastResult, history};

const MAX_MESSAGE: usize = 200;

/// What a scan found, what it could not read, and the error that stopped it, if one did.
#[derive(Debug, Default)]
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

pub async fn scan(session: &Session, scope: &str, window: Window, now: Timestamp) -> ScanResult {
    match Watch::of(session, scope) {
        Some(Watch::Owner(owner)) => alerts::scan(session, scope, owner, window, now).await,
        Some(Watch::Query(query)) => {
            let splunk = &session.splunk;
            if let Some(count) = query.count {
                return counts::scan(session, splunk, scope, query, count, window).await;
            }
            let lines = Lines {
                session,
                splunk,
                scope,
                query,
                most: usize::try_from(query.max_lines).unwrap_or(usize::MAX),
            };
            let mut result = ScanResult::default();
            lines.read(window, &mut result).await;
            result
        }
        None => {
            let mut result = ScanResult::default();
            let missed = format!("{scope} is not a scope of this bridge");
            result.missed.push(missed);
            result
        }
    }
}

#[derive(Clone, Copy)]
enum Watch<'a> {
    Owner(&'a str),
    Query(&'a Query),
}

impl<'a> Watch<'a> {
    fn of(session: &'a Session, scope: &str) -> Option<Self> {
        let config = &session.config;
        let owner = scope
            .strip_prefix(OWNER_PREFIX)
            .and_then(|name| config.owners.iter().find(|o| *o == name));
        if let Some(owner) = owner {
            return Some(Self::Owner(owner));
        }
        let name = scope.strip_prefix(QUERY_PREFIX)?;
        let query = config.queries.iter().find(|q| q.name == name)?;
        Some(Self::Query(query))
    }
}

/// The lines that a watched query finds.
struct Lines<'a> {
    session: &'a Session,
    splunk: &'a Splunk,
    scope: &'a str,
    query: &'a Query,
    /// How many one result holds.
    most: usize,
}

impl Lines<'_> {
    /// Adds the newest lines of the window to the result, as many as it still holds. False if
    /// there are more. An error is in the result too.
    async fn read(&self, window: Window, result: &mut ScanResult) -> bool {
        let max = self.most.saturating_sub(result.found.events.len());
        let search = Search {
            spl: &self.query.spl,
            earliest: window.from(),
            latest: window.to(),
            // One more than reported tells whether there were more.
            count: max.saturating_add(1),
            fields: &LINE_FIELDS,
        };
        let results = match self.splunk.search(&search).await {
            Ok(results) => results,
            Err(e) => {
                result.stopped = Some(e);
                return true;
            }
        };
        for message in results.messages.iter().filter(|m| m.is_problem()) {
            result
                .missed
                .push(format!("Splunk says: {}", message.text.trim()));
        }
        let more = results.results.len() > max;
        if more {
            let most = self.most;
            result
                .missed
                .push(format!("more than {most} lines in the window"));
        }
        let web = events::web_base(&self.session.config.base_url);
        let mut tables = 0;
        for row in results.results.iter().take(max) {
            let subject = Subject::Query(&self.query.name);
            let origin = Origin::Scope(self.scope);
            match events::line_event(&self.query.spl, subject, row, origin, &web) {
                Ok(event) => result.found.events.push(event),
                Err(NotLine::Table) => tables += 1,
                Err(NotLine::Bad(why)) => result.found.problems.push(why),
            }
        }
        if tables > 0 {
            result.missed.push(format!(
                "{tables} rows are not log lines: a watched query must not make a table"
            ));
        }
        !more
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
