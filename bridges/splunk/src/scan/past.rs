//! One past window of one scope, for an import (SPEC §11.5).
//!
//! A search costs Splunk as much as it reads. So a window is cut into hours, the longest that a
//! live scan searches at once when it catches up, and they are searched one after the other, the
//! newest first. Each runs over exactly its hour, so all of them together find what live scans
//! would have found.

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use armageddon_bridge::sdk::{Past, Scanned};
use armageddon_proto::{ErrorCode, ErrorDetail, Event, Timestamp, Window};

use super::{Lines, ScanResult, Watch, scan};
use crate::bridge::Session;
use crate::client;
use crate::{alerts, counts};

const HOUR: Duration = Duration::from_secs(60 * 60);

/// How much an import may take.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// How many lines one window holds. `max_lines` is made for a window of minutes.
    pub lines: usize,
    /// How many events an import brings of one query. A noisy one has millions of lines.
    pub events: usize,
    /// No search starts after this. One takes up to two minutes, and the SDK ends the scan
    /// after ten.
    pub time: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            lines: 1000,
            events: 10_000,
            time: Duration::from_secs(450),
        }
    }
}

/// What was read of a past window.
#[derive(Debug, Default)]
pub struct PastResult {
    pub read: ScanResult,
    /// Where what Splunk still lists begins, if that is after the window's start.
    pub since: Option<Timestamp>,
    /// How many events of this query are here, if that is all that an import brings. Nothing was
    /// read then.
    pub full: Option<usize>,
}

impl PastResult {
    /// The truth about the window. The error says whether to wait, to ask for less or to give up
    /// (SPEC §11.5).
    pub fn into_past(self) -> Past {
        if let Some(count) = self.full {
            let why = format!("{count} events are here. Try again for older ones");
            let error = ErrorDetail::new(ErrorCode::UpstreamError, why);
            return Scanned::Failed(error.with_retryable(false)).into();
        }
        let (mut code, mut hopeless) = (None, false);
        match &self.read.stopped {
            Some(
                client::Error::Network(_)
                | client::Error::Status {
                    status: 502..=504, ..
                },
            ) => code = Some(ErrorCode::Unavailable),
            Some(client::Error::Rejected(why)) if is_busy(why) => {
                code = Some(ErrorCode::Unavailable);
            }
            // Each search is over an hour or less, and only this one can be too much for Splunk.
            Some(client::Error::Timeout(_)) => code = Some(ErrorCode::Expired),
            // The search is the same for every window.
            Some(client::Error::Rejected(_)) => hopeless = true,
            _ => {}
        }
        let mut scanned = self.read.into_scanned();
        if let Scanned::Partial(_, error) | Scanned::Failed(error) = &mut scanned {
            error.code = code.unwrap_or(error.code.clone());
            error.retryable = hopeless.then_some(false);
        }
        let past = Past::from(scanned);
        match self.since {
            Some(since) => past.since(since, "Splunk keeps fired alerts for a day"),
            None => past,
        }
    }
}

/// Whether Splunk refused a search for how many others there are.
fn is_busy(why: &str) -> bool {
    let why = why.to_ascii_lowercase();
    ["quota", "concurren", "maximum number"]
        .iter()
        .any(|part| why.contains(part))
}

/// What imports have read since the bridge was configured.
#[derive(Default)]
pub struct Memory {
    alerts: alerts::FiredCache,
    /// By scope, the ids of its events. One that comes again counts once.
    events: Mutex<HashMap<String, HashSet<u64>>>,
}

impl Memory {
    /// How many events of the scope are here if those are enough. The daemon stops asking then,
    /// so the next request is one that the person wants, and the count starts anew.
    fn full(&self, scope: &str, most: usize) -> Option<usize> {
        let mut known = self.events.lock().unwrap_or_else(PoisonError::into_inner);
        let count = known.get(scope).map_or(0, HashSet::len);
        if count < most {
            return None;
        }
        known.remove(scope);
        Some(count)
    }

    fn count(&self, scope: &str, events: &[Event]) {
        let mut known = self.events.lock().unwrap_or_else(PoisonError::into_inner);
        let known = known.entry(scope.to_owned()).or_default();
        known.extend(events.iter().map(|event| {
            let mut hasher = DefaultHasher::new();
            event.id.as_str().hash(&mut hasher);
            hasher.finish()
        }));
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
    let splunk = session.splunk.patient();
    let query = match Watch::of(session, scope) {
        Some(Watch::Query(query)) => query,
        Some(Watch::Owner(owner)) => {
            let cache = &memory.alerts;
            let (read, since) =
                alerts::history(session, &splunk, cache, scope, owner, window, now).await;
            return PastResult {
                read,
                since,
                full: None,
            };
        }
        None => {
            return PastResult {
                read: scan(session, scope, window, now).await,
                ..PastResult::default()
            };
        }
    };
    if let Some(count) = memory.full(scope, limits.events) {
        return PastResult {
            full: Some(count),
            ..PastResult::default()
        };
    }
    let lines = Lines {
        session,
        splunk: &splunk,
        scope,
        query,
        most: limits.lines,
    };
    let started = Instant::now();
    let mut read = ScanResult::default();
    for (done, hour) in hours(window).into_iter().enumerate() {
        if done > 0 && started.elapsed() >= limits.time {
            let missed = "its searches take too long for one window".to_owned();
            read.missed.push(missed);
            break;
        }
        let more = match query.count {
            None => !lines.read(hour, &mut read).await,
            Some(count) => {
                let hour = counts::scan(session, &splunk, scope, query, count, hour).await;
                read.found.events.extend(hour.found.events);
                read.found.problems.extend(hour.found.problems);
                read.missed.extend(hour.missed);
                read.stopped = hour.stopped;
                false
            }
        };
        if more || read.stopped.is_some() {
            break;
        }
    }
    // The same warning can come with every hour.
    let mut seen = HashSet::new();
    read.missed.retain(|missed| seen.insert(missed.clone()));
    memory.count(scope, &read.found.events);
    PastResult {
        read,
        ..PastResult::default()
    }
}

/// The window in hours, the newest first. The oldest one can be shorter.
fn hours(window: Window) -> Vec<Window> {
    let mut hours = Vec::new();
    let mut to = window.to();
    while to > window.from() {
        let from = to.as_jiff().checked_sub(HOUR).map(Timestamp::from);
        let from = from.map_or(window.from(), |from| from.max(window.from()));
        hours.extend(Window::new(from, to));
        to = from;
    }
    hours
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_busy_splunk_is_no_reason_to_give_up() {
        assert!(is_busy(
            "Search not executed: The maximum number of concurrent historical searches has been reached."
        ));
        assert!(!is_busy(
            "Error in 'rex' command: Regex: missing closing parenthesis."
        ));
    }

    #[test]
    fn a_search_that_takes_too_long_asks_for_a_shorter_window() {
        let read = ScanResult {
            stopped: Some(client::Error::Timeout(Duration::from_secs(120))),
            ..ScanResult::default()
        };
        let past = PastResult {
            read,
            ..PastResult::default()
        };
        let Scanned::Failed(error) = past.into_past().scanned else {
            panic!("it has read something");
        };
        assert_eq!(error.code, ErrorCode::Expired);
        assert_eq!(error.message, "Splunk didn't answer within 120 seconds");
    }

    #[test]
    fn the_hours_of_a_window_are_all_of_it() {
        let window = |from: &str, to: &str| {
            let at = |time: &str| Timestamp::parse(&format!("2026-12-01T{time}Z")).unwrap();
            Window::new(at(from), at(to)).unwrap()
        };
        assert_eq!(
            hours(window("09:30:00", "11:45:00")),
            [
                window("10:45:00", "11:45:00"),
                window("09:45:00", "10:45:00"),
                window("09:30:00", "09:45:00"),
            ]
        );
    }
}
