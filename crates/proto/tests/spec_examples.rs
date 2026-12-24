//! SPEC.md, the types and the schemas can't drift apart: every JSON example in SPEC.md is read
//! into its type, by section, must survive a round trip, and must pass its schema in
//! `protocol/v1/schemas/`; a break the parser refuses, the schema refuses too; every kind §15
//! names must be a standard kind here, and the other way round.

// Tests state what they expect with `unwrap`, as clippy.toml allows inside `#[test]`; this
// file's helpers are test code too.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeSet;
use std::fmt::Debug;

use armageddon_proto::error::{Problem, from_value};
use armageddon_proto::schemas;
use armageddon_proto::settings::SettingsSchema;
use armageddon_proto::{
    ActionReply, ActionRequest, CheckRequest, CheckResponse, CoverageResponse, ErrorBody, Event,
    EventsResponse, Health, Hello, HelloResponse, Outcome, PushResponse, RequestCall, RequestReply,
    ScanReport, SettingsGet, SettingsPut, SettingsPutReply, StandardActionKind, StandardEventKind,
    StandardRequestKind, StatusPush,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};

const SPEC: &str = include_str!("../../../protocol/v1/SPEC.md");

/// The section a heading opens: `8.1` for `### 8.1 …`, `14` for `## 14. …`.
fn heading(line: &str) -> Option<String> {
    let rest = line
        .strip_prefix("### ")
        .or_else(|| line.strip_prefix("## "))?;
    let number = rest.split_whitespace().next()?.trim_end_matches('.');
    number
        .chars()
        .all(|c| c.is_ascii_digit() || c == '.')
        .then(|| number.to_owned())
}

/// Every ```json block of SPEC.md, as (section, index in the section, text).
fn json_blocks() -> Vec<(String, usize, String)> {
    let mut blocks = Vec::new();
    let mut section = String::new();
    let mut index = 0;
    let mut current: Option<String> = None;
    for line in SPEC.lines() {
        match &mut current {
            Some(text) if line.trim_start().starts_with("```") => {
                blocks.push((section.clone(), index, std::mem::take(text)));
                index += 1;
                current = None;
            }
            Some(text) => {
                text.push_str(line);
                text.push('\n');
            }
            None if line.trim_start() == "```json" => current = Some(String::new()),
            None => {
                if let Some(next) = heading(line) {
                    section = next;
                    index = 0;
                }
            }
        }
    }
    blocks
}

/// Reads `example` as `T`, checks it, writes it back and reads it again; then reads it once more
/// with an unknown field added to every object.
fn round_trip<T>(example: &Value, check: fn(&T) -> Vec<Problem>) -> Result<(), String>
where
    T: DeserializeOwned + Serialize + PartialEq + Debug,
{
    let typed: T =
        from_value(example.clone()).map_err(|e| format!("doesn't read: {e} at {:?}", e.field))?;
    let problems = check(&typed);
    if !problems.is_empty() {
        return Err(format!("reads, but check() finds {problems:?}"));
    }
    let written = serde_json::to_value(&typed).map_err(|e| e.to_string())?;
    let again: T =
        from_value(written.clone()).map_err(|e| format!("its own output doesn't read: {e}"))?;
    if again != typed {
        return Err(format!("changes in a round trip:\n{typed:?}\n{again:?}"));
    }
    covers(example, &written, "").map_err(|e| format!("the output lost {e}: {written}"))?;

    let mut with_unknown = example.clone();
    add_unknown(&mut with_unknown);
    let tolerant: T = from_value(with_unknown)
        .map_err(|e| format!("an unknown field breaks it: {e} at {:?}", e.field))?;
    let mut tolerant_written = serde_json::to_value(&tolerant).map_err(|e| e.to_string())?;
    remove_unknown(&mut tolerant_written);
    let tolerant: T = from_value(tolerant_written).map_err(|e| e.to_string())?;
    if tolerant != typed {
        return Err(format!(
            "an unknown field changes it:\n{typed:?}\n{tolerant:?}"
        ));
    }
    Ok(())
}

const UNKNOWN: &str = "zz_unknown";

fn add_unknown(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.values_mut().for_each(add_unknown);
            map.insert(UNKNOWN.to_owned(), json!("zz"));
        }
        Value::Array(items) => items.iter_mut().for_each(add_unknown),
        _ => {}
    }
}

fn remove_unknown(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.remove(UNKNOWN);
            map.values_mut().for_each(remove_unknown);
        }
        Value::Array(items) => items.iter_mut().for_each(remove_unknown),
        _ => {}
    }
}

/// Every value of `example` is in `output`. A `null`, `false`, `[]` or `{}` may be left out,
/// since leaving it out means the same (SPEC §3).
fn covers(example: &Value, output: &Value, path: &str) -> Result<(), String> {
    match (example, output) {
        (Value::Object(want), Value::Object(have)) => {
            for (key, value) in want {
                let at = format!("{path}.{key}");
                match have.get(key) {
                    Some(got) => covers(value, got, &at)?,
                    None if is_empty(value) => {}
                    None => return Err(at),
                }
            }
            Ok(())
        }
        (Value::Array(want), Value::Array(have)) if want.len() == have.len() => want
            .iter()
            .zip(have)
            .enumerate()
            .try_for_each(|(i, (w, h))| covers(w, h, &format!("{path}[{i}]"))),
        (Value::Number(want), Value::Number(have)) if want.as_f64() == have.as_f64() => Ok(()),
        (want, have) if want == have => Ok(()),
        _ => Err(path.to_owned()),
    }
}

fn is_empty(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(false) => true,
        Value::Array(items) => items.is_empty(),
        Value::Object(map) => map.is_empty(),
        _ => false,
    }
}

fn no_check<T>(_: &T) -> Vec<Problem> {
    Vec::new()
}

/// Reads one example and says what was wrong with it.
type Reader = fn(&Value) -> Result<(), String>;

/// The type each ```json block of SPEC.md is an example of.
fn reader(section: &str, index: usize) -> Option<Reader> {
    Some(match (section, index) {
        ("8.1", 0) => |v| round_trip::<Hello>(v, Hello::check),
        ("8.1", 1) => |v| round_trip::<HelloResponse>(v, no_check),
        ("8.2", 0) => |v| round_trip::<EventsResponse>(v, no_check),
        ("8.6", 0) => |v| round_trip::<CoverageResponse>(v, no_check),
        ("9.2", 0) => |v| round_trip::<SettingsGet>(v, no_check),
        ("9.3", 0) => |v| round_trip::<SettingsPut>(v, no_check),
        ("9.4", 0) => |v| {
            round_trip::<ActionRequest>(v, |action| match action.standard_payload() {
                Some(Ok(_)) => Vec::new(),
                other => vec![Problem::new("payload", format!("{other:?}"))],
            })
        },
        ("9.6", 0) | ("11.5", 0) => |v| {
            round_trip::<RequestCall>(v, |call| match call.standard_params() {
                Some(Ok(_)) => Vec::new(),
                other => vec![Problem::new("params", format!("{other:?}"))],
            })
        },
        ("9.7", 0) => |v| round_trip::<CheckRequest>(v, no_check),
        ("9.7", 1) => |v| round_trip::<CheckResponse>(v, no_check),
        ("10.1", 0) => |v| round_trip::<Event>(v, Event::check),
        ("11.1", 0) => |v| round_trip::<ScanReport>(v, ScanReport::check),
        ("12.4", 0) | ("12.5", 0) | ("13.3", 0) => |v| round_trip::<Outcome>(v, Outcome::check),
        ("14", 0) => |v| {
            let form = SettingsSchema::read(v);
            if form.has_raw() {
                return Err(format!("parts of it are outside the subset: {form:?}"));
            }
            if form.secret_paths() != ["api_token"] {
                return Err(format!("secrets: {:?}", form.secret_paths()));
            }
            Ok(())
        },
        ("16.1", 0 | 1) => |v| round_trip::<ErrorBody>(v, no_check),
        _ => return None,
    })
}

#[test]
fn every_json_example_reads_as_its_type() {
    let blocks = json_blocks();
    // Every mapped example is still there: a removed or renamed section shows here.
    let found: Vec<(&str, usize)> = blocks.iter().map(|(s, i, _)| (s.as_str(), *i)).collect();
    let expected = [
        ("8.1", 0),
        ("8.1", 1),
        ("8.2", 0),
        ("8.6", 0),
        ("9.2", 0),
        ("9.3", 0),
        ("9.4", 0),
        ("9.6", 0),
        ("9.7", 0),
        ("9.7", 1),
        ("10.1", 0),
        ("11.1", 0),
        ("11.5", 0),
        ("12.4", 0),
        ("12.5", 0),
        ("13.3", 0),
        ("14", 0),
        ("16.1", 0),
        ("16.1", 1),
    ];
    assert_eq!(found, expected);
    let mut failures = Vec::new();
    for (section, index, text) in blocks {
        let Some(read) = reader(&section, index) else {
            failures.push(format!(
                "§{section} block {index}: no type is mapped to it in this test"
            ));
            continue;
        };
        let value: Value = match serde_json::from_str(&text) {
            Ok(value) => value,
            Err(e) => {
                failures.push(format!("§{section} block {index}: isn't JSON: {e}"));
                continue;
            }
        };
        if let Err(e) = read(&value) {
            failures.push(format!("§{section} block {index}: {e}"));
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

/// SPEC's one-line examples, verbatim: each must still be in SPEC.md, and read as its type.
#[test]
fn every_inline_example_reads_as_its_type() {
    fn inline<T: DeserializeOwned + Serialize + PartialEq + Debug>(text: &str, schema: &str) {
        assert!(SPEC.contains(text), "SPEC.md no longer says {text}");
        let value: Value = serde_json::from_str(text).unwrap();
        round_trip::<T>(&value, no_check).unwrap_or_else(|e| panic!("{text}: {e}"));
        passes(schema, &value).unwrap_or_else(|e| panic!("{text}: {e}"));
    }
    inline::<StatusPush>(
        r#"{ "state": "degraded", "message": "Rate-limited by Slack until 10:40", "until": "2026-12-15T10:40:00Z" }"#,
        "status.json",
    );
    inline::<PushResponse>(
        r#"{ "accepted": 1, "rejected": [] }"#,
        "outcomes-response.json",
    );
    inline::<Health>(
        r#"{ "state": "ok", "message": null, "version": "0.3.1" }"#,
        "health-response.json",
    );
    inline::<SettingsPutReply>(
        r#"{ "revision": "r18", "restart_required": false }"#,
        "settings-put-response.json",
    );
    inline::<SettingsPutReply>(
        r#"{ "revision": "r1", "restart_required": false }"#,
        "settings-put-response.json",
    );
    inline::<ActionReply>(r#"{ "status": "accepted" }"#, "action-reply.json");
    inline::<ActionReply>(r#"{ "status": "pending" }"#, "action-reply.json");
    inline::<RequestReply>(r#"{ "status": "accepted" }"#, "request-reply.json");
    inline::<RequestReply>(r#"{ "status": "pending" }"#, "request-reply.json");
    inline::<armageddon_proto::requests::PingResult>(
        r#"{ "pong": true }"#,
        "request-result/test.ping.json",
    );
    inline::<armageddon_proto::payloads::TestEcho>(
        r#"{ "text": "…" }"#,
        "action-payload/test.echo.json",
    );
    // A receipt is part of action.json's outcome, not a file of its own.
    assert!(SPEC.contains(r#"{ "external_id": "echo-<n>" }"#));
    round_trip::<armageddon_proto::Receipt>(&json!({ "external_id": "echo-<n>" }), no_check)
        .unwrap();

    // §8.3's example elides its error; the rest is SPEC's.
    assert!(SPEC.contains(r#"{ "accepted": 3, "rejected": [ { "index": 1, "error": { … } } ] }"#));
    let scans = json!({ "accepted": 3, "rejected": [ { "index": 1, "error": { "code": "invalid_field", "message": "m" } } ] });
    round_trip::<PushResponse>(&scans, no_check).unwrap();
    passes("scans-response.json", &scans).unwrap();
}

/// The kinds in the first column of the tables of a section, split at `/`.
fn kinds_in(section: &str) -> BTreeSet<String> {
    let mut current = String::new();
    let mut kinds = BTreeSet::new();
    for line in SPEC.lines() {
        if let Some(next) = heading(line) {
            current = next;
            continue;
        }
        if current != section {
            continue;
        }
        let Some(cell) = line
            .strip_prefix("| `")
            .and_then(|rest| rest.split(" |").next())
        else {
            continue;
        };
        for kind in cell.split(" / ") {
            kinds.insert(kind.trim_matches('`').to_owned());
        }
    }
    kinds
}

#[test]
fn the_kinds_of_spec_15_are_the_standard_kinds() {
    let names = |all: &[&str]| all.iter().map(|k| (*k).to_owned()).collect::<BTreeSet<_>>();
    let events: Vec<&str> = StandardEventKind::ALL.iter().map(|k| k.as_str()).collect();
    let actions: Vec<&str> = StandardActionKind::ALL.iter().map(|k| k.as_str()).collect();
    let requests: Vec<&str> = StandardRequestKind::ALL
        .iter()
        .map(|k| k.as_str())
        .collect();
    assert_eq!(kinds_in("15.1"), names(&events));
    assert_eq!(kinds_in("15.2"), names(&actions));
    assert_eq!(kinds_in("13.4"), names(&requests));
    // And each fits the grammar of §15, which the kinds' own types check.
    for kind in kinds_in("15.1") {
        armageddon_proto::EventKind::try_from(kind.as_str()).unwrap();
    }
    for kind in kinds_in("15.2") {
        armageddon_proto::ActionKind::try_from(kind.as_str()).unwrap();
    }
    for kind in kinds_in("13.4") {
        armageddon_proto::RequestKind::try_from(kind.as_str()).unwrap();
    }
    // The vendor examples of §15.4 are kinds too.
    for vendor in [
        "x.slack.huddle_started",
        "x.jira.sprint_started",
        "x.splunk.notable",
    ] {
        assert!(SPEC.contains(vendor));
        assert!(
            armageddon_proto::EventKind::try_from(vendor)
                .unwrap()
                .vendor()
                .is_some()
        );
    }
}

/// The generated schema at `path` under `protocol/v1/schemas/`, as a validator that checks
/// formats (`date-time` among them).
fn validator(path: &str) -> jsonschema::Validator {
    let file = schemas::files()
        .into_iter()
        .find(|file| file.path == path)
        .unwrap_or_else(|| panic!("no schema file {path}"));
    jsonschema::options()
        .should_validate_formats(true)
        .build(&file.schema)
        .unwrap_or_else(|e| panic!("{path} doesn't build: {e}"))
}

/// Whether `value` passes the schema at `path`, alone and with an unknown field in every object.
fn passes(path: &str, value: &Value) -> Result<(), String> {
    let validator = validator(path);
    let errors = |value: &Value| {
        validator
            .iter_errors(value)
            .map(|e| format!("{} at {}", e, e.instance_path()))
            .collect::<Vec<_>>()
    };
    let found = errors(value);
    if !found.is_empty() {
        return Err(format!("fails {path}: {found:?}"));
    }
    let mut with_unknown = value.clone();
    add_unknown(&mut with_unknown);
    let found = errors(&with_unknown);
    if !found.is_empty() {
        return Err(format!("fails {path} with an unknown field: {found:?}"));
    }
    Ok(())
}

/// The schema file each ```json block of SPEC.md must pass. §14's example is a settings schema,
/// which hello.json takes as any object.
fn schema_of(section: &str, index: usize) -> Option<&'static str> {
    Some(match (section, index) {
        ("8.1", 0) => "hello.json",
        ("8.1", 1) => "hello-response.json",
        ("8.2", 0) => "events-response.json",
        ("8.6", 0) => "coverage-response.json",
        ("9.2", 0) => "settings-response.json",
        ("9.3", 0) => "settings-put.json",
        ("9.4", 0) => "action.json",
        ("9.6", 0) | ("11.5", 0) => "request.json",
        ("9.7", 0) => "check-request.json",
        ("9.7", 1) => "check-response.json",
        ("10.1", 0) => "event.json",
        ("11.1", 0) => "scan-report.json",
        ("12.4", 0) | ("12.5", 0) | ("13.3", 0) => "outcome.json",
        ("16.1", 0 | 1) => "error.json",
        _ => return None,
    })
}

#[test]
fn every_json_example_passes_its_schema() {
    let mut failures = Vec::new();
    let mut checked = 0;
    for (section, index, text) in json_blocks() {
        let value: Value = serde_json::from_str(&text).unwrap();
        let mut check = |path: &str, value: &Value| {
            checked += 1;
            if let Err(e) = passes(path, value) {
                failures.push(format!("§{section} block {index}: {e}"));
            }
        };
        match schema_of(&section, index) {
            Some(path) => check(path, &value),
            None => assert_eq!(section, "14", "§{section} block {index} has no schema"),
        }
        // The payload and params of the examples, against their kinds' files.
        match section.as_str() {
            "9.4" => check("action-payload/message.reply.json", &value["payload"]),
            "9.6" => check("request-params/thread.json", &value["params"]),
            "11.5" => check("request-params/history.json", &value["params"]),
            "10.1" => check(
                "events-push.json",
                &json!({ "events": [value.clone(), value.clone()] }),
            ),
            "11.1" => check("scans-push.json", &json!({ "scans": [value.clone()] })),
            "12.4" | "12.5" | "13.3" => check(
                "outcomes-push.json",
                &json!({ "outcomes": [value.clone()] }),
            ),
            _ => {}
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
    assert_eq!(checked, 26);
}

/// A break the parser refuses, the schema refuses too: each is a SPEC example with one thing
/// wrong. Rules across fields (`check()`), and lengths in bytes, are the parser's alone.
#[test]
fn the_parser_and_the_schema_refuse_the_same_breaks() {
    fn example(section: &str) -> Value {
        let (_, _, text) = json_blocks()
            .into_iter()
            .find(|(s, i, _)| s == section && *i == 0)
            .unwrap();
        serde_json::from_str(&text).unwrap()
    }
    fn refused<T: DeserializeOwned + Debug>(
        path: &str,
        what: &str,
        value: &Value,
    ) -> Option<String> {
        let parsed = from_value::<T>(value.clone());
        let by_schema = !validator(path).is_valid(value);
        match (parsed.is_err(), by_schema) {
            (true, true) => None,
            (parser, schema) => Some(format!(
                "{path}, {what}: parser refuses: {parser}, schema refuses: {schema} ({parsed:?})"
            )),
        }
    }
    let event = example("10.1");
    let action = example("9.4");
    let call = example("9.6");
    let hello = example("8.1");
    let scan = example("11.1");
    let error = example("16.1");
    let with = |base: &Value, pointer: &str, new: Value| {
        let mut value = base.clone();
        *value.pointer_mut(pointer).unwrap() = new;
        value
    };
    let without = |base: &Value, key: &str| {
        let mut value = base.clone();
        value.as_object_mut().unwrap().remove(key).unwrap();
        value
    };

    let mut failures: Vec<String> = [
        refused::<Event>(
            "event.json",
            "kind in capitals",
            &with(&event, "/kind", json!("Message.Mention")),
        ),
        refused::<Event>(
            "event.json",
            "kind too long",
            &with(&event, "/kind", json!("a".repeat(129))),
        ),
        refused::<Event>(
            "event.json",
            "id isn't a ref",
            &with(&event, "/id", json!("no-colons")),
        ),
        refused::<Event>(
            "event.json",
            "ref with a space",
            &with(&event, "/id", json!("slack:msg:C0 1")),
        ),
        refused::<Event>(
            "event.json",
            "time isn't RFC 3339",
            &with(&event, "/occurred_at", json!("2026-12-15 10:00")),
        ),
        refused::<Event>("event.json", "no id", &without(&event, "id")),
        refused::<Event>(
            "event.json",
            "mentions_me a string",
            &with(&event, "/mentions_me", json!("yes")),
        ),
        refused::<Event>(
            "event.json",
            "scope isn't a scope id",
            &with(&event, "/scope", json!("Channel C0123")),
        ),
        refused::<ActionRequest>(
            "action.json",
            "short key",
            &with(&action, "/idempotency_key", json!("act_short")),
        ),
        refused::<ActionRequest>(
            "action.json",
            "empty kind",
            &with(&action, "/kind", json!("")),
        ),
        refused::<ActionRequest>("action.json", "no deadline", &without(&action, "deadline")),
        refused::<RequestCall>(
            "request.json",
            "bad request id",
            &with(&call, "/request_id", json!("req_1")),
        ),
        refused::<Hello>(
            "hello.json",
            "remote base_url",
            &with(&hello, "/base_url", json!("http://example.com:8080")),
        ),
        refused::<Hello>(
            "hello.json",
            "https base_url",
            &with(&hello, "/base_url", json!("https://127.0.0.1:8080")),
        ),
        refused::<Hello>(
            "hello.json",
            "protocol 2.0",
            &with(&hello, "/protocol", json!("2.0")),
        ),
        refused::<ScanReport>(
            "scan-report.json",
            "status unknown",
            &with(&scan, "/status", json!("done")),
        ),
        refused::<ScanReport>(
            "scan-report.json",
            "window.from not a time",
            &with(&scan, "/window/from", json!(5)),
        ),
        refused::<ErrorBody>(
            "error.json",
            "no message",
            &with(&error, "/error", json!({ "code": "conflict" })),
        ),
        refused::<ErrorBody>(
            "error.json",
            "retryable a string",
            &with(&error, "/error/retryable", json!("no")),
        ),
        refused::<armageddon_proto::EventsPush>(
            "events-push.json",
            "empty batch",
            &json!({ "events": [] }),
        ),
        refused::<armageddon_proto::EventsPush>(
            "events-push.json",
            "501 events",
            &json!({ "events": vec![event.clone(); 501] }),
        ),
        refused::<armageddon_proto::ScansPush>("scans-push.json", "no scans", &json!({})),
        refused::<armageddon_proto::payloads::MessageReply>(
            "action-payload/message.reply.json",
            "no text",
            &without(&action["payload"], "text"),
        ),
        refused::<armageddon_proto::payloads::MessageReply>(
            "action-payload/message.reply.json",
            "text_format html",
            &with(&action["payload"], "/text", json!("x"))
                .as_object()
                .map(|m| {
                    let mut m = m.clone();
                    m.insert("text_format".into(), json!("html"));
                    Value::Object(m)
                })
                .unwrap(),
        ),
        refused::<armageddon_proto::payloads::MessageReply>(
            "action-payload/message.reply.json",
            "text over 40,000 characters",
            &with(&action["payload"], "/text", json!("é".repeat(40_001))),
        ),
    ]
    .into_iter()
    .flatten()
    .collect();

    // A known gap, by design: a text within its length in characters but over its limit in bytes.
    let wide = with(&event, "/text", json!("é".repeat(40_000)));
    assert!(
        from_value::<Event>(wide.clone()).is_err(),
        "80,000 bytes is over 64 KiB"
    );
    if !validator("event.json").is_valid(&wide) {
        failures.push("event.json counts bytes now: update the README's note".to_owned());
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

/// Whether the parser reads `value` as the type the schema at `path` describes.
fn parses(path: &str, value: &Value) -> bool {
    fn ok<T: DeserializeOwned>(value: &Value) -> bool {
        from_value::<T>(value.clone()).is_ok()
    }
    match path {
        "hello.json" => ok::<Hello>(value),
        "hello-response.json" => ok::<HelloResponse>(value),
        "events-response.json" => ok::<EventsResponse>(value),
        "coverage-response.json" => ok::<CoverageResponse>(value),
        "settings-response.json" => ok::<SettingsGet>(value),
        "settings-put.json" => ok::<SettingsPut>(value),
        "action.json" => ok::<ActionRequest>(value),
        "request.json" => ok::<RequestCall>(value),
        "check-request.json" => ok::<CheckRequest>(value),
        "check-response.json" => ok::<CheckResponse>(value),
        "event.json" => ok::<Event>(value),
        "scan-report.json" => ok::<ScanReport>(value),
        "outcome.json" => ok::<Outcome>(value),
        "error.json" => ok::<ErrorBody>(value),
        other => panic!("no parser for {other}"),
    }
}

/// The JSON pointer of every member of every object in `value`.
fn members(value: &Value, at: &str, found: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            for (key, value) in map {
                let pointer = format!("{at}/{}", key.replace('~', "~0").replace('/', "~1"));
                found.push(pointer.clone());
                members(value, &pointer, found);
            }
        }
        Value::Array(items) => {
            for (i, value) in items.iter().enumerate() {
                members(value, &format!("{at}/{i}"), found);
            }
        }
        _ => {}
    }
}

/// Each SPEC example with one member removed, at any depth: the parser and the schema agree on
/// whether it is still valid. So what the schema requires is what the parser requires.
#[test]
fn removing_any_field_is_judged_alike_by_parser_and_schema() {
    let mut failures = Vec::new();
    let mut tried = 0;
    for (section, index, text) in json_blocks() {
        let Some(path) = schema_of(&section, index) else {
            continue;
        };
        let example: Value = serde_json::from_str(&text).unwrap();
        let validator = validator(path);
        let mut pointers = Vec::new();
        members(&example, "", &mut pointers);
        for pointer in pointers {
            let (parent, key) = pointer.rsplit_once('/').unwrap();
            let key = key.replace("~1", "/").replace("~0", "~");
            let mut value = example.clone();
            value
                .pointer_mut(parent)
                .and_then(Value::as_object_mut)
                .unwrap()
                .remove(&key);
            tried += 1;
            let (parser, schema) = (parses(path, &value), validator.is_valid(&value));
            if parser != schema {
                failures.push(format!(
                    "§{section} without {pointer}: parser accepts: {parser}, {path} accepts: {schema}"
                ));
            }
        }
    }
    assert!(tried > 150, "only {tried} removals");
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

/// §12.4's `found` is the remote's text, bounded as a label: the schema takes 100 characters
/// and refuses 101; the reader, taking what a bridge sends anyway, cuts it to 100.
#[test]
fn a_refusals_found_is_bounded_as_a_label() {
    let (_, _, text) = json_blocks()
        .into_iter()
        .find(|(s, i, _)| s == "12.4" && *i == 0)
        .unwrap();
    let example: Value = serde_json::from_str(&text).unwrap();
    let with = |found: String| {
        let mut v = example.clone();
        v["error"]["found"] = json!(found);
        v
    };
    passes("outcome.json", &with("s".repeat(100))).unwrap();
    let over = with("s".repeat(101));
    assert!(passes("outcome.json", &over).is_err());
    let read: Outcome = from_value(over).unwrap();
    let Outcome::Action(outcome) = read else {
        panic!("{read:?}")
    };
    assert_eq!(outcome.error.unwrap().found.unwrap().chars().count(), 100);
}

#[test]
fn every_schema_file_is_a_valid_2020_12_schema_whose_refs_resolve() {
    fn collect_refs(value: &Value, refs: &mut Vec<String>) {
        match value {
            Value::Object(map) => {
                if let Some(Value::String(r)) = map.get("$ref") {
                    refs.push(r.clone());
                }
                map.values().for_each(|v| collect_refs(v, refs));
            }
            Value::Array(items) => items.iter().for_each(|v| collect_refs(v, refs)),
            _ => {}
        }
    }
    for file in schemas::files() {
        jsonschema::meta::validate(&file.schema)
            .unwrap_or_else(|e| panic!("{} isn't a valid schema: {e}", file.path));
        let defs = file
            .schema
            .get("$defs")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_else(Map::new);
        let mut refs = Vec::new();
        collect_refs(&file.schema, &mut refs);
        for r in refs {
            let name = r
                .strip_prefix("#/$defs/")
                .unwrap_or_else(|| panic!("{}: a $ref that leaves the file: {r}", file.path));
            assert!(
                defs.contains_key(name),
                "{}: {r} doesn't resolve",
                file.path
            );
        }
        validator(&file.path);
    }
}
