//! Pure-Rust event normalization and Drain log-template clustering.
//!
//! Used by the Categorizer intake (in-batch collapse and fast-link template rules) and the
//! Workstream Lead wake pipeline (event batch rollup and duplicate-template wake throttling).
//! Zero external regex dependencies: deterministic, panic-free, and UTF-8 safe.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;

use armageddon_proto::ids::{BridgeId, Ref};
use armageddon_proto::{Event, FieldValue};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// Maximum bytes kept when extracting structural text from an event before tokenization.
pub const MAX_EXTRACT_BYTES: usize = 512;
/// Maximum tokens kept in a normalized template.
pub const MAX_TEMPLATE_TOKENS: usize = 32;
/// Minimum fraction of positions matching (literally or via wildcard) for Drain to merge.
pub const SIMILARITY_THRESHOLD: f64 = 0.75;
/// Minimum fraction of positions remaining non-wildcard literals for templates of length >= 4.
pub const MIN_STATIC_RATIO: f64 = 0.60;
/// Maximum distinct clusters stored in one 2-level prefix leaf to bound lookup cost.
pub const MAX_CLUSTERS_PER_LEAF: usize = 64;

const MAX_SAMPLE_HOST_CHARS: usize = 120;
const MIN_LONG_STATIC_WORD_RATIO: f64 = 0.40;

const META_FIELDS: &[&str] = &["index", "source", "sourcetype"];

const JSON_PRIORITY_KEYS: &[&str] = &[
    "level",
    "severity",
    "logger",
    "service",
    "component",
    "error_code",
    "code",
    "exception",
    "error_type",
    "error",
    "err",
    "message",
    "msg",
    "event",
    "reason",
];

const JSON_NESTED_ERROR_KEYS: &[&str] = &[
    "type",
    "error_type",
    "name",
    "code",
    "error_code",
    "message",
    "msg",
];

const JSON_IGNORE_KEYS: &[&str] = &[
    "timestamp",
    "time",
    "ts",
    "@timestamp",
    "request_id",
    "req_id",
    "trace_id",
    "span_id",
    "correlation_id",
    "host",
    "hostname",
    "pod",
    "container",
    "ip",
    "duration",
    "duration_ms",
    "latency",
    "latency_ms",
    "ms",
    "user_id",
    "account_id",
    "session_id",
    "id",
    "uuid",
];

const PROTECTED_ANCHOR_KEYS: &[&str] =
    &["level", "severity", "error_type", "exception", "error_code"];

/// Returns `true` for query/log/alert stream events whose `subject` is many-to-one or per-line,
/// and `false` for 1:1 entity events (Jira issues, GitLab MRs/pipelines, Sentry issues, Slack
/// threads).
pub fn is_template_clustered(event: &Event) -> bool {
    let subject = event.subject.as_str();
    let kind = event.kind.as_str();
    // Sentry already groups error occurrences into 1:1 issue entities (`sentry:issue:<id>`),
    // even when emitting `alert.fired`.
    if subject.starts_with("sentry:issue:") {
        return false;
    }
    subject.starts_with("splunk:search:")
        || subject.starts_with("splunk:query:")
        || subject.starts_with("splunk:event:")
        || kind.starts_with("query.")
        || kind.starts_with("log.")
        || kind == "alert.fired"
}

/// Stable fast-link rule key for a 1:1 entity event's `(bridge, subject)`.
pub fn subject_rule_key(bridge: &BridgeId, subject: &Ref) -> String {
    format!("sub:{}:{}", bridge.as_str(), subject.as_str())
}

/// Stable fast-link rule key for a template-clustered event, computed as SHA-256 over
/// length-prefixed `(bridge, kind, subject, meta_key, template)` truncated to 24 lowercase hex
/// characters.
pub fn template_rule_key(
    bridge: &str,
    kind: &str,
    subject: &str,
    meta_key: &str,
    template: &str,
) -> String {
    let mut h = Sha256::new();
    for part in [bridge, kind, subject, meta_key, template] {
        let bytes = part.as_bytes();
        h.update((bytes.len() as u64).to_be_bytes());
        h.update(bytes);
    }
    let digest = h.finalize();
    let mut out = String::with_capacity(4 + 24);
    out.push_str("tpl:");
    for byte in digest.iter().take(12) {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn field_first_str<'a>(event: &'a Event, key: &str) -> Option<&'a str> {
    match event.fields.get(key)? {
        FieldValue::String(s) => {
            let trimmed = s.as_str().trim();
            (!trimmed.is_empty()).then_some(trimmed)
        }
        FieldValue::List(items) => items
            .iter()
            .map(|s| s.as_str().trim())
            .find(|s| !s.is_empty()),
        FieldValue::Number(_) | FieldValue::Bool(_) => None,
    }
}

/// Reads `event.fields.get("host")` (string or first non-empty string in a list), trimmed,
/// non-empty, and capped to 120 Unicode scalar values.
pub fn extract_sample_host(event: &Event) -> Option<String> {
    let raw = field_first_str(event, "host")?;
    let capped: String = raw.chars().take(MAX_SAMPLE_HOST_CHARS).collect();
    (!capped.is_empty()).then_some(capped)
}

/// Partition key for Drain template clustering: events never cluster across different buckets.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BucketKey {
    pub bridge: String,
    pub kind: String,
    pub subject: String,
    pub meta_key: String,
    pub token_len: usize,
}

/// Result of format-aware extraction, tokenization, and pre-masking for one event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedEvent {
    pub bucket: BucketKey,
    pub tokens: Vec<String>,
}

/// Normalizes an event into a stable [`BucketKey`] and pre-masked token sequence.
pub fn normalize_event(bridge: &BridgeId, event: &Event) -> NormalizedEvent {
    let meta_key = extract_meta_key(event);
    let raw_text = event
        .text
        .as_ref()
        .map(AsRef::as_ref)
        .filter(|s: &&str| !s.trim().is_empty())
        .or_else(|| event.title.as_deref().filter(|s| !s.trim().is_empty()))
        .or_else(|| {
            event
                .subject_title
                .as_deref()
                .filter(|s| !s.trim().is_empty())
        })
        .unwrap_or("");

    let extracted = extract_structural_text(raw_text);
    let mut tokens: Vec<String> = Vec::new();
    for piece in extracted.split_whitespace() {
        if tokens.len() >= MAX_TEMPLATE_TOKENS {
            break;
        }
        if let Some(tok) = normalize_token(piece) {
            tokens.push(tok);
        }
    }
    if tokens.is_empty() {
        tokens.push("<EMPTY>".to_owned());
    }

    let bucket = BucketKey {
        bridge: bridge.as_str().to_owned(),
        kind: event.kind.as_str().to_owned(),
        subject: event.subject.as_str().to_owned(),
        meta_key,
        token_len: tokens.len(),
    };
    NormalizedEvent { bucket, tokens }
}

fn extract_meta_key(event: &Event) -> String {
    let mut parts = Vec::with_capacity(META_FIELDS.len());
    for &key in META_FIELDS {
        if let Some(val) = field_first_str(event, key) {
            parts.push(format!("{key}={val}"));
        }
    }
    parts.join("|")
}

fn extract_structural_text(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.starts_with('{')
        && let Ok(Value::Object(map)) = serde_json::from_str::<Value>(trimmed)
    {
        let json_text = extract_json_object(&map);
        return truncate_utf8_bytes(&json_text, MAX_EXTRACT_BYTES);
    }
    let summary = extract_multiline_summary(trimmed);
    truncate_utf8_bytes(&summary, MAX_EXTRACT_BYTES)
}

fn find_json_field<'a>(map: &'a serde_json::Map<String, Value>, target: &str) -> Option<&'a Value> {
    map.get(target).or_else(|| {
        map.iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(target))
            .map(|(_, v)| v)
    })
}

fn is_ignored_json_key(key: &str) -> bool {
    JSON_IGNORE_KEYS
        .iter()
        .any(|ignored| key.eq_ignore_ascii_case(ignored))
}

fn extract_json_object(map: &serde_json::Map<String, Value>) -> String {
    let mut parts: Vec<String> = Vec::new();
    for &key in JSON_PRIORITY_KEYS {
        let Some(val) = find_json_field(map, key) else {
            continue;
        };
        match val {
            Value::String(s) => {
                let summary = extract_multiline_summary(s);
                if !summary.is_empty() {
                    parts.push(summary);
                }
            }
            Value::Number(n) => parts.push(format!("{key}={n}")),
            Value::Bool(b) => parts.push(format!("{key}={b}")),
            Value::Object(nested) if matches!(key, "error" | "err" | "exception") => {
                for &nkey in JSON_NESTED_ERROR_KEYS {
                    let Some(nval) = find_json_field(nested, nkey) else {
                        continue;
                    };
                    match nval {
                        Value::String(s) => {
                            let summary = extract_multiline_summary(s);
                            if !summary.is_empty() {
                                parts.push(summary);
                            }
                        }
                        Value::Number(n) => parts.push(format!("{nkey}={n}")),
                        Value::Bool(b) => parts.push(format!("{nkey}={b}")),
                        Value::Null | Value::Array(_) | Value::Object(_) => {}
                    }
                }
            }
            Value::Null | Value::Array(_) | Value::Object(_) => {}
        }
    }

    if !parts.is_empty() {
        return parts.join(" ");
    }

    // Fallback: deterministic sorted top-level keys excluding high-cardinality keys.
    let mut entries: Vec<(&String, &Value)> = map
        .iter()
        .filter(|(k, _)| !is_ignored_json_key(k))
        .collect();
    entries.sort_by(|a, b| a.0.cmp(b.0));

    for (k, v) in entries {
        match v {
            Value::String(s) => {
                let summary = extract_multiline_summary(s);
                if !summary.is_empty()
                    && summary.len() <= 120
                    && !is_number_or_quantity(&summary)
                    && !is_timestamp(&summary)
                    && !is_uuid(&summary)
                    && !is_hex(&summary)
                {
                    if !summary.chars().any(char::is_whitespace) && is_valid_kv_key(k) {
                        parts.push(format!("{k}={summary}"));
                    } else {
                        parts.push(k.clone());
                        parts.push(summary);
                    }
                }
            }
            Value::Number(_) | Value::Array(_) | Value::Object(_) => {
                parts.push(k.clone());
            }
            Value::Bool(b) => {
                if is_valid_kv_key(k) {
                    parts.push(format!("{k}={b}"));
                } else {
                    parts.push(k.clone());
                }
            }
            Value::Null => {}
        }
    }

    parts.join(" ")
}

fn extract_multiline_summary(text: &str) -> String {
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let Some(first) = lines.next() else {
        return String::new();
    };
    if first.len() < 120
        && let Some(second) = lines.next()
        && looks_like_cause_or_frame(second)
    {
        return format!("{first} {second}");
    }
    first.to_owned()
}

fn looks_like_cause_or_frame(line: &str) -> bool {
    if line.starts_with("at ")
        || line.starts_with("File ")
        || line.starts_with("#0")
        || line.starts_with("0:")
        || line.starts_with("goroutine ")
    {
        return true;
    }
    let lower = line.to_ascii_lowercase();
    lower.contains("exception")
        || lower.contains("error")
        || lower.contains("caused by")
        || lower.contains("panic")
        || lower.contains("traceback")
}

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_owned();
    }
    let mut end = 0;
    for (idx, ch) in s.char_indices() {
        let next = idx + ch.len_utf8();
        if next > max_bytes {
            break;
        }
        end = next;
    }
    s.get(..end).unwrap_or("").to_owned()
}

fn trim_delimiters(tok: &str) -> &str {
    tok.trim_matches(|c: char| {
        matches!(
            c,
            '(' | ')' | '[' | ']' | '{' | '}' | '"' | '\'' | '`' | ',' | ';' | ':' | '.'
        )
    })
}

fn is_valid_kv_key(key: &str) -> bool {
    let b = key.as_bytes();
    if b.is_empty() || b.len() > 32 {
        return false;
    }
    let Some((&first, rest)) = b.split_first() else {
        return false;
    };
    first.is_ascii_alphabetic()
        && rest
            .iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-'))
}

fn normalize_token(raw: &str) -> Option<String> {
    let trimmed = trim_delimiters(raw);
    if trimmed.is_empty() {
        return None;
    }
    if let Some(url) = normalize_url(trimmed) {
        return Some(url);
    }
    if let Some((key, raw_val)) = trimmed.split_once('=')
        && is_valid_kv_key(key)
    {
        let lower_key = key.to_ascii_lowercase();
        let val = trim_delimiters(raw_val);
        if val.is_empty() {
            return Some(format!("{lower_key}="));
        }
        return Some(format!("{lower_key}={}", normalize_value(val)));
    }
    Some(normalize_value(trimmed))
}

fn normalize_value(val: &str) -> String {
    if let Some(url) = normalize_url(val) {
        return url;
    }
    if is_timestamp(val) {
        return "<TS>".to_owned();
    }
    if is_uuid(val) {
        return "<UUID>".to_owned();
    }
    if is_ipv4_with_optional_port(val) {
        return "<IP>".to_owned();
    }
    if is_hex(val) {
        return "<HEX>".to_owned();
    }
    if is_number_or_quantity(val) {
        return "<NUM>".to_owned();
    }
    if is_opaque_id(val) {
        return "<ID>".to_owned();
    }
    val.to_ascii_lowercase()
}

fn is_all_ascii_digits(b: &[u8]) -> bool {
    !b.is_empty() && b.iter().all(u8::is_ascii_digit)
}

fn is_valid_time_tail(tail: &[u8]) -> bool {
    let mut rest = tail;
    if matches!(rest.first(), Some(b'.' | b',')) {
        let after = rest.get(1..).unwrap_or(&[]);
        let frac = after.iter().take_while(|c| c.is_ascii_digit()).count();
        if frac == 0 {
            return false;
        }
        rest = after.get(frac..).unwrap_or(&[]);
    }
    match rest {
        [] | [b'Z' | b'z'] => true,
        [b'+' | b'-', d1, d2] => d1.is_ascii_digit() && d2.is_ascii_digit(),
        [b'+' | b'-', d1, d2, d3, d4] => [d1, d2, d3, d4].iter().all(|c| c.is_ascii_digit()),
        [b'+' | b'-', d1, d2, b':', d3, d4] => [d1, d2, d3, d4].iter().all(|c| c.is_ascii_digit()),
        _ => false,
    }
}

fn is_iso_datetime(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() < 19 {
        return false;
    }
    let digits = |r: std::ops::Range<usize>| b.get(r).is_some_and(is_all_ascii_digits);
    let at = |i: usize, c: u8| b.get(i) == Some(&c);
    if !(digits(0..4)
        && at(4, b'-')
        && digits(5..7)
        && at(7, b'-')
        && digits(8..10)
        && matches!(b.get(10), Some(b'T' | b't' | b'_'))
        && digits(11..13)
        && at(13, b':')
        && digits(14..16)
        && at(16, b':')
        && digits(17..19))
    {
        return false;
    }
    is_valid_time_tail(b.get(19..).unwrap_or(&[]))
}

fn is_date_only(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 10 {
        return false;
    }
    let digits = |r: std::ops::Range<usize>| b.get(r).is_some_and(is_all_ascii_digits);
    let sep = b.get(4);
    matches!(sep, Some(b'-' | b'/'))
        && b.get(7) == sep
        && digits(0..4)
        && digits(5..7)
        && digits(8..10)
}

fn is_time_only(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() < 8 {
        return false;
    }
    let digits = |r: std::ops::Range<usize>| b.get(r).is_some_and(is_all_ascii_digits);
    let at = |i: usize, c: u8| b.get(i) == Some(&c);
    if !(digits(0..2) && at(2, b':') && digits(3..5) && at(5, b':') && digits(6..8)) {
        return false;
    }
    is_valid_time_tail(b.get(8..).unwrap_or(&[]))
}

fn is_epoch_ts(s: &str) -> bool {
    let b = s.as_bytes();
    (b.len() == 10 || b.len() == 13)
        && is_all_ascii_digits(b)
        && matches!(b.first(), Some(b'1' | b'2'))
}

fn is_timestamp(s: &str) -> bool {
    is_iso_datetime(s) || is_date_only(s) || is_time_only(s) || is_epoch_ts(s)
}

fn is_uuid(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 36 {
        return false;
    }
    b.iter().enumerate().all(|(i, &ch)| match i {
        8 | 13 | 18 | 23 => ch == b'-',
        _ => ch.is_ascii_hexdigit(),
    })
}

fn is_ipv4(s: &str) -> bool {
    let mut count = 0usize;
    for part in s.split('.') {
        count += 1;
        if count > 4 {
            return false;
        }
        let b = part.as_bytes();
        if b.is_empty() || b.len() > 3 || !is_all_ascii_digits(b) {
            return false;
        }
        if part.parse::<u8>().is_err() {
            return false;
        }
    }
    count == 4
}

fn is_ipv4_with_optional_port(s: &str) -> bool {
    if is_ipv4(s) {
        return true;
    }
    if let Some((host, port)) = s.rsplit_once(':')
        && !port.is_empty()
        && port.len() <= 5
        && is_all_ascii_digits(port.as_bytes())
        && port.parse::<u16>().is_ok()
    {
        return is_ipv4(host);
    }
    if let Some((host, prefix)) = s.rsplit_once('/')
        && !prefix.is_empty()
        && prefix.len() <= 2
        && is_all_ascii_digits(prefix.as_bytes())
        && prefix.parse::<u8>().is_ok_and(|p| p <= 32)
    {
        return is_ipv4(host);
    }
    false
}

fn is_hex(s: &str) -> bool {
    if let Some(rest) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        return !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_hexdigit());
    }
    let b = s.as_bytes();
    b.len() >= 8
        && b.iter().all(u8::is_ascii_hexdigit)
        && b.iter().any(u8::is_ascii_digit)
        && b.iter().any(|c| matches!(c, b'a'..=b'f' | b'A'..=b'F'))
}

fn is_number_unit(unit: &str) -> bool {
    if unit.is_empty() || unit == "µs" {
        return true;
    }
    const UNITS: &[&str] = &[
        "%", "ns", "us", "ms", "s", "sec", "secs", "m", "min", "mins", "h", "hr", "hrs", "d", "b",
        "kb", "mb", "gb", "tb", "kib", "mib", "gib", "tib", "k", "x",
    ];
    UNITS.iter().any(|u| unit.eq_ignore_ascii_case(u))
}

fn is_number_or_quantity(s: &str) -> bool {
    let rest = s
        .strip_prefix('-')
        .or_else(|| s.strip_prefix('+'))
        .unwrap_or(s);
    let b = rest.as_bytes();
    let int_len = b.iter().take_while(|c| c.is_ascii_digit()).count();
    if int_len == 0 {
        return false;
    }
    let mut pos = int_len;
    if b.get(pos) == Some(&b'.') {
        let frac_len = b.get(pos + 1..).map_or(0, |tail| {
            tail.iter().take_while(|c| c.is_ascii_digit()).count()
        });
        if frac_len == 0 {
            return false;
        }
        pos += 1 + frac_len;
    }
    let unit = rest.get(pos..).unwrap_or("");
    is_number_unit(unit)
}

fn is_opaque_id(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() < 10 {
        return false;
    }
    if !b
        .iter()
        .all(|c| c.is_ascii_alphanumeric() || *c == b'_' || *c == b'-')
    {
        return false;
    }
    let has_letter = b.iter().any(u8::is_ascii_alphabetic);
    let has_digit = b.iter().any(u8::is_ascii_digit);
    if !has_letter || !has_digit {
        return false;
    }
    if !b.iter().any(|&c| c == b'_' || c == b'-') {
        return true;
    }
    for seg in s.split(['_', '-']) {
        let sb = seg.as_bytes();
        if sb.len() >= 4 && is_all_ascii_digits(sb) {
            return true;
        }
        let seg_letter = sb.iter().any(u8::is_ascii_alphabetic);
        let seg_digit = sb.iter().any(u8::is_ascii_digit);
        if seg_letter && seg_digit {
            if sb.len() >= 8 {
                return true;
            }
            let transitions = sb
                .windows(2)
                .filter(|w| matches!(w, [a, b] if a.is_ascii_digit() != b.is_ascii_digit()))
                .count();
            if sb.len() >= 5 && transitions >= 2 {
                return true;
            }
        }
    }
    false
}

fn normalize_url(s: &str) -> Option<String> {
    let (scheme, rest) = if s
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
    {
        ("http", s.get(7..)?)
    } else if s
        .get(..8)
        .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
    {
        ("https", s.get(8..)?)
    } else {
        return None;
    };
    let no_query = rest
        .split_once(['?', '#'])
        .map_or(rest, |(before, _)| before);
    let (authority, path_opt) = match no_query.split_once('/') {
        Some((a, p)) => (a, Some(p)),
        None => (no_query, None),
    };
    if authority.is_empty()
        || authority
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
    {
        return Some("<URL>".to_owned());
    }
    let norm_authority = if is_ipv4_with_optional_port(authority) {
        "<IP>".to_owned()
    } else {
        authority.to_ascii_lowercase()
    };
    let mut out = format!("{scheme}://{norm_authority}");
    if let Some(path) = path_opt {
        for seg in path.split('/') {
            if seg.is_empty() {
                continue;
            }
            out.push('/');
            if is_uuid(seg)
                || is_hex(seg)
                || is_number_or_quantity(seg)
                || is_opaque_id(seg)
                || is_timestamp(seg)
            {
                out.push_str("<*>");
            } else {
                out.push_str(&seg.to_ascii_lowercase());
            }
        }
    }
    Some(out)
}

/// Returns `true` if `tok` is a Drain wildcard (`<*>` or `key=<*>`).
pub fn is_wildcard(tok: &str) -> bool {
    tok == "<*>" || tok.ends_with("=<*>")
}

fn is_bare_placeholder(tok: &str) -> bool {
    matches!(
        tok,
        "<TS>" | "<UUID>" | "<IP>" | "<HEX>" | "<NUM>" | "<ID>" | "<URL>" | "<*>"
    )
}

/// Returns `true` if `tok` is a pre-masked placeholder, wildcard, or `key=<placeholder>`.
pub fn is_masked_placeholder(tok: &str) -> bool {
    if is_bare_placeholder(tok) {
        return true;
    }
    tok.split_once('=')
        .is_some_and(|(_, val)| is_bare_placeholder(val))
}

/// Joins template tokens into the canonical single-line template string.
pub fn template_string(tokens: &[String]) -> String {
    tokens.join(" ")
}

/// Parses a stored template string back into tokens.
pub fn parse_template(template: &str) -> Vec<String> {
    template.split_whitespace().map(str::to_owned).collect()
}

fn has_ascii_alpha(s: &str) -> bool {
    s.bytes().any(|b| b.is_ascii_alphabetic())
}

fn find_anchor_index(tokens: &[String]) -> Option<usize> {
    tokens
        .iter()
        .position(|tok| !is_masked_placeholder(tok) && tok != "<EMPTY>" && has_ascii_alpha(tok))
}

fn prefix_token(tok: &str) -> String {
    if let Some((key, _)) = tok.split_once('=')
        && !key.is_empty()
    {
        return format!("{key}=");
    }
    if is_wildcard(tok) || is_masked_placeholder(tok) {
        return "<*>".to_owned();
    }
    tok.to_owned()
}

fn prefix_pair(tokens: &[String]) -> (String, String) {
    let p0 = tokens
        .first()
        .map(String::as_str)
        .map_or_else(|| "<*>".to_owned(), prefix_token);
    let p1 = tokens
        .get(1)
        .map(String::as_str)
        .map_or_else(String::new, prefix_token);
    (p0, p1)
}

struct TemplateMatch {
    score: (usize, usize, usize),
    merged: Vec<String>,
    changed: bool,
}

fn try_match_template(template: &[String], incoming: &[String]) -> Option<TemplateMatch> {
    let len = template.len();
    if len == 0 || len != incoming.len() {
        return None;
    }
    let anchor_idx = find_anchor_index(template);
    let mut matched_literal = 0usize;
    let mut static_literal = 0usize;
    let mut matched_wild = 0usize;
    let mut merged = Vec::with_capacity(len);
    let mut changed = false;

    for (i, (t_tok, x_tok)) in template.iter().zip(incoming.iter()).enumerate() {
        if t_tok == x_tok && !is_wildcard(t_tok) {
            matched_literal += 1;
            if !is_masked_placeholder(t_tok) {
                static_literal += 1;
            }
            merged.push(t_tok.clone());
        } else if t_tok == "<*>" {
            matched_wild += 1;
            merged.push(t_tok.clone());
        } else if let Some(prefix) = t_tok.strip_suffix("<*>")
            && prefix.ends_with('=')
            && x_tok.starts_with(prefix)
        {
            matched_wild += 1;
            merged.push(t_tok.clone());
        } else {
            let shared_key = match (t_tok.split_once('='), x_tok.split_once('=')) {
                (Some((tk, _)), Some((xk, _))) if !tk.is_empty() && tk == xk => Some(tk),
                _ => None,
            };
            if anchor_idx == Some(i) {
                let allowed = shared_key.is_some_and(|k| !PROTECTED_ANCHOR_KEYS.contains(&k));
                if !allowed {
                    return None;
                }
            }
            let next_tok = match shared_key {
                Some(k) => format!("{k}=<*>"),
                None => "<*>".to_owned(),
            };
            if next_tok != *t_tok {
                changed = true;
            }
            merged.push(next_tok);
        }
    }

    let len_f = len as f64;
    let similarity = (matched_literal + matched_wild) as f64 / len_f;
    if similarity < SIMILARITY_THRESHOLD {
        return None;
    }

    let static_ok = if len == 1 {
        matched_literal == 1
    } else if len <= 3 {
        matched_literal >= len - 1 && static_literal >= 1
    } else {
        static_literal >= 3
            && (matched_literal as f64 / len_f) >= MIN_STATIC_RATIO
            && (static_literal as f64 / len_f) >= MIN_LONG_STATIC_WORD_RATIO
    };
    if !static_ok {
        return None;
    }

    Some(TemplateMatch {
        score: (matched_literal, static_literal, matched_wild),
        merged,
        changed,
    })
}

/// One clustered template and its caller-owned payload inside [`DrainClusterer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DrainCluster<T> {
    pub bucket: BucketKey,
    pub tokens: Vec<String>,
    pub payload: T,
}

impl<T> DrainCluster<T> {
    /// Canonical space-joined template string for this cluster.
    pub fn template(&self) -> String {
        template_string(&self.tokens)
    }
}

type PrefixTree = BTreeMap<String, BTreeMap<String, Vec<usize>>>;

/// Deterministic 2-level prefix-indexed Drain log template clusterer with strict anti-over-merge
/// guardrails.
#[derive(Debug, Clone)]
pub struct DrainClusterer<T> {
    clusters: Vec<DrainCluster<T>>,
    index: HashMap<BucketKey, PrefixTree>,
}

impl<T> Default for DrainClusterer<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> DrainClusterer<T> {
    pub fn new() -> Self {
        Self {
            clusters: Vec::new(),
            index: HashMap::new(),
        }
    }

    /// Inserts an already-known template cluster (for example, loaded from SQLite rules or
    /// rebuilt after pruning) and returns its cluster index.
    pub fn seed(&mut self, bucket: BucketKey, tokens: Vec<String>, payload: T) -> usize {
        let (p0, p1) = prefix_pair(&tokens);
        let idx = self.clusters.len();
        self.clusters.push(DrainCluster {
            bucket: bucket.clone(),
            tokens,
            payload,
        });
        let leaf = self
            .index
            .entry(bucket)
            .or_default()
            .entry(p0)
            .or_default()
            .entry(p1)
            .or_default();
        if leaf.len() < MAX_CLUSTERS_PER_LEAF {
            leaf.push(idx);
        }
        idx
    }

    /// Attempts to match `norm` against an existing cluster without inserting on a miss.
    ///
    /// On a hit, updates the matched cluster's template (and prefix index if its prefix changed)
    /// and returns `Some((cluster_index, template_changed))`.
    pub fn match_existing(&mut self, norm: &NormalizedEvent) -> Option<(usize, bool)> {
        let (best_idx, matched) = {
            let tree = self.index.get(&norm.bucket)?;
            let (p0, p1) = prefix_pair(&norm.tokens);

            let mut best: Option<(usize, TemplateMatch)> = None;
            let consider_leaf = |leaf: &[usize], best: &mut Option<(usize, TemplateMatch)>| {
                for &idx in leaf {
                    let Some(cluster) = self.clusters.get(idx) else {
                        continue;
                    };
                    if let Some(m) = try_match_template(&cluster.tokens, &norm.tokens) {
                        let is_better = match best {
                            None => true,
                            Some((best_idx, best_m)) => {
                                m.score > best_m.score
                                    || (m.score == best_m.score && idx < *best_idx)
                            }
                        };
                        if is_better {
                            *best = Some((idx, m));
                        }
                    }
                }
            };

            // Fast path: exact and wildcard 2-level prefix leaves.
            if let Some(l2) = tree.get(&p0) {
                if let Some(leaf) = l2.get(&p1) {
                    consider_leaf(leaf, &mut best);
                }
                if p1 != "<*>"
                    && let Some(leaf) = l2.get("<*>")
                {
                    consider_leaf(leaf, &mut best);
                }
            }
            if p0 != "<*>"
                && let Some(l2) = tree.get("<*>")
            {
                if let Some(leaf) = l2.get(&p1) {
                    consider_leaf(leaf, &mut best);
                }
                if p1 != "<*>"
                    && let Some(leaf) = l2.get("<*>")
                {
                    consider_leaf(leaf, &mut best);
                }
            }

            // Bounded sibling fallback under matching `p0` so the first time position 1 varies
            // (e.g. `error acme ...` followed by `error globex ...`), it can merge and move to `<*>`.
            if best.is_none()
                && let Some(l2) = tree.get(&p0)
            {
                let mut checked = 0usize;
                for (k1, leaf) in l2 {
                    if *k1 == p1 || k1 == "<*>" {
                        continue;
                    }
                    let room = MAX_CLUSTERS_PER_LEAF.saturating_sub(checked);
                    if room == 0 {
                        break;
                    }
                    let take = leaf.len().min(room);
                    if let Some(slice) = leaf.get(..take) {
                        consider_leaf(slice, &mut best);
                    }
                    checked += take;
                }
            }

            best?
        };

        if matched.changed {
            let old_prefix = self.clusters.get(best_idx).map(|c| prefix_pair(&c.tokens));
            let new_prefix = prefix_pair(&matched.merged);
            if let Some(cluster) = self.clusters.get_mut(best_idx) {
                cluster.tokens = matched.merged;
            }
            if let Some(old_p) = old_prefix
                && old_p != new_prefix
            {
                self.move_index_entry(&norm.bucket, best_idx, old_p, new_prefix);
            }
        }
        Some((best_idx, matched.changed))
    }

    /// Matches `norm` against an existing cluster, or inserts a new cluster using `make_payload`.
    ///
    /// Returns `(cluster_index, is_new, template_changed)`.
    pub fn match_or_insert(
        &mut self,
        norm: &NormalizedEvent,
        make_payload: impl FnOnce() -> T,
    ) -> (usize, bool, bool) {
        if let Some((idx, changed)) = self.match_existing(norm) {
            return (idx, false, changed);
        }
        let idx = self.seed(norm.bucket.clone(), norm.tokens.clone(), make_payload());
        (idx, true, false)
    }

    pub fn get(&self, idx: usize) -> Option<&DrainCluster<T>> {
        self.clusters.get(idx)
    }

    pub fn get_mut(&mut self, idx: usize) -> Option<&mut DrainCluster<T>> {
        self.clusters.get_mut(idx)
    }

    pub fn clusters(&self) -> &[DrainCluster<T>] {
        &self.clusters
    }

    pub fn len(&self) -> usize {
        self.clusters.len()
    }

    pub fn is_empty(&self) -> bool {
        self.clusters.is_empty()
    }

    fn move_index_entry(
        &mut self,
        bucket: &BucketKey,
        idx: usize,
        (old_p0, old_p1): (String, String),
        (new_p0, new_p1): (String, String),
    ) {
        let Some(tree) = self.index.get_mut(bucket) else {
            return;
        };
        if let Some(l2) = tree.get_mut(&old_p0) {
            if let Some(leaf) = l2.get_mut(&old_p1) {
                leaf.retain(|&id| id != idx);
                if leaf.is_empty() {
                    l2.remove(&old_p1);
                }
            }
            if l2.is_empty() {
                tree.remove(&old_p0);
            }
        }
        let leaf = tree.entry(new_p0).or_default().entry(new_p1).or_default();
        if !leaf.contains(&idx) && leaf.len() < MAX_CLUSTERS_PER_LEAF {
            leaf.push(idx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn make_event(
        id: &str,
        kind: &str,
        subject: &str,
        text: Option<&str>,
        fields: serde_json::Value,
    ) -> Event {
        let mut obj = json!({
            "id": id,
            "kind": kind,
            "occurred_at": "2026-12-20T10:01:02Z",
            "subject": subject,
            "fields": fields,
        });
        if let Some(t) = text
            && let Some(m) = obj.as_object_mut()
        {
            m.insert("text".into(), json!(t));
        }
        serde_json::from_value(obj).expect("valid event fixture")
    }

    fn bridge(name: &str) -> BridgeId {
        name.parse().expect("valid bridge id")
    }

    #[test]
    fn classifies_entity_vs_template_clustered_across_all_five_bridges() {
        let jira = make_event(
            "jira:issue:PAY-42:1",
            "ticket.commented",
            "jira:issue:PAY-42",
            Some("Looking into refund rounding."),
            json!({}),
        );
        let gitlab_mr = make_event(
            "gitlab:mr:pay/api!18:1",
            "change.opened",
            "gitlab:mr:pay/api!18",
            Some("Fix tax calculation"),
            json!({}),
        );
        let gitlab_pipeline = make_event(
            "gitlab:pipeline:pay/api#991:1",
            "pipeline.failed",
            "gitlab:pipeline:pay/api#991",
            Some("unit tests failed"),
            json!({}),
        );
        let sentry_issue_alert = make_event(
            "sentry:issue:9001",
            "alert.fired",
            "sentry:issue:9001",
            Some("ZeroDivisionError in settle"),
            json!({}),
        );
        let sentry_comment = make_event(
            "sentry:comment:9001:44",
            "ticket.commented",
            "sentry:issue:9001",
            Some("Assigned to oncall"),
            json!({}),
        );
        let slack = make_event(
            "slack:msg:C1:1734259000.000100",
            "message.channel",
            "slack:msg:C1:1734259000.000100",
            Some("Can someone check prod?"),
            json!({}),
        );

        assert!(!is_template_clustered(&jira));
        assert!(!is_template_clustered(&gitlab_mr));
        assert!(!is_template_clustered(&gitlab_pipeline));
        assert!(!is_template_clustered(&sentry_issue_alert));
        assert!(!is_template_clustered(&sentry_comment));
        assert!(!is_template_clustered(&slack));

        let splunk_search = make_event(
            "splunk:event:app~8~4E1F:8:31@1797328500123",
            "query.result",
            "splunk:search:armageddon/gw-errors",
            Some("ERROR timeout"),
            json!({}),
        );
        let splunk_query = make_event(
            "splunk:breach:gw-errors:1797328500000:5m",
            "query.threshold_breached",
            "splunk:query:gw-errors",
            Some("count exceeded threshold"),
            json!({}),
        );
        let splunk_line = make_event(
            "splunk:event:app~8~4E1F:8:32@1797328500200",
            "x.splunk.line",
            "splunk:event:app~8~4E1F:8:32@1797328500200",
            Some("ERROR disk full"),
            json!({}),
        );
        let splunk_alert = make_event(
            "splunk:fired:search/checkout-p95:sid1",
            "alert.fired",
            "splunk:search:search/checkout-p95",
            Some("checkout p95 above 2s"),
            json!({}),
        );
        let generic_log = make_event(
            "logs:line:1",
            "log.error",
            "logs:stream:payments",
            Some("connection reset"),
            json!({}),
        );
        let generic_alert = make_event(
            "dd:alert:1",
            "alert.fired",
            "dd:monitor:42",
            Some("CPU high on web-1"),
            json!({}),
        );

        assert!(is_template_clustered(&splunk_search));
        assert!(is_template_clustered(&splunk_query));
        assert!(is_template_clustered(&splunk_line));
        assert!(is_template_clustered(&splunk_alert));
        assert!(is_template_clustered(&generic_log));
        assert!(is_template_clustered(&generic_alert));
    }

    #[test]
    fn rule_keys_and_sample_host_extraction() {
        let b = bridge("splunk");
        let subj: Ref = "jira:issue:PAY-42".parse().unwrap();
        assert_eq!(subject_rule_key(&b, &subj), "sub:splunk:jira:issue:PAY-42");

        let k1 = template_rule_key(
            "splunk",
            "query.result",
            "splunk:search:a",
            "index=p",
            "err",
        );
        let k2 = template_rule_key(
            "splunk",
            "query.result",
            "splunk:search:a",
            "index=p",
            "err",
        );
        let k3 = template_rule_key(
            "splunk",
            "query.result",
            "splunk:search:a",
            "index=p",
            "err2",
        );
        assert_eq!(k1, k2);
        assert_ne!(k1, k3);
        assert!(k1.starts_with("tpl:"));
        assert_eq!(k1.len(), 4 + 24);
        // Length-prefixing avoids boundary collisions ("ab"+"c" != "a"+"bc").
        let ka = template_rule_key("ab", "c", "s", "m", "t");
        let kb = template_rule_key("a", "bc", "s", "m", "t");
        assert_ne!(ka, kb);

        let ev_str = make_event(
            "splunk:e:1",
            "query.result",
            "splunk:search:a/b",
            Some("err"),
            json!({"host": "  prod-web-01.internal  "}),
        );
        assert_eq!(
            extract_sample_host(&ev_str).as_deref(),
            Some("prod-web-01.internal")
        );

        let ev_list = make_event(
            "splunk:e:2",
            "query.result",
            "splunk:search:a/b",
            Some("err"),
            json!({"host": ["  ", "prod-web-02", "prod-web-03"]}),
        );
        assert_eq!(
            extract_sample_host(&ev_list).as_deref(),
            Some("prod-web-02")
        );

        let long_host = "h".repeat(200);
        let ev_long = make_event(
            "splunk:e:3",
            "query.result",
            "splunk:search:a/b",
            Some("err"),
            json!({"host": long_host}),
        );
        assert_eq!(extract_sample_host(&ev_long).map(|h| h.len()), Some(120));
    }

    #[test]
    fn premasks_timestamps_uuids_ips_urls_hex_numbers_ids_and_preserves_kv() {
        let ev = make_event(
            "splunk:e:1",
            "query.result",
            "splunk:search:armageddon/gw",
            Some(
                "2026-12-20T10:01:02.123Z ERROR req=a9f3c12b \
                 uid=550e8400-e29b-41d4-a716-446655440000 \
                 peer=(10.0.1.8:5432) dur=45.6ms size=1024kb pct=99.5% \
                 pod=payments-api-7f8d9c6b4-x9k2p ptr=0xdeadbeef \
                 url=https://api.stripe.com/v1/charges/ch_3Nq8x2LkdIwHu7ix0/refund?expand=all \
                 ts=1734259000123 code=-42 tenant=acme_corp",
            ),
            json!({
                "index": "prod",
                "sourcetype": "gw:log",
                "host": "web-1",
                "pod": "payments-api-7f8d9c6b4-x9k2p",
                "query": "index=prod ERROR"
            }),
        );
        let norm = normalize_event(&bridge("splunk"), &ev);
        assert_eq!(norm.bucket.meta_key, "index=prod|sourcetype=gw:log");
        assert_eq!(
            norm.tokens,
            vec![
                "<TS>",
                "error",
                "req=<HEX>",
                "uid=<UUID>",
                "peer=<IP>",
                "dur=<NUM>",
                "size=<NUM>",
                "pct=<NUM>",
                "pod=<ID>",
                "ptr=<HEX>",
                "url=https://api.stripe.com/v1/charges/<*>/refund",
                "ts=<TS>",
                "code=<NUM>",
                "tenant=acme_corp",
            ]
        );
    }

    #[test]
    fn json_log_extraction_clusters_same_errors_and_separates_distinct_ones() {
        let b = bridge("splunk");
        let e1 = make_event(
            "splunk:e:1",
            "query.result",
            "splunk:search:armageddon/api",
            Some(
                r#"{"timestamp":"2026-12-20T10:01:02Z","level":"ERROR","service":"payments","request_id":"req_1111111111","host":"web-01","duration_ms":42,"error":{"type":"TimeoutError","code":504,"message":"upstream gateway timed out after 5000ms"}}"#,
            ),
            json!({"index": "prod", "host": "web-01"}),
        );
        let e2 = make_event(
            "splunk:e:2",
            "query.result",
            "splunk:search:armageddon/api",
            Some(
                r#"{"timestamp":"2026-12-20T10:01:09Z","level":"ERROR","service":"payments","request_id":"req_9999999999","host":"web-09","duration_ms":912,"error":{"type":"TimeoutError","code":504,"message":"upstream gateway timed out after 6200ms"}}"#,
            ),
            json!({"index": "prod", "host": "web-09"}),
        );
        let e3 = make_event(
            "splunk:e:3",
            "query.result",
            "splunk:search:armageddon/api",
            Some(
                r#"{"timestamp":"2026-12-20T10:01:10Z","level":"ERROR","service":"payments","request_id":"req_5555555555","host":"web-02","duration_ms":12,"error":{"type":"AuthError","code":401,"message":"invalid merchant signing key was rejected"}}"#,
            ),
            json!({"index": "prod", "host": "web-02"}),
        );

        let n1 = normalize_event(&b, &e1);
        let n2 = normalize_event(&b, &e2);
        let n3 = normalize_event(&b, &e3);
        assert_eq!(n1.tokens.len(), n3.tokens.len());

        let mut clusterer: DrainClusterer<usize> = DrainClusterer::new();
        let (c1, new1, _) = clusterer.match_or_insert(&n1, || 1);
        let (c2, new2, _) = clusterer.match_or_insert(&n2, || 1);
        let (c3, new3, _) = clusterer.match_or_insert(&n3, || 1);

        assert!(new1);
        assert!(!new2);
        assert_eq!(c1, c2);
        assert!(new3);
        assert_ne!(c1, c3);
        assert_eq!(clusterer.len(), 2);
    }

    #[test]
    fn multiline_stack_traces_of_different_depths_collapse_into_one_cluster() {
        let b = bridge("splunk");
        let short_trace = "java.sql.SQLTransientConnectionException: pool exhausted after 3000ms\n\
            \tat com.acme.db.Pool.acquire(Pool.java:142)\n\
            \tat com.acme.App.run(App.java:20)";
        let deep_trace = "java.sql.SQLTransientConnectionException: pool exhausted after 4500ms\n\
            \tat com.acme.db.Pool.acquire(Pool.java:142)\n\
            \tat com.acme.db.Repo.fetch(Repo.java:88)\n\
            \tat com.acme.pay.Service.charge(Service.java:211)\n\
            \tat com.acme.http.Handler.handle(Handler.java:77)\n\
            \tat com.acme.http.Server.dispatch(Server.java:302)";

        let e1 = make_event(
            "splunk:e:1",
            "query.result",
            "splunk:search:armageddon/db",
            Some(short_trace),
            json!({}),
        );
        let e2 = make_event(
            "splunk:e:2",
            "query.result",
            "splunk:search:armageddon/db",
            Some(deep_trace),
            json!({}),
        );

        let mut clusterer: DrainClusterer<usize> = DrainClusterer::new();
        let (c1, new1, _) = clusterer.match_or_insert(&normalize_event(&b, &e1), || 1);
        let (c2, new2, _) = clusterer.match_or_insert(&normalize_event(&b, &e2), || 1);
        assert!(new1);
        assert!(!new2);
        assert_eq!(c1, c2);
        assert_eq!(clusterer.len(), 1);
    }

    #[test]
    fn drain_auto_wildcards_unknown_dynamic_kv_and_subsequent_values_match_immediately() {
        let b = bridge("splunk");
        let make = |id: &str, tenant: &str, shard: usize| {
            make_event(
                id,
                "query.result",
                "splunk:search:armageddon/db",
                Some(&format!(
                    "2026-12-20T10:01:02Z ERROR tenant={tenant} timeout connecting to db shard {shard}"
                )),
                json!({"index": "prod"}),
            )
        };

        let mut clusterer: DrainClusterer<usize> = DrainClusterer::new();
        let (c1, new1, changed1) = clusterer.match_or_insert(
            &normalize_event(&b, &make("splunk:e:1", "acme_corp", 1)),
            || 1,
        );
        assert!(new1);
        assert!(!changed1);

        let (c2, new2, changed2) = clusterer.match_or_insert(
            &normalize_event(&b, &make("splunk:e:2", "globex_inc", 2)),
            || 1,
        );
        assert!(!new2);
        assert!(changed2);
        assert_eq!(c1, c2);
        assert_eq!(
            clusterer.get(c1).unwrap().template(),
            "<TS> error tenant=<*> timeout connecting to db shard <NUM>"
        );

        let (c3, new3, changed3) = clusterer.match_or_insert(
            &normalize_event(&b, &make("splunk:e:3", "initech", 9)),
            || 1,
        );
        assert!(!new3);
        assert!(!changed3);
        assert_eq!(c1, c3);
        assert_eq!(clusterer.len(), 1);
    }

    #[test]
    fn anti_over_merge_guardrails_protect_distinct_short_and_anchor_errors() {
        let b = bridge("splunk");
        let mut clusterer: DrainClusterer<usize> = DrainClusterer::new();

        // 1. Completely different errors of the exact same token length must NOT merge.
        let diff_a = make_event(
            "splunk:e:1",
            "query.result",
            "splunk:search:armageddon/api",
            Some("2026-12-20T10:01:02Z ERROR req=a9f3c12b connection refused by postgres db"),
            json!({}),
        );
        let diff_b = make_event(
            "splunk:e:2",
            "query.result",
            "splunk:search:armageddon/api",
            Some("2026-12-20T10:01:03Z ERROR req=dead1234 invalid jwt signature for user"),
            json!({}),
        );
        let n_a = normalize_event(&b, &diff_a);
        let n_b = normalize_event(&b, &diff_b);
        assert_eq!(n_a.tokens.len(), n_b.tokens.len());
        let (ca, new_a, _) = clusterer.match_or_insert(&n_a, || 1);
        let (cb, new_b, _) = clusterer.match_or_insert(&n_b, || 1);
        assert!(new_a && new_b);
        assert_ne!(ca, cb);

        // 2. Short 1-3 token errors must not collapse into wildcards.
        for (i, msg) in [
            "oom",
            "panic",
            "disk full",
            "disk busy",
            "error disk full",
            "error memory full",
        ]
        .iter()
        .enumerate()
        {
            let ev = make_event(
                &format!("splunk:s:{i}"),
                "query.result",
                "splunk:search:armageddon/short",
                Some(msg),
                json!({}),
            );
            let (_, is_new, _) = clusterer.match_or_insert(&normalize_event(&b, &ev), || 1);
            assert!(is_new, "short distinct message {msg:?} must stay separate");
        }

        // 3. Anchor error token (and protected anchor keys like `level=`) must not be wildcarded,
        // even when similarity and static ratios would otherwise pass.
        let anc_1 = make_event(
            "splunk:a:1",
            "query.result",
            "splunk:search:armageddon/anchor",
            Some("2026-12-20T10:01:02Z timeout connecting to primary billing database"),
            json!({}),
        );
        let anc_2 = make_event(
            "splunk:a:2",
            "query.result",
            "splunk:search:armageddon/anchor",
            Some("2026-12-20T10:01:03Z refused connecting to primary billing database"),
            json!({}),
        );
        let (c_anc1, new_anc1, _) = clusterer.match_or_insert(&normalize_event(&b, &anc_1), || 1);
        let (c_anc2, new_anc2, _) = clusterer.match_or_insert(&normalize_event(&b, &anc_2), || 1);
        assert!(new_anc1 && new_anc2);
        assert_ne!(c_anc1, c_anc2);

        let lvl_1 = make_event(
            "splunk:l:1",
            "query.result",
            "splunk:search:armageddon/anchor",
            Some("level=error connecting to primary billing database"),
            json!({}),
        );
        let lvl_2 = make_event(
            "splunk:l:2",
            "query.result",
            "splunk:search:armageddon/anchor",
            Some("level=warn connecting to primary billing database"),
            json!({}),
        );
        let (c_lvl1, new_lvl1, _) = clusterer.match_or_insert(&normalize_event(&b, &lvl_1), || 1);
        let (c_lvl2, new_lvl2, _) = clusterer.match_or_insert(&normalize_event(&b, &lvl_2), || 1);
        assert!(new_lvl1 && new_lvl2);
        assert_ne!(c_lvl1, c_lvl2);
    }

    #[test]
    fn template_round_trip_and_empty_event_fallback() {
        let tokens = vec!["error".into(), "tenant=<*>".into(), "<NUM>".into()];
        let s = template_string(&tokens);
        assert_eq!(s, "error tenant=<*> <NUM>");
        assert_eq!(parse_template(&s), tokens);

        let empty = make_event(
            "splunk:empty:1",
            "query.result",
            "splunk:search:armageddon/empty",
            None,
            json!({}),
        );
        let norm = normalize_event(&bridge("splunk"), &empty);
        assert_eq!(norm.tokens, vec!["<EMPTY>"]);
        assert_eq!(norm.bucket.token_len, 1);

        let mut clusterer: DrainClusterer<usize> = DrainClusterer::new();
        let (c1, new1, _) = clusterer.match_or_insert(&norm, || 1);
        let (c2, new2, _) = clusterer.match_or_insert(&norm, || 1);
        assert!(new1);
        assert!(!new2);
        assert_eq!(c1, c2);
    }
}
