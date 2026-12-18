//! A private commit of exactly the reviewed edits. Plumbing only, in
//! disposable repositories. The test stands in for the editor.
use super::{result::Case, result::answer, *};
use armageddon_agents::{
    git::coder::{
        Parked,
        commit::{Commit, Identity, Preview, Signature},
    },
    governor::RunId,
    playbook::coder::result::{Current, Error as Refusal, Exit, Review, message},
};
use armageddon_proto::requests::FileStatus;
use std::borrow::Cow;

pub(super) const AT: i64 = 1_765_800_000;

pub(super) fn me() -> Signature {
    Signature::new("Dana Ward", "dana@example.com").unwrap()
}

/// The person as author and committer both.
pub(super) fn who() -> Identity {
    Identity {
        author: me(),
        committer: me(),
    }
}

fn mask(s: &str) -> Cow<'_, str> {
    Cow::Borrowed(s)
}

/// Run the editor with `edit`, then return its review and the parked lease.
pub(super) async fn review(c: &Case, claim: &str, edit: impl FnOnce(&Path)) -> (Review, Parked) {
    let (run, editor) = c.start();
    edit(editor.cwd());
    let output = answer(&editor, claim);
    editor.exited(Exit::Completed(&output));
    let review = run.finish(c.current()).await.unwrap();
    (review, c.parked().unwrap())
}

pub(super) async fn make(
    c: &Case,
    r: &Review,
    p: &Parked,
) -> Result<Option<(Commit, Preview)>, Refusal> {
    r.commit(c.current(), p, &who(), AT, mask).await
}

/// Read the private commit store the way a later push will.
fn store(c: &Case, args: &[&str]) -> Vec<u8> {
    let dir = c.f.dir();
    let out = Command::new(GIT)
        .current_dir(&dir)
        .env_clear()
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_OBJECT_DIRECTORY", dir.join("commit/objects"))
        .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", dir.join("meta/objects"))
        .arg("--git-dir=meta")
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "{args:?}");
    out.stdout
}

fn every_kind_of_edit(cwd: &Path) {
    // CRLF must reach the commit as written, despite `text eol=crlf filter=deny`.
    fs::write(cwd.join("plain"), "first\r\nsecond\r\n").unwrap();
    let run = cwd.join("src/run");
    fs::set_permissions(&run, fs::Permissions::from_mode(0o644)).unwrap();
    fs::remove_file(cwd.join(".gitattributes")).unwrap();
    fs::write(cwd.join("added.txt"), "new\n").unwrap();
    let tool = cwd.join("src/fix.sh");
    fs::write(&tool, "#!/bin/sh\n").unwrap();
    fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(cwd.join(".gitignore"), "*.log\nbuild/\n").unwrap();
    fs::write(cwd.join("debug.log"), "ignored\n").unwrap();
    fs::create_dir(cwd.join("build")).unwrap();
    fs::write(cwd.join("build/out"), "ignored too\n").unwrap();
}

#[tokio::test]
async fn the_commit_holds_exactly_the_reviewed_bytes_and_is_reproducible() {
    for format in ["sha1", "sha256"] {
        let c = Case::with(Repo::make(format, "100755")).await;
        let (r, p) = review(&c, "changed", every_kind_of_edit).await;
        let (commit, preview) = make(&c, &r, &p).await.unwrap().unwrap();
        assert_eq!(preview.left_out, ["build/out", "debug.log"]);
        assert_eq!(commit.left_out, preview.left_out);
        let shape = preview
            .files
            .iter()
            .map(|f| (f.path.as_str(), f.status))
            .collect::<Vec<_>>();
        assert_eq!(
            shape,
            [
                (".gitattributes", FileStatus::Deleted),
                (".gitignore", FileStatus::Added),
                ("added.txt", FileStatus::Added),
                ("plain", FileStatus::Modified),
                ("src/fix.sh", FileStatus::Added),
                ("src/run", FileStatus::Modified),
            ]
        );
        assert!(preview.files[4].new.unwrap().executable);
        let mode = &preview.files[5];
        assert!(mode.lines.is_empty());
        assert!(mode.old.unwrap().executable && !mode.new.unwrap().executable);
        let sha = commit.sha.as_str();
        assert_eq!(
            store(&c, &["cat-file", "blob", &format!("{sha}:plain")]),
            b"first\r\nsecond\r\n"
        );
        let tree = String::from_utf8(store(
            &c,
            &["ls-tree", "-r", "--format=%(objectmode) %(path)", sha],
        ))
        .unwrap();
        assert_eq!(
            tree,
            "100644 .gitignore\n100644 added.txt\n100644 plain\n100755 src/fix.sh\n100644 src/run\n"
        );
        let object = String::from_utf8(store(&c, &["cat-file", "commit", sha])).unwrap();
        let head = c.f.binding().candidate.head.as_str();
        assert!(object.contains(&format!("\nparent {head}\n")));
        assert!(object.contains(&format!("author Dana Ward <dana@example.com> {AT} +0000\n")));
        assert!(object.contains(&format!(
            "committer Dana Ward <dana@example.com> {AT} +0000\n"
        )));
        let report = r.claim().unwrap();
        assert!(object.ends_with(&format!("\n\n{}", message(report, mask))));
        assert_eq!(
            message(report, mask),
            "Fix the failed pipeline for !120\n\nFailed jobs: test_proration\n\
             Coder's report: Private claim\n\
             Checks reported, not verified: tests passed, build failed.\n"
        );
        // Unchanged files come from the base commit, never from the disk.
        assert_eq!(
            store(&c, &["cat-file", "blob", &format!("{sha}:src/run")]),
            store(&c, &["cat-file", "blob", &format!("{head}:src/run")])
        );
        // The sealed checkout is untouched and still verifies.
        drop(p);
        let p = c
            .receipt
            .recover(&c.f.root, &c.f.source, c.f.binding())
            .unwrap();
        r.proof().unwrap().recheck(c.current(), &p).await.unwrap();
        let shown = c
            .receipt
            .preview(
                &c.f.root,
                Path::new(GIT),
                &c.f.source,
                c.f.binding(),
                &p,
                &commit,
            )
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_string(&shown.files).unwrap(),
            serde_json::to_string(&preview.files).unwrap()
        );
        // Same inputs, same commit. A second attempt never adopts the first.
        assert_eq!(make(&c, &r, &p).await.err(), Some(Refusal::Unavailable));
        fs::remove_dir_all(c.f.dir().join("commit")).unwrap();
        let (twin, _) = make(&c, &r, &p).await.unwrap().unwrap();
        assert_eq!((twin.sha, twin.tree), (commit.sha, commit.tree));
    }
}

#[tokio::test]
async fn an_edit_after_review_is_refused() {
    for late in ["modify", "add", "ignore rules", "mode"] {
        let c = Case::new().await;
        let (r, p) = review(&c, "changed", every_kind_of_edit).await;
        let cwd = c.f.dir().join("tree");
        match late {
            "modify" => fs::write(cwd.join("added.txt"), "newer\n").unwrap(),
            "add" => fs::write(cwd.join("late.txt"), "late\n").unwrap(),
            "ignore rules" => fs::write(cwd.join(".gitignore"), "*.log\n").unwrap(),
            _ => fs::set_permissions(cwd.join("plain"), fs::Permissions::from_mode(0o755)).unwrap(),
        }
        assert_eq!(
            make(&c, &r, &p).await.err(),
            Some(Refusal::Changed),
            "{late}"
        );
        assert!(!c.f.dir().join("commit").exists(), "{late}");
    }
}

#[tokio::test]
async fn a_name_check_ignore_cannot_read_never_lets_an_ignored_file_in() {
    let c = Case::new().await;
    let (r, p) = review(&c, "changed", |cwd| {
        every_kind_of_edit(cwd);
        fs::write(cwd.join(".gitignore"), "*.log\nbuild/\n*.key\n").unwrap();
        // Git reads ":!x" as pathspec magic, and check-ignore dies on it
        // before it reaches the ignored "s.key".
        fs::write(cwd.join(":!x"), "magic\n").unwrap();
        fs::write(cwd.join("s.key"), "secret\n").unwrap();
    })
    .await;
    assert_eq!(make(&c, &r, &p).await.err(), Some(Refusal::Unavailable));
    assert!(!c.f.dir().join("commit").exists());
}

#[tokio::test]
async fn only_observed_and_reported_edits_commit_and_ignored_only_makes_none() {
    for (claim, expected) in [
        ("unchanged", Refusal::NoEdits),
        ("blocked", Refusal::NoEdits),
    ] {
        let c = Case::new().await;
        let (r, p) = review(&c, claim, every_kind_of_edit).await;
        assert_eq!(make(&c, &r, &p).await.err(), Some(expected), "{claim}");
    }
    let c = Case::new().await;
    let (r, p) = review(&c, "changed", |_| ()).await;
    assert_eq!(make(&c, &r, &p).await.err(), Some(Refusal::NoEdits));

    // Another run's authority cannot commit this run's edits.
    let c = Case::new().await;
    let (r, p) = review(&c, "changed", every_kind_of_edit).await;
    let other = RunId::random();
    let current = Current {
        run: &other,
        ..c.current()
    };
    assert_eq!(
        r.commit(current, &p, &who(), AT, mask).await.err(),
        Some(Refusal::Authority)
    );
    assert!(!c.f.dir().join("commit").exists());

    // A rule that ignores itself leaves nothing to commit.
    let c = Case::new().await;
    let (r, p) = review(&c, "changed", |cwd| {
        fs::write(cwd.join(".gitignore"), "*\n").unwrap();
        fs::write(cwd.join("debug.log"), "x\n").unwrap();
    })
    .await;
    assert!(make(&c, &r, &p).await.unwrap().is_none());
    // Nothing was written: the empty private store is gone again.
    assert!(!c.f.dir().join("commit").exists());
}

#[tokio::test]
async fn a_changed_store_or_record_is_never_previewed() {
    let c = Case::new().await;
    let (r, p) = review(&c, "changed", every_kind_of_edit).await;
    let (commit, _) = make(&c, &r, &p).await.unwrap().unwrap();
    let preview = async |record: &Commit| {
        c.receipt
            .preview(
                &c.f.root,
                Path::new(GIT),
                &c.f.source,
                c.f.binding(),
                &p,
                record,
            )
            .await
            .err()
    };
    let json = serde_json::to_value(&commit).unwrap();
    for (field, value) in [
        ("message", json!("Something else\n")),
        ("at", json!(AT + 1)),
        (
            "identity",
            json!({"author": {"name": "Someone", "email": "x@example.com"},
                   "committer": json["identity"]["committer"]}),
        ),
        (
            "identity",
            json!({"author": json["identity"]["author"],
                   "committer": {"name": "Someone", "email": "x@example.com"}}),
        ),
    ] {
        let mut forged = json.clone();
        forged[field] = value;
        let forged: Commit = serde_json::from_value(forged).unwrap();
        assert_eq!(preview(&forged).await, Some(Error::Commit), "{field}");
    }
    let extra = c.f.dir().join("commit/objects/extra");
    fs::write(&extra, "x").unwrap();
    assert_eq!(preview(&commit).await, Some(Error::Directory));
    fs::remove_file(extra).unwrap();
    assert!(preview(&commit).await.is_none());
}

#[test]
fn only_a_signature_git_keeps_exactly_is_accepted() {
    for (name, email) in [
        ("Dana Ward", "dana@example.com"),
        ("Zoë O’Neil", "z+fix@mail.example.org"),
    ] {
        let s = Signature::new(name, email).unwrap();
        assert_eq!((s.name(), s.email()), (name, email));
    }
    for (name, email) in [
        ("", "dana@example.com"),
        (" Dana", "dana@example.com"),
        ("Dana.", "dana@example.com"),
        ("Dana <x>", "dana@example.com"),
        ("Dana\nWard", "dana@example.com"),
        ("Dana", "dana"),
        ("Dana", "da na@example.com"),
        ("Dana", "dana@@example.com"),
        ("Dana", "<dana@example.com>"),
        ("Dana", "dana@example.com."),
    ] {
        assert_eq!(
            Signature::new(name, email).err(),
            Some(Error::Signature),
            "{name:?} {email:?}"
        );
    }
}

#[tokio::test]
async fn claude_codes_empty_write_marker_in_the_tree_is_never_part_of_the_fix() {
    let c = Case::new().await;
    let (r, p) = review(&c, "changed", |cwd| {
        fs::write(cwd.join("plain"), "fixed\n").unwrap();
        // Claude Code 2.1.351 makes it, empty, on a Write or Edit (measured).
        fs::create_dir_all(cwd.join(".claude/.cc-writes")).unwrap();
    })
    .await;
    let (commit, preview) = make(&c, &r, &p).await.unwrap().unwrap();
    let paths: Vec<&str> = preview.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, ["plain"]);
    assert!(preview.left_out.is_empty() && commit.left_out.is_empty());
    let tree = String::from_utf8(store(
        &c,
        &["ls-tree", "-r", "--name-only", commit.sha.as_str()],
    ))
    .unwrap();
    assert!(!tree.lines().any(|l| l.starts_with(".claude")), "{tree}");
}

#[tokio::test]
async fn the_commit_is_by_the_person_alone_with_no_trailer() {
    let c = Case::new().await;
    let (r, p) = review(&c, "changed", |cwd| {
        fs::write(cwd.join("plain"), "fixed\n").unwrap();
    })
    .await;
    // Author and committer each as git config gives them for their own role.
    let identity = Identity {
        author: me(),
        committer: Signature::new("Dana W", "dana@work.example").unwrap(),
    };
    let (commit, _) = r
        .commit(c.current(), &p, &identity, AT, mask)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(commit.identity(), &identity);
    let object =
        String::from_utf8(store(&c, &["cat-file", "commit", commit.sha.as_str()])).unwrap();
    assert!(object.contains(&format!(
        "\nauthor Dana Ward <dana@example.com> {AT} +0000\n"
    )));
    assert!(object.contains(&format!(
        "\ncommitter Dana W <dana@work.example> {AT} +0000\n"
    )));
    let message = object.split_once("\n\n").unwrap().1;
    assert_eq!(message, commit.message());
    let last = message.lines().last().unwrap();
    assert_eq!(
        last,
        "Checks reported, not verified: tests passed, build failed."
    );
    for trailer in [
        "co-authored-by",
        "assisted-by",
        "signed-off-by",
        "generated",
        "claude",
    ] {
        assert!(
            !message.to_lowercase().contains(trailer),
            "{trailer}: {message}"
        );
    }
}

const LFS: &str = "This fix changes a file Git LFS keeps, which can't be pushed from here.";

/// A fix to the LFS fixture: withheld, with no commit store, or committed.
async fn lfs(edit: impl FnOnce(&Path)) -> (Case, Result<Option<(Commit, Preview)>, Refusal>) {
    let c = Case::with(Repo::lfs()).await;
    let (r, p) = review(&c, "changed", edit).await;
    let made = make(&c, &r, &p).await;
    (c, made)
}

async fn withheld(edit: impl FnOnce(&Path)) {
    let (c, made) = lfs(edit).await;
    assert_eq!(made.err(), Some(Refusal::Lfs));
    assert!(!c.f.dir().join("commit").exists());
}

#[tokio::test]
async fn new_bytes_where_git_lfs_keeps_a_pointer_withhold_the_whole_fix() {
    assert_eq!(Refusal::Lfs.to_string(), LFS);
    // The pointer itself, edited.
    withheld(|cwd| fs::write(cwd.join("a.bin"), "the whole file\n").unwrap()).await;
    // A new file under the base's pattern, and one under a macro in a nested rules file.
    withheld(|cwd| {
        fs::create_dir(cwd.join("assets")).unwrap();
        fs::write(cwd.join("assets/new.bin"), "binary\n").unwrap();
    })
    .await;
    withheld(|cwd| fs::write(cwd.join("sub/x.dat"), "data\n").unwrap()).await;
    // One LFS file withholds the plain edit beside it.
    withheld(|cwd| {
        fs::write(cwd.join("a.txt"), "fixed\n").unwrap();
        fs::write(cwd.join("a.bin"), "the whole file\n").unwrap();
    })
    .await;
}

#[tokio::test]
async fn the_bases_rules_hold_whatever_the_coder_writes_in_its_own() {
    // The fix drops the pattern and edits the file it covered.
    withheld(|cwd| {
        fs::write(cwd.join(".gitattributes"), "* text eol=crlf\n").unwrap();
        fs::write(cwd.join("a.bin"), "the whole file\n").unwrap();
    })
    .await;
    // A rules file the fix adds says otherwise for the file it edits.
    withheld(|cwd| {
        fs::write(cwd.join("sub/.gitattributes"), "*.dat -filter\n").unwrap();
        fs::write(cwd.join("sub/x.dat"), "data\n").unwrap();
    })
    .await;
}

#[tokio::test]
async fn a_pattern_the_fix_adds_withholds_a_file_it_edits_under_it() {
    withheld(|cwd| {
        let rules = fs::read_to_string(cwd.join(".gitattributes")).unwrap();
        fs::write(
            cwd.join(".gitattributes"),
            format!("{rules}*.txt filter=lfs\n"),
        )
        .unwrap();
        fs::write(cwd.join("a.txt"), "fixed\n").unwrap();
    })
    .await;
    // In a nested rules file, through the base's macro.
    withheld(|cwd| {
        fs::write(cwd.join("sub/.gitattributes"), "*.dat big\n*.txt big\n").unwrap();
        fs::write(cwd.join("sub/keep.txt"), "fixed\n").unwrap();
    })
    .await;
    // Only a new pattern, no new bytes under it: committed as a hand edit would be.
    let (_, made) = lfs(|cwd| {
        let rules = fs::read_to_string(cwd.join(".gitattributes")).unwrap();
        fs::write(
            cwd.join(".gitattributes"),
            format!("{rules}*.txt filter=lfs\n"),
        )
        .unwrap();
    })
    .await;
    assert!(made.unwrap().is_some());
}

#[tokio::test]
async fn deleting_or_only_marking_an_lfs_file_executable_commits() {
    let (_, made) = lfs(|cwd| fs::remove_file(cwd.join("a.bin")).unwrap()).await;
    let (_, preview) = made.unwrap().unwrap();
    assert_eq!(preview.files[0].path, "a.bin");
    assert_eq!(preview.files[0].status, FileStatus::Deleted);
    let (_, made) = lfs(|cwd| {
        fs::set_permissions(cwd.join("a.bin"), fs::Permissions::from_mode(0o755)).unwrap();
    })
    .await;
    let (_, preview) = made.unwrap().unwrap();
    assert_eq!(preview.files[0].path, "a.bin");
    assert!(preview.files[0].lines.is_empty());
    // Plain files beside LFS ones commit as ever.
    let (_, made) = lfs(|cwd| fs::write(cwd.join("a.txt"), "fixed\n").unwrap()).await;
    assert!(made.unwrap().is_some());
}

/// git as 2.39 has it, Xcode 16's: `check-attr` takes no `--source` (2.40).
fn git_2_39(c: &Case) -> PathBuf {
    let path = c.f.root.with_file_name("git-2.39");
    fs::write(
        &path,
        format!(
            "#!/bin/sh\nfor a in \"$@\"; do\n  case \"$a\" in\n    check-attr) attr=1 ;;\n    \
             --source*) [ -n \"$attr\" ] && {{ echo \"error: unknown option\" >&2; exit 129; }} ;;\n  \
             esac\ndone\nexec {GIT} \"$@\"\n"
        ),
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[tokio::test]
async fn git_older_than_2_40_still_withholds_lfs_and_commits_the_rest() {
    let c = Case::with(Repo::lfs()).await;
    let (r, p) = review(&c, "changed", |cwd| {
        fs::write(cwd.join("a.bin"), "the whole file\n").unwrap();
    })
    .await;
    let git = git_2_39(&c);
    let current = Current {
        git: &git,
        ..c.current()
    };
    assert_eq!(
        r.commit(current, &p, &who(), AT, mask).await.err(),
        Some(Refusal::Lfs)
    );
    assert!(!c.f.dir().join("commit").exists());
    let c = Case::with(Repo::lfs()).await;
    let (r, p) = review(&c, "changed", |cwd| {
        fs::write(cwd.join("a.txt"), "fixed\n").unwrap();
    })
    .await;
    let git = git_2_39(&c);
    let current = Current {
        git: &git,
        ..c.current()
    };
    assert!(
        r.commit(current, &p, &who(), AT, mask)
            .await
            .unwrap()
            .is_some()
    );
    // Nothing of the attributes' read is left beside the checkout.
    assert!(!c.f.dir().join("attrs").exists());
}

#[tokio::test]
async fn an_attributes_index_a_killed_attempt_left_is_removed_by_the_next() {
    let c = Case::with(Repo::lfs()).await;
    let (r, p) = review(&c, "changed", |cwd| {
        fs::write(cwd.join("a.txt"), "fixed\n").unwrap();
    })
    .await;
    let left = c.f.dir().join("attrs");
    fs::create_dir(&left).unwrap();
    fs::set_permissions(&left, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(left.join("index.lock"), "half").unwrap();
    assert!(make(&c, &r, &p).await.unwrap().is_some());
    assert!(!left.exists());
}
