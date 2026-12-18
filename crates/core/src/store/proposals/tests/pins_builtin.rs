//! V51: the built-in pins, one row each, and a promise kept.
use super::workstreams_migration::{columns, schema};
use super::*;

const WHO: &str = "a built-in pin is Today by you or My MRs by its bridge";

/// Pin `n`, without a session: a built-in of `kind` on `bridge`, by `by`.
fn builtin(
    s: &Store,
    n: u32,
    kind: &str,
    bridge: Option<&str>,
    by: &str,
) -> rusqlite::Result<usize> {
    s.connection().execute(
        "INSERT INTO pins (id, kind, by, bridge_id, title, wide, version, updated_at, blocks)
         VALUES (?1, ?2, ?3, ?4, 'Pin', 0, 1, 0, '[]')",
        rusqlite::params![format!("pin_{n:026}"), kind, by, bridge],
    )
}

#[track_caller]
fn refused(r: rusqlite::Result<usize>, words: &str) {
    let e = r.expect_err(words).to_string();
    assert!(e.contains(words), "{e} (wanted {words})");
}

#[test]
fn v50_upgrades_and_downgrades_with_the_built_in_pins() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("builtin.db");
    let mut s = Store::open(&path).unwrap();
    populate(&mut s);
    s.connection()
        .execute_batch(wire_migration::UNDO_V51)
        .unwrap();
    assert_eq!(s.schema_version().unwrap(), 50);
    assert!(!columns(s.connection(), "commitments", "main").contains(&"done_at".to_owned()));
    let old = (schema(s.connection()), dump(&s));
    drop(s);
    // A V50 store, as a person's would be, with no built-in pin yet, copied before the upgrade.
    let copy = dir.path().join("copy.db");
    std::fs::copy(&path, &copy).unwrap();
    let s = Store::open(&copy).unwrap();
    assert_eq!(s.schema_version().unwrap(), Store::known_version());
    let c = s.connection();
    assert!(columns(c, "commitments", "main").contains(&"done_at".to_owned()));
    let made: i64 = c
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE name IN
              ('pins_builtin','pins_builtin_kind','pins_builtin_bridge','briefing_promises')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(made, 4);
    let ok: String = c
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .unwrap();
    assert_eq!(ok, "ok");
    let broken: i64 = c
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(broken, 0);
    c.execute_batch(wire_migration::UNDO_V51).unwrap();
    assert_eq!((schema(s.connection()), dump(&s)), old);
}

#[test]
fn a_built_in_is_today_by_you_or_my_mrs_by_its_bridge_and_one_row_each() {
    let s = world();
    let you = r#"{"by":"you"}"#;
    let gitlab = r#"{"by":"bridge","bridge":"gitlab"}"#;
    builtin(&s, 1, "today", None, you).unwrap();
    builtin(&s, 2, "my_mrs", Some("gitlab"), gitlab).unwrap();
    // The byline is read field by field, never as text: any order or spacing will do.
    builtin(
        &s,
        3,
        "my_mrs",
        Some("jira"),
        r#"{ "bridge": "jira", "by": "bridge" }"#,
    )
    .unwrap();
    // A My MRs on a bridge named '' coalesces with Today's none; the kinds keep them
    // one row each.
    builtin(&s, 6, "my_mrs", Some(""), r#"{"by":"bridge","bridge":""}"#).unwrap();
    // One row each, gone or not: a rested built-in comes back as its next version.
    refused(builtin(&s, 4, "today", None, you), "UNIQUE");
    refused(builtin(&s, 4, "my_mrs", Some("gitlab"), gitlab), "UNIQUE");
    s.connection()
        .execute(
            "UPDATE pins SET gone='expired', gone_at=1 WHERE kind='today'",
            [],
        )
        .unwrap();
    refused(builtin(&s, 4, "today", None, you), "UNIQUE");
    for (kind, bridge, by) in [
        ("today", Some("gitlab"), you),
        ("today", None, r#"{"by":"bridge","bridge":"gitlab"}"#),
        (
            "today",
            None,
            r#"{"by":"agent","role":"coder","session":"s"}"#,
        ),
        ("my_mrs", None, you),
        ("my_mrs", None, r#"{"by":"bridge"}"#),
        ("my_mrs", Some("gitlab"), you),
        ("my_mrs", Some("slack"), gitlab),
        ("my_mrs", Some("slack"), r#"{"by":"bridge"}"#),
        ("my_mrs", Some("slack"), r#"{"by":"you","bridge":"slack"}"#),
        ("my_mrs", Some("slack"), r#""bridge""#),
        ("sprint", None, you),
        (
            "on_call",
            Some("slack"),
            r#"{"by":"bridge","bridge":"slack"}"#,
        ),
        ("agent", None, you),
    ] {
        refused(builtin(&s, 5, kind, bridge, by), WHO);
    }
    // A byline that isn't JSON, or none, is still the row's CHECK to refuse.
    for by in ["not json", ""] {
        refused(builtin(&s, 5, "today", None, by), "CHECK constraint failed");
    }
    let c = s.connection();
    refused(
        c.execute(
            "INSERT INTO pins (id, kind, title, wide, version, updated_at, blocks)
             VALUES ('pin_5', 'today', 'Pin', 0, 1, 0, '[]')",
            [],
        ),
        "CHECK constraint failed",
    );
    // A built-in keeps its bridge.
    refused(
        c.execute(
            "UPDATE pins SET bridge_id='slack', version=2 WHERE kind='my_mrs' AND bridge_id='gitlab'",
            [],
        ),
        "a pin is what it was made as",
    );
    assert_eq!(count(&s, "pins"), 4);
}
