//! V52: `pin_presses` keeps its seqs, so a told one's is never given again.
use super::workstreams_migration::schema;
use super::*;

/// A working session `n`.
fn session(s: &Store, n: u32) {
    s.connection()
        .execute(
            "INSERT INTO agent_sessions (id, role, cwd, claude, model, state, state_name,
               started_at, ran_ms, host)
             VALUES (?1, 'coder', '', ?1, '', '{\"state\":\"working\"}', 'working', 0, 0, '{}')",
            rusqlite::params![format!("ses_{n:026}")],
        )
        .unwrap();
}

/// Pin `n`, an agent's, of session `n`.
fn pin(s: &Store, n: u32) {
    s.connection()
        .execute(
            "INSERT INTO pins (id, kind, session, key, by, title, wide, version, updated_at,
               blocks)
             VALUES (?1, 'agent', ?2, ?3, NULL, 'Pin', 0, 1, 0, '[]')",
            rusqlite::params![
                format!("pin_{n:026}"),
                format!("ses_{n:026}"),
                format!("k{n}")
            ],
        )
        .unwrap();
}

/// A press of pin `n`'s version `v` by `who`, without its seq.
fn press(s: &Store, n: u32, v: u32, who: u32) -> rusqlite::Result<usize> {
    s.connection().execute(
        "INSERT INTO pin_presses (pin_id, session, version, pressed)
         VALUES (?1, ?2, ?3, '{}')",
        rusqlite::params![format!("pin_{n:026}"), format!("ses_{who:026}"), v],
    )
}

/// Every press: its seq, pin, session, version and pressed.
fn presses(s: &Store) -> Vec<(i64, String, String, i64, String)> {
    s.connection()
        .prepare("SELECT seq,pin_id,session,version,pressed FROM pin_presses ORDER BY seq")
        .unwrap()
        .query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// The greatest seq in the table.
fn top(s: &Store) -> i64 {
    s.connection()
        .query_row("SELECT coalesce(max(seq),0) FROM pin_presses", [], |r| {
            r.get(0)
        })
        .unwrap()
}

/// Where `pin_presses`' AUTOINCREMENT stands, once it has begun.
fn stood_to(s: &Store) -> Option<i64> {
    s.connection()
        .query_row(
            "SELECT seq FROM sqlite_sequence WHERE name='pin_presses'",
            [],
            |r| r.get(0),
        )
        .ok()
}

#[track_caller]
fn refused(r: rusqlite::Result<usize>, words: &str) {
    let e = r.expect_err(words).to_string();
    assert!(e.contains(words), "{e} (wanted {words})");
}

#[test]
fn v51_upgrades_and_downgrades_with_the_presses_kept() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("presses.db");
    let mut s = Store::open(&path).unwrap();
    populate(&mut s);
    s.connection()
        .execute_batch(wire_migration::UNDO_V52)
        .unwrap();
    assert_eq!(s.schema_version().unwrap(), 51);
    // Presses as V48 kept them, at seqs of its own choosing.
    session(&s, 1);
    session(&s, 2);
    pin(&s, 1);
    pin(&s, 2);
    for (seq, n) in [(3, 1), (7, 2)] {
        s.connection()
            .execute(
                "INSERT INTO pin_presses (seq,pin_id,session,version,pressed)
                 VALUES (?1,?2,?3,1,'{}')",
                rusqlite::params![seq, format!("pin_{n:026}"), format!("ses_{n:026}")],
            )
            .unwrap();
    }
    let then = presses(&s);
    let old = (schema(s.connection()), dump(&s));
    drop(s);
    // A V51 store, as a person's would be, copied before the upgrade.
    let copy = dir.path().join("copy.db");
    std::fs::copy(&path, &copy).unwrap();
    let s = Store::open(&copy).unwrap();
    assert_eq!(s.schema_version().unwrap(), Store::known_version());
    let c = s.connection();
    // The rows keep their seqs, and AUTOINCREMENT stands at the copied max.
    assert_eq!(presses(&s), then);
    assert_eq!(stood_to(&s), Some(7));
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
    // A told press's seq is never given again: the last row deleted, then the table emptied.
    c.execute("DELETE FROM pin_presses WHERE seq=7", [])
        .unwrap();
    press(&s, 2, 2, 2).unwrap();
    assert_eq!(top(&s), 8);
    c.execute("DELETE FROM pin_presses", []).unwrap();
    press(&s, 1, 2, 1).unwrap();
    assert_eq!(top(&s), 9);
    // What the table began with holds: the owner, the fixed, the UNIQUE and the CHECK.
    refused(press(&s, 1, 3, 2), "a press is told to its pin's owner");
    refused(press(&s, 1, 2, 1), "UNIQUE");
    refused(
        c.execute(
            "INSERT INTO pin_presses (pin_id,session,version,pressed)
             VALUES ('pin_00000000000000000000000001','ses_00000000000000000000000001',3,'x')",
            [],
        ),
        "CHECK constraint failed",
    );
    refused(
        c.execute("UPDATE pin_presses SET version=9", []),
        "a press is what it was",
    );
    // The deliverer's read keeps its index.
    let plan: String = {
        let mut stmt = c
            .prepare(
                "EXPLAIN QUERY PLAN
                 SELECT seq,pin_id,pressed FROM pin_presses WHERE session=?1 ORDER BY seq",
            )
            .unwrap();
        stmt.query_map(["ses_00000000000000000000000001"], |r| {
            r.get::<_, String>(3)
        })
        .unwrap()
        .map(Result::unwrap)
        .collect::<Vec<_>>()
        .join("\n")
    };
    assert!(plan.contains("INDEX pin_presses_of (session=?)"), "{plan}");
    assert!(!plan.contains("TEMP B-TREE"), "{plan}");
    // The presses back as they were, and down again to the same place.
    c.execute("DELETE FROM pin_presses", []).unwrap();
    for (seq, n) in [(3, 1), (7, 2)] {
        c.execute(
            "INSERT INTO pin_presses (seq,pin_id,session,version,pressed)
             VALUES (?1,?2,?3,1,'{}')",
            rusqlite::params![seq, format!("pin_{n:026}"), format!("ses_{n:026}")],
        )
        .unwrap();
    }
    c.execute_batch(wire_migration::UNDO_V52).unwrap();
    assert_eq!(presses(&s), then);
    assert_eq!((schema(s.connection()), dump(&s)), old);
}
