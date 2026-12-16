//! Leaving nothing behind: the transcripts of the probe's own sessions, by their ids, and the
//! memory files it seeded. Nothing else in `<claude home>/projects` is touched.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Claude Code's folder for a cwd's transcripts: the canonical path with every character
/// that isn't a letter or a digit turned into `-` (S3).
pub fn slug(cwd: &Path) -> String {
    let p = fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_owned());
    p.to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// A session the probe made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Made {
    pub id: String,
    /// The slug, computed while the cwd still existed.
    pub slug: String,
    /// It started (an `init` came): its transcript must be where the slug rule says.
    pub started: bool,
}

/// What cleanup did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanupReport {
    pub transcripts_removed: usize,
    pub files_removed: usize,
    /// Transcripts that weren't at the path computed for them, and anything that couldn't be
    /// removed. Empty means clean.
    pub problems: Vec<String>,
    /// Slug folders still there afterwards (each had something that isn't the probe's).
    pub slug_folders_left: Vec<String>,
}

impl CleanupReport {
    pub fn ok(&self) -> bool {
        self.problems.is_empty()
    }
}

fn remove_dir_if_empty(dir: &Path) -> io::Result<bool> {
    match fs::read_dir(dir) {
        Ok(mut d) => {
            if d.next().is_none() {
                fs::remove_dir(dir)?;
                Ok(true)
            } else {
                Ok(false)
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(e) => Err(e),
    }
}

/// Removes each made session's `<id>.jsonl` (and `<id>/`, if Claude Code made one), and
/// each of `seeded`'s files with its folders up to `projects` that are left empty, then each
/// slug folder that is left empty.
pub fn clean(projects: &Path, made: &[Made], seeded: &[PathBuf]) -> CleanupReport {
    let mut r = CleanupReport::default();
    for m in made {
        let dir = projects.join(&m.slug);
        let file = dir.join(format!("{}.jsonl", m.id));
        if file.is_file() {
            match fs::remove_file(&file) {
                Ok(()) => r.transcripts_removed += 1,
                Err(e) => r.problems.push(format!("{}: {e}", file.display())),
            }
        } else if m.started {
            r.problems.push(format!(
                "no transcript at {}: Claude Code's slug rule may have changed",
                file.display()
            ));
        }
        let side = dir.join(&m.id);
        if side.is_dir()
            && let Err(e) = fs::remove_dir_all(&side)
        {
            r.problems.push(format!("{}: {e}", side.display()));
        }
    }
    for f in seeded {
        match fs::remove_file(f) {
            Ok(()) => r.files_removed += 1,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => r.problems.push(format!("{}: {e}", f.display())),
        }
        let mut dir = f.parent();
        while let Some(d) = dir.filter(|d| d.starts_with(projects) && *d != projects) {
            match remove_dir_if_empty(d) {
                Ok(true) => dir = d.parent(),
                Ok(false) => break,
                Err(e) => {
                    r.problems.push(format!("{}: {e}", d.display()));
                    break;
                }
            }
        }
    }
    let mut slugs: Vec<&String> = made.iter().map(|m| &m.slug).collect();
    slugs.sort();
    slugs.dedup();
    for s in slugs {
        let dir = projects.join(s);
        match remove_dir_if_empty(&dir) {
            Ok(true) => {}
            Ok(false) => r.slug_folders_left.push(dir.display().to_string()),
            Err(e) => r.problems.push(format!("{}: {e}", dir.display())),
        }
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slug_is_the_canonical_path_with_dashes() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path().join("a b.c");
        fs::create_dir(&d).unwrap();
        let canon = fs::canonicalize(&d).unwrap();
        let want: String = canon
            .to_string_lossy()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        assert_eq!(slug(&d), want);
        assert!(slug(&d).ends_with("-a-b-c"));
    }

    #[test]
    fn removes_only_what_it_made_and_says_when_one_is_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path();
        fs::create_dir_all(p.join("s1/id1")).unwrap();
        fs::write(p.join("s1/id1.jsonl"), "").unwrap();
        fs::write(p.join("s1/other.jsonl"), "keep").unwrap();
        fs::create_dir_all(p.join("s2")).unwrap();
        fs::write(p.join("s2/id2.jsonl"), "").unwrap();
        let r = clean(
            p,
            &[
                Made {
                    id: "id1".into(),
                    slug: "s1".into(),
                    started: true,
                },
                Made {
                    id: "id2".into(),
                    slug: "s2".into(),
                    started: true,
                },
                Made {
                    id: "id3".into(),
                    slug: "s2".into(),
                    started: true,
                },
                // Never started, and wrote nothing: not a problem.
                Made {
                    id: "id4".into(),
                    slug: "s2".into(),
                    started: false,
                },
            ],
            &[],
        );
        assert_eq!(r.transcripts_removed, 2);
        assert_eq!(r.problems.len(), 1, "{r:?}");
        assert!(r.problems[0].contains("id3.jsonl"));
        assert_eq!(
            fs::read_to_string(p.join("s1/other.jsonl")).unwrap(),
            "keep"
        );
        assert!(!p.join("s1/id1").exists());
        assert!(!p.join("s2").exists());
        assert_eq!(r.slug_folders_left, [p.join("s1").display().to_string()]);
    }

    #[test]
    fn a_seeded_file_goes_with_its_empty_folders_and_nothing_above() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("projects");
        fs::create_dir_all(p.join("s/memory")).unwrap();
        fs::write(p.join("s/memory/MEMORY.md"), "").unwrap();
        fs::create_dir_all(p.join("t/memory")).unwrap();
        fs::write(p.join("t/memory/MEMORY.md"), "").unwrap();
        fs::write(p.join("t/memory/theirs.md"), "keep").unwrap();
        let r = clean(
            &p,
            &[],
            &[p.join("s/memory/MEMORY.md"), p.join("t/memory/MEMORY.md")],
        );
        assert!(r.ok(), "{r:?}");
        assert_eq!(r.files_removed, 2);
        assert!(!p.join("s").exists());
        assert!(p.is_dir(), "projects itself stays");
        assert_eq!(
            fs::read_to_string(p.join("t/memory/theirs.md")).unwrap(),
            "keep"
        );
    }
}
