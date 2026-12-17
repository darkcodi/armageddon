//! Decide-only review project settings, with no agent host. The bridge,
//! socket, database and directory tree are private to each test.
#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

mod common;

use std::fs;
use std::path::{Path, PathBuf};

use armageddon_proto::local_api::agents::review::{MAX_REVIEW_PROJECTS, ReviewProjects};
use common::api::{Client, Harness, Options, log, url};
use common::fake::Fake;
use serde_json::{Value, json};

const GET: &str = "agents.review_projects";
const APPLY: &str = "agents.apply_review_project";
const PROJECT: &str = "forge:project:pay/api";
const PRIVATE: &str = "private-review-directory-canary";

fn hello(fake: &Fake, sender: &str) -> Value {
    let mut h = common::hello(&fake.url);
    h["system"] = json!("forge");
    h["account"] = json!({"id":sender,"name":"reviewer"});
    h["scopes"] =
        json!([{"id":"project:pay/api","label":"API","kind":"project","interval_seconds":300}]);
    h["event_kinds"] = json!(["change.review_requested", "change.updated"]);
    h["request_kinds"] = json!([{"kind":"object","label":"Object"},{"kind":"change.diff","label":"Diff"},{"kind":"test.ping"}]);
    h["action_kinds"] = json!([{"kind":"change.comment","label":"Comment","preconditions":["change_head_sha","exists"]},{"kind":"test.echo","label":"Echo","preconditions":[]}]);
    h
}

async fn declare(h: &Harness, body: Value) {
    let (code, response) = h.push("gitlab", "/v1/hello", &body).await;
    assert_eq!(code, 200, "{response}");
}

async fn setup() -> (Harness, Client, Fake) {
    let _ = log();
    let h = Harness::start(Options::default()).await;
    let fake = Fake::start().await;
    let mut app = h.app().await;
    app.ok("bridges.register", url("gitlab", "GitLab", &fake.url))
        .await;
    declare(&h, hello(&fake, "a")).await;
    (h, app, fake)
}

fn directory(h: &Harness) -> PathBuf {
    h.root.path().canonicalize().unwrap().join(PRIVATE)
}

// A local bare directory with no remotes, hooks, checkout or subprocess.
fn bare(h: &Harness) -> PathBuf {
    let dir = directory(h);
    for child in ["objects/info", "objects/pack", "refs/heads", "refs/tags"] {
        fs::create_dir_all(dir.join(child)).unwrap();
    }
    fs::write(dir.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::write(
        dir.join("config"),
        "[core]\nrepositoryformatversion = 0\nbare = true\n",
    )
    .unwrap();
    dir
}

async fn snapshot(app: &mut Client) -> ReviewProjects {
    let snapshot: ReviewProjects =
        serde_json::from_value(app.ok(GET, json!({"bridge":"gitlab"})).await).unwrap();
    assert_eq!(snapshot.bridge.as_str(), "gitlab");
    snapshot
}

fn connect(s: &ReviewProjects, dir: &Path) -> Value {
    json!({"bridge":s.bridge,"revision":s.revision,
        "change":{"op":"connect","project":PROJECT,"directory":dir}})
}

fn disconnect(s: &ReviewProjects) -> Value {
    let [row] = s.projects.as_slice() else {
        panic!("{s:?}")
    };
    json!({"bridge":s.bridge,"revision":s.revision,
        "change":{"op":"disconnect","project":row.project,"id":row.id}})
}

async fn apply(app: &mut Client, request: Value) -> ReviewProjects {
    serde_json::from_value(app.ok(APPLY, request).await).unwrap()
}

async fn refused(app: &mut Client, request: Value, code: &str) {
    let error = app.err(APPLY, request).await;
    assert_eq!(error["code"], code, "{error}");
    assert!(!error.to_string().contains(PRIVATE));
}

async fn private_settings(app: &mut Client) {
    for method in [
        "bridges.list",
        "agents.settings_get",
        "autonomy.get",
        "agents.list",
        "status",
    ] {
        assert!(
            !app.ok(method, json!({}))
                .await
                .to_string()
                .contains(PRIVATE),
            "{method}"
        );
    }
    assert_eq!(
        app.ok("agents.list", json!({})).await,
        json!({"sessions":[]})
    );
}

async fn quiet(h: Harness, app: &mut Client, fake: &Fake) {
    private_settings(app).await;
    assert!(fake.requests().is_empty() && fake.action_calls().is_empty() && fake.puts().is_empty());
    assert!(!log().contains(PRIVATE));
    h.stop_now().await;
}

#[tokio::test]
async fn both_calls_require_decide_before_parsing_and_never_echo_a_directory() {
    let mut h = Harness::start(Options {
        app: Some("/nowhere/armageddon".into()),
        ..Options::default()
    })
    .await;
    let mut cli = h.client("armctl").await;
    for method in [GET, APPLY] {
        for params in [
            json!({"bridge":"gitlab"}),
            json!({"bridge":[PRIVATE],"change":{"op":PRIVATE}}),
        ] {
            let error = cli.err(method, params).await;
            assert_eq!(error["code"], "forbidden");
            assert_eq!(error["capability"], "decide");
            assert!(!error.to_string().contains(PRIVATE));
        }
    }
    drop(cli);
    h.set_app(None);
    h.restart().await;
    let mut app = h.app().await;
    for method in [GET, APPLY] {
        let error = app.err(method, json!(PRIVATE)).await;
        assert_eq!(error["code"], "invalid_params");
        assert!(!error.to_string().contains(PRIVATE));
    }
    assert_eq!(
        app.err(GET, json!({"bridge":"gone"})).await["code"],
        "not_found"
    );
    h.stop_now().await;
}

#[tokio::test]
async fn connect_once_persists_and_disconnect_needs_only_the_exact_mapping_even_disabled() {
    let (mut h, mut app, fake) = setup().await;
    let dir = bare(&h);
    let first = snapshot(&mut app).await;
    assert!(first.projects.is_empty());
    assert_eq!(
        json!(first.revision),
        app.ok("autonomy.get", json!({})).await["revision"]
    );
    let mut other = h.app().await;
    let request = connect(&first, &dir);
    let (a, b) = tokio::join!(app.call(APPLY, request.clone()), other.call(APPLY, request));
    let (won, lost) = if a.get("result").is_some() {
        (a, b)
    } else {
        (b, a)
    };
    assert_eq!(lost["error"]["code"], "conflict");
    let saved: ReviewProjects = serde_json::from_value(won["result"].clone()).unwrap();
    assert_ne!(first.revision, saved.revision);
    let [row] = saved.projects.as_slice() else {
        panic!("{saved:?}")
    };
    assert_eq!(row.project.as_str(), PROJECT);
    assert_eq!(Path::new(row.directory.as_str()), dir);
    let identity: Vec<u8> = rusqlite::Connection::open(h.data.join("armageddon.db"))
        .unwrap()
        .query_row("SELECT repository FROM review_projects", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        identity,
        armageddon_agents::git::review::repository(&row.directory).unwrap()
    );
    assert_eq!(snapshot(&mut other).await, saved);
    private_settings(&mut other).await;
    assert_eq!(
        app.ok("autonomy.get", json!({})).await["revision"],
        json!(saved.revision)
    );
    refused(&mut app, connect(&saved, &dir), "conflict").await;
    drop((app, other));
    h.restart().await;
    let mut app = h.app().await;
    assert_eq!(snapshot(&mut app).await, saved);
    fs::rename(&dir, h.root.path().join("moved")).unwrap();
    app.ok(
        "bridges.set_enabled",
        json!({"id":"gitlab","enabled":false}),
    )
    .await;
    let disabled = snapshot(&mut app).await;
    assert_eq!(saved.projects, disabled.projects);
    refused(&mut app, connect(&disabled, &dir), "unavailable").await;
    refused(&mut app, disconnect(&saved), "conflict").await;
    let mut wrong = disconnect(&disabled);
    wrong["change"]["id"] = json!("repo_01JFP000000000000000000001");
    refused(&mut app, wrong, "conflict").await;
    let removed = apply(&mut app, disconnect(&disabled)).await;
    assert!(removed.projects.is_empty());
    assert_ne!(removed.revision, disabled.revision);
    assert_eq!(snapshot(&mut app).await, removed);
    quiet(h, &mut app, &fake).await;
}

#[tokio::test]
async fn invalid_project_and_offline_directory_failures_are_private_and_leave_no_mapping() {
    let (h, mut app, fake) = setup().await;
    let before = snapshot(&mut app).await;
    let dir = directory(&h);
    for name in [format!("/{PRIVATE}/../a"), "relative".into()] {
        refused(
            &mut app,
            connect(&before, Path::new(&name)),
            "invalid_params",
        )
        .await;
    }
    refused(&mut app, connect(&before, &dir), "invalid_params").await;
    fs::create_dir(&dir).unwrap();
    refused(&mut app, connect(&before, &dir), "invalid_params").await;
    let dir = bare(&h);
    let alternates = dir.join("objects/info/alternates");
    fs::write(&alternates, PRIVATE).unwrap();
    refused(&mut app, connect(&before, &dir), "invalid_params").await;
    fs::remove_file(alternates).unwrap();
    for project in [
        "forge:mr:pay/api!118",
        "forge:project:pay/..",
        "gitlab:project:pay/api",
    ] {
        let mut p = connect(&before, &dir);
        p["change"]["project"] = json!(project);
        refused(&mut app, p, "invalid_params").await;
    }
    assert_eq!(snapshot(&mut app).await, before);
    quiet(h, &mut app, &fake).await;
}

#[tokio::test]
async fn a_changed_or_replaced_source_never_inherits_a_local_directory() {
    let (h, mut app, fake) = setup().await;
    let dir = bare(&h);
    let first = snapshot(&mut app).await;
    let mapped = apply(&mut app, connect(&first, &dir)).await;
    for account in ["b", "a"] {
        declare(&h, hello(&fake, account)).await;
        let next = snapshot(&mut app).await;
        assert_ne!(next.revision, mapped.revision);
        assert!(next.projects.is_empty());
    }
    let current = snapshot(&mut app).await;
    let remapped = apply(&mut app, connect(&current, &dir)).await;
    assert_ne!(remapped.projects, mapped.projects);
    app.ok("bridges.remove", json!({"id":"gitlab"})).await;
    refused(&mut app, disconnect(&remapped), "conflict").await;
    let mut missing = disconnect(&remapped);
    missing["revision"] = app.ok("autonomy.get", json!({})).await["revision"].clone();
    refused(&mut app, missing, "not_found").await;
    app.ok("bridges.register", url("gitlab", "GitLab", &fake.url))
        .await;
    declare(&h, hello(&fake, "a")).await;
    assert!(snapshot(&mut app).await.projects.is_empty());
    refused(&mut app, disconnect(&remapped), "conflict").await;
    quiet(h, &mut app, &fake).await;
}

#[tokio::test]
async fn an_endpoint_edit_requires_a_new_hello_for_connect_but_not_disconnect() {
    let (h, mut app, fake) = setup().await;
    let dir = bare(&h);
    let first = snapshot(&mut app).await;
    let mapped = apply(&mut app, connect(&first, &dir)).await;
    let other = Fake::start().await;
    let mut moved = url("gitlab", "GitLab", &other.url);
    moved["revision"] = json!(mapped.revision);
    app.ok("bridges.edit_connection", moved).await;
    let waiting = snapshot(&mut app).await;
    assert_eq!(waiting.projects, mapped.projects);
    assert_ne!(waiting.revision, mapped.revision);
    let removed = apply(&mut app, disconnect(&waiting)).await;
    assert!(removed.projects.is_empty());
    refused(&mut app, connect(&removed, &dir), "unavailable").await;
    assert!(
        other.requests().is_empty() && other.action_calls().is_empty() && other.puts().is_empty()
    );
    quiet(h, &mut app, &fake).await;
}

#[tokio::test]
async fn reads_are_passive_and_connect_requires_current_review_declarations() {
    let (mut h, mut app, fake) = setup().await;
    let dir = bare(&h);
    let count = app_actions(&h);
    let mut previous = snapshot(&mut app).await;
    assert_eq!(app_actions(&h), count);
    for absent in ["object", "change.diff", "change_head_sha"] {
        let mut body = hello(&fake, "a");
        if absent == "change_head_sha" {
            body["action_kinds"][0]["preconditions"] = json!(["exists"]);
        } else {
            body["request_kinds"]
                .as_array_mut()
                .unwrap()
                .retain(|k| k["kind"] != absent);
        }
        declare(&h, body).await;
        let now = snapshot(&mut app).await;
        assert_ne!(now.revision, previous.revision);
        refused(&mut app, connect(&previous, &dir), "conflict").await;
        refused(&mut app, connect(&now, &dir), "unavailable").await;
        // Missing declarations must refuse even before inspecting a path.
        refused(&mut app, connect(&now, &dir.join("missing")), "unavailable").await;
        assert_eq!(snapshot(&mut app).await, now);
        previous = now;
    }
    declare(&h, hello(&fake, "a")).await;
    let ready = snapshot(&mut app).await;
    drop(app);
    h.restart().await;
    let mut app = h.app().await;
    // A stored URL declaration is enough to list. Connect needs a fresh hello.
    assert_eq!(snapshot(&mut app).await, ready);
    refused(&mut app, connect(&ready, &dir), "unavailable").await;
    declare(&h, hello(&fake, "a")).await;
    let connected = apply(&mut app, connect(&ready, &dir)).await;
    assert_eq!(connected.projects.len(), 1);
    assert!(app_actions(&h) > count);
    quiet(h, &mut app, &fake).await;
}

fn app_actions(h: &Harness) -> i64 {
    rusqlite::Connection::open(h.data.join("armageddon.db"))
        .unwrap()
        .query_row("SELECT count(*) FROM app_actions", [], |r| r.get(0))
        .unwrap()
}

#[tokio::test]
async fn an_accepted_disconnect_finishes_when_its_client_leaves() {
    let (h, mut app, fake) = setup().await;
    let before = snapshot(&mut app).await;
    let mapped = apply(&mut app, connect(&before, &bare(&h))).await;
    let mut other = h.app().await;
    let (release, gate) = common::hold_writer(h.daemon().store().clone()).await;
    app.send(APPLY, disconnect(&mapped)).await;
    // This parse failure is returned by the same connection after dispatch.
    refused(&mut app, json!({}), "invalid_params").await;
    drop(app);
    release.send(()).unwrap();
    gate.await.unwrap();
    common::api::until("disconnect committed", async || {
        snapshot(&mut other).await.projects.is_empty()
    })
    .await;
    assert_ne!(snapshot(&mut other).await.revision, mapped.revision);
    quiet(h, &mut other, &fake).await;
}

#[tokio::test]
async fn a_committed_sender_change_cannot_publish_a_snapshot_beside_the_old_hello() {
    let (h, mut app, _fake) = setup().await;
    let dir = bare(&h);
    let old = snapshot(&mut app).await;
    let next = h
        .daemon()
        .store()
        .call(|s| {
            let mut row = s.hellos()?.remove(0);
            row.hello.account = Some(serde_json::from_value(json!({"id":"b"})).unwrap());
            let _ = s.set_hello(&row.bridge, &row.hello, row.received_at)?;
            Ok(s.autonomy()?.revision.unwrap())
        })
        .await
        .unwrap();
    assert_ne!(old.revision, next);
    assert_eq!(
        app.err(GET, json!({"bridge":"gitlab"})).await["code"],
        "unavailable"
    );
    refused(&mut app, connect(&old, &dir), "conflict").await;
    let mut new = connect(&old, &dir);
    new["revision"] = json!(next);
    refused(&mut app, new, "unavailable").await;
    h.stop_now().await;
}

#[tokio::test]
async fn stale_disconnect_cannot_remove_a_replacement_even_with_the_current_revision() {
    let (h, mut app, fake) = setup().await;
    let dir = bare(&h);
    let empty = snapshot(&mut app).await;
    let original = apply(&mut app, connect(&empty, &dir)).await;
    let removed = apply(&mut app, disconnect(&original)).await;
    let replacement = apply(&mut app, connect(&removed, &dir)).await;
    let mut stale = disconnect(&original);
    stale["revision"] = json!(replacement.revision);
    refused(&mut app, stale, "conflict").await;
    assert_eq!(snapshot(&mut app).await, replacement);
    quiet(h, &mut app, &fake).await;
}

#[tokio::test]
async fn an_unpublished_registration_cannot_be_reviewed_or_changed() {
    let (h, mut app, _fake) = setup().await;
    let old = snapshot(&mut app).await;
    let dir = bare(&h);
    h.daemon()
        .store()
        .call(|s| {
            let reg = s.bridges()?.remove(0);
            assert!(s.update_bridge(&reg.id, "Renamed", &reg.mode)?);
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(
        app.err(GET, json!({"bridge":"gitlab"})).await["code"],
        "unavailable"
    );
    refused(&mut app, connect(&old, &dir), "conflict").await;
    h.stop_now().await;
}

#[tokio::test]
async fn complete_sorted_snapshot_hides_repository_identity_and_storage_diagnostics() {
    let (h, mut app, fake) = setup().await;
    let dir = format!("/{PRIVATE}/{}", "\\".repeat(4000));
    // Seed the maximum snapshot in reverse order in this fixture's database.
    // No directory should be inspected on read or Disconnect.
    {
        let mut db = rusqlite::Connection::open(h.data.join("armageddon.db")).unwrap();
        let tx = db.transaction().unwrap();
        for i in (0..MAX_REVIEW_PROJECTS).rev() {
            tx.execute(
                "INSERT INTO review_projects
                 (bridge_id,project,link_source,id,directory,repository)
                 SELECT bridge_id,?1,link_source,?2,?3,zeroblob(32) FROM bridges WHERE bridge_id='gitlab'",
                rusqlite::params![format!("forge:project:pay/p{i:03}"),format!("repo_{i:026}"),dir],
            ).unwrap();
        }
        tx.execute_batch(&format!(
            "CREATE TRIGGER fail_disconnect BEFORE DELETE ON review_projects
            BEGIN SELECT RAISE(ABORT, '{PRIVATE}'); END;"
        ))
        .unwrap();
        tx.commit().unwrap();
    }
    let wire = app.ok(GET, json!({"bridge":"gitlab"})).await;
    let view: ReviewProjects = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(wire, json!(view));
    assert_eq!(view.projects.len(), MAX_REVIEW_PROJECTS);
    for (i, row) in view.projects.iter().enumerate() {
        assert_eq!(row.project.as_str(), format!("forge:project:pay/p{i:03}"));
        assert_eq!(row.directory.as_str(), dir);
    }
    let row = view.projects.first().unwrap();
    let remove = json!({"bridge":view.bridge,"revision":view.revision,
        "change":{"op":"disconnect","project":row.project,"id":row.id}});
    refused(&mut app, remove, "internal").await;
    assert_eq!(snapshot(&mut app).await, view);
    quiet(h, &mut app, &fake).await;
}
