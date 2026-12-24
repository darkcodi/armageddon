//! One past window of one scope, for an import (SPEC §11.5).
//!
//! It makes the calls of a live scan, so it finds the same events, and there are only more of
//! them. The cursor of a page is known only after the page before it, and each run takes
//! seconds. So the window is cut into parts, whose first pages all go into the first run, and
//! from then on each run reads the next page of every part that has one.
//!
//! The person's account has one allowance at Slack, which the live scans need too. An import
//! lets them go first, and asks for less once Slack says that it is too much.

use std::time::Duration;

use armageddon_bridge::sdk::{Past, Scanned};
use armageddon_proto::{ErrorCode, Timestamp, Window};
use tokio::time::Instant;

use super::{Job, Run, ScanResult, Watch, unknown};
use crate::bridge::Session;
use crate::claude::{self, Call, MAX_CALLS, Reply, one_line};
use crate::messages::is_hidden;

const HOUR: Duration = Duration::from_secs(60 * 60);
const DAY: Duration = Duration::from_secs(24 * 60 * 60);
/// The longest part for each call. Those of a whole week, with the look for older messages, fit
/// into one run.
const DM_PART: Duration = HOUR.saturating_mul(8);
const REPLIES_PART: Duration = HOUR.saturating_mul(12);
const MENTIONS_PART: Duration = DAY;
/// A page of a channel's history has five times as many messages as one of a search.
const HISTORY_PART: Duration = DAY;
/// What a workspace on Slack's free plan shows. The search doesn't say what it leaves out, so
/// before that the bridge looks whether there is anything at all.
const SHOWN: Duration = DAY.saturating_mul(90);
/// How many runs of one window may go wrong, wholly or for some calls, before what they didn't
/// bring counts as missing.
const RETRIES: usize = 3;
const FEWEST_CALLS: usize = 3;

/// How much one past window may take.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub runs: usize,
    /// No run starts after this. One takes up to two minutes, and the SDK ends the scan after ten.
    pub time: Duration,
    /// The first wait when Slack asks for fewer requests. Each further one is longer.
    pub pause: Duration,
    /// How long each run waits for the live scans at work.
    pub give_way: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            runs: 100,
            time: Duration::from_secs(440),
            pause: Duration::from_secs(30),
            give_way: Duration::from_secs(20),
        }
    }
}

/// What was read of a past window.
#[derive(Debug)]
pub struct PastResult {
    pub read: ScanResult,
    /// Set when it is about Slack or the account, and a shorter window is no help.
    pub code: Option<ErrorCode>,
    /// Where what Slack shows begins, and why.
    pub since: Option<(Timestamp, &'static str)>,
}

impl PastResult {
    /// The truth about the window (SPEC §11.5).
    pub fn into_past(self) -> Past {
        let mut scanned = self.read.into_scanned();
        if let Some(code) = self.code
            && let Scanned::Partial(_, error) | Scanned::Failed(error) = &mut scanned
        {
            error.code = code;
        }
        let past = Past::from(scanned);
        match self.since {
            Some((at, why)) => past.since(at, why),
            None => past,
        }
    }
}

pub async fn history(
    session: &Session,
    scope: &str,
    window: Window,
    now: Timestamp,
    limits: Limits,
) -> PastResult {
    let Some(watch) = Watch::of(scope) else {
        return PastResult {
            read: unknown(scope),
            code: None,
            since: None,
        };
    };
    let mut run = Run::new(session, scope, watch, window);
    run.past = true;
    let shown = now.as_jiff().checked_sub(SHOWN).map(Timestamp::from);
    if shown.is_ok_and(|shown| window.from() < shown) {
        run.queue.push_back(Job::Older);
    }
    run.queue.extend(first_pages(watch, window));
    let ended = run.read_past(limits).await;
    let (older, hidden) = (run.older, run.hidden);
    let (code, stopped) = match ended {
        Ok(code) => (code, None),
        Err(error) => (code_of(&error), Some(error)),
    };
    let read = run.result(stopped);
    let since = (older == Some(false)).then(|| {
        let first = read
            .found
            .events
            .iter()
            .map(|event| event.occurred_at)
            .min();
        let why = if hidden {
            "Slack hides older messages on this workspace's plan"
        } else {
            "Slack shows nothing older"
        };
        (first.unwrap_or(window.to()), why)
    });
    PastResult { read, code, since }
}

fn code_of(error: &claude::Error) -> Option<ErrorCode> {
    match error {
        claude::Error::NotLoggedIn => Some(ErrorCode::Unauthorized),
        claude::Error::Exited(why) if is_limit(why) => Some(ErrorCode::RateLimited),
        claude::Error::Spawn(_) => Some(ErrorCode::Unavailable),
        error => error.needs_setup().then_some(ErrorCode::Unavailable),
    }
}

/// The first page of each part.
fn first_pages(watch: Watch<'_>, window: Window) -> Vec<Job> {
    let search = |longest| {
        let parts = parts(window, longest).into_iter();
        parts.map(|part| Job::Search { part, cursor: None })
    };
    match watch {
        Watch::Dms => search(DM_PART).collect(),
        Watch::Mentions => search(MENTIONS_PART).collect(),
        Watch::Channel(_) => {
            let history = parts(window, HISTORY_PART).into_iter();
            let history = history.map(|part| Job::History { part, cursor: None });
            let replies = parts(window, REPLIES_PART).into_iter();
            let replies = replies.map(|part| Job::Replies { part, cursor: None });
            history.chain(replies).collect()
        }
    }
}

/// The window in pieces of `longest`, the newest first. The oldest one can be shorter.
fn parts(window: Window, longest: Duration) -> Vec<Window> {
    let mut parts = Vec::new();
    let mut to = window.to();
    while to > window.from() {
        let from = to.as_jiff().checked_sub(longest).map(Timestamp::from);
        let from = from.map_or(window.from(), |from| from.max(window.from()));
        parts.extend(Window::new(from, to));
        to = from;
    }
    parts
}

impl Run<'_> {
    /// Reads all it can, and notes what is missing. The code is why, as in [`PastResult`].
    async fn read_past(&mut self, limits: Limits) -> Result<Option<ErrorCode>, claude::Error> {
        let started = Instant::now();
        let (mut runs, mut most, mut retries, mut pauses) = (0, MAX_CALLS, RETRIES, 0);
        let mut looked = self.queue.contains(&Job::Older);
        let (mut code, mut limited) = (None, false);
        loop {
            if self.queue.is_empty() {
                if looked || !self.hidden {
                    return Ok(code);
                }
                looked = true;
                self.queue.push_back(Job::Older);
            }
            if runs == limits.runs || started.elapsed() >= limits.time {
                return Ok(self.unfinished(limited, code));
            }
            runs += 1;
            self.session.give_way(limits.give_way).await;
            let take = self.queue.len().min(most);
            let jobs: Vec<Job> = self.queue.drain(..take).collect();
            let calls: Vec<Call> = jobs.iter().map(|job| self.call(job)).collect();
            let ran = match self.session.claude.run(&calls).await {
                Ok(ran) => ran,
                Err(error) if retries == 0 || is_final(&error) => return Err(error),
                Err(_) => {
                    retries -= 1;
                    most = fewer(most);
                    self.again(jobs);
                    continue;
                }
            };
            limited = false;
            let (mut again, mut failed) = (Vec::new(), false);
            for (job, reply) in jobs.into_iter().zip(ran.replies) {
                let (why, cause) = match reply {
                    Ok(Reply::Ok(text)) => {
                        self.answer(job, &text);
                        continue;
                    }
                    Ok(Reply::Failed(text)) => {
                        self.hidden |= is_hidden(&text);
                        (one_line(&text), cause(&text))
                    }
                    Err(missing) => {
                        let lost = missing.maybe_sent.then_some(ErrorCode::Unavailable);
                        (missing.why, lost)
                    }
                };
                if is_limit(&why) {
                    limited = true;
                    again.push(job);
                } else if retries > 0 {
                    failed = true;
                    again.push(job);
                } else {
                    self.missed.push(format!("{}: {why}", job.what()));
                    code = code.or(cause);
                }
            }
            self.again(again);
            retries -= usize::from(failed);
            if limited {
                pauses += 1;
                most = fewer(most);
                let pause = limits.pause.saturating_mul(pauses);
                if started.elapsed().saturating_add(pause) >= limits.time {
                    return Ok(self.unfinished(limited, code));
                }
                tokio::time::sleep(pause).await;
            }
        }
    }

    /// Notes that there was more to read, as the first of what is missing.
    fn unfinished(&mut self, limited: bool, code: Option<ErrorCode>) -> Option<ErrorCode> {
        let (why, code) = if limited {
            let limited = Some(ErrorCode::RateLimited);
            ("Slack asks for fewer requests", limited)
        } else {
            ("too much to read at once", code)
        };
        self.missed.insert(0, why.to_owned());
        code
    }

    /// Puts jobs back where they were taken.
    fn again(&mut self, jobs: Vec<Job>) {
        for job in jobs.into_iter().rev() {
            self.queue.push_front(job);
        }
    }
}

fn fewer(calls: usize) -> usize {
    (calls / 2).max(FEWEST_CALLS)
}

/// Whether another run would end the same way.
fn is_final(error: &claude::Error) -> bool {
    use claude::Error::{Exited, RanModel, Refused};
    match error {
        Exited(why) => is_limit(why),
        Refused(_) | RanModel => true,
        other => other.needs_setup(),
    }
}

/// Whether Slack's or Claude Code's words say that there were too many requests.
fn is_limit(words: &str) -> bool {
    let words = words.to_ascii_lowercase();
    [
        "ratelimit",
        "rate_limit",
        "rate limit",
        "rate-limit",
        "too many requests",
        "hit your limit",
    ]
    .iter()
    .any(|part| words.contains(part))
}

/// What Slack's error is about, if that is Slack or the account, and not what was asked.
fn cause(words: &str) -> Option<ErrorCode> {
    let says = |parts: &[&str]| parts.iter().any(|part| words.contains(part));
    if says(&["service_unavailable", "internal_error", "fatal_error"]) {
        return Some(ErrorCode::Unavailable);
    }
    says(&[
        "invalid_auth",
        "not_authed",
        "account_inactive",
        "token_expired",
        "token_revoked",
    ])
    .then_some(ErrorCode::Unauthorized)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> Timestamp {
        Timestamp::parse(text).unwrap()
    }

    fn window(from: &str, to: &str) -> Window {
        Window::new(at(from), at(to)).unwrap()
    }

    #[test]
    fn the_parts_of_a_window_are_all_of_it() {
        let day = window("2026-12-01T10:00:00Z", "2026-12-02T09:00:00Z");
        assert_eq!(
            parts(day, DM_PART),
            [
                window("2026-12-02T01:00:00Z", "2026-12-02T09:00:00Z"),
                window("2026-12-01T17:00:00Z", "2026-12-02T01:00:00Z"),
                window("2026-12-01T10:00:00Z", "2026-12-01T17:00:00Z"),
            ]
        );
        let short = window("2026-12-01T10:00:00Z", "2026-12-01T11:00:00Z");
        assert_eq!(parts(short, DM_PART), [short]);
    }

    #[test]
    fn a_weeks_first_pages_fit_into_one_run() {
        let week = window("2026-12-01T00:00:00Z", "2026-12-08T00:00:00Z");
        for watch in [Watch::Dms, Watch::Mentions, Watch::Channel("C0PAY00001")] {
            let calls = first_pages(watch, week).len();
            // With the look for older messages.
            assert!(calls < MAX_CALLS, "{watch:?}: {calls}");
        }
    }

    #[test]
    fn a_limit_is_told_by_its_words() {
        for words in [
            "ratelimited",
            "execution_failed: rate_limited",
            "HTTP 429 Too Many Requests",
            "You've hit your limit · resets 9pm (Europe/Berlin)",
        ] {
            assert!(is_limit(words), "{words}");
        }
        for words in ["channel_not_found", "Connection error."] {
            assert!(!is_limit(words), "{words}");
        }
    }
}
