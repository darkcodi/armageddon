//! SPEC.md and the types can't drift apart: every JSON example in SPEC.md is read into its type,
//! by section, and must survive a round trip; every kind §15 names must be a standard kind here,
//! and the other way round.

// Tests state what they expect with `unwrap`, as clippy.toml allows inside `#[test]`; this
// file's helpers are test code too.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeSet;
use std::fmt::Debug;

use armageddon_proto::error::{Problem, from_value};
use armageddon_proto::settings::SettingsSchema;
use armageddon_proto::{
    ActionReply, ActionRequest, CoverageResponse, ErrorBody, Event, EventsResponse, Health, Hello,
    HelloResponse, Outcome, PushResponse, RequestCall, RequestReply, ScanReport, SettingsGet,
    SettingsPut, SettingsPutReply, StandardActionKind, StandardEventKind, StandardRequestKind,
    StatusPush,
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
        ("9.6", 0) => |v| {
            round_trip::<RequestCall>(v, |call| match call.standard_params() {
                Some(Ok(_)) => Vec::new(),
                other => vec![Problem::new("params", format!("{other:?}"))],
            })
        },
        ("10.1", 0) => |v| round_trip::<Event>(v, Event::check),
        ("11.1", 0) => |v| round_trip::<ScanReport>(v, ScanReport::check),
        ("12.5", 0) | ("13.3", 0) => |v| round_trip::<Outcome>(v, Outcome::check),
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
        ("10.1", 0),
        ("11.1", 0),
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
    fn inline<T: DeserializeOwned + Serialize + PartialEq + Debug>(text: &str) {
        assert!(SPEC.contains(text), "SPEC.md no longer says {text}");
        let value: Value = serde_json::from_str(text).unwrap();
        round_trip::<T>(&value, no_check).unwrap_or_else(|e| panic!("{text}: {e}"));
    }
    inline::<StatusPush>(
        r#"{ "state": "degraded", "message": "Rate-limited by Slack until 10:40", "until": "2026-12-15T10:40:00Z" }"#,
    );
    inline::<PushResponse>(r#"{ "accepted": 1, "rejected": [] }"#);
    inline::<Health>(r#"{ "state": "ok", "message": null, "version": "0.3.1" }"#);
    inline::<SettingsPutReply>(r#"{ "revision": "r18", "restart_required": false }"#);
    inline::<SettingsPutReply>(r#"{ "revision": "r1", "restart_required": false }"#);
    inline::<ActionReply>(r#"{ "status": "accepted" }"#);
    inline::<ActionReply>(r#"{ "status": "pending" }"#);
    inline::<RequestReply>(r#"{ "status": "accepted" }"#);
    inline::<RequestReply>(r#"{ "status": "pending" }"#);
    inline::<armageddon_proto::requests::PingResult>(r#"{ "pong": true }"#);
    inline::<armageddon_proto::payloads::TestEcho>(r#"{ "text": "…" }"#);
    inline::<armageddon_proto::Receipt>(r#"{ "external_id": "echo-<n>" }"#);

    // §8.3's example elides its error; the rest is SPEC's.
    assert!(SPEC.contains(r#"{ "accepted": 3, "rejected": [ { "index": 1, "error": { … } } ] }"#));
    let scans = json!({ "accepted": 3, "rejected": [ { "index": 1, "error": { "code": "invalid_field", "message": "m" } } ] });
    round_trip::<PushResponse>(&scans, no_check).unwrap();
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

#[test]
fn every_wire_type_has_a_schema_whose_references_resolve() {
    fn resolves<T: schemars::JsonSchema>() {
        let schema = serde_json::to_value(schemars::schema_for!(T)).unwrap();
        let defs = schema
            .get("$defs")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_else(Map::new);
        let mut refs = Vec::new();
        collect_refs(&schema, &mut refs);
        for r in refs {
            let name = r
                .strip_prefix("#/$defs/")
                .unwrap_or_else(|| panic!("{} has a ref {r}", T::schema_name()));
            assert!(
                defs.contains_key(name),
                "{}: {r} doesn't resolve",
                T::schema_name()
            );
        }
    }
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
    resolves::<Hello>();
    resolves::<HelloResponse>();
    resolves::<StatusPush>();
    resolves::<Health>();
    resolves::<armageddon_proto::EventsPush>();
    resolves::<armageddon_proto::ScansPush>();
    resolves::<armageddon_proto::OutcomesPush>();
    resolves::<EventsResponse>();
    resolves::<PushResponse>();
    resolves::<CoverageResponse>();
    resolves::<SettingsGet>();
    resolves::<SettingsPut>();
    resolves::<SettingsPutReply>();
    resolves::<ActionRequest>();
    resolves::<ActionReply>();
    resolves::<RequestCall>();
    resolves::<RequestReply>();
    resolves::<ErrorBody>();
    resolves::<armageddon_proto::payloads::ChangeComment>();
    resolves::<armageddon_proto::payloads::TicketAssign>();
    resolves::<armageddon_proto::requests::ChangeDiffResult>();
    resolves::<armageddon_proto::requests::ObjectResult>();
}
