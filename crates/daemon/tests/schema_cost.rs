//! What a bridge's lookaround pattern costs on jsonschema's default engine, which the daemon
//! never uses (SPEC §8.1): run by hand, its times go in READY.
//!
//! `cargo test -p armageddond --release --test schema_cost -- --ignored --nocapture`

#![allow(clippy::unwrap_used, clippy::print_stdout)]

use std::time::Instant;

use serde_json::json;

#[test]
#[ignore = "a timing, by hand: seconds of CPU"]
fn a_lookaround_on_the_default_engine_costs_what_the_daemon_avoids() {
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
