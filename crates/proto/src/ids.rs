//! Identifiers (SPEC §6), and the other machine-read strings SPEC gives a form to.
//!
//! Each is a newtype that is checked whenever it is built, deserialising included, and keeps the
//! string exactly as it came. Ids are compared byte for byte (SPEC §6.1).

use std::borrow::Cow;
use std::fmt;
use std::str::FromStr;

use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::json;

use crate::limits::{InvalidValue, MAX_ID_BYTES, MAX_REVISION_CHARS};
use crate::macros::checked_string;

/// The characters a ref's `key` may hold: anything but whitespace and control characters
/// (SPEC §6.1), and not U+FEFF, which ECMAScript's `\s` counts as whitespace. The same set as
/// [`KEY_CHAR_CLASS`].
pub(crate) fn is_key_char(c: char) -> bool {
    !(c.is_whitespace() || c.is_control() || c == '\u{feff}')
}

/// [`is_key_char`] as a regular expression class that ECMAScript and the `regex` crate read alike:
/// the control characters, and Unicode's `White_Space` spelled out.
const KEY_CHAR_CLASS: &str =
    r"[^\x00-\x20\x7f-\xa0\u1680\u2000-\u200a\u2028\u2029\u202f\u205f\u3000\ufeff]";

/// Checks an ASCII grammar of the form `first rest*`, with a length in bytes.
pub(crate) fn ascii_grammar(
    value: &str,
    what: &str,
    first: fn(u8) -> bool,
    rest: fn(u8) -> bool,
    max: usize,
) -> Result<(), InvalidValue> {
    let mut bytes = value.bytes();
    let Some(head) = bytes.next() else {
        return Err(InvalidValue::invalid(what, "it is empty"));
    };
    if value.len() > max {
        return Err(InvalidValue::invalid(
            what,
            format_args!("it is {} bytes, at most {max} allowed", value.len()),
        ));
    }
    if !first(head) {
        return Err(InvalidValue::invalid(
            what,
            format_args!("it starts with {:?}", char::from(head)),
        ));
    }
    if let Some(c) = value
        .chars()
        .skip(1)
        .find(|c| !u8::try_from(*c).is_ok_and(rest))
    {
        return Err(InvalidValue::invalid(
            what,
            format_args!("it contains {c:?}"),
        ));
    }
    Ok(())
}

fn lower(b: u8) -> bool {
    b.is_ascii_lowercase()
}

fn lower_digit(b: u8) -> bool {
    b.is_ascii_lowercase() || b.is_ascii_digit()
}

fn system_rest(b: u8) -> bool {
    lower_digit(b) || b == b'-'
}

fn type_rest(b: u8) -> bool {
    lower_digit(b) || matches!(b, b'_' | b'.' | b'-')
}

pub(crate) fn alnum(b: u8) -> bool {
    b.is_ascii_alphanumeric()
}

fn check_system(value: &str) -> Result<(), InvalidValue> {
    ascii_grammar(value, "system", lower, system_rest, 32)
}

fn check_ref_type(value: &str) -> Result<(), InvalidValue> {
    ascii_grammar(value, "ref type", lower, type_rest, 32)
}

/// Checks that `value` is 1 to [`MAX_ID_BYTES`] bytes, with every character passing `allowed`.
fn check_free(
    value: &str,
    what: &str,
    allowed: fn(char) -> bool,
    max: usize,
) -> Result<(), InvalidValue> {
    if value.is_empty() {
        return Err(InvalidValue::invalid(what, "it is empty"));
    }
    if value.len() > max {
        return Err(InvalidValue::too_large(what, value.len(), max, "bytes"));
    }
    if let Some(c) = value.chars().find(|c| !allowed(*c)) {
        return Err(InvalidValue::invalid(
            what,
            format_args!("it contains {c:?}"),
        ));
    }
    Ok(())
}

fn not_control(c: char) -> bool {
    !c.is_control()
}

fn check_ref(value: &str) -> Result<(), InvalidValue> {
    if value.len() > MAX_ID_BYTES {
        return Err(InvalidValue::too_large(
            "ref",
            value.len(),
            MAX_ID_BYTES,
            "bytes",
        ));
    }
    let mut parts = value.splitn(3, ':');
    let (Some(system), Some(ref_type), Some(key)) = (parts.next(), parts.next(), parts.next())
    else {
        return Err(InvalidValue::invalid(
            "ref",
            format_args!("{value:?} isn't of the form system:type:key"),
        ));
    };
    check_system(system).map_err(|e| InvalidValue::invalid("ref", e))?;
    check_ref_type(ref_type).map_err(|e| InvalidValue::invalid("ref", e))?;
    if key.is_empty() {
        return Err(InvalidValue::invalid("ref", "its key is empty"));
    }
    if let Some(c) = key.chars().find(|c| !is_key_char(*c)) {
        return Err(InvalidValue::invalid(
            "ref",
            format_args!("its key contains {c:?}"),
        ));
    }
    Ok(())
}

checked_string! {
    /// The system of a ref, and a bridge's `system` in its hello (SPEC §6.1):
    /// `[a-z][a-z0-9-]{0,31}`, e.g. `slack` or `slack-acme`.
    pub struct System;
    check = check_system;
    schema = {"type": "string", "pattern": "^[a-z][a-z0-9-]{0,31}$"};
}

checked_string! {
    /// The type of a ref (SPEC §6.1): `[a-z][a-z0-9_.-]{0,31}`, e.g. `msg` or `issue`.
    pub struct RefType;
    check = check_ref_type;
    schema = {"type": "string", "pattern": "^[a-z][a-z0-9_.-]{0,31}$"};
}

checked_string! {
    /// A ref: one thing in an outside system, `system:type:key` (SPEC §6.1), at most 512 bytes.
    /// The key may contain `:` but no whitespace or control characters.
    pub struct Ref;
    check = check_ref;
    schema = {
        "type": "string",
        "pattern": format!("^[a-z][a-z0-9-]{{0,31}}:[a-z][a-z0-9_.-]{{0,31}}:{KEY_CHAR_CLASS}+$"),
        "maxLength": MAX_ID_BYTES,
        "description": "system:type:key (SPEC §6.1), at most 512 bytes"
    };
}

/// An event id has the ref syntax (SPEC §6.2).
pub type EventId = Ref;

impl Ref {
    /// Builds `system:type:key`.
    pub fn new(system: &System, ref_type: &RefType, key: &str) -> Result<Self, InvalidValue> {
        Self::try_from(format!("{system}:{ref_type}:{key}"))
    }

    /// The part before the first `:`.
    pub fn system(&self) -> &str {
        self.parts().0
    }

    /// The part between the first and the second `:`.
    pub fn ref_type(&self) -> &str {
        self.parts().1
    }

    /// Everything after the second `:`.
    pub fn key(&self) -> &str {
        self.parts().2
    }

    fn parts(&self) -> (&str, &str, &str) {
        let (system, rest) = self.0.split_once(':').unwrap_or((&self.0, ""));
        let (ref_type, key) = rest.split_once(':').unwrap_or((rest, ""));
        (system, ref_type, key)
    }
}

checked_string! {
    /// A bridge's id, chosen by the user (SPEC §6.3): `[a-z0-9][a-z0-9-]{0,39}`.
    pub struct BridgeId;
    check = |value| ascii_grammar(value, "bridge id", lower_digit, system_rest, 40);
    schema = {"type": "string", "pattern": "^[a-z0-9][a-z0-9-]{0,39}$"};
}

checked_string! {
    /// A scope id (SPEC §6.3): `[A-Za-z0-9:._/@#-]{1,200}`, stable across restarts.
    pub struct ScopeId;
    check = |value| {
        fn allowed(b: u8) -> bool {
            alnum(b) || matches!(b, b':' | b'.' | b'_' | b'/' | b'@' | b'#' | b'-')
        }
        ascii_grammar(value, "scope id", allowed, allowed, 200)
    };
    schema = {"type": "string", "pattern": "^[A-Za-z0-9:._/@#-]{1,200}$"};
}

checked_string! {
    /// A scan report's id (SPEC §6.3): `[A-Za-z0-9_-]{1,128}`, unique per bridge.
    pub struct ScanId;
    check = |value| {
        fn allowed(b: u8) -> bool {
            alnum(b) || matches!(b, b'_' | b'-')
        }
        ascii_grammar(value, "scan id", allowed, allowed, 128)
    };
    schema = {"type": "string", "pattern": "^[A-Za-z0-9_-]{1,128}$"};
}

/// Checks `prefix` followed by exactly 26 ASCII letters and digits (a ULID, SPEC §6.3).
pub(crate) fn check_prefixed_ulid(
    value: &str,
    what: &str,
    prefix: &str,
) -> Result<(), InvalidValue> {
    let Some(rest) = value.strip_prefix(prefix) else {
        return Err(InvalidValue::invalid(
            what,
            format_args!("it doesn't start with {prefix:?}"),
        ));
    };
    if rest.len() != 26 || !rest.bytes().all(alnum) {
        return Err(InvalidValue::invalid(
            what,
            format_args!("{prefix:?} must be followed by 26 letters and digits"),
        ));
    }
    Ok(())
}

checked_string! {
    /// An action's idempotency key, made by the daemon (SPEC §6.3): `act_` and a ULID.
    pub struct IdempotencyKey;
    check = |value| check_prefixed_ulid(value, "idempotency key", "act_");
    schema = {"type": "string", "pattern": "^act_[A-Za-z0-9]{26}$"};
}

checked_string! {
    /// A request's id, made by the daemon (SPEC §6.3): `req_` and a ULID.
    pub struct RequestId;
    check = |value| check_prefixed_ulid(value, "request id", "req_");
    schema = {"type": "string", "pattern": "^req_[A-Za-z0-9]{26}$"};
}

checked_string! {
    /// A settings revision, made by the bridge (SPEC §6.3): opaque, at most 128 characters.
    pub struct Revision;
    check = |value| {
        let chars = value.chars().count();
        if chars > MAX_REVISION_CHARS {
            return Err(InvalidValue::invalid(
                "revision",
                format_args!("it is {chars} characters, at most {MAX_REVISION_CHARS} allowed"),
            ));
        }
        Ok(())
    };
    schema = {"type": "string", "maxLength": MAX_REVISION_CHARS};
}

checked_string! {
    /// An id SPEC gives no grammar: a scan's `run_id`, a receipt's `external_id`, a proposal's id,
    /// a source's user id. 1 to 512 bytes (SPEC §18), no control characters.
    pub struct OpaqueId;
    check = |value| check_free(value, "id", not_control, MAX_ID_BYTES);
    schema = {
        "type": "string",
        "pattern": r"^[^\x00-\x1f\x7f-\x9f]+$",
        "maxLength": MAX_ID_BYTES,
        "description": "At most 512 bytes of UTF-8, no control characters"
    };
}

checked_string! {
    /// A name a machine reads: a key of an event's `fields`, a setting, a precondition, a ticket
    /// status. 1 to 512 bytes, no control characters.
    pub struct Name;
    check = |value| check_free(value, "name", not_control, MAX_ID_BYTES);
    schema = {
        "type": "string",
        "pattern": r"^[^\x00-\x1f\x7f-\x9f]+$",
        "maxLength": MAX_ID_BYTES,
        "description": "At most 512 bytes of UTF-8, no control characters"
    };
}

checked_string! {
    /// A git branch name: 1 to 512 bytes, no whitespace or control characters.
    pub struct BranchName;
    check = |value| check_free(value, "branch name", is_key_char, MAX_ID_BYTES);
    schema = {
        "type": "string",
        "pattern": format!("^{KEY_CHAR_CLASS}+$"),
        "maxLength": MAX_ID_BYTES,
        "description": "At most 512 bytes of UTF-8, no whitespace or control characters"
    };
}

checked_string! {
    /// A file's path in a repository: not empty, no control characters.
    pub struct RepoPath;
    check = |value| check_free(value, "path", not_control, usize::MAX);
    schema = {"type": "string", "pattern": r"^[^\x00-\x1f\x7f-\x9f]+$"};
}

checked_string! {
    /// A commit SHA: 7 to 64 hexadecimal digits.
    pub struct CommitSha;
    check = |value| {
        fn hex(b: u8) -> bool {
            b.is_ascii_hexdigit()
        }
        if value.len() < 7 {
            return Err(InvalidValue::invalid("commit sha", "it is shorter than 7 digits"));
        }
        ascii_grammar(value, "commit sha", hex, hex, 64)
    };
    schema = {"type": "string", "pattern": "^[0-9a-fA-F]{7,64}$"};
}

checked_string! {
    /// A link: any string without control characters. Only an absolute `http` or `https` URL is
    /// shown as a link (SPEC §19), which [`Link::web`] tells; an odd link never rejects an event.
    pub struct Link;
    check = |value| check_free(value, "link", not_control, usize::MAX);
    schema = {"type": "string", "pattern": r"^[^\x00-\x1f\x7f-\x9f]+$"};
}

impl Link {
    /// The link, when it is an absolute `http` or `https` URL with a host.
    pub fn web(&self) -> Option<&str> {
        let rest = strip_prefix_ignoring_case(&self.0, "https://")
            .or_else(|| strip_prefix_ignoring_case(&self.0, "http://"))?;
        let host_ends = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let has_host = rest.get(..host_ends).is_some_and(|h| !h.is_empty());
        let no_space = !self.0.chars().any(char::is_whitespace);
        (has_host && no_space).then_some(self.0.as_str())
    }
}

fn strip_prefix_ignoring_case<'a>(value: &'a str, prefix: &str) -> Option<&'a str> {
    let head = value.get(..prefix.len())?;
    if head.eq_ignore_ascii_case(prefix) {
        value.get(prefix.len()..)
    } else {
        None
    }
}

const LOOPBACK_HOSTS: [&str; 3] = ["127.0.0.1", "[::1]", "localhost"];

/// Allowed characters in a `LoopbackUrl` path segment: `KEY_CHAR_CLASS` without path/query/
/// fragment/escape delimiters (`/`, `?`, `#`, `\`, `%`).
const LOOPBACK_SEG_CHAR: &str =
    r"[^/?#\\%\x00-\x20\x7f-\xa0\u1680\u2000-\u200a\u2028\u2029\u202f\u205f\u3000\ufeff]";
/// Same as [`LOOPBACK_SEG_CHAR`] without `.`, so `.` and `..` segments are rejected without
/// regex lookahead.
const LOOPBACK_NON_DOT: &str =
    r"[^./?#\\%\x00-\x20\x7f-\xa0\u1680\u2000-\u200a\u2028\u2029\u202f\u205f\u3000\ufeff]";

fn is_loopback_path_char(c: char) -> bool {
    is_key_char(c) && !matches!(c, '?' | '#' | '\\' | '%')
}

fn check_loopback(value: &str) -> Result<(), InvalidValue> {
    let what = "loopback URL";
    let Some(rest) = value.strip_prefix("http://") else {
        return Err(InvalidValue::invalid(
            what,
            "it must start with http:// (SPEC §3)",
        ));
    };
    let Some(after_host) = LOOPBACK_HOSTS.iter().find_map(|h| rest.strip_prefix(h)) else {
        return Err(InvalidValue::invalid(
            what,
            "its host must be 127.0.0.1, [::1] or localhost (SPEC §3)",
        ));
    };
    let (port, path) = match after_host.strip_prefix(':') {
        Some(port_and_path) => {
            let end = port_and_path.find('/').unwrap_or(port_and_path.len());
            let (port, path) = port_and_path.split_at_checked(end).unwrap_or(("", ""));
            (Some(port), path)
        }
        None => (None, after_host),
    };
    if let Some(port) = port {
        let digits =
            !port.is_empty() && port.len() <= 5 && port.bytes().all(|b| b.is_ascii_digit());
        if !digits || port.parse::<u16>().map_or(true, |p| p == 0) {
            return Err(InvalidValue::invalid(
                what,
                format_args!("{port:?} isn't a port"),
            ));
        }
    }
    if !path.is_empty() && !path.starts_with('/') {
        return Err(InvalidValue::invalid(
            what,
            "its host must be 127.0.0.1, [::1] or localhost (SPEC §3)",
        ));
    }
    if let Some(c) = path.chars().find(|c| !is_loopback_path_char(*c)) {
        return Err(InvalidValue::invalid(
            what,
            format_args!("its path contains {c:?}"),
        ));
    }
    if let Some(rest) = path.strip_prefix('/')
        && !rest.is_empty()
    {
        let trimmed = rest.strip_suffix('/').unwrap_or(rest);
        if trimmed.is_empty()
            || trimmed
                .split('/')
                .any(|s| s.is_empty() || s == "." || s == "..")
        {
            return Err(InvalidValue::invalid(
                what,
                "its path must not contain empty, '.' or '..' segments",
            ));
        }
    }
    Ok(())
}

fn loopback_pattern() -> String {
    let seg = format!(
        "({LOOPBACK_NON_DOT}{LOOPBACK_SEG_CHAR}*|\\.{LOOPBACK_NON_DOT}{LOOPBACK_SEG_CHAR}*|\\.\\.{LOOPBACK_SEG_CHAR}+)"
    );
    format!(r"^http://(127\.0\.0\.1|\[::1\]|localhost)(:[0-9]{{1,5}})?((/{seg})*/?)?$")
}

checked_string! {
    /// A bridge's `base_url`: plain `http` to `127.0.0.1`, `[::1]` or `localhost`, with an optional
    /// port and clean path prefix (SPEC §3).
    pub struct LoopbackUrl;
    check = check_loopback;
    schema = {
        "type": "string",
        "pattern": loopback_pattern()
    };
}

impl LoopbackUrl {
    /// The URL of an endpoint below this base: `endpoint("/v1/health")`.
    pub fn endpoint(&self, path: &str) -> String {
        let base = self.0.trim_end_matches('/');
        let path = path.trim_start_matches('/');
        format!("{base}/{path}")
    }
}

/// A protocol version, `1.<minor>` (SPEC §5). Only major version 1 exists.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ProtocolVersion {
    minor: u32,
}

impl ProtocolVersion {
    /// The version this crate implements.
    pub const CURRENT: Self = Self { minor: 0 };

    /// Version `1.minor`.
    pub const fn v1(minor: u32) -> Self {
        Self { minor }
    }

    /// Always 1.
    pub const fn major(self) -> u32 {
        1
    }

    pub const fn minor(self) -> u32 {
        self.minor
    }
}

impl FromStr for ProtocolVersion {
    type Err = InvalidValue;

    fn from_str(value: &str) -> Result<Self, InvalidValue> {
        let invalid = || {
            InvalidValue::invalid(
                "protocol version",
                format_args!("{value:?} isn't 1.<minor>"),
            )
        };
        let minor = value.strip_prefix("1.").ok_or_else(invalid)?;
        let digits = !minor.is_empty() && minor.bytes().all(|b| b.is_ascii_digit());
        if !digits || (minor.len() > 1 && minor.starts_with('0')) {
            return Err(invalid());
        }
        let minor = minor.parse().map_err(|_| invalid())?;
        Ok(Self { minor })
    }
}

impl fmt::Display for ProtocolVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "1.{}", self.minor)
    }
}

impl Serialize for ProtocolVersion {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for ProtocolVersion {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        value.parse().map_err(serde::de::Error::custom)
    }
}

impl JsonSchema for ProtocolVersion {
    fn schema_name() -> Cow<'static, str> {
        "ProtocolVersion".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        crate::serde_util::schema(json!({"type": "string", "pattern": "^1\\.(0|[1-9][0-9]{0,8})$"}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_key_class_and_is_key_char_agree_on_every_code_point() {
        let class = regex::Regex::new(&format!("^{KEY_CHAR_CLASS}$")).unwrap();
        for c in (0..=0x10_ffff_u32).filter_map(char::from_u32) {
            let mut buf = [0; 4];
            assert_eq!(
                class.is_match(c.encode_utf8(&mut buf)),
                is_key_char(c),
                "U+{:04X}",
                c as u32
            );
        }
    }

    #[test]
    fn every_canonical_ref_in_spec_6_1_parses() {
        for (text, system, ref_type, key) in [
            (
                "slack:msg:C0123:1734259200.000100",
                "slack",
                "msg",
                "C0123:1734259200.000100",
            ),
            ("slack:channel:C0123", "slack", "channel", "C0123"),
            ("slack:user:U0DANA", "slack", "user", "U0DANA"),
            ("jira:issue:PAY-42", "jira", "issue", "PAY-42"),
            (
                "jira:comment:PAY-42:10017",
                "jira",
                "comment",
                "PAY-42:10017",
            ),
            ("gitlab:mr:pay/api!123", "gitlab", "mr", "pay/api!123"),
            (
                "gitlab:note:pay/api!123:9981",
                "gitlab",
                "note",
                "pay/api!123:9981",
            ),
            (
                "gitlab:commit:pay/api@0123456789abcdef0123456789abcdef01234567",
                "gitlab",
                "commit",
                "pay/api@0123456789abcdef0123456789abcdef01234567",
            ),
            (
                "gitlab:pipeline:pay/api#5521",
                "gitlab",
                "pipeline",
                "pay/api#5521",
            ),
            ("gitlab:project:pay/api", "gitlab", "project", "pay/api"),
            ("github:pr:acme/api#77", "github", "pr", "acme/api#77"),
            (
                "splunk:search:payments/refund_errors",
                "splunk",
                "search",
                "payments/refund_errors",
            ),
            (
                "splunk:fired:payments/errors:sch_1734",
                "splunk",
                "fired",
                "payments/errors:sch_1734",
            ),
            ("slack-acme:msg:C1:1.2", "slack-acme", "msg", "C1:1.2"),
            (
                "jira:transition:PAY-42:2026-12-15T10:00:00Z:In_Review",
                "jira",
                "transition",
                "PAY-42:2026-12-15T10:00:00Z:In_Review",
            ),
        ] {
            let parsed = Ref::try_from(text).unwrap_or_else(|e| panic!("{text}: {e}"));
            assert_eq!(
                (parsed.system(), parsed.ref_type(), parsed.key()),
                (system, ref_type, key)
            );
        }
    }

    #[test]
    fn the_url_ref_form_is_a_ref() {
        // SPEC §6.1: `url:<absolute URL>`. The URL's scheme becomes the type and the rest the key.
        let r = Ref::try_from("url:https://acme.dev/x").unwrap();
        assert_eq!(
            (r.system(), r.ref_type(), r.key()),
            ("url", "https", "//acme.dev/x")
        );
    }

    #[test]
    fn a_ref_over_512_bytes_is_too_large_and_one_at_512_is_fine() {
        let at_limit = format!("a:b:{}", "k".repeat(MAX_ID_BYTES - 4));
        assert!(Ref::try_from(at_limit.as_str()).is_ok());
        let over = format!("{at_limit}k");
        let err = Ref::try_from(over).unwrap_err();
        assert!(err.is_too_large(), "{err}");
    }

    #[test]
    fn malformed_ids_are_invalid_not_too_large() {
        for bad in [
            "",
            "slack",
            "slack:msg",
            "slack:msg:",
            "Slack:msg:x",
            "slack:Msg:x",
            "slack:msg:a b",
            "slack:msg:a\u{0}b",
            "1slack:msg:x",
        ] {
            let err = Ref::try_from(bad).unwrap_err();
            assert!(!err.is_too_large(), "{bad:?}");
        }
        assert!(BridgeId::try_from("a".repeat(41)).is_err());
        assert!(BridgeId::try_from("0slack").is_ok());
        assert!(ScopeId::try_from("x".repeat(201)).is_err());
        assert!(IdempotencyKey::try_from("act_01JFAX3K6Q0W8M9V2B7N4C5D1").is_err());
        assert!(IdempotencyKey::try_from("act_01JFAX3K6Q0W8M9V2B7N4C5D1E").is_ok());
        assert!(RequestId::try_from("act_01JFAX7Z9Y8X7W6V5U4T3S2R1Q").is_err());
    }

    #[test]
    fn loopback_urls() {
        for good in [
            "http://127.0.0.1:47900",
            "http://[::1]:1",
            "http://localhost",
            "http://localhost:65535/bridge/",
            "http://127.0.0.1",
            "http://127.0.0.1:47900/",
            "http://127.0.0.1:47900/v1.0/a_b-c",
        ] {
            assert!(LoopbackUrl::try_from(good).is_ok(), "{good}");
        }
        for bad in [
            "https://127.0.0.1:1",
            "http://bridges.acme.dev",
            "http://127.0.0.1:0",
            "http://127.0.0.1:65536",
            "http://127.0.0.1.evil.dev",
            "http://localhost:80x",
            "http://127.0.0.1:47900/a b",
            "http://127.0.0.10",
            "http://127.0.0.1:47900/foo?x=1",
            "http://127.0.0.1:47900/foo#",
            "http://127.0.0.1:47900/foo\\bar",
            "http://127.0.0.1:47900/foo%2e%2e/bar",
            "http://127.0.0.1:47900/foo%2fbar",
            "http://127.0.0.1:47900/.",
            "http://127.0.0.1:47900/..",
            "http://127.0.0.1:47900/a/../b",
            "http://127.0.0.1:47900/a/./b",
            "http://127.0.0.1:47900//",
            "http://127.0.0.1:47900/a//b",
            "http://127.0.0.1?x=1",
            "http://127.0.0.1#frag",
        ] {
            assert!(LoopbackUrl::try_from(bad).is_err(), "{bad}");
        }
        let base = LoopbackUrl::try_from("http://127.0.0.1:47900/").unwrap();
        assert_eq!(
            base.endpoint("/v1/health"),
            "http://127.0.0.1:47900/v1/health"
        );
    }

    #[test]
    fn links_tell_web_urls() {
        assert_eq!(
            Link::try_from("https://acme.slack.com/x").unwrap().web(),
            Some("https://acme.slack.com/x")
        );
        assert_eq!(Link::try_from("HTTP://h").unwrap().web(), Some("HTTP://h"));
        assert_eq!(Link::try_from("javascript:alert(1)").unwrap().web(), None);
        assert_eq!(Link::try_from("https:///nohost").unwrap().web(), None);
        assert_eq!(
            Link::try_from("http://é.dev").unwrap().web(),
            Some("http://é.dev")
        );
        assert!(Link::try_from("a\nb").is_err());
    }

    #[test]
    fn protocol_versions() {
        assert_eq!(
            "1.0".parse::<ProtocolVersion>().unwrap(),
            ProtocolVersion::CURRENT
        );
        assert_eq!("1.12".parse::<ProtocolVersion>().unwrap().minor(), 12);
        for bad in ["1", "1.", "2.0", "1.01", "1.x", "v1.0", "1.0.0"] {
            assert!(bad.parse::<ProtocolVersion>().is_err(), "{bad}");
        }
        assert_eq!(
            serde_json::to_string(&ProtocolVersion::v1(3)).unwrap(),
            "\"1.3\""
        );
    }

    #[test]
    fn ids_round_trip_through_serde_unchanged() {
        let r: Ref = serde_json::from_str("\"jira:issue:PAY-42\"").unwrap();
        assert_eq!(serde_json::to_string(&r).unwrap(), "\"jira:issue:PAY-42\"");
        let err = serde_json::from_str::<Ref>("\"jira:issue\"").unwrap_err();
        assert!(err.to_string().contains("not a valid ref"), "{err}");
    }
}
