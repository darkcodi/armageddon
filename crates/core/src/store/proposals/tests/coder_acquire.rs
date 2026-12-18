//! V50: the Coder's acquisition of a failed pipeline's reads, its checks and its triggers.
use super::workstreams_migration::schema;
use super::*;
use rusqlite::types::Value as Sql;

const OPEN: &str = "stage IN ('intake','work','waiting','ready')";
const FINAL: [&str; 5] = ["observed", "refused", "stale", "failed", "expired"];

/// The world, with coder projects A and B on gitlab and C on a second GitLab.
fn ready() -> Store {
    let s = world();
    let c = s.connection();
    c.execute(
        "INSERT INTO bridges(bridge_id,name,created_at,enabled,mode,url)
         VALUES('gitlab2','GitLab 2',0,1,'url','ws://127.0.0.1:1')",
        [],
    )
    .unwrap();
    for (n, (bridge, id)) in [("gitlab", "A"), ("gitlab", "B"), ("gitlab2", "C")]
        .into_iter()
        .enumerate()
    {
        c.execute(
            "INSERT INTO coder_projects(bridge_id,project,scope,id,selection,registration,
              account,directory,repository,enabled_at)
             VALUES(?1,?2,?2,?3,randomblob(16),zeroblob(16),'u1','/src',zeroblob(32),0)",
            rusqlite::params![bridge, format!("project:pay/{n}"), id],
        )
        .unwrap();
    }
    s
}

/// A read the daemon sent, due at 1000.
fn request(s: &Store, id: &str) {
    s.connection()
        .execute(
            "INSERT INTO requests(request_id,bridge_id,kind,params,deadline,state,created_at,sent_at)
             VALUES(?1,'gitlab','change.get','{}',1000,'sent',0,0)",
            [id],
        )
        .unwrap();
}

/// A row with every column the defaults give, except those named.
fn insert(s: &Store, set: &[(&str, Sql)]) -> rusqlite::Result<usize> {
    let mut row: Vec<(&str, Sql)> = vec![
        ("seq", Sql::Integer(1)),
        ("bridge_id", Sql::Text("gitlab".into())),
        ("link_source", Sql::Blob(vec![1; 16])),
        ("scope", Sql::Text("project:pay/0".into())),
        ("coder_id", Sql::Text("A".into())),
        ("registration", Sql::Blob(vec![0; 16])),
        ("change", Sql::Text("gitlab:mr:pay/0!7".into())),
        ("pipeline", Sql::Text("gitlab:pipeline:pay/0#91".into())),
        ("stage", Sql::Text("intake".into())),
    ];
    for (col, value) in set {
        match row.iter_mut().find(|(c, _)| c == col) {
            Some(slot) => slot.1 = value.clone(),
            None => row.push((col, value.clone())),
        }
    }
    let cols: Vec<&str> = row.iter().map(|(c, _)| *c).collect();
    let marks = vec!["?"; row.len()].join(",");
    s.connection().execute(
        &format!(
            "INSERT INTO coder_acquire({}) VALUES({marks})",
            cols.join(",")
        ),
        rusqlite::params_from_iter(row.into_iter().map(|(_, v)| v)),
    )
}

fn text(v: &str) -> Sql {
    Sql::Text(v.to_owned())
}

/// A row at `stage` for coder `coder`, waiting on its change read `r{seq}` when waiting.
fn at(s: &Store, seq: i64, coder: &str, stage: &str) {
    let read = format!("r{seq}");
    request(s, &read);
    let mut set = vec![
        ("seq", Sql::Integer(seq)),
        ("coder_id", text(coder)),
        ("stage", text(stage)),
        ("change_read", text(&read)),
    ];
    if stage == "waiting" {
        set.push(("waiting", text(&read)));
    }
    if stage == "refused" || stage == "stale" {
        set.push(("why", text("closed")));
    }
    insert(s, &set).unwrap();
}

/// The row's stage, waiting and why.
fn row(s: &Store, seq: i64) -> (String, Option<String>, Option<String>) {
    s.connection()
        .query_row(
            "SELECT stage,waiting,why FROM coder_acquire WHERE seq=?1",
            [seq],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap()
}

fn stage(s: &Store, seq: i64) -> String {
    row(s, seq).0
}

/// Settles request `id` to `state` at `finished`, with a valid or invalid result when given.
fn settle(s: &Store, id: &str, state: &str, finished: i64, valid: Option<bool>) {
    let (result, problem) = match valid {
        None => (None, None),
        Some(true) => (Some("{}"), None),
        Some(false) => (Some("{}"), Some("not a change")),
    };
    s.connection()
        .execute(
            "UPDATE requests SET state=?2,finished_at=?3,result=?4,result_valid=?5,
              result_problem=?6 WHERE request_id=?1",
            rusqlite::params![id, state, finished, result, valid, problem],
        )
        .unwrap();
}

#[track_caller]
fn refused(result: rusqlite::Result<usize>, words: &str) {
    let e = result.expect_err(words).to_string();
    assert!(e.contains(words), "{e} (wanted {words})");
}

#[test]
fn v49_upgrades_and_downgrades_with_the_acquisitions() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("acquire.db");
    let mut s = Store::open(&path).unwrap();
    populate(&mut s);
    s.connection()
        .execute_batch(wire_migration::UNDO_V50)
        .unwrap();
    assert_eq!(s.schema_version().unwrap(), 49);
    let old = (schema(s.connection()), dump(&s));
    drop(s);
    // A V49 store, as a person's would be, copied before the upgrade.
    let copy = dir.path().join("copy.db");
    std::fs::copy(&path, &copy).unwrap();
    let s = Store::open(&copy).unwrap();
    assert_eq!(s.schema_version().unwrap(), Store::known_version());
    assert_eq!(count(&s, "coder_acquire"), 0);
    request(&s, "r1");
    insert(
        &s,
        &[
            ("stage", text("waiting")),
            ("change_read", text("r1")),
            ("waiting", text("r1")),
        ],
    )
    .unwrap();
    let c = s.connection();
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
    c.execute("DELETE FROM coder_acquire", []).unwrap();
    c.execute("DELETE FROM requests WHERE request_id='r1'", [])
        .unwrap();
    c.execute_batch(wire_migration::UNDO_V50).unwrap();
    assert_eq!((schema(s.connection()), dump(&s)), old);
}

#[test]
fn each_check_refuses_what_it_should() {
    let s = ready();
    for r in ["r1", "r2", "r3"] {
        request(&s, r);
    }
    // The widest rows that fit: both reads, waiting on either, and a refusal's longest word.
    insert(
        &s,
        &[
            ("seq", Sql::Integer(i64::MAX)),
            ("stage", text("waiting")),
            ("change_read", text("r1")),
            ("pipeline_read", text("r2")),
            ("waiting", text("r2")),
        ],
    )
    .unwrap();
    insert(
        &s,
        &[
            ("seq", Sql::Integer(2)),
            ("stage", text("refused")),
            ("why", text(&"w".repeat(32))),
        ],
    )
    .unwrap();
    insert(
        &s,
        &[
            ("seq", Sql::Integer(3)),
            ("stage", text("waiting")),
            ("change_read", text("r3")),
            ("waiting", text("r3")),
        ],
    )
    .unwrap();
    let seq = |n: i64| ("seq", Sql::Integer(n));
    refused(insert(&s, &[seq(0)]), "CHECK constraint failed");
    refused(insert(&s, &[seq(-1)]), "CHECK constraint failed");
    refused(
        insert(&s, &[seq(4), ("registration", Sql::Blob(vec![0; 15]))]),
        "CHECK constraint failed",
    );
    refused(
        insert(&s, &[seq(4), ("registration", Sql::Blob(vec![0; 17]))]),
        "CHECK constraint failed",
    );
    refused(
        insert(&s, &[seq(4), ("stage", text("proposed"))]),
        "CHECK constraint failed",
    );
    // Waiting, and only waiting, has a read it waits for, and that read is one of its own.
    refused(
        insert(&s, &[seq(4), ("stage", text("waiting"))]),
        "CHECK constraint failed",
    );
    request(&s, "r4");
    request(&s, "r5");
    refused(
        insert(
            &s,
            &[seq(4), ("change_read", text("r4")), ("waiting", text("r4"))],
        ),
        "CHECK constraint failed",
    );
    refused(
        insert(
            &s,
            &[
                seq(4),
                ("stage", text("waiting")),
                ("change_read", text("r4")),
                ("waiting", text("r5")),
            ],
        ),
        "CHECK constraint failed",
    );
    // A why for refused and stale alone, of one to 32 characters.
    for stage in ["refused", "stale"] {
        refused(
            insert(&s, &[seq(4), ("stage", text(stage))]),
            "CHECK constraint failed",
        );
    }
    for stage in ["intake", "work", "ready", "observed", "failed", "expired"] {
        refused(
            insert(
                &s,
                &[seq(4), ("stage", text(stage)), ("why", text("closed"))],
            ),
            "CHECK constraint failed",
        );
    }
    for why in [String::new(), "w".repeat(33)] {
        refused(
            insert(&s, &[seq(4), ("stage", text("stale")), ("why", text(&why))]),
            "CHECK constraint failed",
        );
    }
    // Each read is a request, of one acquisition only.
    for (col, taken) in [("change_read", "r1"), ("pipeline_read", "r2")] {
        refused(
            insert(&s, &[seq(4), (col, text("nothing"))]),
            "FOREIGN KEY constraint failed",
        );
        refused(insert(&s, &[seq(4), (col, text(taken))]), "UNIQUE");
    }
    refused(
        insert(
            &s,
            &[
                seq(4),
                ("stage", text("waiting")),
                ("change_read", text("r4")),
                ("pipeline_read", text("r3")),
                ("waiting", text("r3")),
            ],
        ),
        "UNIQUE",
    );
    refused(insert(&s, &[seq(2)]), "UNIQUE");
    for col in [
        "bridge_id",
        "link_source",
        "scope",
        "coder_id",
        "registration",
        "change",
        "pipeline",
        "stage",
    ] {
        refused(insert(&s, &[seq(4), (col, Sql::Null)]), "NOT NULL");
    }
    refused(
        insert(&s, &[seq(4), ("registration", text(&"0".repeat(16)))]),
        "cannot store TEXT value in BLOB column",
    );
    assert_eq!(count(&s, "coder_acquire"), 3);
}

#[test]
fn a_settled_read_moves_what_waits_for_it_by_its_outcome() {
    let s = ready();
    for seq in 1..=8 {
        at(&s, seq, "A", "waiting");
    }
    at(&s, 9, "A", "work");
    settle(&s, "r1", "completed", 999, Some(true));
    settle(&s, "r2", "completed", 10, Some(false));
    settle(&s, "r3", "failed", 10, None);
    settle(&s, "r4", "expired", 1000, None);
    settle(&s, "r5", "completed", 1000, Some(true));
    settle(&s, "r6", "completed", 10, None);
    // An expiry before its deadline is still an expiry, and a failed read is a
    // failure even when it carries a valid result.
    settle(&s, "r7", "expired", 10, None);
    settle(&s, "r8", "failed", 10, Some(true));
    settle(&s, "r9", "completed", 10, Some(true));
    let moved: Vec<_> = (1..=9).map(|seq| row(&s, seq)).collect();
    let want = |stage: &str| (stage.to_owned(), None, None);
    assert_eq!(
        moved,
        [
            want("work"),
            want("failed"),
            want("failed"),
            want("expired"),
            want("expired"),
            want("failed"),
            want("expired"),
            want("failed"),
            want("work")
        ]
    );
    // A correction after the first settlement never moves anything that waits again.
    s.connection()
        .execute(
            "UPDATE coder_acquire SET stage='waiting',waiting='r9' WHERE seq=9",
            [],
        )
        .unwrap();
    settle(&s, "r9", "failed", 20, None);
    assert_eq!(
        row(&s, 9),
        ("waiting".to_owned(), Some("r9".to_owned()), None)
    );
}

#[test]
fn a_coder_project_disabled_or_latched_stales_only_its_open_acquisitions() {
    let s = ready();
    let open = ["intake", "work", "waiting", "ready"];
    for (n, stage) in open.into_iter().chain(FINAL).enumerate() {
        at(&s, n as i64 + 1, "A", stage);
    }
    at(&s, 20, "B", "waiting");
    at(&s, 30, "C", "work");
    at(&s, 31, "C", "failed");
    let before: Vec<_> = (6..=9).map(|seq| row(&s, seq)).collect();
    let c = s.connection();
    c.execute(
        "UPDATE coder_projects SET problem='account_changed' WHERE id='A'",
        [],
    )
    .unwrap();
    let stale = |why: &str| ("stale".to_owned(), None, Some(why.to_owned()));
    for seq in 1..=4 {
        assert_eq!(row(&s, seq), stale("problem"), "{seq}");
    }
    assert_eq!(
        row(&s, 5),
        ("observed".to_owned(), None, None),
        "final rows stay"
    );
    assert_eq!((6..=9).map(|seq| row(&s, seq)).collect::<Vec<_>>(), before);
    assert_eq!(stage(&s, 20), "waiting");
    // Its read settling later moves nothing.
    settle(&s, "r3", "completed", 10, Some(true));
    assert_eq!(row(&s, 3), stale("problem"));

    c.execute("DELETE FROM coder_projects WHERE id='B'", [])
        .unwrap();
    assert_eq!(row(&s, 20), stale("disabled"));
    assert_eq!(stage(&s, 30), "work");
    // A bridge's removal deletes its coder projects, and that stales theirs.
    c.execute("DELETE FROM bridges WHERE bridge_id='gitlab2'", [])
        .unwrap();
    assert_eq!(row(&s, 30), stale("disabled"));
    assert_eq!(stage(&s, 31), "failed");
}

#[test]
fn what_an_acquisition_began_with_and_a_finished_one_never_change() {
    let s = ready();
    at(&s, 1, "A", "intake");
    request(&s, "p1");
    let c = s.connection();
    let update = |set: &str| c.execute(&format!("UPDATE coder_acquire SET {set} WHERE seq=1"), []);
    for set in [
        "seq=2",
        "bridge_id='gitlab2'",
        "link_source=x'02'",
        "scope='project:pay/1'",
        "coder_id='B'",
        "registration=x'00000000000000000000000000000001'",
        "change='gitlab:mr:pay/0!8'",
        "pipeline='gitlab:pipeline:pay/0#92'",
        "change_read=NULL",
        "change_read='p1'",
    ] {
        refused(update(set), "an acquisition reads what it began with");
    }
    // A read not yet made can be made once; the stages up to observed move.
    update("pipeline_read='p1'").unwrap();
    request(&s, "p2");
    insert(&s, &[("seq", Sql::Integer(2))]).unwrap();
    c.execute("UPDATE coder_acquire SET change_read='p2' WHERE seq=2", [])
        .unwrap();
    refused(
        update("pipeline_read=NULL"),
        "an acquisition reads what it began with",
    );
    for to in ["work", "waiting", "ready", "observed"] {
        let waiting = if to == "waiting" { "'r1'" } else { "NULL" };
        update(&format!("stage='{to}',waiting={waiting}")).unwrap();
    }
    for (n, from) in FINAL.into_iter().enumerate() {
        let seq = n as i64 + 10;
        at(&s, seq, "A", from);
        for set in ["stage='intake',why=NULL", "stage=stage"] {
            refused(
                c.execute(
                    &format!("UPDATE coder_acquire SET {set} WHERE seq=?1"),
                    [seq],
                ),
                "a finished acquisition stays as it ended",
            );
        }
    }
    // Rows may be deleted, open or finished.
    c.execute("DELETE FROM coder_acquire", []).unwrap();
    assert_eq!(count(&s, "coder_acquire"), 0);
}

#[test]
fn open_reads_use_their_indexes() {
    let s = ready();
    let plan = |sql: &str| -> String {
        let mut stmt = s
            .connection()
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap();
        stmt.query_map(["work", "gitlab:mr:pay/0!7"], |r| r.get::<_, String>(3))
            .unwrap()
            .map(Result::unwrap)
            .collect::<Vec<_>>()
            .join("\n")
    };
    let next = plan(&format!(
        "SELECT seq FROM coder_acquire WHERE {OPEN} AND stage=?1 AND ?2 IS NOT NULL ORDER BY seq"
    ));
    assert!(
        next.contains("INDEX coder_acquire_by_stage (stage=?)"),
        "{next}"
    );
    assert!(!next.contains("TEMP B-TREE"), "{next}");
    let change = plan(&format!(
        "SELECT seq FROM coder_acquire WHERE {OPEN} AND bridge_id=?1 AND change=?2"
    ));
    assert!(
        change.contains("INDEX coder_acquire_by_change (bridge_id=? AND change=?)"),
        "{change}"
    );
}
