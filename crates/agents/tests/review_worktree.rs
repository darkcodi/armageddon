//! Private bare repositories only. No source is executed.
#![allow(clippy::unwrap_used, clippy::panic)]

mod common;
#[path = "review_worktree/driver.rs"]
mod driver;
#[path = "review_worktree/host.rs"]
mod host;
#[path = "support/leftovers.rs"]
mod planted;

use armageddon_agents::{
    git::review::{self, Binding, Error, Mapping, Receipt, repository},
    mcp::RunRef,
    playbook::review::{Read, prepare},
    triage::TriageEvent,
};
use armageddon_proto::{
    RequestCall, RequestOutcome,
    local_api::agents::review::{ReviewDirectory, ReviewProject},
};
use serde_json::{Value, json};
use std::{
    borrow::Cow,
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::Command,
};

const GIT: &str = "/usr/bin/git";
const MR: &str = "gitlab:mr:pay/api!118";
const WHEN: &str = "2026-12-15T10:44:00Z";
const SESSION: &str = "ses_01JFN000000000000REVIEWER1";

fn git(dir: &Path) -> Command {
    let mut c = Command::new(GIT);
    c.current_dir(dir)
        .env_clear()
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "commit.gpgSign=false",
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=test@localhost",
        ]);
    c
}

fn output(c: &mut Command) -> String {
    let out = c.output().unwrap();
    assert!(
        out.status.success(),
        "fixture git failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

fn directory(path: &Path) -> ReviewDirectory {
    path.to_str().unwrap().to_owned().try_into().unwrap()
}

fn run(id: &str) -> RunRef {
    RunRef(format!("{SESSION}/{id}"))
}

struct Repo {
    _temp: tempfile::TempDir,
    src: PathBuf,
    data: PathBuf,
    files: PathBuf,
    mapping: Mapping,
    binding: Binding,
}

impl Repo {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let src = root.join("private source.git");
        let data = root.join("Application Support");
        let files = root.join("fixture");
        fs::create_dir(&data).unwrap();
        fs::create_dir_all(files.join("src")).unwrap();
        let diff = card()["context"]["diff"]["diff"]["files"][0]["diff"]
            .as_str()
            .unwrap()
            .to_owned();
        let mut content = "\n".repeat(112);
        for line in diff.lines().skip(1).filter(|l| !l.starts_with('-')) {
            content.push_str(line.get(1..).unwrap());
            content.push('\n');
        }
        fs::write(files.join("src/client.rs"), content).unwrap();
        output(git(&root).args(["init", "--bare", "--template="]).arg(&src));
        let chosen = directory(&src);
        let mapping = Mapping {
            bridge: "gitlab".try_into().unwrap(),
            registered_at: serde_json::from_value(json!(WHEN)).unwrap(),
            project: ReviewProject {
                id: "repo_01JFP000000000000000000001".try_into().unwrap(),
                project: "gitlab:project:pay/api".try_into().unwrap(),
                directory: chosen.clone(),
            },
            repository: repository(&chosen).unwrap(),
        };
        let binding = Binding {
            bridge: mapping.bridge.clone(),
            registered_at: mapping.registered_at,
            mapping: mapping.project.id.clone(),
            repository: mapping.repository,
            project: mapping.project.project.clone(),
            session: SESSION.try_into().unwrap(),
            change: MR.try_into().unwrap(),
            head: "0000000".try_into().unwrap(),
        };
        let mut repo = Self {
            _temp: temp,
            src,
            data,
            files,
            mapping,
            binding,
        };
        repo.commit();
        repo
    }

    fn commit(&mut self) {
        let command = || {
            let mut c = git(&self.files);
            c.env("GIT_INDEX_FILE", self.files.with_file_name("index"))
                .arg("--git-dir")
                .arg(&self.src)
                .arg("--work-tree")
                .arg(&self.files);
            c
        };
        output(command().args(["add", "--all"]));
        output(command().args(["commit", "-qm", "fixture"]));
        self.binding.head = output(command().args(["rev-parse", "HEAD"]))
            .try_into()
            .unwrap();
    }

    async fn create(&self) -> Result<Receipt, Error> {
        review::create(
            &self.data,
            Path::new(GIT),
            self.mapping.clone(),
            self.binding.clone(),
        )
        .await
    }

    fn diagnostic(&self) -> Result<[u8; 32], Error> {
        repository(&self.mapping.project.directory)
    }
}

fn card() -> Value {
    serde_json::from_str(include_str!("../../../fixtures/cards/comment-118.json")).unwrap()
}

fn inputs(
    repo: &Repo,
) -> (
    TriageEvent,
    RequestCall,
    RequestOutcome,
    RequestCall,
    RequestOutcome,
) {
    let card = card();
    let mut mr = card["context"]["objects"][0]["object"].clone();
    let mut diff = card["context"]["diff"]["diff"].clone();
    mr["fields"]["head_sha"] = json!(repo.binding.head);
    diff["head_sha"] = json!(repo.binding.head);
    let mut event = TriageEvent::new(
        serde_json::from_value(json!({
            "id":"gitlab:note:pay/api!118:88101","subject":MR,"scope":"project:pay/api",
            "kind":"change.review_requested","occurred_at":WHEN
        }))
        .unwrap(),
    );
    let bridge = &repo.binding.bridge;
    event.bridge = Some(bridge.clone());
    let pair = |id: &str, kind: &str, result: Value| -> (RequestCall, RequestOutcome) {
        (serde_json::from_value(json!({"request_id":id,"kind":kind,"params":{"ref":MR},"deadline":"2026-12-15T10:45:00Z"})).unwrap(),
        serde_json::from_value(json!({"request_id":id,"status":"completed","at":WHEN,"result":result})).unwrap())
    };
    let (a, b) = pair("req_01JFAX7Z9Y8X7W6V5U4T3S2R1Q", "object", mr);
    let (c, d) = pair("req_01JFAX7Z9Y8X7W6V5U4T3S2R1R", "change.diff", diff);
    (event, a, b, c, d)
}

fn evidence(repo: &Repo) -> armageddon_agents::playbook::review::Prepared {
    let (event, a, b, c, d) = inputs(repo);
    let bridge = &repo.binding.bridge;
    prepare(
        &event,
        &repo.binding.head,
        Read {
            bridge,
            call: &a,
            outcome: &b,
        },
        Read {
            bridge,
            call: &c,
            outcome: &d,
        },
        |s| Cow::Borrowed(s),
    )
    .unwrap()
}

fn check_evidence(repo: &Repo) {
    let p = evidence(repo);
    let card = card();
    let answer = json!({"review":p.prompt().nonce(),"items":[{"kind":"issue","position":card["payload"]["position"],
        "text":card["payload"]["text"],"uncertainty":"Concurrent refill was not reproduced."}]});
    let result = p.finish(answer.to_string().as_bytes()).unwrap();
    assert_eq!(result.head, repo.binding.head);
    assert_eq!(json!(result.findings[0].comment), card["payload"]);
}

#[test]
fn settings_identity_is_the_two_directories_only_and_diagnostics_are_private() {
    let r = Repo::new();
    let mut bytes = Vec::new();
    for path in [&r.src, &r.src.join("objects")] {
        let m = path.metadata().unwrap();
        bytes.extend(m.dev().to_be_bytes());
        bytes.extend(m.ino().to_be_bytes());
    }
    assert_eq!(r.diagnostic().unwrap().as_slice(), bytes);
    assert!(repository(&directory(&r.files)).is_err());
    let link = r.src.with_file_name("private-name");
    symlink(&r.src, &link).unwrap();
    let err = repository(&directory(&link)).unwrap_err();
    assert!(!format!("{err:?} {err}").contains("private"));
    assert!(repository(&directory(&r.src.join("objects"))).is_err());
}

#[tokio::test]
async fn the_actual_review_commit_survives_a_branch_move_and_the_receipts_match() {
    let mut r = Repo::new();
    let original = r.binding.head.clone();
    fs::write(r.files.join("src/client.rs"), "changed").unwrap();
    r.commit();
    assert_ne!(r.binding.head, original);
    r.binding.head = original;
    check_evidence(&r);
    let receipt = r.create().await.unwrap();
    let lease = receipt
        .acquire(&r.data, &r.mapping, &r.binding, run("one"))
        .unwrap();
    assert!(!lease.cwd().join(".git").exists());
    assert!(!lease.cwd().parent().unwrap().join("meta").exists());
    assert_eq!(fs::read_dir(lease.cwd()).unwrap().count(), 1);
    let source = fs::read_to_string(lease.cwd().join("src/client.rs")).unwrap();
    assert!(
        source
            .lines()
            .nth(117)
            .unwrap()
            .contains("self.budget.take()")
    );
    assert_eq!(
        fs::read_to_string(r.files.join("src/client.rs")).unwrap(),
        "changed"
    );
    assert!(!r.src.join("worktrees").exists());
    assert!(!r.src.join("index").exists());
}

#[tokio::test]
async fn a_second_run_or_cleanup_must_wait_and_restart_rechecks_the_binding() {
    let r = Repo::new();
    let receipt = r.create().await.unwrap();
    let saved = serde_json::to_string(&receipt).unwrap();
    assert!(!saved.contains("private source"));
    let restored: Receipt = serde_json::from_str(&saved).unwrap();
    let acquire = || restored.acquire(&r.data, &r.mapping, &r.binding, run("two"));
    let first = receipt
        .acquire(&r.data, &r.mapping, &r.binding, run("one"))
        .unwrap();
    assert_eq!(acquire().err(), Some(Error::Busy));
    assert_eq!(restored.remove(&r.data), Err(Error::Busy));
    assert!(r.create().await.is_err());
    let path = first.cwd().to_owned();
    drop(first);
    let second = acquire().unwrap();
    assert_eq!(second.cwd(), path);
    assert_eq!(second.run(), &run("two"));
    drop(second);
    assert!(
        restored
            .acquire(
                &r.data,
                &r.mapping,
                &r.binding,
                RunRef("another/one".into())
            )
            .is_err()
    );
    restored.remove(&r.data).unwrap();
    assert!(!path.exists());
    assert!(acquire().is_err());
}

#[tokio::test]
async fn an_explicit_mapping_and_full_exact_commit_are_required() {
    let mut r = Repo::new();
    let binding = r.binding.clone();
    for change in [
        (|b: &mut Binding| b.bridge = "other".try_into().unwrap()) as fn(&mut Binding),
        |b| b.mapping = "repo_01JFP000000000000000000002".try_into().unwrap(),
        |b| b.registered_at = serde_json::from_value(json!("2026-12-15T10:00:00Z")).unwrap(),
        |b| b.change = "gitlab:mr:pay/api2!118".try_into().unwrap(),
        |b| b.change = "other:mr:pay/api!118".try_into().unwrap(),
        |b| b.repository = [0; 32],
    ] {
        r.binding = binding.clone();
        change(&mut r.binding);
        assert_eq!(r.create().await.err(), Some(Error::Mapping));
    }
    r.binding = binding;
    for sha in ["abcd123", "0123456789abcdef0123456789abcdef01234567"] {
        r.binding.head = sha.try_into().unwrap();
        assert_eq!(r.create().await.err(), Some(Error::Commit));
    }
    assert_eq!(fs::read_dir(r.data.join("worktrees")).unwrap().count(), 0);
}

#[test]
fn rejects_indirect_stores_and_special_object_entries() {
    let r = Repo::new();
    for name in [
        "commondir",
        "objects/info/alternates",
        "objects/info/http-alternates",
        "objects/pack/local.promisor",
    ] {
        let path = r.src.join(name);
        fs::write(&path, "private").unwrap();
        assert_eq!(r.diagnostic(), Err(Error::Repository));
        fs::remove_file(path).unwrap();
    }
    symlink(&r.files, r.src.join("objects/not-a-fanout")).unwrap();
    assert_eq!(r.diagnostic(), Err(Error::Repository));
}

#[tokio::test]
async fn git_maintenance_and_in_flight_objects_do_not_refuse_the_source() {
    let r = Repo::new();
    let objects = r.src.join("objects");
    let fanout = fs::read_dir(&objects)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .find(|n| n.len() == 2)
        .unwrap();
    fs::create_dir_all(objects.join("pack")).unwrap();
    fs::create_dir(objects.join("incoming-Ab12Cd")).unwrap();
    let transient = [
        "maintenance.lock",
        &format!("{fanout}/tmp_obj_Ab12Cd"),
        "incoming-Ab12Cd/pack-tmp",
        &format!("pack/.tmp-4242-pack-{}.pack", "0".repeat(40)),
        &format!("pack/.tmp-4242-pack-{}.idx", "0".repeat(40)),
    ];
    for name in transient {
        let path = objects.join(name);
        fs::write(&path, "half written").unwrap();
        // Unreadable: opening or copying any of these would fail the create.
        fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
    }
    fs::set_permissions(
        objects.join("incoming-Ab12Cd"),
        fs::Permissions::from_mode(0o000),
    )
    .unwrap();
    assert_eq!(r.diagnostic(), Ok(r.mapping.repository));
    r.create().await.unwrap();
    fs::set_permissions(
        objects.join("incoming-Ab12Cd"),
        fs::Permissions::from_mode(0o700),
    )
    .unwrap();

    // Only a regular file or directory of exactly those shapes is skipped.
    for (name, dir) in [
        ("maintenance.lock", true),
        ("stray.lock", false),
        ("incoming-file", false),
        ("pack/.tmp-4242-pack", true),
    ] {
        let path = objects.join(name);
        let _ = fs::remove_file(&path);
        if dir {
            fs::create_dir(&path).unwrap();
        } else {
            fs::write(&path, "x").unwrap();
        }
        assert_eq!(r.diagnostic(), Err(Error::Repository), "{name}");
        if dir {
            fs::remove_dir(&path).unwrap();
        } else {
            fs::remove_file(&path).unwrap();
        }
    }
    let link = objects.join(&fanout).join("tmp_obj_link");
    symlink(&r.files, &link).unwrap();
    assert_eq!(r.diagnostic(), Err(Error::Repository));
}

#[test]
fn replacing_the_repo_or_its_objects_changes_identity() {
    let r = Repo::new();
    let original = r.diagnostic().unwrap();
    fs::rename(r.src.join("objects"), r.src.join("old")).unwrap();
    symlink("old", r.src.join("objects")).unwrap();
    assert!(r.diagnostic().is_err());
    fs::remove_file(r.src.join("objects")).unwrap();
    fs::create_dir(r.src.join("objects")).unwrap();
    let changed = r.diagnostic().unwrap();
    assert_ne!(original, changed);
    fs::rename(&r.src, r.src.with_file_name("first")).unwrap();
    output(
        git(&r.files)
            .args(["init", "--bare", "--template="])
            .arg(&r.src),
    );
    assert_ne!(r.diagnostic().unwrap(), changed);
}

#[tokio::test]
async fn an_unreachable_private_object_and_the_git_directory_are_never_published() {
    let r = Repo::new();
    let draft = r.src.with_file_name("private draft");
    fs::write(&draft, "private draft unrelated to review").unwrap();
    let other = output(
        git(&r.src)
            .args(["hash-object", "-w", "--no-filters"])
            .arg(&draft),
    );
    assert_eq!(
        output(git(&r.src).args(["cat-file", "-p", &other])),
        "private draft unrelated to review"
    );
    // Include packed objects as well as the unreachable loose object.
    output(git(&r.src).args(["repack", "-ad"]));
    let receipt = r.create().await.unwrap();
    let lease = receipt
        .acquire(&r.data, &r.mapping, &r.binding, run("one"))
        .unwrap();
    let root = lease.cwd().parent().unwrap();
    assert_eq!(fs::read_dir(root).unwrap().count(), 2);
    assert_eq!(fs::metadata(root.join("lock")).unwrap().len(), 32);
    assert_eq!(fs::read_dir(lease.cwd()).unwrap().count(), 1);
    assert_eq!(fs::read_dir(lease.cwd().join("src")).unwrap().count(), 1);
    assert_eq!(
        fs::read(lease.cwd().join("src/client.rs")).unwrap(),
        fs::read(r.files.join("src/client.rs")).unwrap()
    );
    for path in [root, lease.cwd()] {
        assert!(!path.join(".git").exists());
        assert!(!path.join("objects").exists());
    }
    assert!(!serde_json::to_string(&receipt).unwrap().contains(&other));
}

#[tokio::test]
async fn neither_attributes_nor_configuration_can_rewrite_or_run_anything() {
    let mut r = Repo::new();
    fs::write(
        r.files.join(".gitattributes"),
        "raw filter=trip ident eol=crlf\n",
    )
    .unwrap();
    fs::write(r.files.join("raw"), "$Id$\n").unwrap();
    r.commit();
    let marker = r.src.with_file_name("trip");
    let hook = r.src.join("hooks/post-checkout");
    fs::create_dir_all(hook.parent().unwrap()).unwrap();
    fs::write(&hook, format!("#!/bin/sh\ntouch '{}'\n", marker.display())).unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o700)).unwrap();
    use std::io::Write;
    let config = r.src.join("config");
    writeln!(
        fs::OpenOptions::new().append(true).open(&config).unwrap(),
        "[filter \"trip\"]\n smudge = touch '{}'\n required = true\n[core]\n fsmonitor = {}",
        marker.display(),
        hook.display()
    )
    .unwrap();
    let original = fs::read(&config).unwrap();
    let receipt = r.create().await.unwrap();
    let lease = receipt
        .acquire(&r.data, &r.mapping, &r.binding, run("one"))
        .unwrap();
    assert_eq!(fs::read(lease.cwd().join("raw")).unwrap(), b"$Id$\n");
    assert!(!marker.exists());
    assert_eq!(fs::read(config).unwrap(), original);
}

#[tokio::test]
async fn changed_source_and_changed_checkout_cannot_be_resumed_or_deleted_by_name() {
    let r = Repo::new();
    let receipt = r.create().await.unwrap();
    let acquire = || receipt.acquire(&r.data, &r.mapping, &r.binding, run("one"));
    let path = acquire().unwrap().cwd().join("src/client.rs");
    let objects = r.src.join("objects");
    let saved = r.src.join("saved");
    fs::rename(&objects, &saved).unwrap();
    fs::create_dir(&objects).unwrap();
    assert_eq!(acquire().err(), Some(Error::Mapping));
    fs::remove_dir(&objects).unwrap();
    fs::rename(saved, objects).unwrap();
    let original = fs::read(&path).unwrap();
    fs::remove_file(&path).unwrap();
    fs::write(&path, b"replaced").unwrap();
    assert_eq!(acquire().err(), Some(Error::Directory));
    fs::remove_file(&path).unwrap();
    symlink(r.files.join("src/client.rs"), &path).unwrap();
    assert!(acquire().is_err());
    assert!(receipt.remove(&r.data).is_err());
    assert_eq!(fs::read(&path).unwrap(), original);
}

#[tokio::test]
async fn unsupported_trees_and_oversized_blobs_leave_no_partial_checkout() {
    let mut r = Repo::new();
    symlink("../outside", r.files.join("link")).unwrap();
    r.commit();
    assert_eq!(r.create().await.err(), Some(Error::Tree));
    fs::remove_file(r.files.join("link")).unwrap();
    fs::File::create(r.files.join("too-big"))
        .unwrap()
        .set_len((8 << 20) + 1)
        .unwrap();
    r.commit();
    assert_eq!(r.create().await.err(), Some(Error::Limit));
    assert_eq!(fs::read_dir(r.data.join("worktrees")).unwrap().count(), 0);
}

#[tokio::test]
async fn refuses_source_redirection_after_settings_and_never_uses_a_symlinked_destination() {
    let r = Repo::new();
    let redirect = r.src.join("objects/info/alternates");
    fs::write(&redirect, "../other").unwrap();
    assert_eq!(r.create().await.err(), Some(Error::Repository));
    fs::remove_file(redirect).unwrap();
    symlink(&r.files, r.data.join("worktrees")).unwrap();
    assert_eq!(r.create().await.err(), Some(Error::Directory));
    assert_eq!(fs::read_dir(r.files).unwrap().count(), 1);
}

#[tokio::test]
async fn a_receipt_cannot_be_relabelled_or_bypass_an_existing_lease() {
    let r = Repo::new();
    let receipt = r.create().await.unwrap();
    let mut forged = receipt.clone();
    forged.binding.change = "gitlab:mr:pay/api!120".try_into().unwrap();
    assert_eq!(
        forged
            .acquire(&r.data, &r.mapping, &forged.binding, run("other"))
            .err(),
        Some(Error::Directory)
    );
    assert_eq!(forged.remove(&r.data), Err(Error::Directory));
    let first = receipt
        .acquire(&r.data, &r.mapping, &r.binding, run("one"))
        .unwrap();
    let lock = first.cwd().parent().unwrap().join("lock");
    let old = fs::read(&lock).unwrap();
    fs::remove_file(&lock).unwrap();
    fs::write(&lock, old).unwrap();
    fs::set_permissions(&lock, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(
        receipt
            .acquire(&r.data, &r.mapping, &r.binding, run("two"))
            .is_err()
    );
    assert!(receipt.remove(&r.data).is_err());
}

#[test]
fn cancellation_or_deadline_before_the_worker_runs_cannot_publish_a_checkout() {
    for cancel in [true, false] {
        let r = Repo::new();
        // Hold the only blocking worker. No Git process or timing sleeps.
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(1)
            .start_paused(true)
            .build()
            .unwrap();
        let (release, gate) = std::sync::mpsc::channel();
        let held = rt.spawn_blocking(move || gate.recv_timeout(std::time::Duration::from_secs(10)));
        rt.block_on(async {
            let mut building = Box::pin(r.create());
            assert!(
                std::future::poll_fn(|cx| std::task::Poll::Ready(
                    building.as_mut().poll(cx).is_pending()
                ))
                .await
            );
            if cancel {
                drop(building);
            } else {
                tokio::time::advance(std::time::Duration::from_secs(31)).await;
                assert_eq!(building.await.err(), Some(Error::Limit));
            }
            release.send(()).unwrap();
            held.await.unwrap().unwrap();
            tokio::task::spawn_blocking(|| ()).await.unwrap();
        });
        drop(rt);
        if let Ok(mut entries) = fs::read_dir(r.data.join("worktrees")) {
            assert!(entries.next().is_none());
        }
    }
}

#[tokio::test]
async fn a_gitlink_is_never_followed_even_when_the_commit_is_local() {
    let mut r = Repo::new();
    let mut c = git(&r.files);
    c.env("GIT_INDEX_FILE", r.files.with_file_name("index"))
        .arg("--git-dir")
        .arg(&r.src)
        .arg("--work-tree")
        .arg(&r.files);
    output(c.args([
        "update-index",
        "--add",
        "--cacheinfo",
        "160000",
        r.binding.head.as_str(),
        "linked",
    ]));
    output(
        git(&r.files)
            .env("GIT_INDEX_FILE", r.files.with_file_name("index"))
            .arg("--git-dir")
            .arg(&r.src)
            .arg("--work-tree")
            .arg(&r.files)
            .args(["commit", "-qm", "gitlink"]),
    );
    r.binding.head = output(git(&r.src).args(["rev-parse", "HEAD"]))
        .try_into()
        .unwrap();
    assert_eq!(r.create().await.err(), Some(Error::Tree));
}

#[tokio::test]
async fn corrupt_content_cannot_be_served_under_the_requested_commit() {
    let r = Repo::new();
    let blob = output(git(&r.src).args(["rev-parse", "HEAD:src/client.rs"]));
    let (dir, name) = blob.split_at(2);
    let object = r.src.join("objects").join(dir).join(name);
    fs::remove_file(&object).unwrap();
    fs::write(object, b"not a blob").unwrap();
    assert!(r.create().await.is_err());
    assert_eq!(fs::read_dir(r.data.join("worktrees")).unwrap().count(), 0);
}
