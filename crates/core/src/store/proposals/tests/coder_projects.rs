//! Local fix selections use only synthetic paths and identities.
use super::*;
use armageddon_proto::local_api::ApiErrorCode::{Conflict, InvalidParams, NotFound, Unavailable};
use armageddon_proto::local_api::agents::coder::{
    ApplyCoderProject, CoderProblem, CoderProjectChange, CoderProjects, CoderRevision,
    GetCoderProjects, MAX_CODER_PROJECTS,
};
use armageddon_proto::local_api::agents::review::{ApplyReviewProject, ReviewProjectChange};

const PROJECT: &str = "gitlab:project:pay/api";
const OTHER: &str = "gitlab:project:pay/web";
const PATH: &str = "/private/local/api.git";
const IDENTITY: [u8; 32] = [187; 32];
const ACCOUNT: &str = "user-42";

fn declaration(projects: &[&str]) -> Value {
    let scopes: Vec<(String, String)> = projects
        .iter()
        .map(|p| (format!("project:{p}"), (*p).to_owned()))
        .collect();
    let scopes: Vec<(&str, &str)> = scopes
        .iter()
        .map(|(a, b)| (a.as_str(), b.as_str()))
        .collect();
    let mut h = json!(hello_with("gitlab", world_kinds("gitlab"), &scopes));
    for scope in h["scopes"].as_array_mut().unwrap() {
        scope["kind"] = json!("project");
    }
    h["account"] = json!({"id":ACCOUNT,"name":"Me"});
    h["event_kinds"] = json!(["pipeline.failed", "change.opened"]);
    h["request_kinds"] = json!([{"kind":"object"},{"kind":"change.diff"}]);
    h
}
fn usual() -> Value {
    declaration(&["pay/api", "pay/web"])
}
fn declare(s: &mut Store, value: Value) {
    let h: Hello = serde_json::from_value(value).unwrap();
    s.set_hello(&bridge("gitlab"), &h, t("11:18")).unwrap();
}
fn ready() -> Store {
    let mut s = world();
    declare(&mut s, usual());
    s
}
fn get() -> GetCoderProjects {
    GetCoderProjects {
        bridge: bridge("gitlab"),
    }
}
fn read(s: &Store) -> CoderProjects {
    let view = s.coder_projects(&get()).unwrap();
    get().check_result(&view).unwrap();
    view
}
fn current(s: &Store) -> CoderRevision {
    read(s).revision
}
fn enable(s: &Store, project: &str) -> ApplyCoderProject {
    ApplyCoderProject {
        bridge: bridge("gitlab"),
        revision: current(s),
        change: CoderProjectChange::EnableLocalFixes {
            project: project.parse().unwrap(),
            account: ACCOUNT.parse().unwrap(),
            directory: PATH.to_owned().try_into().unwrap(),
        },
    }
}
fn disable(view: &CoderProjects, project: &str) -> ApplyCoderProject {
    let row = view
        .projects
        .iter()
        .find(|p| p.project.as_str() == project)
        .unwrap();
    ApplyCoderProject {
        bridge: view.bridge.clone(),
        revision: view.revision.clone(),
        change: CoderProjectChange::DisableLocalFixes {
            project: row.project.clone(),
            id: row.id.clone(),
        },
    }
}
fn write(s: &mut Store, op: &ApplyCoderProject) -> CoderProjects {
    let before = read(s);
    let repo = matches!(op.change, CoderProjectChange::EnableLocalFixes { .. }).then_some(IDENTITY);
    let view = s.apply_coder_project(op, repo, t("11:18")).unwrap();
    op.check_result(&before, &view).unwrap();
    assert_eq!(view, read(s));
    view
}
fn add(s: &mut Store, project: &str) -> CoderProjects {
    let op = enable(s, project);
    write(s, &op)
}
#[track_caller]
fn denied(s: &mut Store, op: &ApplyCoderProject, repo: Option<[u8; 32]>, code: ApiErrorCode) {
    let before = read(s);
    let n = count(s, "coder_projects");
    let err = refused(s.apply_coder_project(op, repo, t("11:18")));
    assert_eq!(err.code, code);
    assert!(!serde_json::to_string(&err).unwrap().contains(PATH));
    assert_eq!(read(s), before);
    assert_eq!(count(s, "coder_projects"), n);
}
/// An endpoint edit: the declaration goes until the bridge says hello again.
fn forget_hello(s: &mut Store) {
    let reg = s
        .bridges()
        .unwrap()
        .into_iter()
        .find(|r| r.id == bridge("gitlab"))
        .unwrap();
    let other = Mode::Url(LoopbackUrl::try_from("http://127.0.0.1:47901").unwrap());
    assert!(s.update_bridge(&reg.id, &reg.name, &other).unwrap());
    assert_eq!(count(s, "hellos WHERE bridge_id='gitlab'"), 0);
}
fn problem(s: &Store, project: &str) -> Option<CoderProblem> {
    read(s)
        .projects
        .into_iter()
        .find(|p| p.project.as_str() == project)
        .unwrap()
        .problem
}
fn review(s: &mut Store, connect: bool) {
    let view = s
        .review_projects(
            &armageddon_proto::local_api::agents::review::GetReviewProjects {
                bridge: bridge("gitlab"),
            },
        )
        .unwrap();
    let change = if connect {
        ReviewProjectChange::Connect {
            project: PROJECT.parse().unwrap(),
            directory: PATH.to_owned().try_into().unwrap(),
        }
    } else {
        ReviewProjectChange::Disconnect {
            project: PROJECT.parse().unwrap(),
            id: view.projects[0].id.clone(),
        }
    };
    let op = ApplyReviewProject {
        bridge: bridge("gitlab"),
        revision: view.revision,
        change,
    };
    s.apply_review_project(&op, connect.then_some(IDENTITY), t("11:18"))
        .unwrap();
}

#[test]
fn v43_upgrade_starts_empty_and_a_downgrade_restores_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("coder.db");
    let mut s = Store::open(&path).unwrap();
    populate(&mut s);
    declare(&mut s, usual());
    review(&mut s, true);
    s.connection()
        .execute_batch(wire_migration::UNDO_V44)
        .unwrap();
    assert_eq!(s.schema_version().unwrap(), 43);
    let old = dump(&s);
    drop(s);
    let mut s = Store::open(&path).unwrap();
    assert_eq!(s.schema_version().unwrap(), Store::known_version());
    assert!(read(&s).projects.is_empty());
    assert_eq!(count(&s, "review_projects"), 1);
    let view = add(&mut s, PROJECT);
    drop(s);
    let mut s = Store::open(&path).unwrap();
    assert_eq!(read(&s), view);
    write(&mut s, &disable(&view, PROJECT));
    s.connection()
        .execute_batch(wire_migration::UNDO_V44)
        .unwrap();
    assert_eq!(dump(&s), old);
}

#[test]
fn a_selection_binds_the_sender_account_watch_and_repository_privately() {
    let mut s = ready();
    let view = add(&mut s, PROJECT);
    let row = &view.projects[0];
    assert!(row.id.as_str().starts_with("fix_") && row.problem.is_none());
    assert_eq!(row.account.as_str(), ACCOUNT);
    assert!(!format!("{view:?}").contains(PATH));
    let json = serde_json::to_value(&view).unwrap();
    assert_eq!(json["projects"][0].as_object().unwrap().len(), 4);
    assert!(!json.to_string().contains("187,187"));
    let (scope, repository, registration, selection): (String, Vec<u8>, Vec<u8>, Vec<u8>) = s
        .connection()
        .query_row(
            "SELECT scope,repository,registration,selection FROM coder_projects",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!(scope, "project:pay/api");
    assert_eq!(repository, IDENTITY);
    let link: Vec<u8> = s
        .connection()
        .query_row(
            "SELECT link_source FROM bridges WHERE bridge_id='gitlab'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(registration, link);
    assert_eq!(selection.len(), 16);
    // Nothing is inferred from events or review connections.
    assert_eq!(count(&s, "review_projects"), 0);
    assert_eq!(count(&s, "requests"), 0);
}

#[test]
fn every_change_and_its_reversal_gets_a_new_revision() {
    let mut s = ready();
    let mut seen = vec![current(&s)];
    let mut step = |s: &mut Store, f: &dyn Fn(&mut Store)| {
        f(s);
        let r = current(s);
        assert!(!seen.contains(&r), "repeated revision {}", seen.len());
        seen.push(r);
    };
    // Settings → Autonomy's revision ignores event declarations.
    let mut events = usual();
    events["event_kinds"] = json!(["pipeline.failed"]);
    step(&mut s, &|s| declare(s, events.clone()));
    step(&mut s, &|s| declare(s, usual()));
    step(&mut s, &|s| {
        add(s, PROJECT);
    });
    let mut changed = usual();
    changed["account"]["id"] = json!("someone-else");
    step(&mut s, &|s| declare(s, changed.clone()));
    step(&mut s, &|s| declare(s, usual()));
    step(&mut s, &|s| declare(s, declaration(&["pay/web"])));
    step(&mut s, &|s| declare(s, usual()));
    let mut kinds = usual();
    kinds["event_kinds"] = json!(["change.opened"]);
    step(&mut s, &|s| declare(s, kinds.clone()));
    step(&mut s, &|s| declare(s, usual()));
    for on in [false, true] {
        step(&mut s, &|s| {
            s.set_bridge_enabled(&bridge("gitlab"), on, t("11:18"))
                .unwrap();
        });
    }
    // Shared with Settings → Autonomy, by design.
    step(&mut s, &|s| review(s, true));
    step(&mut s, &|s| review(s, false));
    let stale = ApplyCoderProject {
        revision: seen[0].clone(),
        ..enable(&s, OTHER)
    };
    denied(&mut s, &stale, Some(IDENTITY), Conflict);
}

#[test]
fn a_rolled_over_epoch_never_repeats_a_revision_and_a_failed_write_keeps_it() {
    let mut s = ready();
    let max = "UPDATE coder_epoch SET counter=9223372036854775806";
    s.connection().execute(max, []).unwrap();
    let start = current(&s);
    let op = enable(&s, PROJECT);
    s.connection()
        .execute_batch(
            "CREATE TEMP TRIGGER stop AFTER UPDATE ON coder_epoch
             WHEN NEW.counter=0 BEGIN SELECT raise(ABORT,'stop'); END;",
        )
        .unwrap();
    let err = s.apply_coder_project(&op, Some(IDENTITY), t("11:18"));
    assert!(matches!(err, Err(CallError::Store(_))));
    assert_eq!(current(&s), start);
    assert_eq!(count(&s, "coder_projects"), 0);
    s.connection().execute_batch("DROP TRIGGER stop").unwrap();
    let view = write(&mut s, &op);
    let (counter, prefixes): (i64, i64) = s
        .connection()
        .query_row("SELECT counter,count(*) FROM coder_epoch", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!((counter, prefixes), (0, 1));
    assert_ne!(view.revision, start);
    s.connection().execute(max, []).unwrap();
    assert_ne!(current(&s), start);
}

#[test]
fn a_latched_problem_outlives_its_cause_and_only_disable_clears_it() {
    let cases: [(&str, CoderProblem); 5] = [
        ("account", CoderProblem::AccountChanged),
        ("system", CoderProblem::RegistrationChanged),
        ("scope", CoderProblem::MissingScope),
        ("requests", CoderProblem::MissingDeclaration),
        ("events", CoderProblem::MissingDeclaration),
    ];
    // After an endpoint edit the next declaration is a new hello row.
    for (fresh, (case, expected)) in [false, true]
        .into_iter()
        .flat_map(|f| cases.map(|c| (f, c)))
    {
        let case = &*format!("{case} fresh={fresh}");
        let mut s = ready();
        add(&mut s, PROJECT);
        add(&mut s, OTHER);
        let mut h = usual();
        match case.split(' ').next().unwrap() {
            "account" => h["account"]["id"] = json!("someone-else"),
            "system" => h["system"] = json!("gitlab-eu"),
            "scope" => h = declaration(&["pay/web"]),
            "requests" => h["request_kinds"] = json!([{"kind":"change.diff"}]),
            _ => h["event_kinds"] = json!(["change.opened"]),
        }
        if fresh {
            forget_hello(&mut s);
            assert_eq!(problem(&s, PROJECT), None, "{case}");
        }
        declare(&mut s, h);
        declare(&mut s, usual());
        assert_eq!(problem(&s, PROJECT), Some(expected), "{case}");
        let neighbor = problem(&s, OTHER);
        assert_eq!(
            neighbor,
            (!case.starts_with("scope")).then_some(expected),
            "{case} neighbor"
        );
        for sql in [
            "UPDATE coder_projects SET problem=NULL",
            "UPDATE coder_projects SET problem='missing_scope'",
            "UPDATE coder_projects SET directory='/elsewhere'",
        ] {
            assert!(s.connection().execute(sql, []).is_err(), "{case} {sql}");
        }
        // A kept selection blocks a new one for the same project.
        let again = enable(&s, PROJECT);
        denied(&mut s, &again, Some(IDENTITY), Conflict);
        let op = disable(&read(&s), PROJECT);
        let view = write(&mut s, &op);
        assert_eq!(view.projects.len(), 1, "{case}");
        let back = add(&mut s, PROJECT);
        assert_eq!(problem(&s, PROJECT), None, "{case}");
        assert_eq!(back.projects.len(), 2);
    }
}

#[test]
fn re_enabling_gets_a_fresh_id_and_the_old_one_disables_nothing() {
    let mut s = ready();
    let first = add(&mut s, PROJECT);
    write(&mut s, &disable(&first, PROJECT));
    let second = add(&mut s, PROJECT);
    assert_ne!(first.projects[0].id, second.projects[0].id);
    let old = ApplyCoderProject {
        revision: second.revision.clone(),
        ..disable(&first, PROJECT)
    };
    denied(&mut s, &old, None, Conflict);
    let selections: i64 = s
        .connection()
        .query_row(
            "SELECT count(DISTINCT selection) FROM coder_projects",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(selections, 1);
}

#[test]
fn disable_needs_no_account_directory_hello_or_enabled_bridge() {
    for case in ["off", "removing", "no hello", "account", "directory"] {
        let mut s = ready();
        add(&mut s, OTHER);
        let view = add(&mut s, PROJECT);
        match case {
            "off" => s
                .set_bridge_enabled(&bridge("gitlab"), false, t("11:19"))
                .map(|_| ())
                .unwrap(),
            "removing" => assert!(s.mark_bridge_removing(&bridge("gitlab")).unwrap()),
            "no hello" => forget_hello(&mut s),
            "account" => {
                let mut h = usual();
                h["account"]["id"] = json!("someone-else");
                declare(&mut s, h);
            }
            // The store never touches the filesystem for Disable.
            _ => {}
        }
        let view = {
            let now = read(&s);
            assert_eq!(now.projects.len(), view.projects.len(), "{case}");
            now
        };
        let after = write(&mut s, &disable(&view, PROJECT));
        assert_eq!(after.projects.len(), 1, "{case}");
        assert_eq!(after.projects[0].project.as_str(), OTHER, "{case}");
        if case != "directory" && case != "account" {
            let op = enable(&s, PROJECT);
            denied(&mut s, &op, Some(IDENTITY), Unavailable);
        }
    }
}

#[test]
fn enable_needs_the_watched_project_declarations_and_confirmed_account() {
    let mut s = ready();
    let mut op = enable(&s, PROJECT);
    denied(&mut s, &op, None, InvalidParams);
    let mut wrong = enable(&s, "gitlab:project:pay/unwatched");
    denied(&mut s, &wrong, Some(IDENTITY), InvalidParams);
    wrong = enable(&s, "github:project:pay/api");
    denied(&mut s, &wrong, Some(IDENTITY), InvalidParams);
    if let CoderProjectChange::EnableLocalFixes { account, .. } = &mut op.change {
        *account = "someone-else".parse().unwrap();
    }
    denied(&mut s, &op, Some(IDENTITY), Conflict);
    for (field, value) in [
        ("event_kinds", json!(["change.opened"])),
        ("request_kinds", json!([{"kind":"change.diff"}])),
    ] {
        let mut s = ready();
        let mut h = usual();
        h[field] = value;
        declare(&mut s, h);
        let op = enable(&s, PROJECT);
        denied(&mut s, &op, Some(IDENTITY), Unavailable);
    }
    let missing = GetCoderProjects {
        bridge: bridge("nowhere"),
    };
    assert_eq!(refused(s.coder_projects(&missing)).code, NotFound);
    let view = add(&mut s, PROJECT);
    let mut op = disable(&view, PROJECT);
    denied(&mut s, &op, Some(IDENTITY), InvalidParams);
    op.revision = "coder_0".parse().unwrap();
    denied(&mut s, &op, None, Conflict);
}

#[test]
fn the_limit_counts_kept_selections_and_refuses_one_more() {
    // A declaration holds at most 200 scopes. Kept selections whose watch
    // has gone still count toward the 256.
    let names: Vec<String> = (0..=MAX_CODER_PROJECTS + 200)
        .map(|i| format!("pay/{i:03}"))
        .collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let mut s = world();
    let mut enabled = 0;
    for batch in [&refs[..200], &refs[200..400]] {
        declare(&mut s, declaration(batch));
        for name in batch.iter().take(MAX_CODER_PROJECTS - enabled) {
            let op = enable(&s, &format!("gitlab:project:{name}"));
            s.apply_coder_project(&op, Some(IDENTITY), t("11:18"))
                .unwrap();
            enabled += 1;
        }
    }
    let view = read(&s);
    assert_eq!(view.projects.len(), MAX_CODER_PROJECTS);
    assert_eq!(
        view.projects.iter().filter(|p| p.problem.is_some()).count(),
        200
    );
    let last = enable(&s, &format!("gitlab:project:{}", names[MAX_CODER_PROJECTS]));
    denied(&mut s, &last, Some(IDENTITY), Conflict);
}

#[test]
fn a_late_fault_rolls_back_and_two_writers_have_one_winner() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("writers.db");
    let mut left = Store::open(&path).unwrap();
    populate(&mut left);
    declare(&mut left, usual());
    let before = read(&left);
    let a = enable(&left, PROJECT);
    let b = enable(&left, OTHER);
    left.connection()
        .execute_batch(
            "CREATE TEMP TRIGGER stop AFTER INSERT ON coder_projects
   BEGIN SELECT raise(ABORT,'stop'); END;",
        )
        .unwrap();
    assert!(matches!(
        left.apply_coder_project(&a, Some(IDENTITY), t("11:18")),
        Err(CallError::Store(_))
    ));
    assert_eq!(read(&left), before);
    left.connection()
        .execute_batch("DROP TRIGGER stop")
        .unwrap();
    let mut right = Store::open(&path).unwrap();
    let barrier = std::sync::Barrier::new(2);
    let (x, y) = std::thread::scope(|pool| {
        let other = pool.spawn(|| {
            barrier.wait();
            left.apply_coder_project(&a, Some(IDENTITY), t("11:18"))
        });
        barrier.wait();
        let result = right.apply_coder_project(&b, Some(IDENTITY), t("11:18"));
        (other.join().unwrap(), result)
    });
    let (winner, loser) = if x.is_ok() { (x, y) } else { (y, x) };
    assert_eq!(refused(loser).code, Conflict);
    assert_eq!(winner.unwrap(), read(&left));
    assert_eq!(read(&left), read(&right));
    assert_eq!(read(&left).projects.len(), 1);
}

#[test]
fn review_and_local_fixes_never_enable_each_other() {
    let mut s = ready();
    review(&mut s, true);
    assert!(read(&s).projects.is_empty());
    let view = add(&mut s, PROJECT);
    assert_eq!(count(&s, "review_projects"), 1);
    review(&mut s, false);
    assert_eq!(read(&s).projects.len(), 1);
    review(&mut s, true);
    let op = disable(&read(&s), PROJECT);
    assert_eq!(op.change, disable(&view, PROJECT).change);
    write(&mut s, &op);
    assert_eq!(count(&s, "review_projects"), 1);
    assert!(read(&s).projects.is_empty());
}

#[test]
fn removal_takes_the_selections_with_the_registration() {
    let mut s = ready();
    add(&mut s, PROJECT);
    s.forget_bridge(&bridge("gitlab"), t("11:19")).unwrap();
    assert_eq!(count(&s, "coder_projects"), 0);
    assert_eq!(refused(s.coder_projects(&get())).code, NotFound);
}

#[test]
fn reads_and_latches_use_their_indexes() {
    let s = ready();
    let plan = |sql: &str| -> String {
        let mut stmt = s
            .connection()
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap();
        stmt.query_map(["gitlab", "project:pay/api"], |r| r.get::<_, String>(3))
            .unwrap()
            .map(Result::unwrap)
            .collect::<Vec<_>>()
            .join("\n")
    };
    let list = plan(
        "SELECT id FROM coder_projects WHERE bridge_id=?1 AND ?2 IS NOT NULL ORDER BY project",
    );
    assert!(
        list.contains("USING INDEX sqlite_autoindex_coder_projects_"),
        "{list}"
    );
    assert!(!list.contains("TEMP B-TREE"), "{list}");
    let latch = plan(
        "UPDATE coder_projects SET problem='missing_scope'
         WHERE bridge_id=?1 AND scope=?2 AND problem IS NULL",
    );
    assert!(latch.contains("coder_by_scope"), "{latch}");
}
