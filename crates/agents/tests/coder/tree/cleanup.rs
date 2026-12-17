//! Bounded removal of private checkouts. Nothing a Coder could plant is
//! followed, and only the recorded directory and lock are ever removed.
use super::*;
use armageddon_agents::git::coder::{Owner, Progress, Step, listed, remove_unowned};
use std::{
    os::unix::fs::OpenOptionsExt,
    sync::{Arc, Mutex},
    time::Duration,
};

/// The same repository under another reserved session in the same root.
pub(super) fn other(f: &Repo, n: usize) -> (Source, Binding) {
    let alphabet = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    let mut current = f.source.current.clone();
    current.session = format!("ses_01JF000000000000000000000{}", alphabet[n] as char)
        .parse()
        .unwrap();
    let binding = Repo::plan(&current).binding().clone();
    let source = Source {
        directory: f.source.directory.clone(),
        current,
    };
    (source, binding)
}

/// Create under `source`, keeping the Creating owner. `accept` answers the
/// checkpoint: false leaves only the lock, as a crash before it would.
pub(super) async fn create(
    f: &Repo,
    source: &Source,
    binding: &Binding,
    accept: bool,
) -> (Owner, Result<Receipt, Error>) {
    let seen = Arc::new(Mutex::new(None));
    let keep = seen.clone();
    let made = coder::create(
        &f.root,
        Path::new(GIT),
        source.clone(),
        binding,
        move |owner| async move {
            *keep.lock().unwrap() = Some(owner);
            accept
        },
    )
    .await;
    let owner = seen.lock().unwrap().take().unwrap();
    (owner, made)
}

/// One step, retried while Busy for a moment. A child that another test
/// forks shares the lock's open file description until it execs, so its
/// flock can read as held for that instant.
pub(super) fn settled(
    mut step: impl FnMut() -> Result<Progress, Error>,
) -> Result<Progress, Error> {
    for _ in 0..200 {
        match step() {
            Err(Error::Busy) => std::thread::sleep(Duration::from_millis(5)),
            other => return other,
        }
    }
    step()
}

pub(super) fn all(mut step: impl FnMut() -> Result<Progress, Error>) -> Result<usize, Error> {
    for n in 1..=1000 {
        if settled(&mut step)? == Progress::Done {
            return Ok(n);
        }
    }
    Err(Error::Limit)
}

fn outside(f: &Repo) -> PathBuf {
    let out = f.root.parent().unwrap().join("outside");
    fs::create_dir_all(out.join("inner")).unwrap();
    fs::write(out.join("keep"), "canary").unwrap();
    fs::write(out.join("inner/keep"), "canary").unwrap();
    out
}

fn intact(out: &Path) {
    assert_eq!(fs::read_to_string(out.join("keep")).unwrap(), "canary");
    assert_eq!(
        fs::read_to_string(out.join("inner/keep")).unwrap(),
        "canary"
    );
    assert_eq!(fs::metadata(out.join("keep")).unwrap().nlink(), 1);
}

#[tokio::test]
async fn removal_follows_nothing_a_coder_planted() {
    let f = Repo::new();
    let receipt = f.create().await.unwrap();
    let out = outside(&f);
    let dir = f.dir();
    let tree = dir.join("tree");
    symlink(&out, tree.join("escape")).unwrap();
    symlink(out.join("keep"), tree.join("escape-file")).unwrap();
    fs::hard_link(out.join("keep"), tree.join("linked")).unwrap();
    assert!(
        Command::new("mkfifo")
            .arg(tree.join("fifo"))
            .status()
            .unwrap()
            .success()
    );
    // A renamed directory with a symlink in its old place.
    fs::rename(tree.join("src"), tree.join("moved")).unwrap();
    symlink(&out, tree.join("src")).unwrap();
    // A directory the Coder closed, with content and a link inside.
    fs::create_dir(tree.join("closed")).unwrap();
    fs::write(tree.join("closed/x"), "x").unwrap();
    symlink(&out, tree.join("closed/out")).unwrap();
    fs::set_permissions(tree.join("closed"), fs::Permissions::from_mode(0o000)).unwrap();
    // The whole tree swapped for a link out, and meta renamed.
    fs::rename(&tree, dir.join("tree-moved")).unwrap();
    symlink(&out, &tree).unwrap();
    fs::rename(dir.join("meta"), dir.join("meta-moved")).unwrap();

    assert!(all(|| receipt.remove(&f.root, Step::DEFAULT)).unwrap() >= 1);
    assert!(!dir.exists());
    intact(&out);
    assert_eq!(
        fs::read_dir(&out).unwrap().count(),
        2,
        "nothing added or removed outside"
    );
    // Gone is done, and stays done.
    assert_eq!(receipt.remove(&f.root, Step::DEFAULT), Ok(Progress::Done));
}

#[tokio::test]
async fn only_the_recorded_directory_and_lock_are_removed() {
    for case in [
        "swapped dir",
        "symlinked dir",
        "open mode",
        "new lock",
        "new generation",
        "lease",
    ] {
        let f = Repo::new();
        let receipt = f.create().await.unwrap();
        let dir = f.dir();
        let aside = f.root.join("aside");
        let _lease;
        let expected = match case {
            "swapped dir" | "symlinked dir" => {
                fs::rename(&dir, &aside).unwrap();
                if case == "swapped dir" {
                    fs::create_dir(&dir).unwrap();
                    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
                    // The same lock file, moved: only the directory differs.
                    fs::rename(aside.join("lock"), dir.join("lock")).unwrap();
                } else {
                    symlink(&aside, &dir).unwrap();
                }
                Error::Directory
            }
            "open mode" => {
                fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
                Error::Directory
            }
            "new lock" => {
                let bytes = fs::read(dir.join("lock")).unwrap();
                fs::remove_file(dir.join("lock")).unwrap();
                fs::OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .mode(0o600)
                    .open(dir.join("lock"))
                    .unwrap()
                    .write_all(&bytes)
                    .unwrap();
                Error::Directory
            }
            "new generation" => {
                let mut lock = fs::OpenOptions::new()
                    .write(true)
                    .open(dir.join("lock"))
                    .unwrap();
                lock.write_all(&[7; 32]).unwrap();
                Error::Directory
            }
            _ => {
                _lease = f.lease(&receipt).unwrap();
                Error::Busy
            }
        };
        // Only an expected Busy is read once: any other may meet a fork's
        // passing hold on the lock first.
        let got = if expected == Error::Busy {
            receipt.remove(&f.root, Step::DEFAULT)
        } else {
            settled(|| receipt.remove(&f.root, Step::DEFAULT))
        };
        assert_eq!(got, Err(expected), "{case}");
        assert!(dir.symlink_metadata().is_ok(), "{case}");
        assert!(dir.join("lock").exists(), "{case}");
        if aside.exists() {
            assert!(aside.join("tree/plain").exists(), "{case}");
        } else {
            assert!(dir.join("tree/plain").exists(), "{case}");
        }
    }
}

#[tokio::test]
async fn removal_is_bounded_and_a_crash_between_steps_resumes() {
    let f = Repo::new();
    let receipt = f.create().await.unwrap();
    let dir = f.dir();
    let mut deep = dir.join("tree/deep");
    for _ in 0..300 {
        fs::create_dir(&deep).unwrap();
        deep.push("d");
    }
    fs::create_dir(dir.join("tree/many")).unwrap();
    for i in 0..5000 {
        fs::write(dir.join(format!("tree/many/{i}")), "").unwrap();
    }
    // No time left: nothing happens, and the next step still proceeds.
    let none = Step {
        unlinks: usize::MAX,
        time: Duration::ZERO,
    };
    assert_eq!(
        settled(|| receipt.remove(&f.root, none)),
        Ok(Progress::More)
    );
    let small = Step {
        unlinks: 500,
        time: Duration::from_secs(60),
    };
    let mut steps = 0;
    let mut spilled = false;
    // Each step is a fresh call, as after a crash: nothing carries over.
    while settled(|| receipt.remove(&f.root, small)).unwrap() == Progress::More {
        steps += 1;
        spilled |= fs::read_dir(&dir)
            .map(|d| {
                d.flatten()
                    .any(|e| e.file_name().to_string_lossy().starts_with("spill-"))
            })
            .unwrap_or(false);
    }
    assert!(steps >= 10, "{steps} steps for over 5,300 entries");
    assert!(
        spilled,
        "a deep chain moves up instead of holding descriptors"
    );
    assert!(!dir.exists());
}

#[tokio::test]
async fn a_crash_after_the_lock_went_finishes_only_an_empty_directory() {
    for leftover in [false, true] {
        let f = Repo::new();
        let receipt = f.create().await.unwrap();
        let dir = f.dir();
        for name in ["tree", "meta"] {
            fs::remove_dir_all(dir.join(name)).unwrap();
        }
        fs::remove_file(dir.join("lock")).unwrap();
        if leftover {
            fs::write(dir.join("x"), "").unwrap();
            assert_eq!(
                receipt.remove(&f.root, Step::DEFAULT),
                Err(Error::Directory)
            );
            assert!(dir.join("x").exists());
        } else {
            assert_eq!(receipt.remove(&f.root, Step::DEFAULT), Ok(Progress::Done));
            assert!(!dir.exists());
        }
    }
}

#[tokio::test]
async fn a_creating_owner_removes_a_partial_preparation() {
    let f = Repo::new();
    let (owner, made) = create(&f, &f.source, f.binding(), true).await;
    let receipt = made.unwrap();
    // As if copying stopped half way: the receipt was never written.
    drop(receipt);
    fs::create_dir(f.dir().join("scratch")).unwrap();
    fs::remove_dir_all(f.dir().join("meta/objects")).unwrap();
    assert!(all(|| owner.remove(&f.root, Step::DEFAULT)).is_ok());
    assert!(!f.dir().exists());
}

#[tokio::test]
async fn an_unowned_claim_has_only_our_lock_removed() {
    for case in ["only lock", "extra", "held", "absent"] {
        let f = Repo::new();
        let (_, made) = create(&f, &f.source, f.binding(), false).await;
        assert_eq!(made.err(), Some(Error::Binding));
        let dir = f.dir();
        let session = &f.source.current.session;
        let held;
        let expected = match case {
            "extra" => {
                fs::write(dir.join("x"), "").unwrap();
                Err(Error::Directory)
            }
            "held" => {
                held = fs::File::open(dir.join("lock")).unwrap();
                held.try_lock().unwrap();
                Err(Error::Busy)
            }
            "absent" => {
                fs::remove_dir_all(&dir).unwrap();
                Ok(Progress::Done)
            }
            _ => Ok(Progress::Done),
        };
        assert_eq!(remove_unowned(&f.root, session), expected, "{case}");
        assert_eq!(dir.exists(), expected.is_err(), "{case}");
        assert_eq!(dir.join("lock").exists(), expected.is_err(), "{case}");
    }
}

#[tokio::test]
async fn an_unrecorded_commit_store_is_discarded_under_the_lock() {
    let f = Repo::new();
    let receipt = f.create().await.unwrap();
    let store = f.dir().join("commit");
    assert_eq!(receipt.discard_store(&f.root), Ok(false));
    fs::create_dir_all(store.join("objects/ab")).unwrap();
    fs::set_permissions(&store, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(store.join("objects/ab/cdef"), "half").unwrap();
    {
        let _lease = f.lease(&receipt).unwrap();
        assert_eq!(receipt.discard_store(&f.root), Err(Error::Busy));
    }
    assert_eq!(receipt.discard_store(&f.root), Ok(true));
    assert!(!store.exists());
    receipt
        .recover(&f.root, &f.source, f.binding())
        .map(drop)
        .unwrap();

    let out = outside(&f);
    symlink(&out, &store).unwrap();
    assert_eq!(receipt.discard_store(&f.root), Err(Error::Directory));
    intact(&out);
    fs::remove_file(&store).unwrap();
    fs::create_dir(&store).unwrap();
    fs::set_permissions(&store, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(receipt.discard_store(&f.root), Err(Error::Directory));
    assert!(store.exists());
}

#[tokio::test]
async fn only_coder_names_are_listed_and_nothing_is_opened() {
    let f = Repo::new();
    f.create().await.unwrap();
    let (s, b) = other(&f, 1);
    let (_, made) = create(&f, &s, &b, false).await;
    assert!(made.is_err());
    fs::create_dir(f.root.join("review-x")).unwrap();
    fs::write(f.root.join("coder-junk"), "").unwrap();
    let mut names = listed(&f.root, 10).unwrap();
    names.sort();
    let mut expected = vec![
        f.source.current.session.to_string(),
        s.current.session.to_string(),
        "junk".to_owned(),
    ];
    expected.sort();
    assert_eq!(names, expected);
    assert_eq!(listed(&f.root, 2), Err(Error::Limit));
}

fn count(dir: &Path) -> usize {
    fs::read_dir(dir).map_or(0, |d| {
        d.flatten()
            .map(|e| {
                1 + if e.file_type().unwrap().is_dir() {
                    count(&e.path())
                } else {
                    0
                }
            })
            .sum()
    })
}

#[tokio::test]
async fn each_step_removes_no_more_than_its_budget() {
    let f = Repo::new();
    let receipt = f.create().await.unwrap();
    let dir = f.dir();
    // Empty directories: removing them is what spends the budget here.
    let mut chain = dir.join("tree/chain");
    for _ in 0..60 {
        fs::create_dir(&chain).unwrap();
        chain.push("c");
    }
    let one = Step {
        unlinks: 1,
        time: Duration::from_secs(60),
    };
    let mut before = count(&dir);
    while settled(|| receipt.remove(&f.root, one)).unwrap() == Progress::More {
        let now = count(&dir);
        assert!(before - now <= 1, "{before} to {now}");
        before = now;
    }
    assert!(!dir.exists());
}
