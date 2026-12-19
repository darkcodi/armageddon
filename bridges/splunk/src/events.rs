//! Log lines as protocol events (SPEC §10, §15.1).
//!
//! A line's id is Splunk's own address for it, so every scan that finds the line gives it the
//! same id, and the same text (SPEC §6.2, §10.2).

use std::time::Duration;

use armageddon_proto::limits::{MAX_FIELD_LIST_ITEMS, MAX_FIELD_STRING_BYTES, MAX_TEXT_BYTES};
use armageddon_proto::{Event, Timestamp};
use reqwest::Url;
use serde_json::{Map, Value, json};

use crate::client;

pub const EVENT_KINDS: [&str; 3] = ["query.result", "query.threshold_breached", "alert.fired"];

/// What a scan found: the events, and what could not be made into one.
#[derive(Debug, Default)]
pub struct Found {
    pub events: Vec<Event>,
    pub problems: Vec<String>,
}

/// Why the bridge reads a line: the scan of a scope, or a request (SPEC §10.1).
#[derive(Clone, Copy, Debug)]
pub enum Origin<'a> {
    Scope(&'a str),
    /// The request's id. The SDK sets it again as it pushes the events.
    Request(&'a str),
}

/// The item a line belongs to (SPEC §10.1).
#[derive(Clone, Copy, Debug)]
pub enum Subject<'a> {
    /// The watched query that found it, by name.
    Query(&'a str),
    /// The line a `thread` request asked about: the lines around it are its conversation.
    Line(&'a str),
    /// No item: the line is its own subject.
    Own,
}

/// Why a row of a search is no event.
#[derive(Debug, PartialEq, Eq)]
pub enum NotLine {
    /// It has no `_raw`: the search made a table, not log lines.
    Table,
    /// It is a log line, and it can't be reported. The text says why.
    Bad(String),
}

/// Armageddon starts incidents only for `splunk:search:<app>/<name>` subjects.
/// The app is made up: a watched query is not saved in Splunk.
const QUERY_REF: &str = "splunk:search:armageddon/";
/// Events stored before the switch to `QUERY_REF` name queries this way.
const OLD_QUERY_REF: &str = "splunk:query:";

/// A watched query's ref: the subject of the lines it finds.
pub fn query_ref(name: &str) -> String {
    format!("{QUERY_REF}{name}")
}

/// The name in a watched query's ref, new or old.
pub fn query_name(text: &str) -> Option<&str> {
    text.strip_prefix(QUERY_REF)
        .or_else(|| text.strip_prefix(OLD_QUERY_REF))
}

/// A line's ref: its bucket and offset in the bucket, which Splunk keeps for it, and its time,
/// so it can be found again.
pub fn line_ref(bucket: &str, offset: &str, at: Timestamp) -> String {
    format!(
        "splunk:event:{bucket}:{offset}@{}",
        at.as_jiff().as_millisecond()
    )
}

/// A line's ref, read back. Each part is checked, because a request puts them in SPL.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineRef<'a> {
    pub index: &'a str,
    pub bucket: &'a str,
    pub offset: &'a str,
    pub millis: i64,
}

impl<'a> LineRef<'a> {
    pub fn parse(text: &'a str) -> Option<Self> {
        let rest = text.strip_prefix("splunk:event:")?;
        let (address, millis) = rest.rsplit_once('@')?;
        let (bucket, offset) = address.split_once(':')?;
        let (index, _) = bucket.split_once('~')?;
        let word = |s: &str, more: &[u8]| {
            !s.is_empty()
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || more.contains(&b))
        };
        let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        let (block, at) = offset.split_once(':')?;
        if !word(index, b"_-") || !word(bucket, b"_-~") || !digits(block) || !digits(at) {
            return None;
        }
        if !digits(millis) {
            return None;
        }
        Some(Self {
            index,
            bucket,
            offset,
            millis: millis.parse().ok()?,
        })
    }

    pub fn time(self) -> Option<Timestamp> {
        from_millis(self.millis)
    }
}

/// The time `millis` after 1970, if it is a time.
pub fn from_millis(millis: i64) -> Option<Timestamp> {
    shifted(Timestamp::parse("1970-01-01T00:00:00Z").ok()?, millis)
}

pub fn millis(at: Timestamp) -> i64 {
    at.as_jiff().as_millisecond()
}

/// `at` moved by `millis`, if the result is still a time.
pub fn shifted(at: Timestamp, millis: i64) -> Option<Timestamp> {
    let by = Duration::from_millis(millis.unsigned_abs());
    let moved = if millis < 0 {
        at.as_jiff().checked_sub(by)
    } else {
        at.as_jiff().checked_add(by)
    };
    moved.ok().map(Timestamp::from)
}

/// Splunk Web, on the host of the REST API: the same host, on the default port.
pub fn web_base(api: &Url) -> Url {
    let mut web = api.clone();
    // A URL with a host always takes a port change.
    let _ = web.set_port(None);
    web.set_path("");
    web
}

/// A search in Splunk Web over `[earliest, latest)`, in its own time words, such as `-60m`.
pub fn search_link(web: &Url, spl: &str, earliest: &str, latest: &str) -> Option<String> {
    let mut url = web.join("app/search/search").ok()?;
    url.query_pairs_mut()
        .append_pair("q", &client::command(spl))
        .append_pair("earliest", earliest)
        .append_pair("latest", latest);
    Some(url.to_string())
}

/// A search for the SPL in Splunk Web, over the second of the line.
pub fn search_url(web: &Url, spl: &str, at: Timestamp) -> Option<String> {
    let second = at.as_jiff().as_second();
    search_link(web, spl, &second.to_string(), &(second + 1).to_string())
}

/// One row of a search, found by `spl`, as a `query.result` event.
pub fn line_event(
    spl: &str,
    subject: Subject<'_>,
    row: &Map<String, Value>,
    origin: Origin<'_>,
    web: &Url,
) -> Result<Event, NotLine> {
    let text = |name: &str| row.get(name).and_then(Value::as_str);
    let Some(raw) = text("_raw") else {
        return Err(NotLine::Table);
    };
    let bad = |why: &str| match subject {
        Subject::Query(name) => NotLine::Bad(format!("a line of {name}: {why}")),
        _ => NotLine::Bad(format!("a line: {why}")),
    };
    let at = text("_time")
        .and_then(|t| Timestamp::parse(t).ok())
        .ok_or_else(|| bad("no readable _time"))?;
    let (Some(bucket), Some(offset)) = (text("_bkt"), text("_cd")) else {
        return Err(bad("no _bkt and _cd, Splunk's address for it"));
    };
    let fits = |s: &str| !s.is_empty() && !s.chars().any(|c| c.is_whitespace() || c.is_control());
    if !fits(bucket) || !fits(offset) {
        return Err(bad("an address that can't be a ref"));
    }
    let id = line_ref(bucket, offset, at);
    let raw = raw.trim_end_matches(['\n', '\r']);
    let kept = cut(raw, MAX_TEXT_BYTES);
    let mut fields = Map::new();
    fields.insert("query".into(), json!(cut(spl, MAX_FIELD_STRING_BYTES)));
    for name in ["index", "host", "source", "sourcetype"] {
        if let Some(value) = field(row.get(name)) {
            fields.insert(name.into(), value);
        }
    }
    let location = text("index").map(|index| json!({ "label": index }));
    let (scope, request) = match origin {
        Origin::Scope(scope) => (Some(scope), None),
        Origin::Request(request) => (None, Some(request)),
    };
    let (subject, title) = match subject {
        Subject::Query(name) => (query_ref(name), Some(name)),
        Subject::Line(line) => (line.to_owned(), None),
        Subject::Own => (id.clone(), None),
    };
    let value = json!({
        "id": id,
        "kind": "query.result",
        "occurred_at": at,
        "scope": scope,
        "request_id": request,
        "subject": subject,
        "subject_title": title,
        "text": kept,
        "text_format": "plain",
        "location": location,
        "url": search_url(web, spl, at),
        "fields": fields,
        "truncated": kept.len() < raw.len(),
    });
    let event: Event = serde_json::from_value(value).map_err(|e| bad(&e.to_string()))?;
    if let Some(problem) = event.check().first() {
        return Err(bad(&format!("{}: {}", problem.path, problem.message)));
    }
    Ok(event)
}

/// A field as an event takes it. Splunk gives a list when a log has a field of the same name.
pub fn field(value: Option<&Value>) -> Option<Value> {
    match value? {
        Value::String(text) if !text.is_empty() => Some(json!(cut(text, MAX_FIELD_STRING_BYTES))),
        Value::Array(items) => {
            let list: Vec<&str> = items
                .iter()
                .filter_map(Value::as_str)
                .filter(|text| !text.is_empty())
                .take(MAX_FIELD_LIST_ITEMS)
                .map(|text| cut(text, MAX_FIELD_STRING_BYTES))
                .collect();
            (!list.is_empty()).then(|| json!(list))
        }
        _ => None,
    }
}

/// The longest start of `text` that fits in `max` bytes.
pub fn cut(text: &str, max: usize) -> &str {
    let mut end = max.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.get(..end).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPL: &str = "index=app level=ERROR";
    const GW: Subject<'static> = Subject::Query("gw-errors");

    fn row(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap()
    }

    fn web() -> Url {
        web_base(&Url::parse("https://acme.splunkcloud.com:8089").unwrap())
    }

    #[test]
    fn splunk_web_is_on_the_default_port() {
        assert_eq!(web().as_str(), "https://acme.splunkcloud.com/");
    }

    #[test]
    fn a_row_without_raw_is_a_table() {
        let row = row(json!({"host": "gw-1", "count": "12"}));
        let got = line_event(SPL, GW, &row, Origin::Scope("query:gw-errors"), &web());
        assert_eq!(got.unwrap_err(), NotLine::Table);
    }

    #[test]
    fn a_line_without_an_address_is_bad() {
        let row = row(json!({"_raw": "x", "_time": "2026-12-15T09:55:00.000+00:00"}));
        let got = line_event(SPL, GW, &row, Origin::Scope("query:gw-errors"), &web());
        assert!(matches!(got, Err(NotLine::Bad(why)) if why.contains("_bkt")));
    }

    #[test]
    fn a_long_line_is_cut_and_marked() {
        let raw = "é".repeat(MAX_TEXT_BYTES);
        let row = row(json!({
            "_raw": raw, "_time": "2026-12-15T09:55:00.000+00:00",
            "_bkt": "app~12~ABC", "_cd": "12:345"
        }));
        let event = line_event(
            SPL,
            Subject::Own,
            &row,
            Origin::Request("req_01JFAX7Z9Y8X7W6V5U4T3S2R1Q"),
            &web(),
        )
        .unwrap();
        let value = serde_json::to_value(&event).unwrap();
        assert_eq!(value["truncated"], true);
        assert!(value["text"].as_str().unwrap().len() <= MAX_TEXT_BYTES);
        assert_eq!(value["subject"], value["id"]);
        assert!(value.get("subject_title").is_none());
    }

    #[test]
    fn a_line_ref_reads_back_only_when_each_part_is_safe() {
        let line = LineRef::parse("splunk:event:pb-uat~49~1794D46E-0D1A:49:20117086@1797328500123");
        assert_eq!(
            line,
            Some(LineRef {
                index: "pb-uat",
                bucket: "pb-uat~49~1794D46E-0D1A",
                offset: "49:20117086",
                millis: 1797328500123,
            })
        );
        let at = line.unwrap().time().unwrap();
        assert_eq!(at, Timestamp::parse("2026-12-15T09:55:00.123Z").unwrap());
        for bad in [
            "splunk:event:app~8~4E1F:8:31",
            "splunk:event:app:8:31@1",
            "splunk:event:app~8:31@1",
            "splunk:event:app~8~4E1F:8@1",
            "splunk:event:app~8~4E1F:8:31@-1",
            "splunk:event:app~8~4E1F:8:31:9@1",
            "splunk:event:app\"~8~4E1F:8:31@1",
            "splunk:event:a pp~8~4E1F:8:31@1",
            "splunk:query:gw-errors",
        ] {
            assert_eq!(LineRef::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn cut_keeps_whole_characters() {
        assert_eq!(cut("héllo", 2), "h");
        assert_eq!(cut("abc", 10), "abc");
    }
}
