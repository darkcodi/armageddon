//! The JSON Schemas of `protocol/v1/schemas/`, generated from these types: one file for each
//! message that crosses the wire, and a README that maps each file to its SPEC section.
//! `cargo xtask schemas` writes them; `cargo xtask schemas --check`, run by CI, fails when the
//! committed files differ.
//!
//! Each file is a draft 2020-12 schema that stands alone, with its own `$defs` and no reference
//! outside itself, so a bridge author can use any validator without a resolver. The same types
//! always give the same bytes: keys are sorted at every depth, and the text ends in one newline.

use schemars::JsonSchema;
use serde_json::{Map, Value, json};

use crate::actions::{ActionReply, ActionRequest};
use crate::batch::{EventsPush, EventsResponse, OutcomesPush, PushResponse, ScansPush};
use crate::check::{CheckRequest, CheckResponse};
use crate::error::ErrorBody;
use crate::events::Event;
use crate::hello::{Health, Hello, HelloResponse, StatusPush};
use crate::limits;
use crate::local_action::GitPush;
use crate::outcomes::Outcome;
use crate::payloads::{
    ChangeApprove, ChangeComment, ChangeOpen, MessageReact, MessageReply, MessageSend, TestEcho,
    TicketAssign, TicketComment, TicketTransition,
};
use crate::requests::{
    ChangeDiffResult, HistoryParams, ObjectResult, PingResult, RefParams, RequestCall,
    RequestReply, ScanParams, SearchParams,
};
use crate::scans::{CoverageResponse, ScanReport};
use crate::settings::{SettingsGet, SettingsPut, SettingsPutReply};
use crate::vocab::{LocalActionKind, StandardActionKind, StandardRequestKind};

/// Where the files go, from the repository's root.
pub const DIR: &str = "protocol/v1/schemas";

/// One generated file.
#[derive(Clone, Debug, PartialEq)]
pub struct SchemaFile {
    /// The path under [`DIR`], with `/` between folders: `hello.json`,
    /// `action-payload/message.reply.json`.
    pub path: String,
    /// The SPEC sections it belongs to, such as `8.1`.
    pub sections: Vec<&'static str>,
    /// What it is, for the README.
    pub about: String,
    /// The schema, with a `$comment` naming its sections and where it comes from.
    pub schema: Value,
}

impl SchemaFile {
    fn of<T: JsonSchema>(path: &str, sections: &[&'static str], about: &str) -> Self {
        Self::new(
            path.to_owned(),
            sections,
            about.to_owned(),
            schemars::schema_for!(T).to_value(),
        )
    }

    fn new(path: String, sections: &[&'static str], about: String, mut schema: Value) -> Self {
        tidy_descriptions(&mut schema);
        if let Value::Object(map) = &mut schema {
            let sections = sections
                .iter()
                .map(|s| format!("§{s}"))
                .collect::<Vec<_>>()
                .join(", ");
            map.insert(
                "$comment".to_owned(),
                json!(format!(
                    "SPEC {sections}. Generated from crates/proto by `cargo xtask schemas`; don't edit."
                )),
            );
        }
        Self {
            path,
            sections: sections.to_vec(),
            about,
            schema,
        }
    }

    /// The file's text: pretty JSON with its keys sorted at every depth, ending in a newline.
    pub fn contents(&self) -> String {
        render(&self.schema)
    }
}

/// Every schema file, in the README's order.
pub fn files() -> Vec<SchemaFile> {
    let mut files = vec![
        SchemaFile::of::<Hello>("hello.json", &["8.1"], "`POST /v1/hello`: the request"),
        SchemaFile::of::<HelloResponse>(
            "hello-response.json",
            &["8.1"],
            "`POST /v1/hello`: the response",
        ),
        SchemaFile::of::<EventsPush>(
            "events-push.json",
            &["8.2"],
            "`POST /v1/events`: the request",
        ),
        SchemaFile::of::<EventsResponse>(
            "events-response.json",
            &["8.2"],
            "`POST /v1/events`: the response",
        ),
        SchemaFile::of::<ScansPush>("scans-push.json", &["8.3"], "`POST /v1/scans`: the request"),
        SchemaFile::of::<PushResponse>(
            "scans-response.json",
            &["8.3"],
            "`POST /v1/scans`: the response",
        ),
        SchemaFile::of::<OutcomesPush>(
            "outcomes-push.json",
            &["8.4"],
            "`POST /v1/outcomes`: the request",
        ),
        SchemaFile::of::<PushResponse>(
            "outcomes-response.json",
            &["8.4"],
            "`POST /v1/outcomes`: the response",
        ),
        SchemaFile::of::<StatusPush>("status.json", &["8.5"], "`POST /v1/status`: the request"),
        SchemaFile::of::<CoverageResponse>(
            "coverage-response.json",
            &["8.6"],
            "`GET /v1/coverage`: the response",
        ),
        SchemaFile::of::<Health>(
            "health-response.json",
            &["9.1"],
            "`GET /v1/health`: the response",
        ),
        SchemaFile::of::<SettingsGet>(
            "settings-response.json",
            &["9.2"],
            "`GET /v1/settings`: the response",
        ),
        SchemaFile::of::<SettingsPut>(
            "settings-put.json",
            &["9.3"],
            "`PUT /v1/settings`: the request",
        ),
        SchemaFile::of::<SettingsPutReply>(
            "settings-put-response.json",
            &["9.3"],
            "`PUT /v1/settings`: the response",
        ),
        SchemaFile::of::<ActionRequest>(
            "action.json",
            &["9.4", "12"],
            "`POST /v1/actions`: the request",
        ),
        SchemaFile::of::<ActionReply>(
            "action-reply.json",
            &["9.4", "9.5"],
            "`POST /v1/actions` and `GET /v1/actions/{idempotency_key}`: the response",
        ),
        SchemaFile::of::<RequestCall>(
            "request.json",
            &["9.6", "13"],
            "`POST /v1/requests`: the request",
        ),
        SchemaFile::of::<RequestReply>(
            "request-reply.json",
            &["9.6"],
            "`POST /v1/requests`: the response",
        ),
        SchemaFile::of::<CheckRequest>(
            "check-request.json",
            &["9.7", "12.4"],
            "`POST /v1/check`: the request",
        ),
        SchemaFile::of::<CheckResponse>(
            "check-response.json",
            &["9.7", "12.4"],
            "`POST /v1/check`: the response",
        ),
        SchemaFile::of::<Event>("event.json", &["10.1"], "An event"),
        SchemaFile::of::<ScanReport>("scan-report.json", &["11.1"], "A scan report"),
        SchemaFile::of::<Outcome>(
            "outcome.json",
            &["12.5", "13.3"],
            "The outcome of an action or a request",
        ),
        SchemaFile::of::<ErrorBody>(
            "error.json",
            &["16.1"],
            "The body of every `4xx` and `5xx` response",
        ),
    ];
    for kind in StandardActionKind::ALL {
        files.push(action_payload(*kind));
    }
    for kind in StandardRequestKind::ALL {
        files.push(request_params(*kind));
    }
    for kind in StandardRequestKind::ALL {
        files.extend(request_result(*kind));
    }
    for kind in LocalActionKind::ALL {
        files.push(local_action(*kind));
    }
    files
}

/// The payload of one of the daemon's own action kinds (SPEC §15.2): never sent to a bridge.
fn local_action(kind: LocalActionKind) -> SchemaFile {
    let path = format!("local-action/{}.json", kind.as_str());
    let about = format!(
        "The payload of the daemon's own {} action: run by its executor, never sent to a bridge",
        kind.as_str()
    );
    match kind {
        LocalActionKind::GitPush => SchemaFile::new(
            path,
            &["15.2"],
            about,
            schemars::schema_for!(GitPush).to_value(),
        ),
    }
}

/// The payload of a standard action kind (SPEC §15.2).
fn action_payload(kind: StandardActionKind) -> SchemaFile {
    let path = format!("action-payload/{}.json", kind.as_str());
    let about = format!("The payload of {} action", a_kind(kind.as_str()));
    let of = |schema: schemars::Schema| {
        SchemaFile::new(path.clone(), &["15.2"], about.clone(), schema.to_value())
    };
    use schemars::schema_for;
    match kind {
        StandardActionKind::MessageReply => of(schema_for!(MessageReply)),
        StandardActionKind::MessageSend => of(schema_for!(MessageSend)),
        StandardActionKind::MessageReact => of(schema_for!(MessageReact)),
        StandardActionKind::TicketComment => of(schema_for!(TicketComment)),
        StandardActionKind::TicketTransition => of(schema_for!(TicketTransition)),
        StandardActionKind::TicketAssign => of(schema_for!(TicketAssign)),
        StandardActionKind::ChangeComment => of(schema_for!(ChangeComment)),
        StandardActionKind::ChangeApprove => of(schema_for!(ChangeApprove)),
        StandardActionKind::ChangeOpen => of(schema_for!(ChangeOpen)),
        StandardActionKind::TestEcho => of(schema_for!(TestEcho)),
    }
}

/// The params of a standard request kind (SPEC §13.4).
fn request_params(kind: StandardRequestKind) -> SchemaFile {
    let path = format!("request-params/{}.json", kind.as_str());
    let about = format!("The params of {} request", a_kind(kind.as_str()));
    let of = |schema: Value| SchemaFile::new(path.clone(), &["13.4"], about.clone(), schema);
    use schemars::schema_for;
    match kind {
        StandardRequestKind::Scan => of(schema_for!(ScanParams).to_value()),
        StandardRequestKind::History => of(schema_for!(HistoryParams).to_value()),
        StandardRequestKind::Thread
        | StandardRequestKind::Object
        | StandardRequestKind::ChangeDiff => of(schema_for!(RefParams).to_value()),
        StandardRequestKind::Search => of(schema_for!(SearchParams).to_value()),
        StandardRequestKind::TestPing => of(json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "title": "TestPingParams",
            "description": "No params: `{}`",
            "type": "object"
        })),
    }
}

/// The result of a standard request kind whose answer isn't events (SPEC §13.4).
fn request_result(kind: StandardRequestKind) -> Option<SchemaFile> {
    let path = format!("request-result/{}.json", kind.as_str());
    let about = format!("The result of {} request", a_kind(kind.as_str()));
    let of = |schema: schemars::Schema| {
        Some(SchemaFile::new(
            path.clone(),
            &["13.4"],
            about.clone(),
            schema.to_value(),
        ))
    };
    use schemars::schema_for;
    match kind {
        StandardRequestKind::Object => of(schema_for!(ObjectResult)),
        StandardRequestKind::ChangeDiff => of(schema_for!(ChangeDiffResult)),
        StandardRequestKind::TestPing => of(schema_for!(PingResult)),
        // Their answer is events; `result` is null.
        StandardRequestKind::Scan
        | StandardRequestKind::History
        | StandardRequestKind::Thread
        | StandardRequestKind::Search => None,
    }
}

/// "a `scan`", "an `object`".
fn a_kind(kind: &str) -> String {
    let article = if kind.starts_with(['a', 'e', 'i', 'o', 'u']) {
        "an"
    } else {
        "a"
    };
    format!("{article} `{kind}`")
}

/// Every file `cargo xtask schemas` writes under [`DIR`], as (path, contents): the schemas and
/// the README.
pub fn outputs() -> Vec<(String, String)> {
    let files = files();
    let mut outputs: Vec<(String, String)> = files
        .iter()
        .map(|file| (file.path.clone(), file.contents()))
        .collect();
    outputs.push(("README.md".to_owned(), readme(&files)));
    outputs
}

/// The README: what the files are, which section each belongs to, and what they can't say.
pub fn readme(files: &[SchemaFile]) -> String {
    let mut text = String::from(
        "# Schemas of the bridge protocol, v1

JSON Schemas (draft 2020-12) for every message of [SPEC.md](../SPEC.md) that crosses the wire.
They are generated from the types in `crates/proto` by `cargo xtask schemas`: don't edit them by
hand. CI fails when they are out of date. A disagreement between a schema and SPEC.md is a bug
in one of them.

Each file stands alone, with its own `$defs` and no reference outside itself, so any validator
can use it without a resolver.

| File | SPEC | What it is |
| --- | --- | --- |
",
    );
    for file in files {
        let sections = file
            .sections
            .iter()
            .map(|s| format!("§{s}"))
            .collect::<Vec<_>>()
            .join(", ");
        text.push_str(&format!(
            "| [`{path}`]({path}) | {sections} | {about} |\n",
            path = file.path,
            about = file.about
        ));
    }
    text.push_str(&format!(
        "
## What the schemas don't say

- **Lengths in bytes.** SPEC's limits on text are in bytes of UTF-8 (§18), but JSON Schema's
  `maxLength` counts characters. So a schema accepts some texts the daemon refuses as
  `too_large`. Each such field states its limit in bytes in its description.
- **Rules across fields or items**, which SPEC states and the daemon checks: §8.1's checks of a
  hello (scope ids unique, `test.echo` and `test.ping` declared, a vendor action kind with a
  `payload_schema`, …), §10.1's scope rule, a scan report's `error` unless it is `complete`, and
  others.
- **`settings_schema`** is any object here. The daemon checks it against §14's subset, and
  `armctl bridge check` shows the problems.
- **Unknown fields** are allowed everywhere: no schema forbids them, and a reader ignores them
  (§3). A newer minor version only adds. A proposal's payload of a standard kind, or of the
  daemon's own (`local-action/`), is the exception: the daemon refuses a field its schema
  doesn't name.
- **Body sizes** are limited too: {push} MiB for a push, {call} MiB for a call (§18).
",
        push = limits::MAX_PUSH_BODY_BYTES / MIB,
        call = limits::MAX_CALL_BODY_BYTES / MIB,
    ));
    text
}

/// Joins the lines that doc comments wrap in every `description`, keeping paragraph breaks and
/// list items, so a description reads as prose in any tool.
fn tidy_descriptions(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (key, value) in map.iter_mut() {
                match (key.as_str(), value) {
                    ("description", Value::String(text)) => *text = unwrap_lines(text),
                    // Values, not schemas.
                    ("default" | "examples" | "const" | "enum", _) => {}
                    (_, value) => tidy_descriptions(value),
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(tidy_descriptions),
        _ => {}
    }
}

fn unwrap_lines(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut previous_blank = true;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            out.push_str("\n\n");
            previous_blank = true;
            continue;
        }
        if !previous_blank {
            out.push(if line.starts_with("- ") { '\n' } else { ' ' });
        }
        out.push_str(line);
        previous_blank = false;
    }
    let collapsed = out.trim().to_owned();
    // Several blank lines in a row are one paragraph break.
    collapsed
        .split("\n\n")
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

const MIB: usize = 1024 * 1024;

/// Pretty JSON with the keys of every object sorted, and a final newline. Sorting here, not
/// relying on `serde_json::Map`'s order, keeps the bytes the same should any crate turn on
/// serde_json's `preserve_order`.
pub fn render(value: &Value) -> String {
    let mut text = serde_json::to_string_pretty(&sorted(value)).unwrap_or_default();
    text.push('\n');
    text
}

fn sorted(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut out = Map::new();
            for key in keys {
                if let Some(v) = map.get(key) {
                    out.insert(key.clone(), sorted(v));
                }
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(sorted).collect()),
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_standard_kind_has_its_files() {
        let paths: Vec<String> = files().into_iter().map(|f| f.path).collect();
        for kind in StandardActionKind::ALL {
            assert!(paths.contains(&format!("action-payload/{}.json", kind.as_str())));
        }
        for kind in StandardRequestKind::ALL {
            assert!(paths.contains(&format!("request-params/{}.json", kind.as_str())));
        }
        for kind in LocalActionKind::ALL {
            assert!(paths.contains(&format!("local-action/{}.json", kind.as_str())));
            assert!(!paths.contains(&format!("action-payload/{}.json", kind.as_str())));
        }
        let results: Vec<&String> = paths
            .iter()
            .filter(|p| p.starts_with("request-result/"))
            .collect();
        assert_eq!(results.len(), 3);
        let mut unique = paths.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), paths.len(), "two files share a path");
    }

    #[test]
    fn output_is_the_same_every_time_and_sorted() {
        let first = outputs();
        assert_eq!(first, outputs());
        for (path, text) in &first {
            assert!(text.ends_with('\n') && !text.ends_with("\n\n"), "{path}");
        }
        fn keys_sorted(value: &Value) -> bool {
            match value {
                Value::Object(map) => {
                    let keys: Vec<&String> = map.keys().collect();
                    keys.windows(2).all(|w| w[0] < w[1]) && map.values().all(keys_sorted)
                }
                Value::Array(items) => items.iter().all(keys_sorted),
                _ => true,
            }
        }
        for file in files() {
            let text = file.contents();
            let read: Value = serde_json::from_str(&text).unwrap();
            assert!(keys_sorted(&read), "{}", file.path);
            assert_eq!(render(&read), text, "{} isn't a fixed point", file.path);
        }
    }

    #[test]
    fn render_sorts_what_it_is_given() {
        let mut map = Map::new();
        map.insert("b".into(), json!({"z": 1, "a": [{"y": 2, "x": 3}]}));
        map.insert("a".into(), json!(0));
        assert_eq!(
            render(&Value::Object(map)),
            "{\n  \"a\": 0,\n  \"b\": {\n    \"a\": [\n      {\n        \"x\": 3,\n        \"y\": 2\n      }\n    ],\n    \"z\": 1\n  }\n}\n"
        );
    }

    #[test]
    fn descriptions_read_as_protocol_not_rust() {
        fn check(path: &str, value: &Value) {
            match value {
                Value::Object(map) => {
                    if let Some(Value::String(text)) = map.get("description") {
                        for rust in ["[`", "crate::", "`None`", "`Some", "Self"] {
                            assert!(!text.contains(rust), "{path}: {text:?} has {rust}");
                        }
                        assert!(
                            !text.contains("\n") || text.contains("\n\n") || text.contains("\n- "),
                            "{path}: {text:?} is wrapped"
                        );
                    }
                    map.values().for_each(|v| check(path, v));
                }
                Value::Array(items) => items.iter().for_each(|v| check(path, v)),
                _ => {}
            }
        }
        for file in files() {
            check(&file.path, &file.schema);
        }
        assert_eq!(
            unwrap_lines("one\ntwo\n\n\nthree:\n- a\n- b\n"),
            "one two\n\nthree:\n- a\n- b"
        );
    }

    #[test]
    fn no_file_has_an_invisible_character() {
        for (path, text) in outputs() {
            let invisible = text.chars().find(|&c| {
                c != '\n'
                    && c != ' '
                    && (c.is_whitespace()
                        || c.is_control()
                        || matches!(c, '\u{200b}'..='\u{200f}' | '\u{feff}'))
            });
            assert_eq!(invisible, None, "{path}");
        }
    }

    #[test]
    fn every_file_names_its_sections() {
        for file in files() {
            let comment = file.schema["$comment"].as_str().unwrap();
            assert!(
                comment.starts_with(&format!("SPEC §{}", file.sections[0])),
                "{}",
                file.path
            );
            assert_eq!(
                file.schema["$schema"],
                "https://json-schema.org/draft/2020-12/schema"
            );
        }
    }
}
