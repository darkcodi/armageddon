//! `git.push`'s preview: what the commit changes, recomputed by the daemon from the commit
//! objects against its base, never from a bridge or the agent's report. It is the whole change
//! and is never cut: one over its bounds is refused, so a card never shows part of a push.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::error::Problem;
use crate::ids::RepoPath;
use crate::requests::FileStatus;
use crate::serde_util::{is_default, or_default};
use crate::text::is_escaped;

use super::super::bounds::json_len;

/// The files a push may change, and the ignored additions it may leave out.
pub const MAX_PUSH_FILES: usize = 64;
/// A push's preview, serialized.
pub const MAX_PUSH_DIFF_BYTES: usize = 256 * 1024;

/// Every file the commit changes, and what the checkout held that it doesn't publish.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushDiff {
    /// In path order: 1 to [`MAX_PUSH_FILES`].
    pub files: Vec<PushFile>,
    /// *Left out*: ignored additions in the checkout, not in the commit. At most
    /// [`MAX_PUSH_FILES`], in path order.
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub left_out: Vec<RepoPath>,
}

/// One changed file. Added has only `new_mode`, deleted only `old_mode`, modified both; a
/// mode-only change has no hunks. Renames are an addition and a deletion.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushFile {
    pub path: RepoPath,
    pub status: FileStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_mode: Option<FileMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_mode: Option<FileMode>,
    /// Its bytes aren't text: changed, with no lines shown.
    #[serde(default, skip_serializing_if = "is_default")]
    pub binary: bool,
    #[serde(
        default,
        deserialize_with = "or_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub hunks: Vec<PushHunk>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileMode {
    Regular,
    Executable,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushHunk {
    pub lines: Vec<PushLine>,
}

/// A context line has both numbers, a removed line `old` alone, an added line `new` alone.
/// `text` is the line without its ending.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushLine {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new: Option<u32>,
    pub text: String,
    #[serde(default, skip_serializing_if = "is_default")]
    pub ending: LineEnding,
}

/// How a line ends: `\n`, `\r\n`, or not at all (the file's last line).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LineEnding {
    #[default]
    Lf,
    #[serde(rename = "crlf")]
    CrLf,
    None,
}

impl PushDiff {
    /// What makes the preview unfit to approve, each at its path. The writer refuses the
    /// proposal instead of cutting it.
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let mut problems = Vec::new();
        if self.files.is_empty() || self.files.len() > MAX_PUSH_FILES {
            problems.push(Problem::new(
                "files",
                format!("1 to {MAX_PUSH_FILES} files"),
            ));
        }
        if self.left_out.len() > MAX_PUSH_FILES {
            problems.push(Problem::new(
                "left_out",
                format!("at most {MAX_PUSH_FILES} paths"),
            ));
        }
        if !problems.is_empty() {
            return Err(problems);
        }
        if json_len(self) > MAX_PUSH_DIFF_BYTES {
            return Err(vec![Problem::new(
                "files",
                format!("at most {MAX_PUSH_DIFF_BYTES} bytes"),
            )]);
        }
        let mut seen = BTreeSet::new();
        let mut last: Option<&str> = None;
        for (i, file) in self.files.iter().enumerate() {
            let at = format!("files[{i}]");
            if !safe(&file.path) || last.is_some_and(|p| p >= file.path.as_str()) {
                problems.push(Problem::new(format!("{at}.path"), "a safe path, in order"));
            }
            last = Some(file.path.as_str());
            seen.insert(file.path.as_str().to_lowercase());
            file.check(&at, &mut problems);
        }
        let mut last: Option<&str> = None;
        for (i, path) in self.left_out.iter().enumerate() {
            if !safe(path)
                || last.is_some_and(|p| p >= path.as_str())
                || seen.contains(&path.as_str().to_lowercase())
            {
                problems.push(Problem::new(
                    format!("left_out[{i}]"),
                    "a safe path, in order, not among files",
                ));
            }
            last = Some(path.as_str());
        }
        if problems.is_empty() {
            Ok(())
        } else {
            Err(problems)
        }
    }
}

fn safe(path: &RepoPath) -> bool {
    let path = path.as_str();
    !path.contains('\\')
        && !path.chars().any(is_escaped)
        && path
            .split('/')
            .all(|s| !matches!(s, "" | "." | "..") && !s.eq_ignore_ascii_case(".git"))
}

impl PushFile {
    fn check(&self, at: &str, problems: &mut Vec<Problem>) {
        let modes = match self.status {
            FileStatus::Added => self.old_mode.is_none() && self.new_mode.is_some(),
            FileStatus::Deleted => self.old_mode.is_some() && self.new_mode.is_none(),
            FileStatus::Modified => {
                self.old_mode.is_some()
                    && self.new_mode.is_some()
                    && (self.old_mode != self.new_mode || self.binary || !self.hunks.is_empty())
            }
            FileStatus::Renamed => {
                problems.push(Problem::new(
                    format!("{at}.status"),
                    "added, modified or deleted",
                ));
                return;
            }
        };
        if !modes {
            problems.push(Problem::new(
                format!("{at}.status"),
                "modes that match the status, and a change",
            ));
        }
        if self.binary && !self.hunks.is_empty() {
            problems.push(Problem::new(
                format!("{at}.hunks"),
                "none for a binary file",
            ));
        }
        let (mut old, mut new) = (0, 0);
        for (h, hunk) in self.hunks.iter().enumerate() {
            if hunk.lines.is_empty() {
                problems.push(Problem::new(format!("{at}.hunks[{h}]"), "at least 1 line"));
            }
            for (l, line) in hunk.lines.iter().enumerate() {
                let ordered = match (line.old, line.new) {
                    (None, None) => false,
                    (o, n) => {
                        let fine = o.is_none_or(|o| o > old) && n.is_none_or(|n| n > new);
                        old = o.unwrap_or(old);
                        new = n.unwrap_or(new);
                        fine
                    }
                };
                let wrong_side = match self.status {
                    FileStatus::Added => line.old.is_some(),
                    FileStatus::Deleted => line.new.is_some(),
                    _ => false,
                };
                if !ordered || wrong_side || line.text.contains(['\n', '\r']) {
                    problems.push(Problem::new(
                        format!("{at}.hunks[{h}].lines[{l}]"),
                        "numbered in order on its sides, one line of text",
                    ));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn diff() -> Value {
        json!({
            "files": [
                {"path": "bin/check", "status": "modified", "old_mode": "regular",
                 "new_mode": "executable"},
                {"path": "src/proration.rs", "status": "modified", "old_mode": "regular",
                 "new_mode": "regular", "hunks": [{"lines": [
                    {"old": 41, "new": 41, "text": "fn prorate(days: u32) -> Cents {"},
                    {"old": 42, "text": "    total * days / 30", "ending": "crlf"},
                    {"new": 42, "text": "    (total * days).div_round(30)", "ending": "crlf"},
                    {"old": 43, "new": 43, "text": "}", "ending": "none"}]}]},
                {"path": "src/rounding_old.rs", "status": "deleted", "old_mode": "regular",
                 "hunks": [{"lines": [{"old": 1, "text": "pub fn round() {}"}]}]},
                {"path": "tests/fixtures/rate.bin", "status": "added", "new_mode": "regular",
                 "binary": true}
            ],
            "left_out": ["target/debug/out.log"]
        })
    }

    fn problems(value: Value) -> Vec<String> {
        let diff: PushDiff = serde_json::from_value(value).unwrap();
        diff.check()
            .map_or_else(|p| p.into_iter().map(|p| p.path).collect(), |()| vec![])
    }

    #[test]
    fn a_whole_commit_diff_round_trips_and_is_valid() {
        let read: PushDiff = serde_json::from_value(diff()).unwrap();
        assert_eq!(serde_json::to_value(&read).unwrap(), diff());
        assert_eq!(problems(diff()), Vec::<String>::new());
    }

    /// The diff with the value at `path` replaced, or added to its object.
    fn set(path: &str, value: Value) -> Value {
        let mut diff = diff();
        let (parent, key) = path.rsplit_once('/').unwrap();
        match diff.pointer_mut(parent).unwrap() {
            Value::Object(object) => {
                object.insert(key.to_owned(), value);
            }
            Value::Array(items) => items[key.parse::<usize>().unwrap()] = value,
            other => panic!("{path}: {other}"),
        }
        diff
    }

    #[test]
    fn modes_and_sides_match_the_status() {
        for (path, value, at) in [
            ("/files/0/new_mode", json!("regular"), "files[0].status"),
            ("/files/1/status", json!("renamed"), "files[1].status"),
            ("/files/3/status", json!("deleted"), "files[3].status"),
            (
                "/files/3/hunks",
                json!([{"lines": [{"new": 1, "text": "x"}]}]),
                "files[3].hunks",
            ),
            (
                "/files/2/hunks/0/lines/0/new",
                json!(1),
                "files[2].hunks[0].lines[0]",
            ),
            (
                "/files/1/hunks/0/lines/1/text",
                json!("a\rb"),
                "files[1].hunks[0].lines[1]",
            ),
            (
                "/files/1/hunks/0/lines/2/new",
                json!(41),
                "files[1].hunks[0].lines[2]",
            ),
            (
                "/files/1/hunks/0/lines/3",
                json!({"text": "}"}),
                "files[1].hunks[0].lines[3]",
            ),
            ("/files/1/hunks/0/lines", json!([]), "files[1].hunks[0]"),
        ] {
            assert_eq!(problems(set(path, value)), [at], "{path}");
        }
        // A deleted file's lines named as added are wrong twice over.
        assert_eq!(
            problems(set("/files/2/status", json!("added"))),
            ["files[2].status", "files[2].hunks[0].lines[0]"]
        );
        // A modified file with the same mode and no lines changes nothing.
        let mut same = diff();
        same["files"][1]["hunks"] = json!([]);
        assert_eq!(problems(same), ["files[1].status"]);
    }

    #[test]
    fn paths_are_safe_ordered_and_distinct_from_left_out() {
        for (path, value, at) in [
            ("/files/1/path", json!("src/../etc/passwd"), "files[1].path"),
            (
                "/files/1/path",
                json!(".git/hooks/pre-push"),
                "files[1].path",
            ),
            ("/files/1/path", json!("src/p\\x.rs"), "files[1].path"),
            ("/files/1/path", json!("a/.GIT/config"), "files[1].path"),
            ("/files/1/path", json!("bin/check"), "files[1].path"),
            ("/files/1/path", json!("src/p\u{202e}.rs"), "files[1].path"),
            ("/left_out/0", json!("SRC/Proration.rs"), "left_out[0]"),
            ("/left_out/0", json!("/abs"), "left_out[0]"),
        ] {
            assert_eq!(problems(set(path, value)), [at], "{path}");
        }
        let mut twice = diff();
        twice["left_out"] = json!(["b", "a"]);
        assert_eq!(problems(twice), ["left_out[1]"]);
    }

    fn file(i: usize, lines: usize, width: usize) -> Value {
        let lines: Vec<Value> = (1..=lines)
            .map(|n| json!({"new": n, "text": "x".repeat(width)}))
            .collect();
        json!({"path": format!("f{i:03}"), "status": "added", "new_mode": "regular",
               "hunks": [{"lines": lines}]})
    }

    #[test]
    fn a_push_is_never_cut_and_refused_past_its_bounds() {
        let files = |n| json!({"files": (0..n).map(|i| file(i, 1, 1)).collect::<Vec<_>>()});
        assert_eq!(problems(files(MAX_PUSH_FILES)), Vec::<String>::new());
        assert_eq!(problems(files(MAX_PUSH_FILES + 1)), ["files"]);
        assert_eq!(problems(json!({"files": []})), ["files"]);
        let mut left = files(1);
        left["left_out"] = json!(
            (0..=MAX_PUSH_FILES)
                .map(|i| format!("o{i:03}"))
                .collect::<Vec<_>>()
        );
        assert_eq!(problems(left), ["left_out"]);
        // One line's width decides: at the byte bound, then one byte over.
        let one = |width| json!({"files": [file(0, 1, width)]});
        let base = json_len(&serde_json::from_value::<PushDiff>(one(0)).unwrap());
        let width = MAX_PUSH_DIFF_BYTES - base;
        assert_eq!(problems(one(width)), Vec::<String>::new());
        assert_eq!(problems(one(width + 1)), ["files"]);
    }
}
