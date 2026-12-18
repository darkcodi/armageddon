//! Local plumbing in isolated disposable repositories. No project code runs.
use armageddon_agents::{
    git::{
        coder::{self, Error, Lease, Receipt, Source},
        review::repository,
    },
    mcp::RunRef,
    playbook::coder::plan::{Binding, Prepared},
};
use serde_json::json;
use std::{
    fs,
    io::Write,
    os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const GIT: &str = "/usr/bin/git";
const CONTENT: &str = "exact\nbytes\n";

fn git(dir: &Path, args: &[&str], input: &str) -> String {
    let mut child = Command::new(GIT)
        .current_dir(dir)
        .env_clear()
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .args([
            "--no-optional-locks",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=test@localhost",
            "-c",
            "commit.gpgSign=false",
        ])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "fixture git failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

fn blob(src: &Path, text: &str) -> String {
    git(src, &["hash-object", "-w", "--stdin"], text)
}

pub(super) struct Repo {
    _temp: tempfile::TempDir,
    root: PathBuf,
    src: PathBuf,
    prepared: Prepared,
    source: Source,
    parent: String,
    unrelated: String,
}

impl Repo {
    fn new() -> Self {
        Self::make("sha1", "100755")
    }

    fn make(format: &str, mode: &str) -> Self {
        Self::build(format, mode, false)
    }

    /// A base whose attributes give Git LFS `*.bin` and, through a macro in `sub/`, `*.dat`.
    /// `a.bin` holds a pointer, as a checkout without filters has it.
    pub(super) fn lfs() -> Self {
        Self::build("sha1", "100755", true)
    }

    fn build(format: &str, mode: &str, lfs: bool) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().canonicalize().unwrap();
        let src = dir.join("original.git");
        let root = dir.join("Application Support");
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        git(
            &dir,
            &[
                "init",
                "--bare",
                "--template=",
                &format!("--object-format={format}"),
                "original.git",
            ],
            "",
        );
        let unrelated = blob(&src, "unreachable private object");
        let old = blob(&src, "only in the parent");
        let tree = git(&src, &["mktree"], &format!("100644 blob {old}\tprivate\n"));
        let parent = git(&src, &["commit-tree", &tree], "ancestor");
        let body = blob(&src, CONTENT);
        let attrs = blob(
            &src,
            if lfs {
                "* text eol=crlf filter=deny\n*.bin filter=lfs diff=lfs merge=lfs -text\n[attr]big filter=lfs\n"
            } else {
                "* text eol=crlf filter=deny\n"
            },
        );
        let row = if mode == "160000" {
            format!("160000 commit {parent}")
        } else {
            format!("{mode} blob {body}")
        };
        let nested = git(&src, &["mktree"], &format!("{row}\trun\n"));
        let mut rows = format!(
            "100644 blob {attrs}\t.gitattributes\n100644 blob {body}\tplain\n040000 tree {nested}\tsrc\n"
        );
        if lfs {
            let pointer = blob(
                &src,
                &format!(
                    "version https://git-lfs.github.com/spec/v1\noid sha256:{}\nsize 12\n",
                    "4d".repeat(32)
                ),
            );
            let text = blob(&src, "plain text\n");
            let rules = blob(&src, "*.dat big\n");
            let sub = git(
                &src,
                &["mktree"],
                &format!("100644 blob {rules}\t.gitattributes\n100644 blob {text}\tkeep.txt\n"),
            );
            rows.push_str(&format!(
                "100644 blob {pointer}\ta.bin\n100644 blob {text}\ta.txt\n040000 tree {sub}\tsub\n"
            ));
        }
        let tree = git(&src, &["mktree"], &rows);
        let head = git(&src, &["commit-tree", &tree, "-p", &parent], "observed");
        git(&src, &["update-ref", "refs/heads/main", &parent], "");
        git(
            &src,
            &[
                "update-ref",
                &format!("refs/heads/{}", super::SOURCE),
                &head,
            ],
            "",
        );
        git(&src, &["repack", "-ad"], "");
        fs::OpenOptions::new().append(true).open(src.join("config")).unwrap()
            .write_all(b"[filter \"deny\"]\nrequired = true\n[remote \"upstream\"]\nurl = private-only\n[core]\nfsmonitor = forbidden\n").unwrap();
        let directory = src.to_str().unwrap().to_owned().try_into().unwrap();
        let mut current = super::plan::setup();
        current.repository = repository(&directory).unwrap();
        current.verified_head = head.parse().unwrap();
        let prepared = Self::plan(&current);
        Self {
            _temp: temp,
            root,
            src,
            prepared,
            source: Source { directory, current },
            parent,
            unrelated,
        }
    }

    fn plan(current: &armageddon_agents::playbook::coder::plan::Setup) -> Prepared {
        let mut s = super::story();
        s.change
            .edit(|v| v["fields"]["head_sha"] = json!(current.verified_head));
        s.pipeline
            .edit(|v| v["fields"]["sha"] = json!(current.verified_head));
        super::plan::plan(&s, current.clone()).unwrap()
    }

    fn binding(&self) -> &Binding {
        self.prepared.binding()
    }

    fn dir(&self) -> PathBuf {
        self.root
            .join(format!("coder-{}", self.source.current.session))
    }

    fn run(&self) -> RunRef {
        RunRef(format!("{}/run", self.source.current.session))
    }

    async fn create(&self) -> Result<Receipt, Error> {
        let session = self.source.current.session.clone();
        coder::create(
            &self.root,
            Path::new(GIT),
            self.source.clone(),
            self.binding(),
            move |owner| async move {
                assert_eq!(owner.session(), &session);
                true
            },
        )
        .await
    }

    fn lease(&self, r: &Receipt) -> Result<Lease, Error> {
        r.acquire(&self.root, &self.source, self.binding(), self.run())
    }
}

#[tokio::test]
async fn the_private_branch_contains_only_the_observed_head_and_exact_bytes() {
    for format in ["sha1", "sha256"] {
        let f = Repo::make(format, "100755");
        let refs = git(&f.src, &["show-ref"], "");
        let config = fs::read(f.src.join("config")).unwrap();
        let r = f.create().await.unwrap();
        let lease = f.lease(&r).unwrap();
        assert_eq!(lease.run(), &f.run());
        let cwd = lease.cwd();
        assert_eq!(cwd, f.dir().join("tree"));
        assert_eq!(
            fs::read_to_string(cwd.join(".git")).unwrap(),
            format!("gitdir: {}\n", f.dir().join("meta").display())
        );
        assert_eq!(fs::read_to_string(cwd.join("plain")).unwrap(), CONTENT);
        assert_eq!(fs::read_to_string(cwd.join("src/run")).unwrap(), CONTENT);
        for (name, mode) in [("plain", 0o600), ("src/run", 0o700)] {
            assert_eq!(fs::metadata(cwd.join(name)).unwrap().mode() & 0o777, mode);
        }
        let head = f.source.current.verified_head.as_str();
        assert_eq!(
            git(cwd, &["symbolic-ref", "HEAD"], ""),
            format!("refs/heads/{}", f.binding().branch)
        );
        assert_eq!(
            git(cwd, &["show-ref"], ""),
            format!("{head} refs/heads/{}", f.binding().branch)
        );
        assert_eq!(git(cwd, &["rev-list", "HEAD"], ""), head);
        assert_eq!(git(cwd, &["diff-index", "--cached", "HEAD", "--"], ""), "");
        let inventory = git(
            cwd,
            &[
                "cat-file",
                "--batch-all-objects",
                "--batch-check=%(objectname)",
            ],
            "",
        );
        assert_eq!(inventory.lines().count(), 5);
        assert!(!inventory.contains(&f.parent) && !inventory.contains(&f.unrelated));
        assert!(!f.dir().join("scratch").exists());
        let local = fs::read_to_string(f.dir().join("meta/config")).unwrap();
        assert!(
            !local.contains("private-only")
                && !local.contains("deny")
                && !local.contains("fsmonitor")
        );
        assert_eq!(git(&f.src, &["show-ref"], ""), refs);
        assert_eq!(fs::read(f.src.join("config")).unwrap(), config);
        r.recheck(&f.root, &f.source, f.binding(), &lease).unwrap();
    }
}

#[tokio::test]
async fn a_restart_recovers_the_edits_but_cannot_lease_them_for_a_new_start() {
    let f = Repo::new();
    let r = f.create().await.unwrap();
    let bytes = serde_json::to_string(&r).unwrap();
    assert!(!bytes.contains(f.root.to_str().unwrap()) && !bytes.contains("private-only"));
    let saved: Receipt = serde_json::from_str(&bytes).unwrap();
    let lease = f.lease(&r).unwrap();
    assert_eq!(f.lease(&saved).err(), Some(Error::Busy));
    assert_eq!(
        saved.recover(&f.root, &f.source, f.binding()).err(),
        Some(Error::Busy)
    );
    let cwd = lease.cwd().to_owned();
    fs::write(cwd.join("plain"), "local work").unwrap();
    fs::write(cwd.join("added"), "new").unwrap();
    fs::remove_file(cwd.join("src/run")).unwrap();
    assert!(r.recheck(&f.root, &f.source, f.binding(), &lease).is_err());
    drop(lease);
    assert_eq!(f.lease(&saved).err(), Some(Error::Directory));
    assert_eq!(f.create().await.err(), Some(Error::Directory));
    let parked = saved.recover(&f.root, &f.source, f.binding()).unwrap();
    assert_eq!(parked.cwd(), cwd);
    assert_eq!(fs::read_to_string(cwd.join("plain")).unwrap(), "local work");
    assert_eq!(fs::read_to_string(cwd.join("added")).unwrap(), "new");
    assert!(!cwd.join("src/run").exists());
    assert_eq!(git(&cwd, &["show", "HEAD:plain"], ""), "exact\nbytes");
    assert_eq!(f.lease(&r).err(), Some(Error::Busy));
}

#[tokio::test]
async fn the_current_setup_run_and_full_reservation_must_still_match() {
    let mut f = Repo::new();
    f.source.current.opted_in = false;
    assert_eq!(f.create().await.err(), Some(Error::Binding));
    f.source.current.opted_in = true;
    let mut forged = f.binding().clone();
    forged.branch = forged.candidate.source.clone();
    assert_eq!(
        coder::create(
            &f.root,
            Path::new(GIT),
            f.source.clone(),
            &forged,
            |_| async { true }
        )
        .await
        .err(),
        Some(Error::Binding)
    );
    assert!(!f.dir().exists());
    let r = f.create().await.unwrap();
    for bad in [
        "other/run".to_string(),
        format!("{}/x", f.run().0),
        format!("{}/", f.source.current.session),
    ] {
        assert_eq!(
            r.acquire(&f.root, &f.source, f.binding(), RunRef(bad))
                .err(),
            Some(Error::Binding)
        );
    }
    let lease = f.lease(&r).unwrap();
    let mut changed = f.source.clone();
    changed.current.selection = [9; 16];
    let newer = Repo::plan(&changed.current);
    assert_eq!(
        r.recheck(&f.root, &changed, newer.binding(), &lease),
        Err(Error::Binding)
    );
    let mut other = f.binding().clone();
    other.candidate.revision += 1;
    assert_eq!(
        r.recheck(&f.root, &f.source, &other, &lease),
        Err(Error::Binding)
    );
    f.source.current.settings_revision += 1;
    assert_eq!(
        r.recheck(&f.root, &f.source, f.binding(), &lease),
        Err(Error::Binding)
    );
    f.source.current.settings_revision -= 1;
    r.recheck(&f.root, &f.source, f.binding(), &lease).unwrap();
    fs::rename(f.src.join("objects"), f.src.join("old")).unwrap();
    fs::create_dir(f.src.join("objects")).unwrap();
    assert_eq!(
        r.recheck(&f.root, &f.source, f.binding(), &lease),
        Err(Error::Binding)
    );
    drop(lease);
    assert_eq!(
        r.recover(&f.root, &f.source, f.binding()).err(),
        Some(Error::Binding)
    );
}

#[tokio::test]
async fn edited_administration_cannot_be_recovered_as_ordinary_work() {
    let f = Repo::new();
    let r = f.create().await.unwrap();
    let dir = f.dir();
    let branch = format!("meta/refs/heads/{}", f.binding().branch);
    for name in [
        "meta/config",
        "meta/index",
        "meta/HEAD",
        "meta/shallow",
        &branch,
        "tree/.git",
        "lock",
    ] {
        let p = dir.join(name);
        let original = fs::read(&p).unwrap();
        fs::write(&p, b"replaced").unwrap();
        assert!(
            r.recover(&f.root, &f.source, f.binding()).is_err(),
            "{name}"
        );
        assert!(f.lease(&r).is_err(), "{name}");
        fs::write(&p, original).unwrap();
    }
    drop(f.lease(&r).unwrap());
    fs::rename(dir.join("tree/.git"), dir.join("tree/saved")).unwrap();
    symlink("saved", dir.join("tree/.git")).unwrap();
    assert!(r.recover(&f.root, &f.source, f.binding()).is_err());
    assert!(f.create().await.is_err());
    assert!(dir.join("tree/saved").exists());
}

#[tokio::test]
async fn no_checkout_on_wrong_head_unsafe_object_or_excess_total_copy() {
    let mut f = Repo::new();
    f.source.current.verified_head = super::HEAD.parse().unwrap();
    f.prepared = Repo::plan(&f.source.current);
    assert_eq!(f.create().await.err(), Some(Error::Commit));
    for mode in ["120000", "160000"] {
        let f = Repo::make("sha1", mode);
        assert_eq!(f.create().await.err(), Some(Error::Commit));
        assert!(!f.dir().join("tree/.git").exists());
    }
    let f = Repo::new();
    // A sparse object just over the temporary allowance. The reader must
    // reject its declared size before streaming it into a private copy.
    let dir = f.src.join("objects/aa");
    fs::create_dir_all(&dir).unwrap();
    fs::File::create_new(dir.join("a".repeat(38)))
        .unwrap()
        .set_len((192 << 20) + 1)
        .unwrap();
    assert_eq!(f.create().await.err(), Some(Error::Limit));
    assert!(!f.dir().join("scratch").exists());
    assert!(!f.dir().join("tree").exists());
}

#[tokio::test]
async fn only_a_private_explicit_nonoverlapping_root_can_be_used() {
    let mut f = Repo::new();
    fs::set_permissions(&f.root, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(f.create().await.err(), Some(Error::Directory));
    fs::set_permissions(&f.root, fs::Permissions::from_mode(0o700)).unwrap();
    let link = f.root.with_file_name("alias");
    symlink(&f.root, &link).unwrap();
    f.root = link;
    assert_eq!(f.create().await.err(), Some(Error::Directory));
    f.root = f.src.join("private");
    fs::create_dir(&f.root).unwrap();
    fs::set_permissions(&f.root, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(f.create().await.err(), Some(Error::Binding));
    assert!(!f.dir().exists());
}

#[tokio::test]
async fn a_lost_or_refused_checkpoint_never_exposes_or_reuses_a_checkout() {
    use tokio::sync::oneshot;
    let f = Repo::new();
    let (sent, started) = oneshot::channel();
    let (gone, dropped) = oneshot::channel::<()>();
    let program = Path::new(GIT);
    let prepare = coder::create(
        &f.root,
        program,
        f.source.clone(),
        f.binding(),
        move |_| async move {
            let _guard = gone;
            sent.send(()).unwrap();
            std::future::pending().await
        },
    );
    assert!(tokio::select! { started = started => started.is_ok(), _ = prepare => false });
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(5), dropped)
            .await
            .unwrap()
            .is_err()
    );
    assert!(f.dir().join("lock").exists());
    assert!(!f.dir().join("meta").exists());
    assert!(f.create().await.is_err());

    let f = Repo::new();
    assert_eq!(
        coder::create(&f.root, program, f.source.clone(), f.binding(), |_| async {
            false
        })
        .await
        .err(),
        Some(Error::Binding)
    );
    assert!(!f.dir().join("tree").exists());
    assert!(!f.dir().join("scratch").exists());
}

#[tokio::test]
async fn the_source_is_rechecked_after_the_writer_checkpoint() {
    let f = Repo::new();
    let objects = f.src.join("objects");
    let moved = f.src.join("moved");
    let dir = f.dir();
    let result = coder::create(
        &f.root,
        Path::new(GIT),
        f.source.clone(),
        f.binding(),
        move |_| async move {
            assert!(!dir.join("scratch").exists());
            assert!(!dir.join("meta").exists());
            fs::rename(&objects, &moved).unwrap();
            symlink(moved, objects).unwrap();
            true
        },
    )
    .await;
    assert_eq!(result.err(), Some(Error::Binding));
    assert!(!f.dir().join("meta").exists());
    assert!(!f.dir().join("tree").exists());
}

#[tokio::test]
async fn a_replaced_lock_or_tree_cannot_inherit_the_receipt() {
    let f = Repo::new();
    let receipt = f.create().await.unwrap();
    let lease = f.lease(&receipt).unwrap();
    let dir = f.dir();
    let file = dir.join("lock");
    let saved = dir.join("tree/old");
    fs::rename(&file, &saved).unwrap();
    fs::copy(&saved, &file).unwrap();
    assert_eq!(f.lease(&receipt).err(), Some(Error::Directory));
    assert_eq!(
        receipt.recheck(&f.root, &f.source, f.binding(), &lease),
        Err(Error::Directory)
    );
    drop(lease);
    fs::rename(&saved, &file).unwrap();
    let tree = dir.join("tree");
    let original = f.root.join("saved");
    fs::rename(&tree, &original).unwrap();
    fs::create_dir(&tree).unwrap();
    fs::set_permissions(&tree, fs::Permissions::from_mode(0o700)).unwrap();
    fs::rename(original.join(".git"), tree.join(".git")).unwrap();
    assert_eq!(
        receipt.recover(&f.root, &f.source, f.binding()).err(),
        Some(Error::Directory)
    );
    assert_eq!(fs::read_to_string(original.join("plain")).unwrap(), CONTENT);
}

#[path = "tree/changes.rs"]
mod changes;
#[path = "tree/driver.rs"]
mod driver;
#[path = "tree/result.rs"]
mod result;

#[path = "tree/host.rs"]
mod host;

#[path = "tree/cleanup.rs"]
mod cleanup;
#[path = "tree/commit.rs"]
mod commit;
#[path = "tree/draft.rs"]
mod draft;
#[path = "tree/launcher.rs"]
mod launcher;
#[path = "tree/push.rs"]
mod push;
#[path = "tree/reconcile.rs"]
mod reconcile;
#[path = "tree/sweep.rs"]
mod sweep;
