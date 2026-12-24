//! A watched query with limits on its count: one search counts its lines in each bucket of
//! time. A run of buckets that break the same limit is one `query.threshold_breached` event,
//! at its first bucket. The search also counts the bucket before the window, so a run that
//! started in an earlier window gives no new event.
//!
//! A bucket is counted only once Splunk has indexed its lines, a while after it ends. Its
//! breach happens then, so a scan reports each bucket in the window where it became known,
//! and a later scan never adds one to a window already reported complete (SPEC §11.2).

use std::collections::BTreeMap;

use armageddon_proto::limits::MAX_FIELD_STRING_BYTES;
use armageddon_proto::{Event, Window};
use reqwest::Url;
use serde_json::{Value, json};

use crate::bridge::Session;
use crate::client::{self, Search, Splunk};
use crate::events::{self, from_millis, millis};
use crate::scan::ScanResult;
use crate::settings::{Breach, Count, Query};
use crate::spl;

/// Splunk indexed every line within about 10 s in UAT: a minute leaves room.
pub const SETTLE_MILLIS: i64 = 60_000;
const BUCKET: &str = "bucket_start";
/// The bucket of a row with no `_raw`: the query made a table, not lines.
const TABLE_BUCKET: i64 = -1;

/// The buckets a window reports: those that end at `[from, to)`, less the settle time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Buckets {
    /// The start of the first bucket and the end of the last one, in ms.
    pub start: i64,
    pub end: i64,
    pub span: i64,
}

impl Buckets {
    pub fn of(window: Window, minutes: u32) -> Option<Self> {
        let span = i64::from(minutes.max(1)) * 60_000;
        let first_end = ceil(millis(window.from()) - SETTLE_MILLIS, span);
        let last_end = ceil(millis(window.to()) - SETTLE_MILLIS, span) - span;
        (first_end <= last_end).then_some(Self {
            start: first_end - span,
            end: last_end,
            span,
        })
    }

    /// The start of each bucket, in ms.
    pub fn starts(self) -> impl Iterator<Item = i64> {
        let span = self.span;
        let count = (self.end - self.start) / span;
        (0..count).map(move |i| self.start + i * span)
    }
}

/// The smallest multiple of `span` at or after `at`.
fn ceil(at: i64, span: i64) -> i64 {
    -(-at).div_euclid(span) * span
}

/// The SPL that counts the query's lines in each bucket.
pub fn count_spl(spl: &str, span: i64) -> String {
    let seconds = span / 1000;
    format!(
        "{} | eval {BUCKET}=if(isnull(_raw), {TABLE_BUCKET}, floor(_time/{seconds})*{seconds}) | stats count by {BUCKET}",
        client::command(spl)
    )
}

pub async fn scan(
    session: &Session,
    splunk: &Splunk,
    scope: &str,
    query: &Query,
    count: Count,
    window: Window,
) -> ScanResult {
    let mut result = ScanResult::default();
    let Some(buckets) = Buckets::of(window, count.bucket_minutes) else {
        return result;
    };
    let spl = count_spl(&query.spl, buckets.span);
    if let Err(why) = spl::check(&spl) {
        result.missed.push(format!("the count search {why}"));
        return result;
    }
    let (Some(earliest), Some(latest)) = (
        from_millis(buckets.start - buckets.span),
        from_millis(buckets.end),
    ) else {
        result.missed.push("no time for the buckets".to_owned());
        return result;
    };
    let search = Search {
        spl: &spl,
        earliest,
        latest,
        count: buckets.starts().count() + 2,
        fields: &[BUCKET, "count"],
    };
    let results = match splunk.search(&search).await {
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
    let mut counts = BTreeMap::new();
    for row in &results.results {
        match (number(row.get(BUCKET)), number(row.get("count"))) {
            (Some(TABLE_BUCKET), _) => {
                result.missed.push(
                    "the query makes a table: a query with count limits must find log lines"
                        .to_owned(),
                );
                return result;
            }
            (Some(start), Some(lines)) => {
                counts.insert(start.saturating_mul(1000), lines.max(0).unsigned_abs());
            }
            _ => result
                .missed
                .push("Splunk gave a count row the bridge can't read".to_owned()),
        }
    }
    let web = events::web_base(&session.config.base_url);
    let lines_at = |start: i64| counts.get(&start).copied().unwrap_or(0);
    for start in buckets.starts() {
        let lines = lines_at(start);
        let Some(breach) = count.breach(lines) else {
            continue;
        };
        if count.breach(lines_at(start - buckets.span)) == Some(breach) {
            continue;
        }
        let bucket = Bucket {
            start,
            span: buckets.span,
            lines,
        };
        match breach_event(query, count, bucket, breach, scope, &web) {
            Ok(event) => result.found.events.push(event),
            Err(why) => result.found.problems.push(why),
        }
    }
    result
}

/// A whole number, as Splunk gives it in a row: text, maybe with a fraction.
fn number(value: Option<&Value>) -> Option<i64> {
    let number = match value? {
        Value::String(text) => text.trim().parse::<f64>().ok()?,
        Value::Number(n) => n.as_f64()?,
        _ => return None,
    };
    // Bucket starts and counts are whole numbers far below 2^53.
    number.is_finite().then(|| number.floor() as i64)
}

#[derive(Clone, Copy, Debug)]
struct Bucket {
    start: i64,
    span: i64,
    lines: u64,
}

fn breach_event(
    query: &Query,
    count: Count,
    bucket: Bucket,
    breach: Breach,
    scope: &str,
    web: &Url,
) -> Result<Event, String> {
    let end_ms = bucket.start + bucket.span;
    let (Some(start), Some(end), Some(known)) = (
        from_millis(bucket.start),
        from_millis(end_ms),
        from_millis(end_ms + SETTLE_MILLIS),
    ) else {
        return Err(format!("a bucket of {}: no time for it", query.name));
    };
    let minutes = count.bucket_minutes;
    let (threshold, said) = match breach {
        Breach::Below(min) => (min, format!("fewer than the min of {min}")),
        Breach::Above(max) => (max, format!("more than the max of {max}")),
    };
    let noun = if bucket.lines == 1 { "line" } else { "lines" };
    let text = format!(
        "{} {noun} in the {minutes} minutes from {}: {said}",
        bucket.lines,
        start.utc_minute()
    );
    let seconds = |ms: i64| (ms / 1000).to_string();
    let value = json!({
        "id": format!("splunk:breach:{}:{}:{minutes}m", query.name, bucket.start),
        "kind": "query.threshold_breached",
        "occurred_at": known,
        "scope": scope,
        "subject": events::query_ref(&query.name),
        "subject_title": query.name,
        "text": text,
        "text_format": "plain",
        "url": events::search_link(web, &query.spl, &seconds(bucket.start), &seconds(end_ms)),
        "fields": {
            "value": bucket.lines,
            "threshold": threshold,
            "query": events::cut(&query.spl, MAX_FIELD_STRING_BYTES),
            "bucket_minutes": minutes,
            "bucket_start": start,
            "bucket_end": end,
        },
    });
    let bad = |why: String| format!("a bucket of {}: {why}", query.name);
    let event: Event = serde_json::from_value(value).map_err(|e| bad(e.to_string()))?;
    if let Some(problem) = event.check().first() {
        return Err(bad(format!("{}: {}", problem.path, problem.message)));
    }
    Ok(event)
}

#[cfg(test)]
mod tests {
    use super::*;
    use armageddon_proto::Timestamp;

    fn window(from: &str, to: &str) -> Window {
        let at = |s: &str| Timestamp::parse(s).unwrap();
        Window::new(at(from), at(to)).unwrap()
    }

    fn ms(at: &str) -> i64 {
        millis(Timestamp::parse(at).unwrap())
    }

    #[test]
    fn a_window_reports_the_buckets_that_settled_in_it() {
        let buckets = Buckets::of(window("2026-12-15T09:50:00Z", "2026-12-15T10:00:00Z"), 5);
        let buckets = buckets.unwrap();
        assert_eq!(buckets.start, ms("2026-12-15T09:45:00Z"));
        assert_eq!(buckets.end, ms("2026-12-15T09:55:00Z"));
        let starts: Vec<i64> = buckets.starts().collect();
        assert_eq!(
            starts,
            [ms("2026-12-15T09:45:00Z"), ms("2026-12-15T09:50:00Z")]
        );
    }

    #[test]
    fn back_to_back_windows_report_each_bucket_once() {
        let first = Buckets::of(window("2026-12-15T09:50:00Z", "2026-12-15T09:56:00Z"), 5);
        let second = Buckets::of(window("2026-12-15T09:56:00Z", "2026-12-15T10:02:00Z"), 5);
        assert_eq!(first.unwrap().end, ms("2026-12-15T09:50:00Z"));
        assert_eq!(second.unwrap().start, first.unwrap().end);
        assert_eq!(second.unwrap().end, ms("2026-12-15T10:00:00Z"));
    }

    #[test]
    fn a_short_window_may_report_no_bucket() {
        let none = Buckets::of(window("2026-12-15T09:56:30Z", "2026-12-15T09:58:00Z"), 5);
        assert_eq!(none, None);
    }

    #[test]
    fn the_count_spl_only_reads() {
        let spl = count_spl("index=app level=ERROR", 300_000);
        assert_eq!(
            spl,
            "search index=app level=ERROR | eval bucket_start=if(isnull(_raw), -1, floor(_time/300)*300) | stats count by bucket_start"
        );
        assert_eq!(spl::check(&spl), Ok(()));
    }
}
