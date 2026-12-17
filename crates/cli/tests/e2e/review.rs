//! A real, local pair of commits for the GitLab bridge story. The checked-in
//! scenario has illustrative ids. Only this test's copy names the new objects.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use armageddon_agents::git::review::{self, Binding, Mapping};
use armageddon_agents::mcp::RunRef;
use armageddon_core::store::RequestState;
use armageddon_proto::local_api::agents::review::ReviewProjects;
use armageddon_proto::requests::ChangeDiffResult;
use serde_json::{Value, json};

use crate::harness::E2e;
use crate::{m4, requests};

mod scripted;

const MR: &str = "gitlab:mr:pay/api!118";
const PROJECT: &str = "gitlab:project:pay/api";
const STORY: &str = include_str!("../../../../fixtures/scenarios/gitlab.toml");

struct Project {
    bare: PathBuf,
    scenario: PathBuf,
    base: String,
    head: String,
    diff: ChangeDiffResult,
}

fn git(root: &Path, args: &[&str]) -> String {
    let out = Command::new("/usr/bin/git")
        .current_dir(root)
        .env_clear()
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_INDEX_FILE", root.join("index"))
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=test@localhost",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "private Git fixture failed");
    String::from_utf8(out.stdout).unwrap()
}

fn commit(root: &Path, name: &str) -> String {
    git(
        root,
        &["--git-dir=pay.git", "--work-tree=files", "add", "--all"],
    );
    git(
        root,
        &[
            "--git-dir=pay.git",
            "--work-tree=files",
            "commit",
            "-qm",
            name,
        ],
    );
    git(root, &["--git-dir=pay.git", "rev-parse", "HEAD"])
        .trim()
        .to_owned()
}

// Just the two single-hunk files in this fixture. Keep the real line numbers
// and whitespace on each side and leave paths under the test's control.
fn lines(diff: &str, new: bool) -> String {
    let mut body = String::new();
    for line in diff.lines().skip(1) {
        let (sign, text) = line.split_at(1);
        assert!(matches!(sign, " " | "+" | "-"));
        if sign == " " || new == (sign == "+") {
            body.push_str(text);
            body.push('\n');
        }
    }
    body
}

impl Project {
    fn new(e: &E2e) -> Self {
        let story: Value = toml::from_str(STORY).unwrap();
        let mr = story["object"]
            .as_array()
            .unwrap()
            .iter()
            .find(|o| o["ref"] == MR)
            .unwrap();
        let diff: ChangeDiffResult = serde_json::from_value(mr["diff"].clone()).unwrap();
        let [source, tests] = diff.files.as_slice() else {
            panic!("expected both review hunks")
        };
        assert_eq!(source.path.as_str(), "src/client.rs");
        assert_eq!(tests.path.as_str(), "tests/retry.rs");
        assert!(source.diff.starts_with("@@ -113,9 +113,9 @@"));
        assert!(tests.diff.starts_with("@@ -0,0 +1,13 @@"));
        let root = e.path("private review");
        fs::create_dir_all(root.join("files/src")).unwrap();
        let root = root.canonicalize().unwrap();
        git(&root, &["init", "--bare", "--template=", "pay.git"]);
        let client = root.join("files/src/client.rs");
        let source_at = |new| format!("{}{}", "\n".repeat(112), lines(&source.diff, new));
        fs::write(&client, source_at(false)).unwrap();
        let base = commit(&root, "Original retry policy");
        fs::write(&client, source_at(true)).unwrap();
        fs::create_dir(root.join("files/tests")).unwrap();
        fs::write(root.join("files/tests/retry.rs"), lines(&tests.diff, true)).unwrap();
        let head = commit(&root, "Use the shared budget");
        let scenario = root.join("review.toml");
        // Both the object and its diff must name the same head. Leave the
        // other merge requests and the original history intact.
        assert_eq!(STORY.matches(diff.head_sha.as_str()).count(), 2);
        assert_eq!(STORY.matches(diff.base_sha.as_str()).count(), 1);
        let local = STORY
            .replace(diff.head_sha.as_str(), &head)
            .replace(diff.base_sha.as_str(), &base);
        fs::write(&scenario, local).unwrap();
        Self {
            bare: root.join("pay.git"),
            scenario,
            diff: ChangeDiffResult {
                base_sha: base.as_str().try_into().unwrap(),
                head_sha: head.as_str().try_into().unwrap(),
                ..diff
            },
            base,
            head,
        }
    }
}

// Stand in for the later session admission. Use the identity saved by
// Connect, the revision reported over the wire and a private test session.
async fn check_tree(e: &E2e, saved: &ReviewProjects, diff: &Value) {
    let connected = &saved.projects[0];
    let repository: Vec<u8> = rusqlite::Connection::open_with_flags(
        e.data().join("armageddon.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap()
    .query_row(
        "SELECT repository FROM review_projects WHERE id = ?1 AND bridge_id = ?2",
        [connected.id.as_str(), saved.bridge.as_str()],
        |row| row.get(0),
    )
    .unwrap();
    let reg = e
        .running()
        .registry()
        .get(&saved.bridge)
        .unwrap()
        .registration;
    let mapping = Mapping {
        bridge: reg.id,
        registered_at: reg.created_at,
        project: connected.clone(),
        repository: repository.try_into().unwrap(),
    };
    let binding = Binding {
        bridge: saved.bridge.clone(),
        registered_at: reg.created_at,
        project: connected.project.clone(),
        mapping: connected.id.clone(),
        repository: mapping.repository,
        change: MR.try_into().unwrap(),
        head: serde_json::from_value(diff["head_sha"].clone()).unwrap(),
        session: "ses_01JFN000000000000REVIEWER1".try_into().unwrap(),
    };
    let data = e.data().canonicalize().unwrap();
    let receipt = review::create(
        &data,
        Path::new("/usr/bin/git"),
        mapping.clone(),
        binding.clone(),
    )
    .await
    .unwrap();
    let run = RunRef(format!("{}/one", binding.session));
    let tree = receipt.acquire(&data, &mapping, &binding, run).unwrap();
    let source = fs::read_to_string(tree.cwd().join("src/client.rs")).unwrap();
    assert!(
        source
            .lines()
            .nth(117)
            .unwrap()
            .contains("self.budget.take()")
    );
    assert_eq!(
        fs::read_to_string(tree.cwd().join("tests/retry.rs")).unwrap(),
        lines(diff["files"][1]["diff"].as_str().unwrap(), true)
    );
    assert!(!tree.cwd().join(".git").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_gitlab_mock_reports_the_exact_two_commits_connected_in_settings() {
    let mut e = E2e::start().await;
    let project = Project::new(&e);
    let mut app = e.api().await;
    let gitlab = m4::bridge(
        &mut e,
        &mut app,
        "gitlab",
        project.scenario.to_str().unwrap(),
    )
    .await;
    let before = app
        .ok("agents.review_projects", json!({"bridge":"gitlab"}))
        .await;
    let saved: ReviewProjects = serde_json::from_value(
        app.ok(
            "agents.apply_review_project",
            json!({
                "bridge":"gitlab", "revision":before["revision"],
                "change":{"op":"connect","project":PROJECT,"directory":project.bare}
            }),
        )
        .await,
    )
    .unwrap();
    let [row] = saved.projects.as_slice() else {
        panic!("expected one mapping")
    };
    assert_eq!(row.directory.as_str(), project.bare.to_str().unwrap());
    assert_eq!(row.project.as_str(), PROJECT);
    assert!(gitlab.calls.of("POST", "/v1/requests").is_empty());

    // The host is off. Exercise the two reads explicitly, with no model or draft.
    for kind in ["object", "change.diff"] {
        let request = e
            .running()
            .registry()
            .links()
            .request(
                &saved.bridge,
                kind.try_into().unwrap(),
                json!({"ref":MR}).as_object().unwrap().clone(),
                e.timer.now() + jiff::SignedDuration::from_mins(1),
            )
            .await
            .unwrap();
        let read = requests::finished(&e, &request).await;
        assert_eq!(read.state, RequestState::Completed);
        assert_eq!(read.bridge, saved.bridge);
        assert_eq!(read.kind.as_str(), kind);
        let calls = gitlab.calls.of("POST", "/v1/requests");
        let wire = calls.last().unwrap().json();
        assert_eq!(wire["request_id"], request.as_str());
        assert_eq!(wire["params"], json!({"ref":MR}));
        let answer = read.outcome.unwrap().result.unwrap();
        if kind == "object" {
            assert_eq!(answer["ref"], MR);
            assert_eq!(answer["fields"]["head_sha"], project.head);
        } else {
            assert_eq!(answer["base_sha"], project.base);
            assert_eq!(answer["head_sha"], project.head);
            assert_eq!(answer["files"][0]["path"], "src/client.rs");
            assert_eq!(answer["files"][1]["path"], "tests/retry.rs");
            let root = project.bare.parent().unwrap();
            let old = git(
                root,
                &[
                    "--git-dir=pay.git",
                    "show",
                    &format!("{}:src/client.rs", project.base),
                ],
            );
            assert!(
                old.lines()
                    .nth(117)
                    .unwrap()
                    .contains("attempt < self.max_retries")
            );
            check_tree(&e, &saved, &answer).await;
        }
    }
    assert_eq!(gitlab.calls.of("POST", "/v1/requests").len(), 2);
    assert!(gitlab.calls.of("POST", "/v1/actions").is_empty());
    assert!(gitlab.all_executions().is_empty());
}
