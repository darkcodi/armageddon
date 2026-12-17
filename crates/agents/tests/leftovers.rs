//! Removing what Claude Code kept of an admitted run: only the run's own
//! names, never through a link, in bounded steps that a crash can cut.
#![allow(clippy::unwrap_used, clippy::panic)]

#[path = "support/leftovers.rs"]
mod planted;

use std::{
    ffi::OsStr,
    fs,
    os::unix::fs::{PermissionsExt as _, symlink},
    path::{Path, PathBuf},
    time::Duration,
};

use armageddon_agents::{
    SessionId,
    claude::leftovers::{Error, Run, SLUG_MAX, config_dir, make_tmp, remove, slug},
    git::coder::{Progress, Step},
};
use planted::{Planted, plant};

struct World {
    _dir: tempfile::TempDir,
    root: PathBuf,
    config: PathBuf,
    data: PathBuf,
}

impl World {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let data = root.join("data");
        fs::create_dir_all(data.join("worktrees")).unwrap();
        Self {
            config: root.join("config"),
            root,
            data,
            _dir: dir,
        }
    }

    fn run(&self, n: usize) -> Run {
        let session = SessionId::random();
        Run {
            cwd: self.data.join(format!("worktrees/review-s{n}/tree")),
            tmp: self.data.join("claude-tmp").join(session.as_str()),
            session,
        }
    }

    fn plant(&self, n: usize) -> Planted {
        plant(&self.config, &self.run(n))
    }

    fn remove(&self, run: &Run) -> Result<Progress, Error> {
        remove(Some(&self.config), run, Step::DEFAULT)
    }

    /// A file outside every folder of ours, for links to point at.
    fn canary(&self) -> PathBuf {
        let outside = self.root.join("outside");
        fs::create_dir_all(outside.join("dir")).unwrap();
        fs::write(outside.join("canary"), "keep").unwrap();
        fs::write(outside.join("dir/canary"), "keep").unwrap();
        outside
    }

    fn canaries_intact(&self) -> bool {
        let outside = self.root.join("outside");
        fs::read_to_string(outside.join("canary")).ok().as_deref() == Some("keep")
            && fs::read_to_string(outside.join("dir/canary"))
                .ok()
                .as_deref()
                == Some("keep")
    }
}

fn none() -> Vec<&'static str> {
    Vec::new()
}

#[test]
fn every_part_goes_with_its_emptied_folder_and_nothing_beside_it() {
    let w = World::new();
    let ours = w.plant(1);
    let theirs = w.plant(2);
    assert_eq!(ours.left().len(), 5);
    assert_eq!(w.remove(&ours.run), Ok(Progress::Done));
    assert_eq!(ours.left(), none());
    assert_eq!(theirs.left().len(), 5, "another run's parts stay");
    // The containers are the person's (and claude-tmp the daemon's).
    assert!(w.config.join("projects").is_dir() && w.config.join("session-env").is_dir());
    assert!(w.data.join("claude-tmp").is_dir());
}

#[test]
fn a_read_only_run_left_less_and_still_ends_done() {
    let w = World::new();
    let p = w.plant(1);
    fs::remove_dir(w.config.join("session-env").join(p.run.session.as_str())).unwrap();
    fs::remove_dir_all(p.folder.join(p.run.session.as_str())).unwrap();
    assert_eq!(w.remove(&p.run), Ok(Progress::Done));
    assert_eq!(p.left(), none());
}

#[test]
fn already_gone_is_done_at_every_level() {
    let w = World::new();
    let run = w.run(1);
    // No config folder, no tmp root.
    assert_eq!(w.remove(&run), Ok(Progress::Done));
    assert_eq!(remove(None, &run, Step::DEFAULT), Ok(Progress::Done));
    // Folders there, nothing of the run in them.
    fs::create_dir_all(w.config.join("projects")).unwrap();
    fs::create_dir_all(w.config.join("session-env")).unwrap();
    make_tmp(&run.tmp).unwrap();
    fs::remove_dir(&run.tmp).unwrap();
    assert_eq!(w.remove(&run), Ok(Progress::Done));
    // A second removal of a removed run.
    let p = w.plant(2);
    assert_eq!(w.remove(&p.run), Ok(Progress::Done));
    assert_eq!(w.remove(&p.run), Ok(Progress::Done));
}

#[test]
fn anything_else_in_the_folder_keeps_it_and_the_run_is_done() {
    let w = World::new();
    let p = w.plant(1);
    let other = SessionId::random();
    fs::write(p.folder.join(format!("{other}.jsonl")), "theirs").unwrap();
    fs::create_dir_all(p.folder.join("memory")).unwrap();
    fs::write(p.folder.join("memory/MEMORY.md"), "theirs").unwrap();
    assert_eq!(w.remove(&p.run), Ok(Progress::Done));
    assert_eq!(p.left(), vec!["folder"]);
    assert_eq!(
        fs::read_to_string(p.folder.join(format!("{other}.jsonl"))).unwrap(),
        "theirs"
    );
    assert!(p.folder.join("memory/MEMORY.md").is_file());
}

#[test]
fn links_at_the_runs_names_lose_only_their_names() {
    let w = World::new();
    let outside = w.canary();
    let p = w.plant(1);
    let id = p.run.session.as_str();
    // The transcript and its folder, and a link inside the folder.
    fs::remove_file(p.folder.join(format!("{id}.jsonl"))).unwrap();
    symlink(outside.join("canary"), p.folder.join(format!("{id}.jsonl"))).unwrap();
    symlink(
        outside.join("canary"),
        p.folder.join(id).join("tool-results/link"),
    )
    .unwrap();
    symlink(outside.join("dir"), p.folder.join(id).join("subagents/dir")).unwrap();
    assert_eq!(w.remove(&p.run), Ok(Progress::Done));
    assert_eq!(p.left(), none());
    assert!(w.canaries_intact());

    let q = w.plant(2);
    let id = q.run.session.as_str();
    fs::remove_dir_all(q.folder.join(id)).unwrap();
    symlink(outside.join("dir"), q.folder.join(id)).unwrap();
    assert_eq!(w.remove(&q.run), Ok(Progress::Done));
    assert_eq!(q.left(), none());
    assert!(w.canaries_intact());
}

#[test]
fn a_link_where_a_folder_of_ours_must_be_is_refused_and_nothing_goes_through_it() {
    let w = World::new();
    let outside = w.canary();
    let ids = |n| {
        let p = w.plant(n);
        let id = p.run.session.as_str().to_owned();
        (p, id)
    };

    // The slug folder: its contents moved outside, a link left in its place.
    let (p, id) = ids(1);
    let moved = outside.join("slug");
    fs::rename(&p.folder, &moved).unwrap();
    symlink(&moved, &p.folder).unwrap();
    assert_eq!(w.remove(&p.run), Err(Error::Changed));
    assert!(moved.join(format!("{id}.jsonl")).is_file() && moved.join(&id).is_dir());

    // session-env/<id>.
    let (q, id) = ids(2);
    let env = w.config.join("session-env").join(&id);
    fs::remove_dir(&env).unwrap();
    symlink(outside.join("dir"), &env).unwrap();
    assert_eq!(w.remove(&q.run), Err(Error::Changed));
    assert!(q.left().contains(&"transcript"), "nothing else went");

    // The run's tmp folder, and the tmp root.
    let (r, _) = ids(3);
    fs::remove_dir_all(&r.run.tmp).unwrap();
    symlink(outside.join("dir"), &r.run.tmp).unwrap();
    assert_eq!(w.remove(&r.run), Err(Error::Changed));
    let tmp = w.data.join("claude-tmp");
    let parked = w.root.join("parked-tmp");
    fs::rename(&tmp, &parked).unwrap();
    symlink(&parked, &tmp).unwrap();
    assert_eq!(w.remove(&r.run), Err(Error::Changed));
    assert!(w.canaries_intact());
}

#[test]
fn a_tmp_root_anyone_else_can_open_is_refused() {
    let w = World::new();
    let p = w.plant(1);
    let tmp = w.data.join("claude-tmp");
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(w.remove(&p.run), Err(Error::Changed));
    assert_eq!(p.left().len(), 5);
    assert!(make_tmp(&w.data.join("claude-tmp/next")).is_err());
}

#[test]
fn a_fifo_or_socket_name_is_removed_without_being_opened() {
    let w = World::new();
    let p = w.plant(1);
    let id = p.run.session.as_str();
    let fifo = |at: &Path| {
        let c = std::ffi::CString::new(at.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: a valid C string and mode.
        #[allow(unsafe_code)]
        let rc = unsafe { libc::mkfifo(c.as_ptr(), 0o600) };
        assert_eq!(rc, 0);
    };
    fs::remove_file(p.folder.join(format!("{id}.jsonl"))).unwrap();
    fifo(&p.folder.join(format!("{id}.jsonl")));
    fifo(&p.folder.join(id).join("tool-results/pipe"));
    fifo(&p.run.tmp.join("pipe"));
    assert_eq!(w.remove(&p.run), Ok(Progress::Done));
    assert_eq!(p.left(), none());
}

#[test]
fn a_removal_cut_short_anywhere_is_finished_by_the_next() {
    let w = World::new();
    let p = w.plant(1);
    for i in 0..40 {
        fs::write(
            p.folder
                .join(p.run.session.as_str())
                .join(format!("tool-results/{i}")),
            "",
        )
        .unwrap();
        fs::write(p.run.tmp.join(format!("t{i}")), "").unwrap();
    }
    let step = Step {
        unlinks: 7,
        time: Duration::from_secs(60),
    };
    let mut steps = 0;
    while remove(Some(&w.config), &p.run, step).unwrap() == Progress::More {
        steps += 1;
        assert!(p.left().contains(&"transcript"), "the transcript goes last");
        assert!(steps < 100);
    }
    assert!(steps > 5);
    assert_eq!(p.left(), none());

    // Each state a crash can leave between parts.
    let q = w.plant(2);
    let id = q.run.session.as_str();
    fs::remove_dir_all(&q.run.tmp).unwrap();
    fs::remove_dir_all(q.folder.join(id)).unwrap();
    assert_eq!(w.remove(&q.run), Ok(Progress::Done));
    assert_eq!(q.left(), none());
    let r = w.plant(3);
    let id = r.run.session.as_str();
    fs::remove_dir_all(&r.run.tmp).unwrap();
    fs::remove_dir(w.config.join("session-env").join(id)).unwrap();
    fs::remove_dir_all(r.folder.join(id)).unwrap();
    fs::remove_file(r.folder.join(format!("{id}.jsonl"))).unwrap();
    assert_eq!(r.left(), vec!["folder"]);
    assert_eq!(w.remove(&r.run), Ok(Progress::Done));
    assert_eq!(r.left(), none());
}

#[test]
fn a_long_slug_finds_its_folder_by_the_runs_transcript_only() {
    let w = World::new();
    let deep = w.data.join(format!("worktrees/{}", "d".repeat(220)));
    let run = |cwd: PathBuf| {
        let session = SessionId::random();
        Run {
            cwd,
            tmp: w.data.join("claude-tmp").join(session.as_str()),
            session,
        }
    };
    let ours = run(deep.join("review-a/tree"));
    let theirs = run(deep.join("review-b/tree"));
    let s = slug(&ours.cwd);
    assert!(s.len() > SLUG_MAX);
    let head = s.get(..SLUG_MAX).unwrap();
    let projects = w.config.join("projects");
    let mine = projects.join(format!("{head}-kb72k"));
    let other = projects.join(format!("{head}-703wlk"));
    for (dir, r) in [(&mine, &ours), (&other, &theirs)] {
        fs::create_dir_all(dir.join(r.session.as_str()).join("tool-results")).unwrap();
        fs::write(dir.join(format!("{}.jsonl", r.session)), "{}").unwrap();
    }
    assert_eq!(w.remove(&ours), Ok(Progress::Done));
    assert!(!mine.exists());
    assert!(other.join(format!("{}.jsonl", theirs.session)).is_file());

    // Two folders holding the run's transcript: a guess is never made.
    let twice = run(deep.join("review-c/tree"));
    for name in ["-aaa", "-bbb"] {
        let dir = projects.join(format!("{head}{name}"));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(format!("{}.jsonl", twice.session)), "{}").unwrap();
    }
    assert_eq!(w.remove(&twice), Err(Error::Changed));
}

#[test]
fn the_run_tmp_folder_is_made_private_and_used_again() {
    let w = World::new();
    let tmp = w.data.join("claude-tmp/run");
    make_tmp(&tmp).unwrap();
    for dir in [&tmp, &w.data.join("claude-tmp")] {
        let m = fs::symlink_metadata(dir).unwrap();
        assert!(m.is_dir());
        assert_eq!(m.permissions().mode() & 0o777, 0o700);
    }
    make_tmp(&tmp).unwrap();
    assert!(make_tmp(Path::new("relative/claude-tmp/run")).is_err());
    let link = w.data.join("claude-tmp/link");
    symlink(w.canary().join("dir"), &link).unwrap();
    assert!(make_tmp(&link).is_err());
}

#[test]
fn the_config_folder_is_claude_codes_own_rule() {
    let env = |pairs: &[(&'static str, &'static str)]| -> Vec<(&'static OsStr, &'static OsStr)> {
        pairs
            .iter()
            .map(|(k, v)| (OsStr::new(*k), OsStr::new(*v)))
            .collect()
    };
    let at = |pairs| config_dir(env(pairs));
    assert_eq!(
        at(&[("HOME", "/h"), ("CLAUDE_CONFIG_DIR", "/c")]),
        Some("/c".into())
    );
    assert_eq!(at(&[("HOME", "/h")]), Some("/h/.claude".into()));
    assert_eq!(
        at(&[("HOME", "/h"), ("CLAUDE_CONFIG_DIR", "")]),
        Some("/h/.claude".into())
    );
    assert_eq!(at(&[("CLAUDE_CONFIG_DIR", "rel")]), None);
    assert_eq!(at(&[]), None);
}
