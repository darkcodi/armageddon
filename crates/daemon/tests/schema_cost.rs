//! What checking a value against a bridge schema costs, and that the daemon bounds it
//! (SPEC §8.1, `armageddond::schema`). The shapes that would cost seconds or gigabytes are only
//! ever refused here, never validated; what is validated is accepted, and checked well within
//! the bound, so a regression that multiplies its cost fails a test rather than the host.
//!
//! The timings for READY, in release, by hand:
//! `cargo test -p armageddond --release --test schema_cost -- --ignored --nocapture`

#![allow(clippy::unwrap_used, clippy::print_stdout, clippy::panic)]

#[path = "common/shapes.rs"]
mod shapes;

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use armageddond::schema::{Compiled, compile, first_problem};
use serde_json::{Value, json};
use shapes::*;

/// Counts the bytes this test binary holds, and the most since [`peak_from_now`].
struct Counting;

static HELD: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

// SAFETY: every call goes to the system allocator with the caller's own layout and pointer, as
// `GlobalAlloc` requires; the counters are only arithmetic beside it.
#[allow(unsafe_code)]
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's layout, passed on unchanged.
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            let held = HELD.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
            PEAK.fetch_max(held, Ordering::Relaxed);
        }
        p
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: a pointer this allocator gave, with the layout it was given for.
        unsafe { System.dealloc(ptr, layout) };
        HELD.fetch_sub(layout.size(), Ordering::Relaxed);
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// Each test holds this, so the counter sees one test at a time.
static ALONE: Mutex<()> = Mutex::new(());

fn alone() -> MutexGuard<'static, ()> {
    ALONE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What `f` took, and the most it held beyond what was held before it.
fn measure<T>(f: impl FnOnce() -> T) -> (T, Duration, usize) {
    let before = HELD.load(Ordering::Relaxed);
    PEAK.store(before, Ordering::Relaxed);
    let t = Instant::now();
    let out = f();
    let took = t.elapsed();
    (
        out,
        took,
        PEAK.load(Ordering::Relaxed).saturating_sub(before),
    )
}

const MIB: usize = 1024 * 1024;

fn refused(schema: &Value) -> String {
    match compile(schema) {
        Err(e) => format!("{}: {}", e.at, e.message),
        Ok(_) => panic!("accepted {schema}"),
    }
}

fn accepted(schema: &Value) -> Compiled {
    match compile(schema) {
        Ok(compiled) => compiled,
        Err(e) => panic!("refused {schema}: {e:?}"),
    }
}

/// The deepest ladder over a base of `base` the daemon accepts.
fn deepest_ladder(base: usize) -> usize {
    let deepest = (0..20)
        .take_while(|&n| compile(&ladder(n, base)).is_ok())
        .last();
    deepest.unwrap_or_else(|| panic!("no ladder over {base} is accepted"))
}

#[test]
fn shapes_that_cost_seconds_are_refused() {
    let _alone = alone();
    // Unchecked, each of these costs seconds to gigabytes on a short value (READY M2-schema-cost).
    for (name, schema) in [
        ("the chain at 30", chain(30)),
        ("the chain at 5", chain(5)),
        ("crossing chains at 30", crossing(30)),
        ("crossing chains at 5", crossing(5)),
        ("the ladder at 6 over 16", ladder(6, 16)),
        ("the ladder at 1 over 16", ladder(1, 16)),
        ("a recursion through two branches", following()),
        ("a comment tree whose kinds recurse", comments_inside()),
    ] {
        let why = refused(&schema);
        assert!(
            why.contains("subschema applications (at most 64"),
            "{name}: {why}"
        );
    }
    let why = refused(&chain(5));
    assert!(why.starts_with(": the value itself meets 126"), "{why}");
    let why = refused(&comments_inside());
    assert!(
        why.contains("a value at replies[0+]") && why.contains("multiplies at each level"),
        "{why}"
    );
    let why = refused(&following());
    assert!(why.contains("a value at c.c"), "{why}");
}

#[test]
fn the_widest_accepted_shapes_are_checked_within_the_bound() {
    let _alone = alone();
    let bound = Duration::from_secs(2);
    // The chain at its deepest accepted, on what it holds and what it doesn't.
    let schema = accepted(&chain(4));
    for value in [json!(5), json!("x")] {
        let (_, took, _) = measure(|| first_problem(&schema, &value));
        assert!(took < bound, "the chain at 4 on {value}: {took:?}");
    }
    assert_eq!(
        first_problem(&schema, &json!("x")).as_deref(),
        Some("matches none of its anyOf")
    );

    // The deepest ladders, over 20,000 numbers and one that isn't.
    for base in [1, 4, 16] {
        let levels = deepest_ladder(base);
        let schema = accepted(&ladder(levels, base));
        let mut items: Vec<Value> = (0..20_000).map(|i| json!(i)).collect();
        let valid = Value::Array(items.clone());
        items.push(json!(true));
        let invalid = Value::Array(items);
        let (none, took, _) = measure(|| first_problem(&schema, &valid));
        assert_eq!(none, None);
        assert!(took < bound, "the ladder at {levels} over {base}: {took:?}");
        let (problem, took, _) = measure(|| first_problem(&schema, &invalid));
        assert_eq!(
            problem.as_deref(),
            Some("[20000]: matches none of its anyOf")
        );
        assert!(took < bound, "the ladder at {levels} over {base}: {took:?}");
    }

    // The comment tree written to be accepted, 100 replies deep, its leaf wrong.
    let schema = accepted(&comments_beside());
    let good = thread(100, json!({"kind": "image", "url": "u"}));
    let bad = thread(100, json!({"kind": "text", "text": 5}));
    assert_eq!(first_problem(&schema, &good), None);
    let (problem, took, _) = measure(|| first_problem(&schema, &bad));
    let problem = problem.unwrap();
    assert!(
        problem.starts_with(&"replies[0].".repeat(40)) && problem.ends_with('…'),
        "{problem}"
    );
    assert!(took < bound, "{took:?}");
    let bad = thread(20, json!({"kind": "text", "text": 5}));
    let place = "replies[0].".repeat(20);
    assert_eq!(
        first_problem(&schema, &bad).unwrap(),
        format!("{}: matches none of its anyOf", place.trim_end_matches('.'))
    );
}

#[test]
fn a_schema_at_the_limit_is_accepted_and_names_its_places() {
    let _alone = alone();
    // At an item: the items subschema, its two branches, and 61 more beside them: 64.
    let at_limit = |extra: usize| {
        json!({"type": "array", "items": {
            "allOf": vec![json!(true); extra],
            "anyOf": [
                {"type": "string"},
                {"type": "object", "properties": {"n": {"anyOf": [{"type": "integer"}, {"type": "null"}]}}}
            ]
        }})
    };
    let schema = accepted(&at_limit(61));
    assert_eq!(first_problem(&schema, &json!(["a", {"n": 1}])), None);
    assert_eq!(
        first_problem(&schema, &json!(["a", {"n": 1}, 3])).as_deref(),
        Some("[2]: matches none of its anyOf")
    );
    let why = refused(&at_limit(62));
    assert!(why.contains("a value at [0+] meets 65"), "{why}");
}

#[test]
fn a_vendor_schema_is_accepted_and_checked() {
    let _alone = alone();
    let schema = accepted(&vendor_result());
    assert_eq!(first_problem(&schema, &vendor_page(200)), None);
    let mut page = vendor_page(200);
    page["items"][5]["size"] = json!(-1);
    assert_eq!(
        first_problem(&schema, &page).as_deref(),
        Some("items[5]: matches none of its anyOf")
    );
    let mut page = vendor_page(8);
    page["cursor"] = json!(7);
    let problem = first_problem(&schema, &page).unwrap();
    assert!(problem.starts_with("cursor: 7 is not of type"), "{problem}");
}

#[test]
fn memory() {
    let _alone = alone();
    // The counter counts.
    let (_, _, held) = measure(|| std::hint::black_box(vec![1u8; MIB]).len());
    assert!(held >= MIB / 2, "{held}");
    // A failing anyOf collects every branch's errors:
    // here an error per item, about 400 MB; the locator holds none of them.
    let schema = accepted(&json!({"anyOf": [
        {"type": "array", "items": {"type": "string"}},
        {"type": "object"}
    ]}));
    let value = Value::Array((0..1_000_000).map(|_| json!(1)).collect());
    let (problem, _, held) = measure(|| first_problem(&schema, &value));
    assert_eq!(problem.as_deref(), Some("matches none of its anyOf"));
    assert!(held < 50 * MIB, "{held} bytes");

    // The comment tree 100 deep: no branch error lists either.
    let schema = accepted(&comments_beside());
    let bad = thread(100, json!({"kind": "text", "text": 5}));
    let (_, _, held) = measure(|| first_problem(&schema, &bad));
    assert!(held < 4 * MIB, "{held} bytes");
}

/// About `bytes` of a bridge result: an array of one-digit numbers.
fn numbers(bytes: usize) -> Vec<Value> {
    (0..bytes / 2).map(|i| json!(i % 10)).collect()
}

fn mb(bytes: usize) -> String {
    format!("{:.3} MB", bytes as f64 / 1e6)
}

/// An array of what `schema`, whose root is a `$ref` beside its `$defs`, describes.
fn of_items(mut schema: Value) -> Value {
    let target = schema
        .as_object_mut()
        .and_then(|m| m.remove("$ref"))
        .unwrap();
    schema["type"] = json!("array");
    schema["items"] = json!({"$ref": target});
    schema
}

#[test]
#[ignore = "timings, by hand, in release: seconds of CPU"]
fn the_bound_measured() {
    let _alone = alone();
    let four = 4 * MIB;
    let row = |name: &str, schema: &Value, valid: &Value, invalid: &Value| {
        let compiled = accepted(schema);
        let (ok, holds_took, holds_held) = measure(|| first_problem(&compiled, valid));
        assert_eq!(ok, None, "{name}");
        let (problem, broken_took, broken_held) = measure(|| first_problem(&compiled, invalid));
        let problem = problem.unwrap();
        println!(
            "| {name} | {holds_took:.2?} | {} | {broken_took:.2?} | {} | {} |",
            mb(holds_held),
            mb(broken_held),
            problem.chars().take(50).collect::<String>()
        );
    };
    println!("| Shape | holds | held | breaks | held | problem |");
    println!("| --- | --- | --- | --- | --- | --- |");

    let mut values = numbers(four);
    let valid = Value::Array(values.clone());
    values.push(json!(true));
    let invalid = Value::Array(values);
    // Width: distinct subschemas per item, 2M items.
    let distinct = |n: i64| {
        let all: Vec<Value> = (0..n)
            .map(|i| json!({"type": "number", "minimum": -i - 1}))
            .collect();
        json!({"type": "array", "items": {"allOf": all}})
    };
    row(
        "15 distinct per item, 2M items",
        &distinct(15),
        &valid,
        &invalid,
    );
    row(
        "63 distinct per item, 2M items",
        &distinct(63),
        &valid,
        &invalid,
    );
    // One target 31 times per item: the memo's case.
    let same = json!({"$defs": {"d": {"type": "number", "minimum": -1}},
        "type": "array", "items": {"allOf": vec![json!({"$ref": "#/$defs/d"}); 31]}});
    row(
        "one target 31 times per item, 2M items",
        &same,
        &valid,
        &invalid,
    );
    for base in [1, 4, 16] {
        let levels = deepest_ladder(base);
        row(
            &format!("the ladder at {levels} over {base}, 2M items"),
            &ladder(levels, base),
            &valid,
            &invalid,
        );
    }
    row(
        "the chain at 4, 2M items",
        &of_items(chain(4)),
        &valid,
        &invalid,
    );

    // The memo's own memory: about 500k small objects and arrays, each meeting shared targets.
    let shared = json!({"$defs": {
        "o": {"type": ["object", "array"], "maxProperties": 2},
        "p": {"type": ["object", "array"], "maxItems": 3}},
    "type": "array",
    "items": {"allOf": [
        {"allOf": vec![json!({"$ref": "#/$defs/o"}); 7]},
        {"allOf": vec![json!({"$ref": "#/$defs/p"}); 7]},
        {"allOf": vec![json!({"$ref": "#/$defs/o"}); 7]},
        {"allOf": vec![json!({"$ref": "#/$defs/p"}); 7]}
    ]}});
    let mut small: Vec<Value> = (0..500_000)
        .map(|i| {
            if i % 2 == 0 {
                json!({"a": 1})
            } else {
                json!([1])
            }
        })
        .collect();
    let valid_small = Value::Array(small.clone());
    small.push(json!("x"));
    row(
        "2 targets 14 times each, 500k containers",
        &shared,
        &valid_small,
        &Value::Array(small),
    );
    let nested = json!({"$defs": {
            "o": {"type": "array", "maxItems": 3},
            "t": {"type": "array", "items": {"$ref": "#/$defs/t"},
                  "allOf": vec![json!({"$ref": "#/$defs/o"}); 7]}},
        "type": "array", "items": {"$ref": "#/$defs/t"}});
    let mut one = json!([]);
    for _ in 0..4 {
        one = json!([one]);
    }
    let mut deep: Vec<Value> = (0..100_000).map(|_| one.clone()).collect();
    let valid_deep = Value::Array(deep.clone());
    deep.push(json!(1));
    row(
        "a target 7 times per level, 500k nested arrays",
        &nested,
        &valid_deep,
        &Value::Array(deep),
    );

    // Realistic shapes at about 4 MiB.
    let page = vendor_page(38_000);
    println!("(the vendor page: {} bytes)", page.to_string().len());
    let mut broken = page.clone();
    broken["items"][37_001]["size"] = json!(-1);
    row("a vendor result", &vendor_result(), &page, &broken);
    let threads: Vec<Value> = (0..800)
        .map(|_| thread(120, json!({"kind": "image", "url": "u"})))
        .collect();
    let mut bad_threads = threads.clone();
    bad_threads[799] = thread(120, json!({"kind": "text", "text": 5}));
    let threads = Value::Array(threads);
    println!("(the threads: {} bytes)", threads.to_string().len());
    row(
        "comment trees 120 deep",
        &of_items(comments_beside()),
        &threads,
        &Value::Array(bad_threads),
    );
    let any =
        json!({"anyOf": [{"type": "array", "items": {"type": "string"}}, {"type": "object"}]});
    row(
        "an anyOf over 2M numbers",
        &any,
        &json!({}),
        &Value::Array(numbers(four)),
    );
}

#[test]
#[ignore = "a timing, by hand: seconds of CPU"]
fn a_lookaround_on_the_default_engine_costs_what_the_daemon_avoids() {
    let _alone = alone();
    // A lookahead that isn't leading, and a backreference: jsonschema splits off leading
    // lookaheads, but these go to fancy-regex's backtracking VM, bounded only per match.
    let cases = [
        (
            "a lookahead after (a+)+",
            json!({"type": "string", "pattern": "^(a+)+(?!x)$"}),
        ),
        (
            "a backreference",
            json!({"type": "string", "pattern": "^(a+)+\\1$"}),
        ),
    ];
    let linear = json!({"type": "string", "pattern": "^(a+)+$"});
    let plain = jsonschema::draft202012::options()
        .with_pattern_options(jsonschema::PatternOptions::regex())
        .build(&linear)
        .unwrap();
    for (name, schema) in &cases {
        assert!(
            armageddond::schema::compile(schema).is_err(),
            "the daemon's compiler refuses {name}"
        );
    }
    for n in [16usize, 24, 32, 1024, 64 * 1024, 1024 * 1024] {
        // No match: the `!` at the end sends the engine back through every split of the a's.
        let text = json!(format!("{}!", "a".repeat(n)));
        let t = Instant::now();
        let plain_ok = plain.is_valid(&text);
        let plain_took = t.elapsed();
        println!("{n:>8} bytes: the linear engine, ^(a+)+$: {plain_took:>10.3?} ({plain_ok})");
        for (name, schema) in &cases {
            let fancy = jsonschema::draft202012::new(schema).unwrap();
            let t = Instant::now();
            let ok = fancy.is_valid(&text);
            println!(
                "{n:>8} bytes:   the default engine, {name}: {:>10.3?} ({ok})",
                t.elapsed()
            );
        }
    }
    // The limit is per match: a result of many short strings pays it for each.
    let many = json!({"type": "array", "items": {"type": "string", "pattern": "^(a+)+\\1$"}});
    // Distinct strings: an engine may match equal ones once.
    let strings = json!(
        (30..130)
            .map(|n| format!("{}!", "a".repeat(n)))
            .collect::<Vec<_>>()
    );
    let fancy = jsonschema::draft202012::new(&many).unwrap();
    let t = Instant::now();
    // Every error, as a check that reports all problems does; `is_valid` stops at the first.
    let errors = fancy.iter_errors(&strings).count();
    println!(
        "100 strings of 31 to 130 bytes (8 KiB): the backreference, {:.3?} ({errors} errors)",
        t.elapsed()
    );
}
