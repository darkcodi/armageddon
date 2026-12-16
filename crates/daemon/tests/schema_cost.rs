//! What checking a value against a bridge schema costs, and that the daemon bounds it
//! (SPEC §8.1, `armageddond::schema`). The shapes that would cost seconds or gigabytes are only
//! ever refused here, never validated; what is validated is accepted, and checked well within
//! the bound, so a regression that multiplies its cost fails a test rather than the host.
//!
//! The bounds are on the measuring thread's CPU time ([`measure`]), so a busy machine never
//! fails them: each sits about the geometric middle of what it takes in debug and what the
//! failure it guards takes, written beside it.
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

/// A CPU clock: what this thread, or the whole process, has run.
fn cpu(clock: libc::clockid_t) -> Duration {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid timespec this function owns, for the call to fill.
    #[allow(unsafe_code)]
    let r = unsafe { libc::clock_gettime(clock, &mut ts) };
    assert_eq!(
        r,
        0,
        "clock_gettime({clock}): {}",
        std::io::Error::last_os_error()
    );
    Duration::new(
        u64::try_from(ts.tv_sec).unwrap(),
        u32::try_from(ts.tv_nsec).unwrap(),
    )
}

/// The CPU time `f` took on this thread, and the most it held beyond what was held before it.
///
/// CPU time, not wall time: a busy machine makes `f` wait, never run longer, so a bound fails
/// only when the code gets slower. `f` must do its work on this thread; the process's CPU time
/// is read too, and work done on other threads fails the test, so a pool can't hide a cost.
/// Every test here holds [`alone`], so the binary's other threads are idle meanwhile.
fn measure<T>(f: impl FnOnce() -> T) -> (T, Duration, usize) {
    let before = HELD.load(Ordering::Relaxed);
    PEAK.store(before, Ordering::Relaxed);
    let (thread0, process0) = (
        cpu(libc::CLOCK_THREAD_CPUTIME_ID),
        cpu(libc::CLOCK_PROCESS_CPUTIME_ID),
    );
    let out = f();
    let took = cpu(libc::CLOCK_THREAD_CPUTIME_ID) - thread0;
    let process = cpu(libc::CLOCK_PROCESS_CPUTIME_ID) - process0;
    let elsewhere = process.saturating_sub(took);
    assert!(
        elsewhere <= ELSEWHERE.max(took / 10),
        "the measured work ran on other threads: {took:?} on this one, {process:?} in all"
    );
    (
        out,
        took,
        PEAK.load(Ordering::Relaxed).saturating_sub(before),
    )
}

/// What other threads may run while one measures: libtest's own, and the allocator's counters.
const ELSEWHERE: Duration = Duration::from_millis(50);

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
        // 136 s on 4 MiB of `99999.0`: a number that isn't an i64 is compared with each member.
        (
            "an enum of 100,000 integers",
            json!({"type": "array", "items": {"enum": (0..100_000).collect::<Vec<_>>()}}),
        ),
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
    // Each bound below is CPU time on this thread: what it takes in debug, the bound, and what
    // the failure it guards takes, measured with that slow path put back (READY M2-cost-cpu).
    // ~10–30 µs (chain), ~4–24 ms (ladders), ~0.6 ms (comment tree) debug; bound 0.1 s; the
    // ladders with no application limit, at their deepest (19): 0.18–0.38 s valid, 0.72 s
    // invalid. The chain and the comment tree are fixed shapes no slow path reaches; chain(5)'s
    // seconds are refused above.
    let bound = Duration::from_millis(100);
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
fn unique_items_that_round_to_one_number_are_checked_within_the_bound() {
    let _alone = alone();
    // About 4 MiB of distinct pairs of integers near 2^64, which all round to one f64: hashed
    // by that f64, as jsonschema hashes them, each insert compared with every one before (17 s).
    let base = 18_446_744_073_709_549_568u64 - 1000;
    let mut pairs: Vec<Value> = (0..95_000u64)
        .map(|k| json!([base + k % 2000, base + k / 2000]))
        .collect();
    let schema = accepted(&json!({"type": "array", "uniqueItems": true}));
    let valid = Value::Array(pairs.clone());
    // CPU time: ~70 ms debug; bound 2 s; hashed by the f64, as jsonschema hashes: 37 s.
    let (problem, took, _) = measure(|| first_problem(&schema, &valid));
    assert_eq!(problem, None);
    assert!(took < Duration::from_secs(2), "{took:?}");
    pairs.push(json!([base + 7, base]));
    // CPU time: ~150 ms debug; bound 2 s; hashed by the f64: as the valid one, it reads them all.
    let (problem, took, _) = measure(|| first_problem(&schema, &Value::Array(pairs)));
    assert_eq!(problem.as_deref(), Some("items [7] and [95000] are equal"));
    assert!(took < Duration::from_secs(2), "{took:?}");
}

/// `n` uniqueItems on one array.
fn unique_flat(n: usize) -> Value {
    json!({"allOf": vec![json!({"uniqueItems": true}); n]})
}

/// One uniqueItems at each of `n` levels of arrays.
fn unique_nested(n: usize) -> Value {
    (0..n).fold(
        json!({}),
        |inner, _| json!({"uniqueItems": true, "items": inner}),
    )
}

/// Arrays `levels` deep around about `bytes` of distinct integers, each array of `width` items
/// but the innermost.
fn nested_integers(bytes: usize, levels: u32, width: usize) -> Value {
    let inner = bytes / 8 / width.pow(levels - 1);
    let mut next = 1_000_000u64;
    fn build(levels: u32, width: usize, inner: usize, next: &mut u64) -> Value {
        if levels == 1 {
            let items = (0..inner).map(|_| {
                *next += 1;
                json!(*next)
            });
            return Value::Array(items.collect());
        }
        Value::Array(
            (0..width)
                .map(|_| build(levels - 1, width, inner, next))
                .collect(),
        )
    }
    build(levels, width, inner, &mut next)
}

/// About `bytes` of distinct objects of 26 small members.
fn small_objects(bytes: usize) -> Value {
    let one: serde_json::Map<String, Value> =
        ('a'..='z').map(|c| (c.to_string(), json!(0))).collect();
    let size = serde_json::to_vec(&one).unwrap().len() + 6;
    Value::Array(
        (0..bytes / size)
            .map(|i| {
                let mut o = one.clone();
                o.insert("a".into(), json!(i));
                Value::Object(o)
            })
            .collect(),
    )
}

#[test]
fn unique_items_count_for_every_value_under_their_array() {
    let _alone = alone();
    // 63 on one array of 500,000 distinct integers took 6.7 s: refused, as the 64 applications
    // allow it.
    // CPU time: ~0.5–2 ms debug; bound 0.1 s; no slow path of the analysis was found (with its
    // work unbounded and no cycle check, it refuses in ~2 ms): the bound is its own cost alone.
    let (why, took, _) = measure(|| refused(&unique_flat(63)));
    println!("63 uniqueItems refused in {took:.2?}");
    assert!(took < Duration::from_millis(100), "{took:?}");
    assert!(
        why.starts_with(": the value itself is under more than 4 uniqueItems"),
        "{why}"
    );
    // 62 on each level of a recursion took 0.31 s more a level, 45 s at serde_json's 128.
    let deep = json!({"$defs": {"n": {"allOf": vec![json!({"uniqueItems": true}); 62],
        "items": {"$ref": "#/$defs/n"}}}, "$ref": "#/$defs/n"});
    // CPU time: ~0.4 ms debug; bound 0.1 s; as above, no slow path of the analysis was found.
    let (why, took, _) = measure(|| refused(&deep));
    println!("62 uniqueItems in a cycle refused in {took:.2?}");
    assert!(took < Duration::from_millis(100), "{took:?}");
    assert!(
        why.starts_with("$defs.n.allOf[0].uniqueItems: a uniqueItems in a $ref cycle"),
        "{why}"
    );
    // The widest accepted: 4 on one array, and 4 levels of arrays, on 4 MiB.
    let flat = Value::Array(distinct_integers(4 * MIB));
    let nested = nested_integers(4 * MIB, 4, 16);
    let objects = small_objects(4 * MIB);
    for (schema, value) in [
        (unique_flat(4), &flat),
        (unique_nested(4), &nested),
        (unique_flat(4), &objects),
    ] {
        let schema = accepted(&schema);
        // CPU time: ~1.2 s (flat), ~0.4 s (nested), ~0.85 s (objects) debug; bound 30 s; items
        // told apart by a hash they all share: over 900 s. jsonschema's own uniqueItems takes
        // 0.16 s here: not a slow path on these values.
        let (problem, took, _) = measure(|| first_problem(&schema, value));
        assert_eq!(problem, None);
        assert!(took < Duration::from_secs(30), "{took:?}");
    }
}

/// The pattern regex's lazy DFA thrashes on: a word character `k` from the end of a repeat.
fn thrash(k: usize) -> Value {
    json!({"type": "string", "pattern": format!("^[\\s\\S]*\\w[\\s\\S]{{{k}}}$")})
}

#[test]
fn a_pattern_costs_one_step_per_byte_whatever_it_is() {
    let _alone = alone();
    // On jsonschema's engine K = 1000 took 50 s on 4 MiB; here it is refused, as is K = 100.
    for k in [100, 1000] {
        let why = refused(&thrash(k));
        assert!(
            why.starts_with("pattern: this pattern's automaton is larger than 1 MiB"),
            "{why}"
        );
    }
    let k = (0..40)
        .take_while(|&k| compile(&thrash(k)).is_ok())
        .last()
        .unwrap();
    assert!(k >= 8, "{k}");
    // 4 MiB of `a` and space with a word character k + 1 from the end: every application
    // reads the whole string to find its match. 64 applications: the items subschema and 63.
    let mut seed = 7u32;
    let mut text: Vec<u8> = (0..4 * MIB)
        .map(|_| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            if seed >> 16 & 1 == 0 { b'a' } else { b' ' }
        })
        .collect();
    let at = text.len() - k - 1;
    text[at] = b'a';
    let text = String::from_utf8(text).unwrap();
    let schema = accepted(&json!({"type": "array", "items": {"allOf": vec![thrash(k); 63]}}));
    let value = json!([text]);
    // CPU time: ~0.95 s debug; bound 30 s; jsonschema's engine (regex's lazy DFA) with K
    // unbounded, at K = 1000: over 900 s (50 s in release on one application). At the K accepted
    // here it takes 0.37 s: the slow path is the pattern that thrashes, which the budget refuses.
    let (problem, took, held) = measure(|| first_problem(&schema, &value));
    assert_eq!(problem, None);
    assert!(took < Duration::from_secs(30), "K = {k}: {took:?}");
    assert!(held < MIB, "{held}");
}

#[test]
fn a_schema_s_patterns_are_built_within_their_budget() {
    let _alone = alone();
    // 400 patterns of ~1.5 MiB each in jsonschema's engine (586 MiB, your FIX's point 4): each
    // one's DFA is over 1 MiB, so the first is refused and nothing more is built.
    let many = |n: usize, count: usize| {
        let properties: serde_json::Map<String, Value> = (0..count)
            .map(|i| {
                let pattern = format!("[\\s\\S]{{{n}}}x{i}");
                (
                    format!("p{i}"),
                    json!({"type": "string", "pattern": pattern}),
                )
            })
            .collect();
        json!({"properties": properties})
    };
    // CPU time: ~0.25 s debug; bound 7 s; with no budget, every DFA built: ~200 s.
    let (why, took, held) = measure(|| compile(&many(1000, 400)).err().unwrap());
    assert_eq!(why.at, "properties.p0.pattern", "{why:?}");
    assert!(
        took < Duration::from_secs(7) && held < 16 * MIB,
        "{took:?} {held}"
    );
    // Smaller ones, accepted one by one, until together they would pass 4 MiB.
    // CPU time: ~0.64 s debug; bound 3 s; with no budget, all 400 built: 14–16 s.
    let (why, took, held) = measure(|| compile(&many(250, 400)).err().unwrap());
    assert!(
        why.message.contains("together are larger than 4 MiB"),
        "{why:?}"
    );
    assert!(
        took < Duration::from_secs(3) && held < 16 * MIB,
        "{took:?} {held}"
    );
}

#[test]
#[ignore = "timings, by hand, in release"]
fn the_slowest_pattern_builds() {
    let _alone = alone();
    let mut slowest: Vec<(Duration, String, bool)> = Vec::new();
    type Family = (&'static str, Box<dyn Fn(usize) -> String>, Vec<usize>);
    let families: Vec<Family> = vec![
        (
            "digits",
            Box::new(|n| format!("x(?:\\d+,?){{1,{n}}}")),
            (500..=3000).step_by(250).collect(),
        ),
        (
            "words",
            Box::new(|n| format!("x(?:[a-z]+[0-9]*){{1,{n}}}")),
            (500..=3000).step_by(250).collect(),
        ),
        (
            "pairs",
            Box::new(|n| format!("x(?:[ab]+[cd]?){{1,{n}}}")),
            (500..=3000).step_by(250).collect(),
        ),
        (
            "dot",
            Box::new(|n| format!("^.{{1,{n}}}$")),
            (100..=1000).step_by(100).collect(),
        ),
        (
            "any",
            Box::new(|n| format!("[\\s\\S]{{{n}}}x")),
            (100..=1000).step_by(100).collect(),
        ),
        (
            "thrash",
            Box::new(|n| format!("^[\\s\\S]*\\w[\\s\\S]{{{n}}}$")),
            (4..=14).collect(),
        ),
        (
            "letters",
            Box::new(|n| format!("^\\p{{L}}{{1,{n}}}$")),
            (5..=40).step_by(5).collect(),
        ),
    ];
    for (name, pattern, sizes) in &families {
        for &n in sizes {
            let schema = json!({"pattern": pattern(n)});
            let t = Instant::now();
            let ok = compile(&schema).is_ok();
            slowest.push((t.elapsed(), format!("{name} {n}: {}", pattern(n)), ok));
        }
    }
    slowest.sort_by_key(|a| std::cmp::Reverse(a.0));
    // The most a schema's patterns take: the slowest that is accepted, until the budget.
    for n in [300, 600] {
        let properties: serde_json::Map<String, Value> = (0..100)
            .map(|i| {
                let pattern = format!("[\\s\\S]{{{n}}}x{i}");
                (
                    format!("p{i}"),
                    json!({"type": "string", "pattern": pattern}),
                )
            })
            .collect();
        let schema = json!({"properties": properties});
        let (refused, took, held) = measure(|| compile(&schema).err());
        println!(
            "100 patterns [\\s\\S]{{{n}}}x<i>: {took:.2?}, held {} at most, refused at {:?}",
            mb(held),
            refused.map(|e| e.at)
        );
    }
    for (took, what, ok) in slowest.iter().take(12) {
        println!(
            "{took:>10.2?} {} {what}",
            if *ok { "accepted" } else { "refused " }
        );
    }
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

#[test]
fn a_failing_value_is_never_copied_to_say_where() {
    let _alone = alone();
    // jsonschema copies the value into the error a custom keyword returns: for this array, about
    // 64 MB of values. The daemon's keywords leave their failure in the schema's slot instead.
    let schema = accepted(&json!({"type": "object", "properties": {
        "rows": {"type": "array", "uniqueItems": true}}}));
    // 1,024 distinct rows of 2,048 digits: 4 MiB of JSON, 2M values.
    let row = |k: usize| -> Value {
        let mut digits = vec![json!(0); 2048];
        for (d, digit) in digits.iter_mut().take(4).enumerate() {
            *digit = json!(k / 10usize.pow(u32::try_from(d).unwrap()) % 10);
        }
        Value::Array(digits)
    };
    let mut rows: Vec<Value> = (0..1024).map(row).collect();
    rows.push(row(7));
    let value = json!({"rows": rows});
    assert!(serde_json::to_vec(&value).unwrap().len() > 4 * MIB);
    // ~70 MB before; now the hash of 1,025 rows.
    let (problem, _, held) = measure(|| first_problem(&schema, &value));
    assert_eq!(
        problem.as_deref(),
        Some("rows: items [7] and [1024] are equal")
    );
    assert!(held < 8 * MIB, "{held} bytes");

    // A 4 MiB string that fails its pattern: neither copied nor quoted whole.
    let schema = accepted(&json!({"type": "array", "items": {"pattern": "^a+$"}}));
    let text = format!("{}!", "a".repeat(4 * MIB));
    let value = json!(["aaa", text]);
    let (problem, _, held) = measure(|| first_problem(&schema, &value));
    let problem = problem.unwrap();
    assert!(problem.starts_with("[1]: \"aaaa"), "{problem}");
    assert!(
        problem.ends_with("…\" does not match \"^a+$\""),
        "{problem}"
    );
    assert!(held < MIB, "{held} bytes");
}

/// About `bytes` of a bridge result: an array of one-digit numbers.
/// About `bytes` of distinct integers, from 1000000: 500,000 in 4 MiB.
fn distinct_integers(bytes: usize) -> Vec<Value> {
    (0..bytes / 8).map(|i| json!(1_000_000 + i)).collect()
}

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
    // The pattern regex's lazy DFA thrashes on, at the largest K accepted: 64 applications to a
    // 4 MiB string that matches only at its end.
    let k = (0..40)
        .take_while(|&k| compile(&thrash(k)).is_ok())
        .last()
        .unwrap();
    let mut text = "a ".repeat(2 * MIB).into_bytes();
    let at = text.len() - k - 1;
    text[at] = b'a';
    let text = String::from_utf8(text).unwrap();
    row(
        &format!("a pattern, K = {k}, 64 times on one 4 MiB string"),
        &json!({"type": "array", "items": {"allOf": vec![thrash(k); 63]}}),
        &json!([text]),
        &json!([text, 1, "no"]),
    );
    // Distinct pairs of integers near 2^64, which round to one f64.
    let base = 18_446_744_073_709_549_568u64 - 1000;
    let mut pairs: Vec<Value> = (0..95_000u64)
        .map(|k| json!([base + k % 2000, base + k / 2000]))
        .collect();
    let valid_pairs = Value::Array(pairs.clone());
    pairs.push(json!([base, base]));
    row(
        "uniqueItems, 95k pairs near 2^64",
        &json!({"type": "array", "uniqueItems": true}),
        &valid_pairs,
        &Value::Array(pairs),
    );
    // uniqueItems: one on 500k distinct integers, and the widest accepted.
    let mut repeat = distinct_integers(four);
    let unique = Value::Array(repeat.clone());
    repeat.push(repeat[0].clone());
    let repeat = Value::Array(repeat);
    row(
        "uniqueItems, 500k distinct integers",
        &json!({"uniqueItems": true}),
        &unique,
        &repeat,
    );
    row(
        "4 uniqueItems, 500k distinct integers",
        &unique_flat(4),
        &unique,
        &repeat,
    );
    // With the widest items besides: distinct values are longer, so fewer.
    let mut both = distinct(63);
    both["allOf"] = unique_flat(4)["allOf"].clone();
    row(
        "4 uniqueItems and 63 distinct per item, 500k distinct integers",
        &both,
        &unique,
        &repeat,
    );
    let nested = nested_integers(four, 4, 16);
    let mut broken = nested.clone();
    broken[0][0][0][1] = broken[0][0][0][0].clone();
    row(
        "uniqueItems at 4 levels of arrays, integers",
        &unique_nested(4),
        &nested,
        &broken,
    );
    let objects = small_objects(four);
    let mut broken = objects.clone();
    if let Some(items) = broken.as_array_mut() {
        let first = items[0].clone();
        items.push(first);
    }
    row(
        &format!(
            "4 uniqueItems, {} objects of 26 members",
            objects.as_array().map_or(0, Vec::len)
        ),
        &unique_flat(4),
        &objects,
        &broken,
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

/// What the process holds now, from the kernel: VmRSS in /proc/self/status.
#[cfg(target_os = "linux")]
fn rss() -> usize {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let kib: usize = status
        .lines()
        .find_map(|l| l.strip_prefix("VmRSS:"))
        .and_then(|v| v.trim().trim_end_matches("kB").trim().parse().ok())
        .unwrap();
    kib * 1024
}

/// A hello whose schemas are `schemas` and a payload schema padded so they come to `bytes`.
#[cfg(target_os = "linux")]
fn hello_of(mut schemas: Value, bytes: usize) -> armageddon_proto::Hello {
    let size = |v: &Value| serde_json::to_vec(v).unwrap().len();
    let mut hello = json!({
        "protocol": "1.0",
        "bridge": {"name": "Test", "version": "0.1.0"},
        "base_url": "http://127.0.0.1:47900",
        "system": "slack",
        "state": "ok",
        "scopes": [],
        "event_kinds": [],
        "action_kinds": [{"kind": "test.echo", "label": "Test"}],
        "request_kinds": [{"kind": "test.ping"}]
    });
    if let Some(settings) = schemas.get_mut("settings").map(Value::take) {
        hello["settings_schema"] = settings;
    }
    if let Some(Value::Array(requests)) = schemas.get_mut("requests").map(Value::take) {
        for (i, params) in requests.into_iter().enumerate() {
            hello["request_kinds"]
                .as_array_mut()
                .unwrap()
                .push(json!({"kind": format!("x.test.r{i}"), "params_schema": params}));
        }
    }
    let parsed: armageddon_proto::Hello = serde_json::from_value(hello.clone()).unwrap();
    let empty = json!({"type": "object", "title": ""});
    let pad = bytes - parsed.schema_bytes() - size(&empty);
    hello["action_kinds"]
        .as_array_mut()
        .unwrap()
        .push(json!({"kind": "x.test.pad", "label": "Pad",
            "payload_schema": {"type": "object", "title": "x".repeat(pad)}}));
    let hello: armageddon_proto::Hello = serde_json::from_value(hello).unwrap();
    assert_eq!(hello.schema_bytes(), bytes);
    hello
}

/// A tree of objects `levels` deep, `width` properties each, strings at its leaves.
#[cfg(target_os = "linux")]
fn tree(levels: u32, width: usize) -> Value {
    if levels == 0 {
        return json!({"type": "string"});
    }
    let properties: serde_json::Map<String, Value> = (0..width)
        .map(|i| (format!("p{i}"), tree(levels - 1, width)))
        .collect();
    json!({"type": "object", "properties": properties})
}

#[test]
#[ignore = "a measurement, by hand: SPEC §8.1's figure for the hello's schema bound"]
#[cfg(target_os = "linux")]
fn the_hello_schema_bound_measured() {
    use armageddon_proto::limits::MAX_HELLO_SCHEMA_BYTES as AT;
    let _alone = alone();
    let mode = armageddon_core::store::Mode::Url("http://127.0.0.1:47900".try_into().unwrap());
    let flat: serde_json::Map<String, Value> = (0..9_000)
        .map(|i| (format!("p{i:05}"), json!({"type": "string"})))
        .collect();
    let enums: Vec<Value> = (0..99)
        .map(|r| {
            let words: Vec<String> = (0..200).map(|w| format!("w{r}x{w}")).collect();
            json!({"type": "object", "properties": {"q": {"enum": words}}})
        })
        .collect();
    let shapes = [
        (
            "flat: string properties",
            json!({"settings": {"type": "object", "properties": flat}}),
        ),
        ("a tree 4 deep, 9 wide", json!({"settings": tree(4, 9)})),
        (
            "99 request kinds, an enum of 200 each",
            json!({"requests": enums}),
        ),
    ];
    for (name, schemas) in shapes {
        let hello = hello_of(schemas, AT);
        let before = rss();
        let (result, took, peak) = measure(|| armageddond::ingest::hello::check(&hello, &mode));
        let after = rss();
        let held = result.map(|_| "accepted").unwrap_or_else(|p| {
            panic!("{name}: refused: {:?}", p.first());
        });
        println!(
            "{name}: {held}; {} KiB of schemas; the allocator's peak {}; RSS {} -> {} (+{}); \
             {took:?} CPU",
            AT / 1024,
            mb(peak),
            mb(before),
            mb(after),
            mb(after.saturating_sub(before)),
        );
    }
}

#[test]
fn a_pattern_failing_deep_in_a_long_array_is_located_cheaply() {
    let _alone = alone();
    let schema = accepted(&json!({"type": "array", "items": {"type": "string", "pattern": "^a$"}}));
    let mut items = vec![json!("a"); 1_000_000];
    items.push(json!("b"));
    let value = Value::Array(items);
    // The walk holds its path, as deep as the value: 54 MB when it held a pointer per item.
    let (problem, _, held) = measure(|| first_problem(&schema, &value));
    assert_eq!(
        problem.as_deref(),
        Some("[1000000]: \"b\" does not match \"^a$\"")
    );
    assert!(held < 4 * 1024, "{held} bytes held while locating");

    // Nested, the failure first: found before the long arrays beside it are opened.
    let schema = accepted(&json!({"properties": {"a": {"items": {"properties": {
        "b": {"items": {"pattern": "^a$"}}}}}}}));
    let mut long = vec![json!("a"); 1_000_000];
    long[0] = json!("x");
    let value = json!({"a": [{"b": long}, {"b": vec![json!("a"); 1_000_000]}]});
    let (problem, _, held) = measure(|| first_problem(&schema, &value));
    assert_eq!(
        problem.as_deref(),
        Some("a[0].b[0]: \"x\" does not match \"^a$\"")
    );
    assert!(held < 4 * 1024, "{held} bytes held while locating");
}
