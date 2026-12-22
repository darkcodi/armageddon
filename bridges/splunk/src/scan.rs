//! One scan of one scope over one window (SPEC §11): a watched query's lines or counts, or an
//! owner's fired alerts.
//!
//! A query for lines runs over exactly the window, by the lines' own time. Splunk may index a
//! line a little late: the SDK starts each window a while before the last one ended, for that.

use armageddon_bridge::sdk::Scanned;
use armageddon_proto::{ErrorCode, Timestamp, Window};

use crate::bridge::{OWNER_PREFIX, QUERY_PREFIX, Session};
use crate::client::{self, LINE_FIELDS, Search};
use crate::events::{self, Found, NotLine, Origin, Subject};
use crate::settings::Query;
use crate::{alerts, counts};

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
    let config = &session.config;
    if let Some(owner) = scope
        .strip_prefix(OWNER_PREFIX)
        .and_then(|name| config.owners.iter().find(|o| *o == name))
    {
        return alerts::scan(session, scope, owner, window, now).await;
    }
    let query = scope
        .strip_prefix(QUERY_PREFIX)
        .and_then(|name| config.queries.iter().find(|q| q.name == name));
    match query {
        Some(query) => match query.count {
            Some(count) => counts::scan(session, scope, query, count, window).await,
            None => lines(session, scope, query, window).await,
        },
        None => {
            let mut result = ScanResult::default();
            let missed = format!("{scope} is not a scope of this bridge");
            result.missed.push(missed);
            result
        }
    }
}

async fn lines(session: &Session, scope: &str, query: &Query, window: Window) -> ScanResult {
    let mut result = ScanResult::default();
    let max = usize::try_from(query.max_lines).unwrap_or(usize::MAX);
    let search = Search {
        spl: &query.spl,
        earliest: window.from(),
        latest: window.to(),
        // One more than reported tells whether there were more.
        count: max.saturating_add(1),
        fields: &LINE_FIELDS,
    };
    let results = match session.splunk.search(&search).await {
        Ok(results) => results,
        Err(e) => {
            result.stopped = Some(e);
            return result;
        }
    };
    for message in results.messages.iter().filter(|m| m.is_problem()) {
        result
            .missed
            .push(format!("Splunk says: {}", message.text.trim()));
    }
    if results.results.len() > max {
        result
            .missed
            .push(format!("more than {max} lines in the window"));
    }
    let web = events::web_base(&session.config.base_url);
    let mut tables = 0;
    for row in results.results.iter().take(max) {
        let subject = Subject::Query(&query.name);
        match events::line_event(&query.spl, subject, row, Origin::Scope(scope), &web) {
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
    result
}

fn short(text: String) -> String {
    if text.chars().count() <= MAX_MESSAGE {
        return text;
    }
    let mut cut: String = text.chars().take(MAX_MESSAGE - 1).collect();
    cut.push('…');
    cut
}
