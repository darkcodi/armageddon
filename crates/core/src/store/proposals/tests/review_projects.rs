//! Review project connections use only synthetic paths and identities.
mod acquisition;
use super::*;
use crate::store::NewRequest;
use armageddon_proto::local_api::ApiErrorCode::{Conflict, InvalidParams, NotFound, Unavailable};
use armageddon_proto::local_api::agents::review::{
    ApplyReviewProject, GetReviewProjects, MAX_REVIEW_PROJECTS, ReviewProjectChange, ReviewProjects,
};
use armageddon_proto::local_api::autonomy::{AutonomyRevision, Level};

const PROJECT: &str = "gitlab:project:pay/api";
const PATH: &str = "/private/local/review";
const IDENTITY: [u8; 32] = [187; 32];

fn current(s: &Store) -> AutonomyRevision {
    s.autonomy().unwrap().revision.unwrap()
}
fn get_params() -> GetReviewProjects {
    GetReviewProjects {
        bridge: bridge("gitlab"),
    }
}
fn read(s: &Store) -> ReviewProjects {
    let view = s.review_projects(&get_params()).unwrap();
    assert_eq!(view.revision, current(s));
    view
}

fn declaration() -> Value {
    let mut value = serde_json::to_value(hello("gitlab", world_kinds("gitlab"))).unwrap();
    value["request_kinds"] = json!([{"kind":"test.ping"},{"kind":"object"},{"kind":"change.diff"}]);
    value
}

fn declare(s: &mut Store, value: Value) {
    let h: Hello = serde_json::from_value(value).unwrap();
    s.set_hello(&bridge("gitlab"), &h, t("11:18")).unwrap();
}

fn ready() -> Store {
    let mut s = world();
    declare(&mut s, declaration());
    s
}

fn connect(s: &Store, project: &str) -> ApplyReviewProject {
    ApplyReviewProject {
        bridge: bridge("gitlab"),
        revision: current(s),
        change: ReviewProjectChange::Connect {
            project: project.parse().unwrap(),
            directory: PATH.to_owned().try_into().unwrap(),
        },
    }
}
fn disconnect(view: &ReviewProjects) -> ApplyReviewProject {
    let p = &view.projects[0];
    ApplyReviewProject {
        bridge: view.bridge.clone(),
        revision: view.revision.clone(),
        change: ReviewProjectChange::Disconnect {
            project: p.project.clone(),
            id: p.id.clone(),
        },
    }
}
fn write(s: &mut Store, op: &ApplyReviewProject) -> ReviewProjects {
    let repo = matches!(op.change, ReviewProjectChange::Connect { .. }).then_some(IDENTITY);
    let view = s.apply_review_project(op, repo, t("11:18")).unwrap();
    assert_ne!(view.revision, op.revision);
    assert_eq!(view, read(s));
    view
}
fn add(s: &mut Store) -> ReviewProjects {
    let op = connect(s, PROJECT);
    write(s, &op)
}
#[track_caller]
fn denied(s: &mut Store, op: &ApplyReviewProject, repo: Option<[u8; 32]>, code: ApiErrorCode) {
    let version = current(s);
    let n = count(s, "review_projects");
    let err = refused(s.apply_review_project(op, repo, t("11:18")));
    assert_eq!(err.code, code);
    assert!(!serde_json::to_string(&err).unwrap().contains(PATH));
    assert_eq!(current(s), version);
    assert_eq!(count(s, "review_projects"), n);
}

#[test]
fn v30_upgrade_starts_empty_and_only_settings_get_the_directory_after_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("review.db");
    let mut s = Store::open(&path).unwrap();
    populate(&mut s);
    declare(&mut s, declaration());
    reply(&mut s, "unrelated");
    // Read before the downgrade: today's read needs today's tables (V44's coder_projects).
    let revision = current(&s);
    s.connection()
        .execute_batch(wire_migration::UNDO_V31)
        .unwrap();
    assert_eq!(s.schema_version().unwrap(), 30);
    let old = dump(&s);
    drop(s);
    let mut s = Store::open(&path).unwrap();
    assert_eq!(s.schema_version().unwrap(), Store::known_version());
    assert_eq!(read(&s).revision, revision);
    assert!(read(&s).projects.is_empty());
    let view = add(&mut s);
    assert_eq!(view.projects[0].directory.as_str(), PATH);
    assert_eq!(view.projects[0].project.as_str(), PROJECT);
    assert!(view.projects[0].id.as_str().starts_with("repo_"));
    assert!(!format!("{view:?}").contains(PATH));
    let json = serde_json::to_value(&view).unwrap();
    assert_eq!(json["projects"][0].as_object().unwrap().len(), 3);
    assert!(!json.to_string().contains("187,187"));
    drop(s);
    let mut s = Store::open(&path).unwrap();
    let private: Vec<u8> = s
        .connection()
        .query_row("SELECT repository FROM review_projects", [], |r| r.get(0))
        .unwrap();
    assert_eq!(private, IDENTITY);
    assert_eq!(read(&s), view);
    assert!(write(&mut s, &disconnect(&view)).projects.is_empty());
    assert_eq!(old, dump(&s));
    assert_eq!(count(&s, "agent_sessions"), 0);
    assert_eq!(count(&s, "requests"), 0);
}

#[test]
fn validation_then_revision_then_current_registration() {
    let mut s = ready();
    let gitlab = bridge("gitlab");
    let stale = connect(&s, PROJECT);
    let malformed = connect(&s, "gitlab:mr:pay/api!118");
    let wrong = connect(&s, "elsewhere:project:pay/api");
    denied(&mut s, &wrong, Some(IDENTITY), InvalidParams);
    denied(&mut s, &stale, None, InvalidParams);
    let view = add(&mut s);
    denied(&mut s, &disconnect(&view), Some(IDENTITY), InvalidParams);
    denied(&mut s, &stale, Some(IDENTITY), Conflict);
    let duplicate = connect(&s, PROJECT);
    denied(&mut s, &duplicate, Some([1; 32]), Conflict);
    let stored: Vec<u8> = s
        .connection()
        .query_row("SELECT repository FROM review_projects", [], |r| r.get(0))
        .unwrap();
    assert_eq!(stored, IDENTITY);
    s.mark_bridge_removing(&gitlab).unwrap();
    denied(&mut s, &malformed, Some(IDENTITY), InvalidParams);
    denied(&mut s, &stale, None, InvalidParams);
    denied(&mut s, &stale, Some(IDENTITY), Conflict);
    let removing = connect(&s, PROJECT);
    denied(&mut s, &removing, Some(IDENTITY), Unavailable);
    assert_eq!(refused(s.review_projects(&get_params())).code, Unavailable);
    s.forget_bridge(&gitlab, t("11:18")).unwrap();
    denied(&mut s, &removing, Some(IDENTITY), Conflict);
    let missing = connect(&s, PROJECT);
    denied(&mut s, &missing, Some(IDENTITY), NotFound);
    assert_eq!(refused(s.review_projects(&get_params())).code, NotFound);
}

#[test]
fn only_the_current_hello_can_authorize_connect_but_disconnect_needs_no_hello() {
    let mut s = ready();
    for pointer in [
        "/request_kinds/1/kind",
        "/request_kinds/2/kind",
        "/action_kinds/0/kind",
        "/action_kinds/0/preconditions/0",
    ] {
        let mut incomplete = declaration();
        *incomplete.pointer_mut(pointer).unwrap() = match pointer {
            "/action_kinds/0/kind" => json!("ticket.comment"),
            "/action_kinds/0/preconditions/0" => json!("ticket_status"),
            _ => json!("search"),
        };
        let view = add(&mut s);
        let old = disconnect(&view);
        declare(&mut s, incomplete);
        denied(&mut s, &old, None, Conflict);
        let request = connect(&s, "gitlab:project:next");
        denied(&mut s, &request, Some(IDENTITY), Unavailable);
        let remove = disconnect(&read(&s));
        write(&mut s, &remove);
        declare(&mut s, declaration());
    }
    let gitlab = bridge("gitlab");
    add(&mut s);
    s.set_bridge_enabled(&gitlab, false, t("11:18")).unwrap();
    let next = connect(&s, "gitlab:project:next");
    denied(&mut s, &next, Some(IDENTITY), Unavailable);
    let remove = disconnect(&read(&s));
    write(&mut s, &remove);
    s.set_bridge_enabled(&gitlab, true, t("11:18")).unwrap();
    add(&mut s);
    s.update_bridge(
        &gitlab,
        "changed",
        &Mode::Url("http://127.0.0.1:40102".parse().unwrap()),
    )
    .unwrap();
    assert!(!s.has_hello(&gitlab).unwrap());
    let next = connect(&s, "gitlab:project:next");
    denied(&mut s, &next, Some(IDENTITY), Unavailable);
    let remove = disconnect(&read(&s));
    write(&mut s, &remove);
}

#[test]
fn a_sender_swap_and_readd_cannot_revive_a_mapping_or_a_disconnect() {
    let mut s = ready();
    let gitlab = bridge("gitlab");
    let old = s
        .bridges()
        .unwrap()
        .into_iter()
        .find(|r| r.id == gitlab)
        .unwrap();
    for swap in [true, false] {
        let first = add(&mut s);
        let mut remove = disconnect(&first);
        if swap {
            let mut other = declaration();
            other["account"] = json!({"id":"elsewhere"});
            declare(&mut s, other);
            assert!(read(&s).projects.is_empty());
        } else {
            s.forget_bridge(&gitlab, t("11:18")).unwrap();
            s.insert_bridge(&old).unwrap();
        }
        declare(&mut s, declaration());
        assert_eq!(count(&s, "review_projects"), 0);
        let second = add(&mut s);
        assert_ne!(second.projects[0].id, first.projects[0].id);
        denied(&mut s, &remove, None, Conflict);
        remove.revision = second.revision.clone();
        denied(&mut s, &remove, None, Conflict);
        assert_eq!(read(&s), second);
        write(&mut s, &disconnect(&second));
    }
}

#[test]
fn only_declarations_and_decisions_advance_the_shared_revision() {
    let mut s = ready();
    let gitlab = bridge("gitlab");
    let view = add(&mut s);
    let mut status = declaration();
    status["state"] = json!("degraded");
    status["message"] = json!("catching up");
    status["limits"] = json!({"max_in_flight":3});
    declare(&mut s, status);
    s.set_heard(&gitlab, t("11:22").into()).unwrap();
    let r = NewRequest {
        id: crate::ids::request_id(t("11:22")).unwrap(),
        bridge: gitlab,
        kind: "object".parse().unwrap(),
        params: serde_json::from_value(json!({"ref":"gitlab:mr:pay/api!118"})).unwrap(),
        deadline: t("11:30").into(),
    };
    s.new_request(&r, t("11:22")).unwrap();
    s.request_sent(&r.id, t("11:23")).unwrap();
    s.request_failed(
        &r.id,
        &armageddon_proto::ErrorDetail::new(armageddon_proto::ErrorCode::UpstreamError, "failed"),
        t("11:25"),
    )
    .unwrap();
    assert_eq!(read(&s), view);
    let mut revised = declaration();
    revised["request_kinds"][1]["label"] = json!("Read this MR");
    declare(&mut s, revised);
    assert_ne!(current(&s), view.revision);
    declare(&mut s, declaration());
    denied(&mut s, &disconnect(&view), None, Conflict);
    let old = disconnect(&read(&s));
    autonomy::set(&mut s, "slack", "message.reply", None, Level::Never).unwrap();
    denied(&mut s, &old, None, Conflict);
    assert_eq!(read(&s).projects, view.projects);
}

#[test]
fn two_connects_from_the_same_snapshot_have_one_winner() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("race.db");
    let mut left = Store::open(&path).unwrap();
    populate(&mut left);
    declare(&mut left, declaration());
    let mut right = Store::open(&path).unwrap();
    let a = connect(&left, PROJECT);
    let b = connect(&right, "gitlab:project:another");
    let start = std::sync::Barrier::new(2);
    let (x, y) = std::thread::scope(|threads| {
        let other = threads.spawn(|| {
            start.wait();
            left.apply_review_project(&a, Some(IDENTITY), t("11:18"))
        });
        start.wait();
        let result = right.apply_review_project(&b, Some([1; 32]), t("11:18"));
        (other.join().unwrap(), result)
    });
    let (winner, loser) = if x.is_ok() { (x, y) } else { (y, x) };
    assert_eq!(refused(loser).code, Conflict);
    assert_eq!(winner.unwrap(), read(&right));
    assert_eq!(read(&left).projects.len(), 1);
}

#[test]
fn review_projects_are_sorted_complete_and_fit_at_the_per_bridge_limit() {
    let mut s = ready();
    let directory = format!("/{}", "\\".repeat(4095));
    let prefix = "gitlab:project:";
    let project = |i: usize| format!("{prefix}{}{i:03}", "x".repeat(512 - prefix.len() - 3));
    // Fill in reverse order with maximally escaped synthetic directories.
    // Exercise the public Connect on the last free slot and on overflow.
    for i in (1..MAX_REVIEW_PROJECTS).rev() {
        s.connection().execute("INSERT INTO review_projects
            SELECT bridge_id,?1,link_source,?2,?3,zeroblob(32),NULL FROM bridges WHERE bridge_id='gitlab'",
            rusqlite::params![project(i),format!("repo_{i:026}"),directory]).unwrap();
    }
    let mut op = connect(&s, &project(0));
    if let ReviewProjectChange::Connect { directory: dir, .. } = &mut op.change {
        *dir = directory.try_into().unwrap();
    }
    let view = write(&mut s, &op);
    assert_eq!(view.projects.len(), MAX_REVIEW_PROJECTS);
    for (i, item) in view.projects.iter().enumerate() {
        assert_eq!(item.project.as_str(), project(i));
    }
    assert!(
        serde_json::to_vec(&view).unwrap().len() + 4096 < armageddon_proto::local_api::MAX_LINE
    );
    let overflow = connect(&s, PROJECT);
    denied(&mut s, &overflow, Some(IDENTITY), Conflict);
    assert_eq!(read(&s), view);
    let removed = write(&mut s, &disconnect(&view));
    assert_eq!(removed.projects.len(), MAX_REVIEW_PROJECTS - 1);
    assert_eq!(add(&mut s).projects.len(), MAX_REVIEW_PROJECTS);
}

#[test]
fn failed_result_read_rolls_back_the_connection_and_token_even_at_rollover() {
    let mut s = ready();
    s.connection()
        .execute(
            "UPDATE autonomy_revision SET counter=9223372036854775806",
            [],
        )
        .unwrap();
    let op = connect(&s, PROJECT);
    s.connection()
        .execute_batch(
            "CREATE TEMP TRIGGER bad_snapshot AFTER INSERT ON review_projects
         WHEN NEW.project='gitlab:project:pay/api'
         BEGIN
           INSERT INTO review_projects VALUES(NEW.bridge_id,'gitlab:project:other',NEW.link_source,
             'repo_00000000000000000000000000','relative/private/local/review',zeroblob(32),NULL);
         END;",
        )
        .unwrap();
    let err = s
        .apply_review_project(&op, Some(IDENTITY), t("11:18"))
        .unwrap_err();
    assert!(matches!(err, CallError::Store(_)));
    assert!(!format!("{err:?}").contains(PATH));
    assert!(read(&s).projects.is_empty());
    assert_eq!(current(&s), op.revision);
    s.connection()
        .execute_batch("DROP TRIGGER bad_snapshot;")
        .unwrap();
    let after = write(&mut s, &op);
    assert_ne!(
        after.revision.as_str().split('-').next(),
        op.revision.as_str().split('-').next()
    );
    let remove = disconnect(&after);
    s.connection()
        .execute_batch(
            "CREATE TEMP TRIGGER rollback_remove AFTER DELETE ON review_projects
         BEGIN SELECT RAISE(ABORT,'injected'); END;",
        )
        .unwrap();
    assert!(s.apply_review_project(&remove, None, t("11:19")).is_err());
    assert_eq!(read(&s), after);
}

#[test]
fn v26_empty_source_is_exact_even_for_two_bridges_of_the_same_system() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v26.db");
    let mut s = Store::open(&path).unwrap();
    populate(&mut s);
    declare(&mut s, declaration());
    let other = bridge("jira");
    let h = serde_json::from_value(declaration()).unwrap();
    s.set_hello(&other, &h, t("11:19")).unwrap();
    s.connection()
        .execute_batch(wire_migration::UNDO_V27)
        .unwrap();
    drop(s);
    let mut s = Store::open(&path).unwrap();
    let first = add(&mut s);
    let mut second = connect(&s, PROJECT);
    second.bridge = other.clone();
    let other_view = s
        .apply_review_project(&second, Some([44; 32]), t("11:18"))
        .unwrap();
    assert_eq!(other_view.projects.len(), 1);
    assert_ne!(first.projects[0].id, other_view.projects[0].id);
    assert_eq!(read(&s).projects, first.projects);
    let mut change = declaration();
    change["system"] = json!("new-gitlab");
    declare(&mut s, change);
    declare(&mut s, declaration());
    assert!(read(&s).projects.is_empty());
    let view = s
        .review_projects(&GetReviewProjects { bridge: other })
        .unwrap();
    assert_eq!(view.projects, other_view.projects);
    assert_eq!(count(&s, "review_projects"), 1);
}

#[test]
fn a_foreign_source_cannot_be_read_or_disconnected_even_with_its_exact_id() {
    let mut s = ready();
    let view = add(&mut s);
    let mut remove = disconnect(&view);
    // Simulate a missed retirement. The reads and writer each check
    // source independently of the trigger.
    s.connection()
        .execute_batch(
            "DROP TRIGGER review_sender_changed;
         UPDATE bridges SET link_source=X'1234' WHERE bridge_id='gitlab';",
        )
        .unwrap();
    remove.revision = current(&s);
    assert!(read(&s).projects.is_empty());
    denied(&mut s, &remove, None, Conflict);
    assert_eq!(count(&s, "review_projects"), 1);
}
