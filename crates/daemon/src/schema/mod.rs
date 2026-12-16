//! The one place the daemon compiles a bridge's JSON Schema: hello's checks (SPEC §8.1), and
//! the vendor request kinds' params and results it checks (§13.4); action payloads later.
//!
//! A bridge's schema is data, and checking a value against it must not be able to stall the
//! daemon or exhaust its memory (SPEC §8.1). So a schema is accepted only when:
//! - it is self-contained: a `$ref` outside it is refused, and nothing is ever fetched;
//! - it is draft 2020-12;
//! - each `pattern` builds a full DFA of at most 1 MiB, and a hello's together hold at most
//!   4 MiB ([`pattern`]); `patternProperties` is refused;
//! - [`graph::check`] passes: no `$ref` cycle on one value, and at most
//!   [`graph::MAX_APPLICATIONS`] subschema applications per value, each counted once per way it
//!   is reached.
//!
//! **The bound.** Checking a value (at most `limits::MAX_RESULT_BYTES`, so at most about two
//! million JSON values) applies at most 64 subschemas to each of its values, each subschema
//! weighed by what its own keywords compare ([`graph::weight`]). The count is of every path, so
//! it holds whatever the validator memoizes: an update of `jsonschema` can't undo it. Each
//! keyword costs at most the size of the value it applies to:
//! - an `enum` of more than ten strings is looked up by hash; any other is weighed by its
//!   members, and `const` and `dependentRequired` by theirs;
//! - `required` stops at the first name missing;
//! - `pattern` is the daemon's own DFA, one step per byte whatever the pattern ([`pattern`]);
//! - `uniqueItems` is the daemon's own, hashing numbers by their exact value ([`unique`]); it
//!   reads every value under its array, so the graph allows at most [`graph::MAX_UNIQUE`] on one
//!   value and the arrays it is in, and none in a cycle that descends;
//! - `format` and `content*` are annotations only in 2020-12 (a test holds that).
//!
//! Measured in release, the widest schemas accepted take at most about 1.5 s on a 4 MiB result,
//! with the validator's own memo adding nothing measurable to the value's memory (see
//! `tests/schema_cost.rs`).
//!
//! **Problems.** [`first_problem`] asks the validator only whether a value holds. When it
//! doesn't, it asks [`locate`]'s locator where, which never builds the error lists `anyOf` and
//! `oneOf` carry: one per branch, per item, per path, which cost hundreds of megabytes on a big
//! value. A problem is at most [`MAX_PROBLEM_BYTES`].
//!
//! **Our keywords' failures.** jsonschema copies the value into the error whenever a custom
//! keyword fails (its wrapper calls `to_owned`): for `uniqueItems` on a 4 MiB array, about
//! 69 MB. So while [`first_problem`] locates, `pattern` and `uniqueItems` leave their failure in
//! the schema's [`Slot`] instead, as the address of the value that failed, and let validation go
//! on; the problem's place is found by one walk of the value, comparing addresses.

pub mod graph;
mod locate;
pub mod pattern;
pub mod unique;

pub use pattern::Patterns;

use std::sync::{Arc, Mutex};

use jsonschema::error::ValidationErrorKind;
use jsonschema::{PatternOptions, ValidationError, Validator};
use serde_json::Value;

/// The draft every bridge schema is (SPEC §8.1, §14). A schema without `$schema` is taken as it.
pub const DRAFT_2020_12: &str = "https://json-schema.org/draft/2020-12/schema";

/// The most a pattern may compile to (SPEC §8.1).
pub const PATTERN_SIZE_LIMIT: usize = 1024 * 1024;

/// The longest problem [`first_problem`] gives: it is stored with a result, and a type error
/// prints the value.
pub const MAX_PROBLEM_BYTES: usize = 512;

/// A bridge schema, accepted and compiled: the validator that says whether a value holds, and the
/// locator that says where it doesn't.
pub struct Compiled {
    check: Validator,
    locate: Option<Validator>,
    /// Where `pattern` and `uniqueItems` leave a failure while [`first_problem`] locates.
    slot: Arc<Slot>,
    /// Held for the whole of one [`first_problem`]: a compiled schema is shared, and one call
    /// must not read another's failure.
    call: Mutex<()>,
}

/// A failure our keywords found: the address of the value that failed, and what.
type Failure = (usize, String);

/// Where our keywords leave a failure. Outside [`first_problem`] they fail as any keyword does.
#[derive(Debug, Default)]
pub struct Slot(Mutex<SlotState>);

#[derive(Debug, Default)]
struct SlotState {
    /// Leave failures here rather than in an error.
    quiet: bool,
    first: Option<Failure>,
}

impl Slot {
    fn state(&self) -> std::sync::MutexGuard<'_, SlotState> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// A keyword's failure at `instance`: kept here while quiet, else an error as usual.
    pub(crate) fn fail<'i>(
        &self,
        instance: &'i Value,
        message: String,
    ) -> Result<(), ValidationError<'i>> {
        let mut state = self.state();
        if !state.quiet {
            return Err(ValidationError::custom(message));
        }
        if state.first.is_none() {
            state.first = Some((std::ptr::from_ref(instance) as usize, message));
        }
        Ok(())
    }

    fn quiet(&self, quiet: bool) -> Option<Failure> {
        let mut state = self.state();
        state.quiet = quiet;
        state.first.take()
    }
}

impl std::fmt::Debug for Compiled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Compiled")
    }
}

/// Why a schema was refused: where in it, as a path below the schema (`properties.a.pattern`,
/// empty for the whole), and what.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SchemaError {
    pub at: String,
    pub message: String,
}

impl SchemaError {
    fn whole(message: impl Into<String>) -> Self {
        Self {
            at: String::new(),
            message: message.into(),
        }
    }

    /// The path below `path`, the schema's own place: `settings_schema.properties.a.pattern`.
    pub fn path_below(&self, path: &str) -> String {
        if self.at.is_empty() {
            path.to_owned()
        } else if self.at.starts_with('[') {
            format!("{path}{}", self.at)
        } else {
            format!("{path}.{}", self.at)
        }
    }
}

/// A bridge schema, checked and compiled; nothing else in the daemon builds a validator.
pub fn compile(schema: &Value) -> Result<Compiled, SchemaError> {
    compile_with(schema, &Patterns::new())
}

/// [`compile`], with the patterns of the hello `schema` is part of: built once for all its
/// schemas, within the hello's budgets.
pub fn compile_with(schema: &Value, patterns: &Arc<Patterns>) -> Result<Compiled, SchemaError> {
    if let Some(error) = outside_reference(schema) {
        return Err(error);
    }
    if let Some(draft) = schema.get("$schema") {
        let named = draft.as_str().map(|d| d.trim_end_matches('#'));
        if named != Some(DRAFT_2020_12) {
            return Err(SchemaError {
                at: "$schema".to_owned(),
                message: format!("schemas are draft 2020-12 ({DRAFT_2020_12})"),
            });
        }
    }
    if let Err(e) = jsonschema::draft202012::meta::validate(schema) {
        return Err(SchemaError {
            at: dotted(e.instance_path().as_str()),
            message: format!("not a JSON Schema: {e}"),
        });
    }
    let graph = graph::Graph::build(schema)
        .and_then(|g| g.check().map(|()| g))
        .map_err(|r| SchemaError {
            at: dotted(&r.at),
            message: r.message,
        })?;
    // Every pattern, built before the validators that match with it.
    for node in &graph.nodes {
        if let Some(Value::String(text)) = node.value.get("pattern") {
            patterns.prepare(text).map_err(|message| SchemaError {
                at: dotted(&format!("{}/pattern", node.pointer)),
                message,
            })?;
        }
    }
    let slot = Arc::new(Slot::default());
    let check = build(schema, patterns, &slot).map_err(|e| SchemaError {
        at: dotted(e.instance_path().as_str()),
        message: format!("not a usable JSON Schema: {e}"),
    })?;
    // The locator is the daemon's own rewrite of an accepted schema, so it compiles; were it not
    // to, problems would lose their place, not their truth.
    let locate = match build(&locate::locator(&graph, schema), patterns, &slot) {
        Ok(locate) => Some(locate),
        Err(e) => {
            tracing::error!(error = %e, "a schema's locator didn't compile");
            None
        }
    };
    Ok(Compiled {
        check,
        locate,
        slot,
        call: Mutex::new(()),
    })
}

fn build(
    schema: &Value,
    patterns: &Arc<Patterns>,
    slot: &Arc<Slot>,
) -> Result<Validator, ValidationError<'static>> {
    jsonschema::draft202012::options()
        // No regex of a bridge's is compiled by jsonschema: `pattern` is the daemon's own and
        // `patternProperties` is refused. The limit stays, a second wall.
        .with_pattern_options(PatternOptions::regex().size_limit(PATTERN_SIZE_LIMIT))
        .with_retriever(Refuse)
        .with_keyword("uniqueItems", {
            let slot = slot.clone();
            move |_, value, _| unique::factory(value, slot.clone())
        })
        .with_keyword("pattern", {
            let patterns = patterns.clone();
            let slot = slot.clone();
            move |_, value, _| patterns.keyword(value, slot.clone())
        })
        .build(schema)
}

/// Where `value` first breaks `schema`, as `path: message`; `None` if it holds. At most
/// [`MAX_PROBLEM_BYTES`].
pub fn first_problem(schema: &Compiled, value: &Value) -> Option<String> {
    first_problem_at(schema, value).map(|p| problem(&p.at, p.message))
}

/// Where a value first breaks its schema, the place and the message apart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Located {
    /// Dotted from the value (`n`, `items[2].id`); empty at the value itself. At most
    /// [`MAX_PROBLEM_BYTES`].
    pub at: String,
    /// At most [`MAX_PROBLEM_BYTES`]. It may quote a part of the value, cut.
    pub message: String,
}

impl Located {
    fn new(at: &str, message: String) -> Self {
        Self {
            at: cut(at.to_owned(), MAX_PROBLEM_BYTES),
            message: cut(message, MAX_PROBLEM_BYTES),
        }
    }
}

/// As [`first_problem`], the place apart from the message.
pub fn first_problem_at(schema: &Compiled, value: &Value) -> Option<Located> {
    if schema.check.is_valid(value) {
        return None;
    }
    let _call = schema
        .call
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let validator = schema.locate.as_ref().unwrap_or(&schema.check);
    schema.slot.quiet(true);
    let error = validator.validate(value).err();
    let failure = schema.slot.quiet(false);
    // Validation stops at its first error, so a failure kept in the slot came before it.
    let error = match (failure, error) {
        (Some((address, message)), _) => match pointer_to(value, address) {
            Some(pointer) => return Some(Located::new(&dotted(&pointer), message)),
            // A value jsonschema made for the keyword (a property's name): small, so it is
            // located the usual way, the slot no longer quiet.
            None => match validator.validate(value).err() {
                Some(error) => error,
                None => return Some(Located::new("", message)),
            },
        },
        (None, Some(error)) => error,
        // The locator holds what the schema doesn't: two `oneOf` branches both hold.
        (None, None) => {
            return Some(Located::new(
                "",
                "doesn't match its schema (more than one of a oneOf's branches)".to_owned(),
            ));
        }
    };
    let at = dotted(error.instance_path().as_str());
    let message = match error.kind() {
        ValidationErrorKind::Not { schema } => match schema
            .get("$comment")
            .and_then(Value::as_str)
            .and_then(|c| c.strip_prefix(locate::MARK))
        {
            Some(keyword) => format!("matches none of its {keyword}"),
            // The bridge's own `not`, whose subschema the locator refers to rather than copies.
            None => "matches what its not forbids".to_owned(),
        },
        _ => error.to_string(),
    };
    Some(Located::new(&at, message))
}

/// `at: message`, or `message` at the value itself, cut to [`MAX_PROBLEM_BYTES`].
fn problem(at: &str, message: String) -> String {
    let problem = if at.is_empty() {
        message
    } else {
        format!("{at}: {message}")
    };
    cut(problem, MAX_PROBLEM_BYTES)
}

/// The JSON pointer of the value inside `root` at `address`, or `None` if none is there. One
/// walk, depth first, holding only the path it is on: an iterator and a step for each level, as
/// many as the value is deep (serde_json reads at most 128).
fn pointer_to(root: &Value, address: usize) -> Option<String> {
    enum Step<'v> {
        Index(usize),
        Key(&'v str),
    }
    enum Level<'v> {
        Items(std::iter::Enumerate<std::slice::Iter<'v, Value>>),
        Members(serde_json::map::Iter<'v>),
    }
    fn level(value: &Value) -> Option<Level<'_>> {
        match value {
            Value::Array(items) => Some(Level::Items(items.iter().enumerate())),
            Value::Object(map) => Some(Level::Members(map.iter())),
            _ => None,
        }
    }
    let here = |value: &Value| std::ptr::from_ref(value) as usize == address;
    if here(root) {
        return Some(String::new());
    }
    // `path[i]` is the step from `levels[i]`'s container to `levels[i + 1]`'s.
    let mut levels: Vec<Level<'_>> = level(root).into_iter().collect();
    let mut path: Vec<Step<'_>> = Vec::new();
    while let Some(current) = levels.last_mut() {
        let next = match current {
            Level::Items(items) => items.next().map(|(i, v)| (Step::Index(i), v)),
            Level::Members(members) => members.next().map(|(k, v)| (Step::Key(k.as_str()), v)),
        };
        let Some((step, value)) = next else {
            levels.pop();
            path.pop();
            continue;
        };
        if here(value) {
            path.push(step);
            let mut pointer = String::new();
            for step in path {
                match step {
                    Step::Index(i) => pointer.push_str(&format!("/{i}")),
                    Step::Key(key) => {
                        pointer.push('/');
                        pointer.push_str(&key.replace('~', "~0").replace('/', "~1"));
                    }
                }
            }
            return Some(pointer);
        }
        if let Some(inner) = level(value) {
            levels.push(inner);
            path.push(step);
        }
    }
    None
}

/// `text`, at most `max` bytes, ending on a character's boundary, with `…` where it was cut.
fn cut(mut text: String, max: usize) -> String {
    if text.len() <= max {
        return text;
    }
    let mut end = max.saturating_sub('…'.len_utf8());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    text.push('…');
    text
}

/// A JSON pointer (`/properties/a/pattern`, `/items/0`) as SPEC's paths write it
/// (`properties.a.pattern`, `items[0]`).
fn dotted(pointer: &str) -> String {
    let mut out = String::new();
    for part in pointer.split('/').skip(1) {
        let part = part.replace("~1", "/").replace("~0", "~");
        if !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()) {
            out.push_str(&format!("[{part}]"));
        } else {
            if !out.is_empty() {
                out.push('.');
            }
            out.push_str(&part);
        }
    }
    out
}

/// The first `$ref` or `$dynamicRef` that points outside the schema: anything but a fragment.
fn outside_reference(schema: &Value) -> Option<SchemaError> {
    let mut stack = vec![schema];
    while let Some(value) = stack.pop() {
        match value {
            Value::Object(map) => {
                for key in ["$ref", "$dynamicRef"] {
                    if let Some(Value::String(target)) = map.get(key)
                        && !target.starts_with('#')
                    {
                        return Some(SchemaError::whole(format!(
                            "refers outside itself ({key} {target}); a schema must be \
                             self-contained"
                        )));
                    }
                }
                stack.extend(map.values());
            }
            Value::Array(items) => stack.extend(items),
            _ => {}
        }
    }
    None
}

/// A retriever that fetches nothing: the daemon never follows a bridge's schema anywhere.
struct Refuse;

impl jsonschema::Retrieve for Refuse {
    fn retrieve(
        &self,
        uri: &jsonschema::Uri<String>,
    ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        Err(format!(
            "{} is outside the schema, and is never fetched",
            uri.as_str()
        )
        .into())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn schemas_are_checked_without_fetching() {
        let ok = [
            json!({}),
            json!(true),
            json!({"type": "object", "properties": {"a": {"$ref": "#/$defs/a"}},
                   "$defs": {"a": {"type": "string"}}}),
            json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "type": "string"}),
            // A property named $ref is not a reference.
            json!({"properties": {"$ref": {"type": "string"}}}),
            // Linear patterns are fine.
            json!({"pattern": "^[a-z]+(-[a-z]+)*$"}),
            json!({"propertyNames": {"pattern": "^x-[a-z]+$"}}),
        ];
        for schema in ok {
            assert_eq!(compile(&schema).err(), None, "{schema}");
        }
        let bad = [
            (json!(5), "", "not a JSON Schema"),
            (json!({"type": "nothing"}), "type", "not a JSON Schema"),
            (json!({"pattern": "("}), "pattern", "not a valid pattern"),
            (
                json!({"$ref": "https://example.com/s.json"}),
                "",
                "refers outside itself",
            ),
            (
                json!({"items": {"$ref": "other.json#/a"}}),
                "",
                "refers outside itself",
            ),
            (
                json!({"$dynamicRef": "file:///etc/passwd"}),
                "",
                "refers outside itself",
            ),
            (
                json!({"$ref": "#/$defs/missing"}),
                "$ref",
                "points at nothing",
            ),
            (
                json!({"$schema": "http://json-schema.org/draft-07/schema#"}),
                "$schema",
                "draft 2020-12",
            ),
        ];
        for (schema, at, want) in bad {
            let error = compile(&schema).unwrap_err();
            assert_eq!(error.at, at, "{schema}: {error:?}");
            assert!(error.message.contains(want), "{schema}: {error:?}");
        }
    }

    #[test]
    fn a_pattern_that_needs_backtracking_never_compiles() {
        for (schema, at) in [
            (json!({"pattern": "^(?=a)a$"}), "pattern"),
            (json!({"pattern": "^(?=.*\\d)(?=.*[a-z]).{8,}$"}), "pattern"),
            (json!({"pattern": "a(?!b)"}), "pattern"),
            (json!({"pattern": "(?<=a)b"}), "pattern"),
            (json!({"pattern": "(?<!a)b"}), "pattern"),
            (json!({"pattern": "(a)\\1"}), "pattern"),
            (
                json!({"properties": {"name": {"pattern": "(\\w+) \\1"}}}),
                "properties.name.pattern",
            ),
            (
                json!({"prefixItems": [{"pattern": "(?=x)"}]}),
                "prefixItems[0].pattern",
            ),
            (
                json!({"propertyNames": {"pattern": "(?=x)y"}}),
                "propertyNames.pattern",
            ),
            (
                json!({"$defs": {"a": {"pattern": "(a)\\1"}}}),
                "$defs.a.pattern",
            ),
        ] {
            let error = compile(&schema).unwrap_err();
            assert_eq!(error.at, at, "{schema}: {error:?}");
            assert!(error.message.contains("linear time"), "{schema}: {error:?}");
        }
    }

    #[test]
    fn a_pattern_over_the_size_limit_never_compiles() {
        // A counted repetition of a class: about 2 MiB compiled.
        let schema = json!({"pattern": "^(\\w{100}){1000}$"});
        let error = compile(&schema).unwrap_err();
        assert_eq!(error.at, "pattern", "{error:?}");
        assert!(compile(&json!({"pattern": "^(\\w{10}){10}$"})).is_ok());
    }

    #[test]
    fn problems_name_their_place() {
        let validator = compile(&json!({"type": "object", "properties": {
            "a": {"type": "array", "items": {"type": "string"}}}}))
        .unwrap();
        assert_eq!(first_problem(&validator, &json!({"a": ["x"]})), None);
        let problem = first_problem(&validator, &json!({"a": ["x", 3]})).unwrap();
        assert!(problem.starts_with("a[1]: "), "{problem}");
        assert_eq!(dotted("/a~1b/0/c~0d"), "a/b[0].c~d");
    }

    #[test]
    fn a_failing_any_of_is_named_at_its_value() {
        let schema = compile(&json!({"type": "array", "items": {"anyOf": [
            {"type": "string"},
            {"type": "object", "properties": {"n": {"anyOf": [{"type": "integer"}, {"type": "null"}]}}}
        ]}}))
        .unwrap();
        assert_eq!(first_problem(&schema, &json!(["a", {"n": 1}])), None);
        assert_eq!(
            first_problem(&schema, &json!(["a", {"n": 1}, 3])).as_deref(),
            Some("[2]: matches none of its anyOf")
        );
        // A one-of whose branches both hold has no single place.
        let one = compile(&json!({"oneOf": [{"type": "number"}, {"type": "integer"}]})).unwrap();
        assert!(
            first_problem(&one, &json!(5))
                .unwrap()
                .contains("more than one")
        );
        assert_eq!(
            first_problem(&one, &json!("x")).as_deref(),
            Some("matches none of its oneOf")
        );
        let not = compile(&json!({"items": {"not": {"type": "null"}}})).unwrap();
        assert_eq!(
            first_problem(&not, &json!([1, null])).as_deref(),
            Some("[1]: matches what its not forbids")
        );
    }

    #[test]
    fn a_property_name_that_fails_its_pattern_is_named_at_its_object() {
        // jsonschema gives `propertyNames` a value of its own for each name: not in the value's
        // tree, so it is located the usual way.
        let schema = compile(&json!({"properties": {"headers": {
            "propertyNames": {"pattern": "^x-[a-z]+$"}}}}))
        .unwrap();
        let problem = first_problem(&schema, &json!({"headers": {"x-ok": 1, "Bad": 2}}));
        assert_eq!(
            problem.as_deref(),
            Some("headers: \"Bad\" does not match \"^x-[a-z]+$\"")
        );
    }

    #[test]
    fn the_first_problem_is_named_whichever_keyword_finds_it() {
        let schema = compile(&json!({"type": "array", "items": {
            "type": "string", "pattern": "^[a-z]+$"}}))
        .unwrap();
        // [1] fails our pattern, [2] too, [3] jsonschema's own type.
        let problem = first_problem(&schema, &json!(["a", "B", "C", 3]));
        assert_eq!(
            problem.as_deref(),
            Some("[1]: \"B\" does not match \"^[a-z]+$\"")
        );
    }

    #[test]
    fn calls_at_once_on_one_schema_each_get_their_own_failure() {
        let schema = compile(&json!({"type": "array", "items": {"properties": {
            "tags": {"uniqueItems": true},
            "name": {"pattern": "^[a-z]+$"}}}}))
        .unwrap();
        let mut repeated = vec![json!({"tags": [1, 2], "name": "a"}); 8];
        repeated[3] = json!({"tags": [5, 5], "name": "a"});
        let mut misnamed = vec![json!({"tags": [1], "name": "a"}); 8];
        misnamed[6] = json!({"tags": [1], "name": "A"});
        let (repeated, misnamed) = (Value::Array(repeated), Value::Array(misnamed));
        std::thread::scope(|threads| {
            for (value, want) in [
                (&repeated, "[3].tags: items [0] and [1] are equal"),
                (&misnamed, "[6].name: \"A\" does not match \"^[a-z]+$\""),
            ] {
                let schema = &schema;
                threads.spawn(move || {
                    for _ in 0..2000 {
                        assert_eq!(first_problem(schema, value).as_deref(), Some(want));
                    }
                });
            }
        });
    }

    #[test]
    fn a_problem_is_cut_on_a_character() {
        // A type error prints the value: 1 MiB of a three-byte character.
        let schema = compile(&json!({"items": {"type": "number"}})).unwrap();
        let value = json!(["€".repeat(350_000)]);
        let problem = first_problem(&schema, &value).unwrap();
        assert!(problem.len() <= MAX_PROBLEM_BYTES, "{}", problem.len());
        assert!(problem.starts_with("[0]: \"€€"), "{problem}");
        assert!(problem.ends_with('…'), "{problem}");
        for max in 0..12 {
            let text = cut("a€b€".repeat(4), max);
            assert!(text.len() <= max.max('…'.len_utf8()), "{max}: {text}");
        }
        assert_eq!(cut("short".to_owned(), 5), "short");
    }

    #[test]
    fn patterns_are_matched_by_the_daemon_s_automaton() {
        // jsonschema's engine reads `\b` as a Unicode word boundary, so it finds none between
        // `é` and `a`; the daemon's, as ECMA 262 says, finds one: the validator and the locator
        // both match with the daemon's.
        let schema = compile(&json!({"items": {"pattern": "\\bab"}})).unwrap();
        assert_eq!(first_problem(&schema, &json!(["éab", "x ab"])), None);
        let problem = first_problem(&schema, &json!(["éab", "xab"])).unwrap();
        assert_eq!(problem, "[1]: \"xab\" does not match \"\\\\bab\"");
    }

    #[test]
    fn formats_and_contents_are_annotations() {
        // What the bound leans on: these check nothing in 2020-12, so decoding or parsing a
        // string never happens.
        for (schema, value) in [
            (json!({"format": "email"}), json!("x")),
            (json!({"format": "regex"}), json!("(")),
            (json!({"contentEncoding": "base64"}), json!("!!!")),
            (json!({"contentMediaType": "application/json"}), json!("{")),
            (
                json!({"contentMediaType": "application/json", "contentSchema": {"type": "null"}}),
                json!("1"),
            ),
        ] {
            assert_eq!(
                first_problem(&compile(&schema).unwrap(), &value),
                None,
                "{schema}"
            );
        }
    }

    /// Schemas with every kind of keyword the locator meets, and values that break each.
    fn corpus() -> (Vec<Value>, Vec<Value>) {
        let schemas = vec![
            json!({"type": "string"}),
            json!({"type": ["integer", "null"]}),
            json!({"enum": ["a", "b"]}),
            json!({"enum": [1, "a", [1], {"k": 1}]}),
            json!({"const": {"a": [1, 2]}}),
            json!({"multipleOf": 2}),
            json!({"maximum": 3, "exclusiveMinimum": 0}),
            json!({"exclusiveMaximum": 3, "minimum": 0}),
            json!({"minLength": 2, "maxLength": 3, "pattern": "^[a-z]+$"}),
            json!({"minItems": 1, "maxItems": 2, "uniqueItems": true}),
            json!({"contains": {"type": "string"}, "minContains": 2, "maxContains": 3}),
            json!({"minProperties": 1, "maxProperties": 2, "required": ["a"]}),
            json!({"dependentRequired": {"a": ["b"]}}),
            json!({"properties": {"a": {"type": "integer"}, "b": {"items": {"type": "string"}}}}),
            json!({"propertyNames": {"pattern": "^x"}, "properties": {"x1": {"type": "null"}}}),
            json!({"prefixItems": [{"type": "integer"}, {"type": "string"}], "items": false}),
            json!({"items": {"properties": {"n": {"minimum": 0}}}}),
            json!({"propertyNames": {"maxLength": 1}}),
            json!({"dependentSchemas": {"a": {"required": ["c"]}}}),
            json!({"allOf": [{"type": "object"}, {"required": ["a"]}]}),
            json!({"anyOf": [{"type": "string"}, {"items": {"type": "integer"}}]}),
            json!({"oneOf": [{"type": "integer"}, {"type": "string"}]}),
            json!({"not": {"type": "array"}}),
            json!({"if": {"type": "integer"}, "then": {"minimum": 5}, "else": {"type": "string"}}),
            json!({"$defs": {"p": {"$anchor": "p", "type": "integer", "minimum": 1}},
                   "properties": {"a": {"$ref": "#p"}, "b": {"$ref": "#/$defs/p"}}}),
            json!({"properties": {"a/b": {"type": "string"}, "c d": {"$ref": "#/properties/a~1b"}}}),
            json!({"type": ["object", "integer"], "properties": {"next": {"$ref": "#"}}}),
            json!({"$defs": {"node": {"type": "object", "required": ["v"],
                       "properties": {"v": {"type": "integer"}, "kids": {"items": {"$ref": "#/$defs/node"}}},
                       "anyOf": [{"properties": {"v": {"minimum": 0}}}, {"required": ["neg"]}]}},
                   "$ref": "#/$defs/node"}),
            json!({"items": {"oneOf": [{"type": "integer"}, {"anyOf": [{"type": "string"}, {"type": "null"}]}]},
                   "maxItems": 4}),
            json!({"properties": {
                "50%": {"anyOf": [{"type": "integer"}, {"type": "string"}]},
                "a b#c\u{e9}": {"not": {"type": "null"}}}}),
            json!(false),
            json!(true),
        ];
        let values = vec![
            json!(null),
            json!(true),
            json!(0),
            json!(4),
            json!(7),
            json!(1.5),
            json!(-3),
            json!(""),
            json!("abc"),
            json!("A b"),
            json!([]),
            json!([1, 2, 2]),
            json!([1, "a"]),
            json!(["a", "b", "c", "d"]),
            json!([{"n": -1}]),
            json!({}),
            json!({"a": 1}),
            json!({"a": "x", "b": [1]}),
            json!({"a": 1, "b": ["x"], "c": 3}),
            json!({"x1": null, "y": 1}),
            json!({"a": [1, 2]}),
            json!({"a/b": "x", "c d": 3}),
            json!({"next": {"next": "no"}}),
            json!({"v": 1, "kids": [{"v": -1, "kids": [{"v": "x"}]}]}),
            json!({"v": 1, "kids": [{"v": 2}, {"v": -1, "neg": true}]}),
            json!({"50%": [], "a b#c\u{e9}": 1}),
            json!({"50%": 5, "a b#c\u{e9}": null}),
        ];
        (schemas, values)
    }

    #[test]
    fn the_locator_holds_what_the_schema_holds_and_names_true_places() {
        let (schemas, values) = corpus();
        let mut errors = 0;
        for schema in &schemas {
            let compiled = compile(schema).unwrap();
            let Some(locate) = &compiled.locate else {
                panic!("no locator for {schema}");
            };
            for value in &values {
                let holds = compiled.check.is_valid(value);
                let found = locate.validate(value).err();
                // It accepts at least what the schema does.
                if holds {
                    assert!(found.is_none(), "{schema} {value}: {found:?}");
                    continue;
                }
                let Some(found) = found else {
                    // Only a one-of with two branches holding.
                    assert!(schema.to_string().contains("oneOf"), "{schema} {value}");
                    continue;
                };
                errors += 1;
                // Its place is one the schema's own errors name.
                let theirs: Vec<String> = compiled
                    .check
                    .iter_errors(value)
                    .map(|e| e.instance_path().as_str().to_owned())
                    .collect();
                let place = found.instance_path().as_str().to_owned();
                assert!(
                    theirs.contains(&place),
                    "{schema} {value}: {place} not in {theirs:?}"
                );
                // With one error, not under an anyOf or oneOf, it is that error's.
                let first = compiled.check.validate(value).unwrap_err();
                let under = first.schema_path().as_str();
                if theirs.len() == 1 && !under.contains("anyOf") && !under.contains("oneOf") {
                    assert_eq!(place, theirs[0], "{schema} {value}");
                    if !under.ends_with("/not") {
                        assert_eq!(found.to_string(), first.to_string(), "{schema} {value}");
                    }
                }
            }
        }
        assert!(errors > 300, "{errors}");
    }
}
