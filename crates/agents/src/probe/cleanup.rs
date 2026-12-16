//! Leaving nothing behind: the transcripts of the probe's own sessions, by their ids, and the
//! memory files it seeded. Nothing else in `<claude home>/projects` is touched, and the
//! names of the folders there (the person's other projects) are read only to match them:
//! none is recorded or shown but the folder a transcript was found in.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The longest slug Claude Code uses whole as a folder name (measured, 2.1.348).
pub const SLUG_MAX: usize = 200;
/// The most characters of `[0-9a-z]` after a shortened slug's `-`: a 32-bit hash in base36,
/// not padded, so 1 to 6 (seen: `kb72k` and `703wlk`).
const SUFFIX_MAX: usize = 6;

/// The cwd's slug: the canonical path with every character that isn't a letter or a digit
/// turned into `-` (S3). Claude Code's folder for the cwd's transcripts is named by it (see
/// [`named_by`]).
pub fn slug(cwd: &Path) -> String {
    let p = fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_owned());
    p.to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// Whether a folder of `<claude home>/projects` is named by `slug`, as Claude Code names
/// them: the slug itself, up to [`SLUG_MAX`] characters; past that, its first
/// [`SLUG_MAX`], `-`, and 1 to 6 of `[0-9a-z]` (a hash of the path, which isn't computed
/// here).
pub fn named_by(name: &str, slug: &str) -> bool {
    if slug.len() <= SLUG_MAX {
        return name == slug;
    }
    let Some(rest) = slug
        .get(..SLUG_MAX)
        .and_then(|head| name.strip_prefix(head))
    else {
        return false;
    };
    rest.strip_prefix('-').is_some_and(|suffix| {
        (1..=SUFFIX_MAX).contains(&suffix.len())
            && suffix
                .bytes()
                .all(|b| b.is_ascii_digit() || b.is_ascii_lowercase())
    })
}

/// Whether `p` is a regular file or folder itself, not a link to one.
fn real(p: &Path, dir: bool) -> bool {
    fs::symlink_metadata(p).is_ok_and(|m| if dir { m.is_dir() } else { m.is_file() })
}

/// The folder holding session `id`'s transcript, among the direct children of `projects`
/// that `slug` names: none, or the one that holds `<id>.jsonl`. Links are not followed, and
/// two folders holding it is an error, never a guess.
pub fn transcript(projects: &Path, slug: &str, id: &str) -> Result<Option<PathBuf>, String> {
    let file = format!("{id}.jsonl");
    let entries = match fs::read_dir(projects) {
        Ok(d) => d,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", projects.display())),
    };
    let mut holding: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter(|e| e.file_name().to_str().is_some_and(|n| named_by(n, slug)))
        .map(|e| e.path())
        .filter(|d| real(&d.join(&file), false))
        .collect();
    holding.sort();
    match holding.len() {
        0 => Ok(None),
        1 => Ok(holding.pop()),
        n => Err(format!(
            "{file} is in {n} folders the slug rule names: {}",
            holding
                .iter()
                .map(|d| d.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// Whether `projects` has any folder `slug` names.
pub fn any_named_by(projects: &Path, slug: &str) -> bool {
    fs::read_dir(projects).is_ok_and(|d| {
        d.filter_map(Result::ok).any(|e| {
            e.file_type().is_ok_and(|t| t.is_dir())
                && e.file_name().to_str().is_some_and(|n| named_by(n, slug))
        })
    })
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
    /// The folders the transcripts were found in, by the slug rule.
    #[serde(default)]
    pub transcript_folders: Vec<String>,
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

/// The problem for a started session whose transcript isn't in any folder the slug rule
/// names: it says where the rule looked.
fn no_transcript(projects: &Path, m: &Made) -> String {
    let rule = if m.slug.len() <= SLUG_MAX {
        projects.join(&m.slug).display().to_string()
    } else {
        format!(
            "{}-<1 to 6 of 0-9a-z>",
            projects
                .join(m.slug.get(..SLUG_MAX).unwrap_or(&m.slug))
                .display()
        )
    };
    format!(
        "no transcript {}.jsonl in a folder the slug rule names ({rule}): Claude Code's slug \
         rule may have changed",
        m.id
    )
}

/// Removes each made session's `<id>.jsonl` (and `<id>/`, if Claude Code made one), found
/// by the slug rule ([`transcript`]), and each of `seeded`'s files with its folders up to
/// `projects` that are left empty. Then the folders the transcripts were found in, and a
/// short slug's own folder, are removed when left empty.
pub fn clean(projects: &Path, made: &[Made], seeded: &[PathBuf]) -> CleanupReport {
    let mut r = CleanupReport::default();
    let mut found: Vec<PathBuf> = Vec::new();
    for m in made {
        let dir = match transcript(projects, &m.slug, &m.id) {
            Ok(Some(dir)) => dir,
            Ok(None) => {
                if m.started {
                    r.problems.push(no_transcript(projects, m));
                }
                continue;
            }
            Err(e) => {
                r.problems.push(e);
                continue;
            }
        };
        let file = dir.join(format!("{}.jsonl", m.id));
        match fs::remove_file(&file) {
            Ok(()) => r.transcripts_removed += 1,
            Err(e) => r.problems.push(format!("{}: {e}", file.display())),
        }
        let side = dir.join(&m.id);
        if real(&side, true)
            && let Err(e) = fs::remove_dir_all(&side)
        {
            r.problems.push(format!("{}: {e}", side.display()));
        }
        if !found.contains(&dir) {
            found.push(dir);
        }
    }
    r.transcript_folders = found.iter().map(|d| d.display().to_string()).collect();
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
    // The folders a transcript was found in; a short slug's folder too, which Claude Code
    // can make without writing a transcript in it.
    let mut dirs = found;
    for m in made.iter().filter(|m| m.slug.len() <= SLUG_MAX) {
        let d = projects.join(&m.slug);
        if real(&d, true) && !dirs.contains(&d) {
            dirs.push(d);
        }
    }
    dirs.sort();
    for dir in dirs {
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

    /// A slug of `n` characters.
    fn slug_of(n: usize) -> String {
        let mut s = "-home-x-".to_owned();
        while s.len() < n {
            s.push('d');
        }
        s
    }

    #[test]
    fn the_rule_takes_a_short_slug_whole_and_a_long_one_cut_with_a_suffix() {
        let at = slug_of(SLUG_MAX);
        assert!(named_by(&at, &at));
        assert!(!named_by(&format!("{at}-abc123"), &at));
        let over = slug_of(SLUG_MAX + 1);
        let head = over.get(..SLUG_MAX).unwrap();
        assert!(
            !named_by(&over, &over),
            "a slug over 200 is never used whole"
        );
        assert!(named_by(&format!("{head}-abc123"), &over));
        assert!(named_by(&format!("{head}-0z9y8x"), &over));
        // Not padded: shorter suffixes too, as Claude Code gave one (kb72k).
        assert!(named_by(&format!("{head}-kb72k"), &over));
        assert!(named_by(&format!("{head}-7"), &over));
        for bad in [
            format!("{head}-abc1234"),
            format!("{head}-"),
            format!("{head}-ABC123"),
            format!("{head}abc123"),
            format!("{head}_abc123"),
            format!("{head}-abc12-"),
            format!("{}-abc123", over.get(..SLUG_MAX - 1).unwrap()),
        ] {
            assert!(!named_by(&bad, &over), "{bad}");
        }
    }

    /// A projects folder with a 250-character slug's transcript in `<first 200>-abc123`,
    /// and decoys of the person's.
    struct Projects {
        _tmp: tempfile::TempDir,
        root: PathBuf,
        slug: String,
        decoys: Vec<String>,
    }

    const ID: &str = "6b7b1d2e-3c4d-4e5f-8a9b-0c1d2e3f4a5b";

    fn projects() -> Projects {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("projects");
        let slug = slug_of(250);
        let head = slug.get(..SLUG_MAX).unwrap();
        let ours = root.join(format!("{head}-abc123"));
        fs::create_dir_all(&ours).unwrap();
        fs::write(ours.join(format!("{ID}.jsonl")), "{}").unwrap();
        // The same first 200 with no file; a 7-character suffix; uppercase: each holding
        // a file of the same id, so only the rule keeps them out.
        let decoys = vec![
            format!("{head}-zzz999"),
            format!("{head}-abc1234"),
            format!("{head}-ABC123"),
        ];
        for (i, d) in decoys.iter().enumerate() {
            fs::create_dir_all(root.join(d)).unwrap();
            if i > 0 {
                fs::write(root.join(d).join(format!("{ID}.jsonl")), "theirs").unwrap();
            }
        }
        Projects {
            _tmp: tmp,
            root,
            slug,
            decoys,
        }
    }

    #[test]
    fn a_long_slugs_transcript_is_found_in_its_cut_folder_and_only_there() {
        let p = projects();
        let head = p.slug.get(..SLUG_MAX).unwrap();
        assert_eq!(
            transcript(&p.root, &p.slug, ID).unwrap(),
            Some(p.root.join(format!("{head}-abc123")))
        );
        assert_eq!(transcript(&p.root, &p.slug, "other").unwrap(), None);
        // A link the rule names is not followed.
        let elsewhere = p.root.parent().unwrap().join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        fs::write(elsewhere.join(format!("{ID}.jsonl")), "x").unwrap();
        std::os::unix::fs::symlink(&elsewhere, p.root.join(format!("{head}-lnk000"))).unwrap();
        assert!(transcript(&p.root, &p.slug, ID).unwrap().is_some());
        // So is a transcript that is a link.
        let linked = p.root.join(format!("{head}-lnkf00"));
        fs::create_dir_all(&linked).unwrap();
        std::os::unix::fs::symlink(
            elsewhere.join(format!("{ID}.jsonl")),
            linked.join(format!("{ID}.jsonl")),
        )
        .unwrap();
        assert_eq!(
            transcript(&p.root, &p.slug, ID).unwrap(),
            Some(p.root.join(format!("{head}-abc123")))
        );
        // Two folders holding it: an error, naming both, never a guess.
        let second = p.root.join(format!("{head}-def456"));
        fs::create_dir_all(&second).unwrap();
        fs::write(second.join(format!("{ID}.jsonl")), "{}").unwrap();
        let e = transcript(&p.root, &p.slug, ID).unwrap_err();
        assert!(e.contains("in 2 folders"), "{e}");
        assert!(e.contains("-abc123") && e.contains("-def456"), "{e}");
    }

    #[test]
    fn cleanup_removes_exactly_the_found_transcript_and_names_no_other_folder() {
        let p = projects();
        let head = p.slug.get(..SLUG_MAX).unwrap();
        let made = [Made {
            id: ID.into(),
            slug: p.slug.clone(),
            started: true,
        }];
        let r = clean(&p.root, &made, &[]);
        assert!(r.ok(), "{r:?}");
        assert_eq!(r.transcripts_removed, 1);
        let ours = p.root.join(format!("{head}-abc123"));
        assert_eq!(r.transcript_folders, [ours.display().to_string()]);
        assert!(!ours.exists(), "its folder, left empty, goes");
        for (i, d) in p.decoys.iter().enumerate() {
            assert!(p.root.join(d).is_dir(), "{d}");
            assert_eq!(p.root.join(d).join(format!("{ID}.jsonl")).exists(), i > 0);
        }
        // The person's folder names are matched, never recorded.
        let shown = format!("{r:?}{}", serde_json::to_string(&r).unwrap());
        for d in &p.decoys {
            assert!(!shown.contains(d.as_str()), "{d} is in the report");
        }
        // Missing, it says where the rule looked.
        let r = clean(&p.root, &made, &[]);
        assert!(r.problems[0].contains("no transcript "), "{r:?}");
        assert!(r.problems[0].contains("-<1 to 6 of 0-9a-z>"), "{r:?}");
    }

    #[test]
    fn slugs_of_200_and_201_characters_each_find_their_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("projects");
        for (n, name) in [
            (SLUG_MAX, slug_of(SLUG_MAX)),
            (
                SLUG_MAX + 1,
                format!("{}-q1w2e3", slug_of(SLUG_MAX + 1).get(..SLUG_MAX).unwrap()),
            ),
        ] {
            let slug = slug_of(n);
            fs::create_dir_all(root.join(&name)).unwrap();
            fs::write(root.join(&name).join(format!("{ID}.jsonl")), "{}").unwrap();
            assert_eq!(
                transcript(&root, &slug, ID).unwrap(),
                Some(root.join(&name)),
                "{n}"
            );
            let r = clean(
                &root,
                &[Made {
                    id: ID.into(),
                    slug,
                    started: true,
                }],
                &[],
            );
            assert!(r.ok() && r.transcripts_removed == 1, "{n}: {r:?}");
            assert!(!root.join(&name).exists(), "{n}");
        }
    }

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
