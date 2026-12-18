//! V47: the Coder's observed failures and its jobs, as the store's own triggers keep them.
use super::*;
use rusqlite::Connection;

const WS: &str = "ws_01JFN0000000000000000000CJ";

/// One observed failure on `coder` in `ws`, with its two reads.
pub(super) fn intake(c: &Connection, generation: i64, coder: &str, ws: &str) {
    for read in ["change", "pipeline"] {
        c.execute(
            "INSERT INTO requests (request_id, bridge_id, kind, params, deadline, state, created_at)
             VALUES (?1, 'gitlab', 'object', '{}', 0, 'created', 0)",
            [format!("req_{generation}_{read}")],
        )
        .unwrap();
    }
    c.execute(
        "INSERT INTO coder_intake (generation, bridge_id, registration, coder_id, project, scope,
           change, pipeline, head, workstream, failed, observed_at, change_read, pipeline_read)
         VALUES (?1, 'gitlab', zeroblob(16), ?2, 'gitlab:project:pay/api', 'project:pay/api',
           'gitlab:mr:pay/api!120', 'gitlab:pipeline:pay/api:900', ?3, ?4, 'test_proration', 0,
           ?5, ?6)",
        rusqlite::params![
            generation,
            coder,
            "a".repeat(40),
            ws,
            format!("req_{generation}_change"),
            format!("req_{generation}_pipeline"),
        ],
    )
    .unwrap();
}

fn native(session: &str) -> String {
    format!("native-{session}")
}

fn session(c: &Connection, id: &str, role: &str, claude: &str) -> rusqlite::Result<usize> {
    c.execute(
        "INSERT INTO agent_sessions (id, role, cwd, claude, model, state, state_name, started_at,
           ran_ms, host)
         VALUES (?1, ?2, '', ?3, '', '{\"state\":\"working\"}', 'working', 0, 0, '{}')",
        [id, role, claude],
    )
}

/// A finished Unverified job for `session`: what a push needs.
pub(super) fn unverified(c: &Connection, generation: i64, session: &str, coder: &str, ws: &str) {
    intake(c, generation, coder, ws);
    self::session(c, session, "coder", &native(session)).unwrap();
    c.execute(
        "INSERT INTO coder_jobs (generation, session_id, claude, binding, claimed_at, phase,
           outcome, finished_at, result)
         VALUES (?1, ?2, ?3, '{}', 0, 'finished', 'unverified', 1, '{}')",
        rusqlite::params![generation, session, native(session)],
    )
    .unwrap();
}

fn store() -> Store {
    let s = Store::open_in_memory().unwrap();
    s.connection()
        .execute(
            "INSERT INTO workstreams (id, title, state, created_at, updated_at)
             VALUES (?1, 'Fix !120', 'doing', 0, 0)",
            [WS],
        )
        .unwrap();
    s
}

fn ses(n: i64) -> String {
    format!("ses_{n}")
}

/// Job `n` in `phase`, with what that phase needs and `outcome` once it has one. Its run, when
/// started, is `run{n}`; `other{n}` is another run in the ledger.
fn job(c: &Connection, n: i64, phase: &str, outcome: &str) {
    intake(c, n, "fix_x", WS);
    session(c, &ses(n), "coder", &native(&ses(n))).unwrap();
    for run in [format!("run{n}"), format!("other{n}")] {
        c.execute(
            "INSERT INTO agent_ledger (run_id, role, at) VALUES (?1, 'coder', 0)",
            [run],
        )
        .unwrap();
    }
    let open = ["claimed", "creating", "prepared", "started"].contains(&phase);
    let owned = ["creating", "prepared", "started"].contains(&phase);
    let received = ["prepared", "started"].contains(&phase);
    c.execute(
        "INSERT INTO coder_jobs (generation, session_id, claude, binding, claimed_at, phase,
           owner, receipt, run, outcome, finished_at, result, cleaned)
         VALUES (?1, ?2, ?3, '{}', 0, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        rusqlite::params![
            n,
            ses(n),
            native(&ses(n)),
            phase,
            owned.then_some(vec![1u8]),
            received.then_some(vec![2u8]),
            (phase == "started").then(|| format!("run{n}")),
            (!open).then_some(outcome),
            (!open).then_some(1),
            (!open && outcome == "unverified").then_some("{}"),
            phase == "closed",
        ],
    )
    .unwrap();
}

fn update(c: &Connection, n: i64, set: &str) -> rusqlite::Result<usize> {
    c.execute(
        &format!("UPDATE coder_jobs SET {set} WHERE generation=?1"),
        [n],
    )
}

#[track_caller]
fn refused(r: rusqlite::Result<usize>, why: &str) {
    let e = r.unwrap_err().to_string();
    assert!(e.contains(why), "{e}");
}

#[track_caller]
fn taken(r: rusqlite::Result<usize>) {
    assert_eq!(r.unwrap(), 1);
}

const FIXED: &str = "an observed failure is what it was";
const ONCE: &str = "a coder job is written once";
const CHECK: &str = "CHECK constraint failed";

#[test]
fn an_observed_failure_never_changes_but_for_its_first_cause_and_is_kept() {
    let s = store();
    let c = s.connection();
    intake(c, 1, "fix_x", WS);
    let stale = "UPDATE coder_intake SET stale_at=5, stale_why='pipeline'";
    for (column, value) in [
        ("generation", "99"),
        ("bridge_id", "'x'"),
        ("registration", "x'00000000000000000000000000000001'"),
        ("coder_id", "'x'"),
        ("project", "'x'"),
        ("scope", "'x'"),
        ("change", "'x'"),
        ("pipeline", "'x'"),
        ("head", "'x'"),
        ("workstream", "'x'"),
        ("failed", "'x'"),
        ("observed_at", "99"),
        ("change_read", "'x'"),
        ("pipeline_read", "'x'"),
    ] {
        refused(c.execute(&format!("{stale}, {column}={value}"), []), FIXED);
    }
    // Nothing is written while it is open but its cause.
    refused(
        c.execute("UPDATE coder_intake SET failed=failed", []),
        FIXED,
    );
    taken(c.execute(stale, []));
    refused(
        c.execute("UPDATE coder_intake SET stale_at=6, stale_why='closed'", []),
        FIXED,
    );
    refused(
        c.execute("UPDATE coder_intake SET stale_at=NULL, stale_why=NULL", []),
        FIXED,
    );
    refused(
        c.execute("DELETE FROM coder_intake", []),
        "an observed failure is kept",
    );
}

#[test]
fn a_disabled_or_latched_coder_project_marks_only_its_open_failures() {
    for (write, why) in [
        (
            "UPDATE coder_projects SET problem='missing_scope' WHERE id=?1",
            "problem",
        ),
        ("DELETE FROM coder_projects WHERE id=?1", "disabled"),
    ] {
        let (s, coder) = super::push::ready();
        let c = s.connection();
        // ready() made 1 and 2, open, on this coder project.
        intake(c, 3, coder.as_str(), super::push::WS);
        c.execute(
            "UPDATE coder_intake SET stale_at=5, stale_why='pipeline' WHERE generation=3",
            [],
        )
        .unwrap();
        intake(c, 4, "fix_other", super::push::WS);
        c.execute(write, [coder.as_str()]).unwrap();
        let marked: Vec<(i64, String)> = c
            .prepare("SELECT generation, why FROM coder_invalidations ORDER BY generation")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(marked, [(1, why.to_owned()), (2, why.to_owned())]);
    }
    // Latched, then disabled: the first mark is kept.
    let (s, coder) = super::push::ready();
    let c = s.connection();
    c.execute(
        "UPDATE coder_projects SET problem='missing_scope' WHERE id=?1",
        [coder.as_str()],
    )
    .unwrap();
    c.execute("DELETE FROM coder_projects WHERE id=?1", [coder.as_str()])
        .unwrap();
    let whys: Vec<String> = c
        .prepare("SELECT why FROM coder_invalidations")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(whys, ["problem", "problem"]);
}

#[test]
fn a_job_is_its_coder_sessions_and_reserves_its_native_id() {
    let s = store();
    let c = s.connection();
    intake(c, 1, "fix_x", WS);
    let insert = |session: &str, claude: &str| {
        c.execute(
            "INSERT INTO coder_jobs (generation, session_id, claude, binding, claimed_at, phase)
             VALUES (1, ?1, ?2, '{}', 0, 'claimed')",
            [session, claude],
        )
    };
    let why = "a coder job is its coder session's";
    session(c, "ses_review", "reviewer", "native-review").unwrap();
    refused(insert("ses_review", "native-review"), why);
    session(c, "ses_1", "coder", "native-1").unwrap();
    refused(insert("ses_1", "native-other"), why);
    taken(insert("ses_1", "native-1"));
    // No other session takes its native id, and other ids are free.
    refused(
        session(c, "ses_2", "assistant", "native-1"),
        "reserved coder identity",
    );
    taken(session(c, "ses_2", "assistant", "native-2"));
}

#[test]
fn what_a_job_is_never_changes_and_it_is_kept() {
    let s = store();
    let c = s.connection();
    job(c, 1, "claimed", "");
    for column in [
        "generation",
        "session_id",
        "claude",
        "binding",
        "claimed_at",
    ] {
        refused(
            update(c, 1, &format!("{column}={column}")),
            "fixed coder binding",
        );
    }
    refused(
        c.execute("DELETE FROM coder_jobs", []),
        "a coder job is kept",
    );
}

/// What a move to `to` writes beside the phase, as its writer would.
fn moving_to(n: i64, to: &str) -> String {
    let with = match to {
        "creating" => ", owner=x'01'".to_owned(),
        "prepared" => ", receipt=x'02'".to_owned(),
        "started" => format!(", run='run{n}'"),
        "finished" => ", outcome='stale', finished_at=1".to_owned(),
        "closed" => ", cleaned=1".to_owned(),
        _ => String::new(),
    };
    format!("phase='{to}'{with}")
}

#[test]
fn a_job_only_moves_forward() {
    const PHASES: [&str; 7] = [
        "claimed", "creating", "prepared", "started", "finished", "cleanup", "closed",
    ];
    let legal = [
        ("claimed", "creating"),
        ("claimed", "finished"),
        ("creating", "prepared"),
        ("creating", "finished"),
        ("prepared", "started"),
        ("prepared", "finished"),
        ("started", "finished"),
        ("finished", "cleanup"),
        ("cleanup", "closed"),
    ];
    let s = store();
    let c = s.connection();
    let mut n = 0;
    for from in PHASES {
        for to in PHASES {
            n += 1;
            job(c, n, from, "stale");
            let r = update(c, n, &moving_to(n, to));
            if from == to || legal.contains(&(from, to)) {
                assert_eq!(r.unwrap(), 1, "{from} to {to}");
            } else {
                let e = r.unwrap_err().to_string();
                assert!(
                    e.contains("a coder job only moves forward"),
                    "{from} to {to}: {e}"
                );
            }
        }
    }
}

#[test]
fn each_written_once_column_is_refused_once_set() {
    let s = store();
    let c = s.connection();
    job(c, 1, "creating", "");
    taken(update(c, 1, "owner=x'01'"));
    refused(update(c, 1, "owner=x'03'"), ONCE);
    refused(update(c, 1, "owner=NULL"), ONCE);
    job(c, 2, "prepared", "");
    taken(update(c, 2, "receipt=x'02'"));
    refused(update(c, 2, "receipt=x'03'"), ONCE);
    refused(update(c, 2, "receipt=NULL"), ONCE);
    job(c, 3, "started", "");
    taken(update(c, 3, "run='run3'"));
    refused(update(c, 3, "run='other3'"), ONCE);
    refused(update(c, 3, "run=NULL"), ONCE);
    // The editor: its three columns together, once.
    job(c, 4, "started", "");
    for one in [
        "editor_boot=zeroblob(16)",
        "editor_pid=7",
        "editor_started=5",
    ] {
        refused(update(c, 4, one), CHECK);
    }
    taken(update(
        c,
        4,
        "editor_boot=zeroblob(16), editor_pid=7, editor_started=5",
    ));
    for change in [
        "editor_boot=x'00000000000000000000000000000001'",
        "editor_pid=8",
        "editor_started=6",
        "editor_boot=NULL, editor_pid=NULL, editor_started=NULL",
    ] {
        refused(update(c, 4, change), ONCE);
    }
    job(c, 5, "claimed", "");
    taken(update(c, 5, "cancelled=1"));
    refused(update(c, 5, "cancelled=0"), ONCE);
    // The outcome, its time and its result, together once.
    job(c, 6, "finished", "unverified");
    for change in [
        "outcome='failed', result=NULL",
        "finished_at=2",
        "result=NULL",
        "result='[]'",
        "outcome=NULL, finished_at=NULL, result=NULL",
    ] {
        refused(update(c, 6, change), ONCE);
    }
    job(c, 7, "closed", "stale");
    refused(update(c, 7, "cleaned=0"), ONCE);
}

#[test]
fn an_outcome_comes_with_finished_and_a_result_only_with_unverified() {
    let s = store();
    let c = s.connection();
    job(c, 1, "started", "");
    // Neither an outcome nor a result while open.
    refused(update(c, 1, "outcome='stale', finished_at=1"), CHECK);
    refused(update(c, 1, "result='{}'"), CHECK);
    refused(
        update(
            c,
            1,
            "phase='finished', outcome='failed', finished_at=1, result='{}'",
        ),
        CHECK,
    );
    // Nor finished without one.
    refused(update(c, 1, "phase='finished'"), CHECK);
    taken(update(
        c,
        1,
        "phase='finished', outcome='unverified', finished_at=1, result='{}'",
    ));
    // Cleaned only as it closes.
    job(c, 2, "cleanup", "stale");
    refused(update(c, 2, "cleaned=1"), CHECK);
    taken(update(c, 2, "phase='closed', cleaned=1"));
}

#[test]
fn settled_is_set_once_on_an_uncertain_end_and_never_cleared() {
    let s = store();
    let c = s.connection();
    for (n, outcome) in [(1, "unsettled"), (2, "uncertain_exit")] {
        job(c, n, "finished", outcome);
        taken(update(c, n, "settled=1"));
        refused(update(c, n, "settled=0"), ONCE);
    }
    let mut n = 2;
    for outcome in [
        "unverified",
        "failed",
        "sandbox_unavailable",
        "stale",
        "stopped",
        "interrupted",
    ] {
        n += 1;
        job(c, n, "finished", outcome);
        refused(update(c, n, "settled=1"), CHECK);
    }
    // Nor before there is an outcome.
    job(c, 9, "started", "");
    refused(update(c, 9, "settled=1"), CHECK);
}

const DRAFT: &str = "a coder draft is its own finished fix's";

/// ready()'s two finished Unverified jobs, 1 for SESSION and 2 for OTHER_SESSION, with SESSION's
/// push proposed.
fn drafting() -> (Store, String) {
    let (mut s, coder) = super::push::ready();
    let card = super::push::propose(&mut s, &coder).to_string();
    (s, card)
}

#[test]
fn a_draft_is_its_own_sessions_push_or_a_refusal_once_while_finished() {
    let (s, card) = drafting();
    let c = s.connection();
    // Another session's push is never this job's draft.
    refused(update(c, 2, &format!("draft='{card}'")), DRAFT);
    // Never both, and a refusal has words a person can read.
    refused(
        update(c, 1, &format!("draft='{card}', draft_refused='No fix'")),
        CHECK,
    );
    refused(update(c, 1, "draft_refused=''"), CHECK);
    refused(
        update(c, 1, &format!("draft_refused='{}'", "x".repeat(301))),
        CHECK,
    );
    taken(update(c, 1, &format!("draft='{card}'")));
    taken(update(c, 1, &format!("draft='{card}'")));
    refused(update(c, 1, "draft=NULL"), ONCE);
    refused(update(c, 1, "draft=NULL, draft_refused='No fix'"), ONCE);
    taken(update(
        c,
        2,
        &format!("draft_refused='{}'", "x".repeat(300)),
    ));
    refused(update(c, 2, "draft_refused='Other words'"), ONCE);
    refused(update(c, 2, "draft_refused=NULL"), ONCE);
}

#[test]
fn a_draft_is_written_only_while_the_job_is_finished() {
    let (s, card) = drafting();
    let c = s.connection();
    // Not as it leaves finished, nor after.
    refused(
        update(c, 1, &format!("phase='cleanup', draft='{card}'")),
        DRAFT,
    );
    refused(
        update(c, 2, "phase='cleanup', draft_refused='No fix'"),
        DRAFT,
    );
    taken(update(c, 1, "phase='cleanup'"));
    taken(update(c, 2, "phase='cleanup'"));
    refused(update(c, 1, &format!("draft='{card}'")), DRAFT);
    refused(update(c, 2, "draft_refused='No fix'"), DRAFT);
    // Nor before.
    let fresh = store();
    let c = fresh.connection();
    job(c, 1, "started", "");
    refused(update(c, 1, "draft_refused='No fix'"), DRAFT);
    // Nor as it finishes: the draft comes after.
    refused(
        update(
            c,
            1,
            "phase='finished', outcome='unverified', finished_at=1, result='{}', \
             draft_refused='No fix'",
        ),
        DRAFT,
    );
    taken(update(
        c,
        1,
        "phase='finished', outcome='unverified', finished_at=1, result='{}'",
    ));
    taken(update(c, 1, "draft_refused='No fix'"));
}

#[test]
fn only_an_unverified_job_has_a_draft() {
    let s = store();
    let c = s.connection();
    for (n, outcome) in [(1, "failed"), (2, "stale"), (3, "unsettled")] {
        job(c, n, "finished", outcome);
        refused(update(c, n, "draft_refused='No fix'"), CHECK);
    }
    job(c, 4, "finished", "unverified");
    taken(update(c, 4, "draft_refused='No fix'"));
}
