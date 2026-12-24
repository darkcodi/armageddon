//! The fired alerts of a Splunk user's saved searches, as `alert.fired` events.
//!
//! Splunk lists every fired alert the token's user can see, newest first, and keeps each one
//! for a day by default. A scan reads pages until it is past the window, and keeps the alerts
//! the owner owns.

use std::collections::HashSet;

use armageddon_proto::{Event, Timestamp, Window};
use reqwest::Url;
use serde_json::{Map, Value, json};
use tokio::sync::Mutex;

use crate::bridge::Session;
use crate::client::{Fired, Splunk};
use crate::events::{self, from_millis, millis};
use crate::scan::ScanResult;

const PAGE: usize = 100;
const MAX_PAGES: usize = 5;
/// The pages that an import may read.
const PAST_PAGES: usize = 50;
/// How long Splunk keeps a fired alert unless the alert says otherwise (`alert.expires`).
const KEPT_MILLIS: i64 = 24 * 60 * 60 * 1000;
/// Short TTL for sharing the global `fired_alerts` feed across owner scopes in one scan cycle.
const CACHE_TTL_MILLIS: i64 = 25_000;

/// Shared short-TTL cache of the global `fired_alerts` feed across `owner:*` scopes.
///
/// Guarded by an async mutex so concurrent owner scans coalesce into a single upstream fetch,
/// and a deeper window extends the cached prefix from `pages_fetched` instead of refetching page 0.
#[derive(Default)]
pub struct FiredCache {
    inner: Mutex<Option<CachedFeed>>,
}

struct CachedFeed {
    fetched_at: i64,
    alerts: Vec<Fired>,
    seen_names: HashSet<String>,
    pages_fetched: usize,
    reached_end: bool,
    oldest_seen: Option<i64>,
}

impl CachedFeed {
    fn new(fetched_at: i64) -> Self {
        Self {
            fetched_at,
            alerts: Vec::new(),
            seen_names: HashSet::new(),
            pages_fetched: 0,
            reached_end: false,
            oldest_seen: None,
        }
    }

    fn extend(&mut self, entries: Vec<Fired>) {
        for alert in entries {
            if !alert.name.is_empty() && !self.seen_names.insert(alert.name.clone()) {
                continue;
            }
            if let Some(at) = trigger_time(&alert) {
                let at_ms = millis(at);
                self.oldest_seen = Some(self.oldest_seen.map_or(at_ms, |prev| prev.min(at_ms)));
            }
            self.alerts.push(alert);
        }
    }
}

pub async fn scan(
    session: &Session,
    scope: &str,
    owner: &str,
    window: Window,
    now: Timestamp,
) -> ScanResult {
    let feed = Feed {
        session,
        splunk: &session.splunk,
        cache: &session.fired_alerts,
        max_pages: MAX_PAGES,
    };
    let (mut result, listed) = feed.read(scope, owner, window, now).await;
    if listed.to_the_end && expired(window, now) {
        let missed = "the window starts before the oldest fired alert Splunk keeps";
        result.missed.push(missed.to_owned());
    }
    result
}

/// A past window, for an import, and where what Splunk keeps begins if that is inside. `cache` is
/// the import's own, so that no live scan waits for its many pages.
///
/// An alert can say that Splunk keeps it for longer than a day. So before that, what is listed
/// is there, but not surely all that fired. Once nothing older is listed, nothing older comes.
pub async fn history(
    session: &Session,
    splunk: &Splunk,
    cache: &FiredCache,
    scope: &str,
    owner: &str,
    window: Window,
    now: Timestamp,
) -> (ScanResult, Option<Timestamp>) {
    let feed = Feed {
        session,
        splunk,
        cache,
        max_pages: PAST_PAGES,
    };
    let (mut result, listed) = feed.read(scope, owner, window, now).await;
    if !expired(window, now) {
        return (result, None);
    }
    if listed.older {
        let missed = "Splunk keeps most fired alerts for only a day";
        result.missed.push(missed.to_owned());
        return (result, None);
    }
    let since = from_millis(millis(now) - KEPT_MILLIS);
    (result, since.filter(|_| listed.to_the_end))
}

/// Whether some that fired in the window can be gone.
fn expired(window: Window, now: Timestamp) -> bool {
    millis(window.from()) < millis(now).saturating_sub(KEPT_MILLIS)
}

/// How far the list was read, unless an error ended that.
#[derive(Clone, Copy, Debug, Default)]
struct Listed {
    /// To an alert from before the window.
    older: bool,
    to_the_end: bool,
}

/// The list of fired alerts, and who reads it.
struct Feed<'a> {
    session: &'a Session,
    splunk: &'a Splunk,
    cache: &'a FiredCache,
    max_pages: usize,
}

impl Feed<'_> {
    async fn read(
        &self,
        scope: &str,
        owner: &str,
        window: Window,
        now: Timestamp,
    ) -> (ScanResult, Listed) {
        let mut result = ScanResult::default();
        let (from, to, now_ms) = (millis(window.from()), millis(window.to()), millis(now));
        let web = events::web_base(&self.session.config.base_url);

        let mut guard = self.cache.inner.lock().await;
        let fresh = guard
            .as_ref()
            .is_some_and(|c| now_ms >= c.fetched_at && now_ms - c.fetched_at < CACHE_TTL_MILLIS);
        if !fresh {
            *guard = Some(CachedFeed::new(now_ms));
        }
        let Some(cached) = guard.as_mut() else {
            return (result, Listed::default());
        };

        while !cached.reached_end
            && cached.pages_fetched < self.max_pages
            && !cached.oldest_seen.is_some_and(|t| t < from)
        {
            let page = cached.pages_fetched;
            match self.splunk.fired_alerts(page * PAGE, PAGE).await {
                Ok(fired) => {
                    let count = fired.entry.len();
                    cached.extend(fired.entry);
                    cached.pages_fetched += 1;
                    if count < PAGE {
                        cached.reached_end = true;
                    }
                }
                Err(e) => {
                    result.stopped = Some(e);
                    break;
                }
            }
        }

        let reached_end = cached.reached_end;
        let pages_fetched = cached.pages_fetched;
        let mut past = false;
        for alert in &cached.alerts {
            let Some(at) = trigger_time(alert) else {
                let missed = format!("fired alert {} has no trigger time", alert.name);
                result.missed.push(missed);
                continue;
            };
            if millis(at) < from {
                past = true;
                break;
            }
            if millis(at) >= to || !alert.acl.owner.eq_ignore_ascii_case(owner) {
                continue;
            }
            match fired_event(alert, at, scope, &web) {
                Ok(event) => result.found.events.push(event),
                Err(why) => result.found.problems.push(why),
            }
        }

        if pages_fetched == 0 {
            *guard = None;
        }
        drop(guard);

        if result.stopped.is_some() {
            return (result, Listed::default());
        }
        if !past && !reached_end {
            let count = PAGE * self.max_pages;
            let missed = format!("more than {count} fired alerts since the window");
            result.missed.push(missed);
        }
        let listed = Listed {
            older: past,
            to_the_end: reached_end,
        };
        (result, listed)
    }
}

/// When the alert fired: Splunk's `trigger_time`, or the seconds that end its name.
pub fn trigger_time(alert: &Fired) -> Option<Timestamp> {
    let seconds = match &alert.content.trigger_time {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(text)) => text.trim().parse::<f64>().ok(),
        _ => None,
    };
    let seconds = seconds.or_else(|| {
        let (_, tail) = alert.name.rsplit_once('_')?;
        let digits = !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit());
        digits.then(|| tail.parse::<f64>().ok()).flatten()
    })?;
    // Seconds since 1970 fit in an f64 to the millisecond.
    let ms = (seconds * 1000.0).round();
    (ms.is_finite() && ms >= 0.0)
        .then(|| from_millis(ms as i64))
        .flatten()
}

/// Splunk's severity, 1 (debug) to 6 (fatal), in the protocol's words.
fn severity(value: Option<&Value>) -> Option<&'static str> {
    let level = match value? {
        Value::Number(n) => n.as_u64()?,
        Value::String(text) => text.trim().parse().ok()?,
        _ => return None,
    };
    Some(match level {
        1 | 2 => "info",
        3 => "low",
        4 => "medium",
        5 => "high",
        6 => "critical",
        _ => return None,
    })
}

/// A name as a ref's key takes it: no whitespace and no control characters (SPEC §6.1).
pub fn key(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if c.is_whitespace() || c.is_control() || c == '%' {
            let mut bytes = [0; 4];
            for b in c.encode_utf8(&mut bytes).bytes() {
                out.push_str(&format!("%{b:02X}"));
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Decodes a ref key produced by [`key`], rejecting path traversal, slashes, control characters,
/// and malformed percent-escapes.
pub fn decode_key(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hi = hex_nibble(*bytes.get(i + 1)?)?;
            let lo = hex_nibble(*bytes.get(i + 2)?)?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    let decoded = String::from_utf8(out).ok()?;
    if decoded.is_empty()
        || decoded == "."
        || decoded == ".."
        || decoded.contains('/')
        || decoded.chars().any(char::is_control)
    {
        return None;
    }
    Some(decoded)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn job_url(web: &Url, app: &str, sid: &str) -> Option<String> {
    let mut url = web.clone();
    url.path_segments_mut()
        .ok()?
        .pop_if_empty()
        .extend(["app", app, "search"]);
    url.query_pairs_mut().append_pair("sid", sid);
    Some(url.to_string())
}

pub fn fired_event(alert: &Fired, at: Timestamp, scope: &str, web: &Url) -> Result<Event, String> {
    let content = &alert.content;
    let name = content.savedsearch_name.trim();
    let app = alert.acl.app.trim();
    let sid = content.sid.trim();
    if name.is_empty() || app.is_empty() || sid.is_empty() {
        return Err(format!(
            "fired alert {}: no saved search, app or job",
            alert.name
        ));
    }
    let app_key = key(app);
    let name_key = key(name);
    let alert_ref = format!("splunk:search:{app_key}/{name_key}");
    let mut fields = Map::new();
    if let Some(severity) = severity(content.severity.as_ref()) {
        fields.insert("severity".into(), json!(severity));
    }
    fields.insert("alert_name".into(), json!(name));
    fields.insert("app".into(), json!(app));
    fields.insert("owner".into(), json!(alert.acl.owner));
    fields.insert("sid".into(), json!(sid));
    let value = json!({
        "id": format!("splunk:fired:{app_key}/{name_key}:{}", key(sid)),
        "kind": "alert.fired",
        "occurred_at": at,
        "scope": scope,
        "subject": alert_ref,
        "subject_title": name,
        "text": format!("Alert {name} fired"),
        "text_format": "plain",
        "location": { "label": app },
        "url": job_url(web, app, sid),
        "fields": fields,
    });
    let bad = |why: String| format!("fired alert {name}: {why}");
    let event: Event = serde_json::from_value(value).map_err(|e| bad(e.to_string()))?;
    if let Some(problem) = event.check().first() {
        return Err(bad(format!("{}: {}", problem.path, problem.message)));
    }
    Ok(event)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::{Acl, FiredContent};

    fn alert(name: &str, trigger: Option<Value>) -> Fired {
        Fired {
            name: name.into(),
            acl: Acl {
                app: "search".into(),
                owner: "tf-api-custody-alerting".into(),
            },
            content: FiredContent {
                savedsearch_name: "custody gw silence".into(),
                sid: "scheduler_x_at_1797328500_7".into(),
                severity: Some(json!("5")),
                trigger_time: trigger,
            },
        }
    }

    #[test]
    fn the_trigger_time_comes_from_splunk_or_the_name() {
        let at = |s: &str| Some(Timestamp::parse(s).unwrap());
        let given = alert("x", Some(json!(1797328530)));
        assert_eq!(trigger_time(&given), at("2026-12-15T09:55:30Z"));
        let text = alert("x", Some(json!("1797328530.250")));
        assert_eq!(trigger_time(&text), at("2026-12-15T09:55:30.25Z"));
        let named = alert("scheduler_x_at_1797328500_7_1797328530", None);
        assert_eq!(trigger_time(&named), at("2026-12-15T09:55:30Z"));
        assert_eq!(trigger_time(&alert("scheduler_x", None)), None);
    }

    #[test]
    fn a_ref_key_keeps_no_whitespace() {
        assert_eq!(key("custody - deposit"), "custody%20-%20deposit");
        assert_eq!(key("50% done\tnow"), "50%25%20done%09now");
        assert_eq!(key("spot-trading-uat"), "spot-trading-uat");
    }

    #[test]
    fn decode_key_round_trips_safe_names_and_rejects_traversal() {
        assert_eq!(
            decode_key(&key("custody gw silence")),
            Some("custody gw silence".to_owned())
        );
        assert_eq!(decode_key(&key("50% CPU")), Some("50% CPU".to_owned()));
        assert_eq!(
            decode_key("spot-trading-uat"),
            Some("spot-trading-uat".to_owned())
        );
        for bad in [
            "", ".", "..", "%2E%2E", "a/b", "a%2Fb", "bad%ZZ", "%C0%AF", "a%00b",
        ] {
            assert_eq!(decode_key(bad), None, "{bad}");
        }
    }

    #[test]
    fn severity_one_to_six_is_info_to_critical() {
        let words: Vec<Option<&str>> = (0..=7).map(|n| severity(Some(&json!(n)))).collect();
        assert_eq!(
            words,
            [
                None,
                Some("info"),
                Some("info"),
                Some("low"),
                Some("medium"),
                Some("high"),
                Some("critical"),
                None
            ]
        );
    }
}
