//! Line positions for inline review. This is a consumer of checked
//! change.diff results. Other uses of the bridge may accept opaque patches.
//! A path names the file on both sides, including a renamed file.

use std::{collections::HashMap, ops::Range};

use crate::{
    RepoPath,
    payloads::{Position, Side},
    requests::{DiffFile, FileStatus},
    text::is_escaped,
};

const MAX_FILES: usize = 64;
const MAX_ROWS: usize = 4096;
const MAX_BYTES: usize = 96 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("The diff does not identify lines unambiguously.")]
    Invalid,
    #[error("The diff exceeds the review limit.")]
    Limit,
}
use Error::{Invalid, Limit};

/// Only the line layout is retained. Compare indices before and after masking
/// to ensure that no addition or deletion moved to a different row.
#[derive(PartialEq, Eq)]
pub struct Index(HashMap<RepoPath, Vec<Hunk>>);

#[derive(PartialEq, Eq)]
struct Hunk {
    old: Range<u32>,
    new: Range<u32>,
    skip: usize,
    prefixes: Vec<u8>,
}

impl Hunk {
    fn range(&self, side: Side) -> &Range<u32> {
        match side {
            Side::Old => &self.old,
            Side::New => &self.new,
        }
    }
}

impl Index {
    /// Validate the whole set before accepting even one position. Allocation
    /// and iteration follow the actual rows, never the counts in a header.
    pub fn new(files: &[DiffFile]) -> Result<Self, Error> {
        if files.len() > MAX_FILES {
            return Err(Limit);
        }
        let mut remaining = MAX_ROWS;
        let mut bytes = MAX_BYTES;
        let mut index = HashMap::new();
        for file in files {
            bytes = bytes.checked_sub(file.diff.len()).ok_or(Limit)?;
            for path in std::iter::once(&file.path).chain(&file.old_path) {
                let path = path.as_str();
                // Paths may be longer than the patch. Charge both names before indexing.
                bytes = bytes.checked_sub(path.len()).ok_or(Limit)?;
                if path.split('/').any(|part| matches!(part, "" | "." | ".."))
                    || path.chars().any(is_escaped)
                {
                    return Err(Invalid);
                }
            }
            let hunks = parse(file, &mut remaining)?;
            if index.insert(file.path.clone(), hunks).is_some() {
                return Err(Invalid);
            }
        }
        Ok(Self(index))
    }

    fn hunk(&self, at: &Position) -> Option<&Hunk> {
        self.0
            .get(&at.path)?
            .iter()
            .find(|h| h.range(at.side).contains(&at.line.get()))
    }

    pub fn contains(&self, at: &Position) -> bool {
        self.hunk(at).is_some()
    }
}

/// The selected side of the single hunk containing the requested position.
pub struct Selection<'a> {
    pub file: &'a DiffFile,
    pub range: Range<u32>,
    rows: Range<usize>,
    side: Side,
}

impl<'a> Selection<'a> {
    /// Borrow the original text with only the unified diff prefix removed.
    pub fn lines(&self) -> impl Iterator<Item = (u32, &'a str)> {
        let own = match self.side {
            Side::Old => '-',
            Side::New => '+',
        };
        self.range.clone().zip(
            self.file
                .diff
                .lines()
                .skip(self.rows.start)
                .take(self.rows.len())
                .filter_map(move |s| s.strip_prefix(' ').or_else(|| s.strip_prefix(own))),
        )
    }
}

pub fn locate<'a>(files: &'a [DiffFile], at: &Position) -> Result<Option<Selection<'a>>, Error> {
    let index = Index::new(files)?;
    let Some(hunk) = index.hunk(at) else {
        return Ok(None);
    };
    let file = files
        .iter()
        .find(|file| file.path == at.path)
        .ok_or(Invalid)?;
    Ok(Some(Selection {
        file,
        range: hunk.range(at.side).clone(),
        rows: hunk.skip..hunk.skip + hunk.prefixes.len(),
        side: at.side,
    }))
}

// Empty sides begin just after the line in the header.
fn span(raw: &str, sign: char) -> Result<Range<u32>, Error> {
    let raw = raw.strip_prefix(sign).ok_or(Invalid)?;
    let (start, count) = raw.split_once(',').unwrap_or((raw, "1"));
    let number = |s: &str| {
        if !s.bytes().all(|c| c.is_ascii_digit()) {
            return Err(Invalid);
        }
        s.parse::<u32>().map_err(|_| Invalid)
    };
    let count = number(count)?;
    let start = number(start)?
        .checked_add(u32::from(count == 0))
        .ok_or(Invalid)?;
    if start == 0 {
        return Err(Invalid);
    }
    Ok(start..start.checked_add(count).ok_or(Invalid)?)
}

fn parse(file: &DiffFile, remaining: &mut usize) -> Result<Vec<Hunk>, Error> {
    let mut lines = file.diff.lines().enumerate().peekable();
    let mut hunks = Vec::new();
    let (mut old_end, mut new_end) = (1, 1);
    let (mut old_eof, mut new_eof) = (false, false);
    // A binary file has only this notice, and no lines to point at.
    if lines
        .next_if(|(_, s)| s.starts_with("Binary files ") && s.ends_with(" differ"))
        .is_some()
    {
        return if lines.next().is_none() {
            Ok(hunks)
        } else {
            Err(Invalid)
        };
    }
    // The file headers are optional, but come as a pair.
    if lines.next_if(|(_, s)| s.starts_with("--- ")).is_some() {
        lines
            .next_if(|(_, s)| s.starts_with("+++ "))
            .ok_or(Invalid)?;
    }
    while let Some((row, header)) = lines.next() {
        let (positions, title) = header
            .strip_prefix("@@ ")
            .and_then(|s| s.split_once(" @@"))
            .ok_or(Invalid)?;
        if !title.is_empty() && !title.starts_with(' ') {
            return Err(Invalid);
        }
        let (left, right) = positions.split_once(' ').ok_or(Invalid)?;
        let old = span(left, '-')?;
        let new = span(right, '+')?;
        let gap = old.start.checked_sub(old_end).ok_or(Invalid)?;
        if gap != new.start.checked_sub(new_end).ok_or(Invalid)?
            || (gap > 0 && (old_eof || new_eof))
            || (file.status == FileStatus::Added && old != (1..1))
            || (file.status == FileStatus::Deleted && new != (1..1))
        {
            return Err(Invalid);
        }

        let (mut a, mut b) = (old.start, new.start);
        let mut changed = false;
        let mut prefixes = Vec::new();
        while let Some((_, line)) = lines.next_if(|(_, s)| !s.starts_with("@@ ")) {
            *remaining = remaining.checked_sub(1).ok_or(Limit)?;
            if line == "\\ No newline at end of file" {
                match prefixes.last() {
                    Some(b'-') => old_eof = true,
                    Some(b'+') => new_eof = true,
                    Some(b' ') => (old_eof, new_eof) = (true, true),
                    _ => return Err(Invalid),
                }
                prefixes.push(b'\\');
                continue;
            }
            let prefix = *line.as_bytes().first().ok_or(Invalid)?;
            match prefix {
                b' ' => {}
                b'+' | b'-' => changed = true,
                _ => return Err(Invalid),
            }
            if (old_eof && prefix != b'+') || (new_eof && prefix != b'-') {
                return Err(Invalid);
            }
            prefixes.push(prefix);
            if prefix != b'+' {
                a = a.checked_add(1).ok_or(Invalid)?;
            }
            if prefix != b'-' {
                b = b.checked_add(1).ok_or(Invalid)?;
            }
        }
        if !changed || a != old.end || b != new.end {
            return Err(Invalid);
        }
        old_end = a;
        new_end = b;
        hunks.push(Hunk {
            old,
            new,
            skip: row + 1,
            prefixes,
        });
    }
    Ok(hunks)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn file(diff: &str) -> DiffFile {
        DiffFile {
            path: "client.rs".try_into().unwrap(),
            old_path: Some("before.rs".try_into().unwrap()),
            status: FileStatus::Renamed,
            diff: diff.into(),
        }
    }

    fn at(side: Side, line: u32) -> Position {
        Position {
            path: "client.rs".try_into().unwrap(),
            side,
            line: line.try_into().unwrap(),
        }
    }

    #[test]
    fn a_comment_has_the_same_side_and_line_in_the_index_and_the_excerpt() {
        let files = [file(
            "@@ -1 +1,2 @@\n header\n+extra\n@@ -5,2 +6,2 @@ fn f\n \tα\n-  old\n\\ No newline at end of file\n+  new \n\\ No newline at end of file\n",
        )];
        let index = Index::new(&files).unwrap();
        for (side, n, expected) in [
            (Side::New, 2, [(1, "header"), (2, "extra")]),
            (Side::Old, 6, [(5, "\tα"), (6, "  old")]),
            (Side::New, 7, [(6, "\tα"), (7, "  new ")]),
        ] {
            let pos = at(side, n);
            assert!(index.contains(&pos));
            let found = locate(&files, &pos).unwrap().unwrap();
            assert_eq!(found.file, &files[0]);
            assert_eq!(found.lines().collect::<Vec<_>>(), expected);
            assert_eq!(found.range, expected[0].0..expected[1].0 + 1);
        }
        let mut old_name = at(Side::Old, 6);
        old_name.path = "before.rs".try_into().unwrap();
        for pos in [
            at(Side::Old, 2),
            at(Side::New, 5),
            at(Side::Old, 7),
            old_name,
        ] {
            assert!(!index.contains(&pos));
            assert!(locate(&files, &pos).unwrap().is_none());
        }
    }

    #[test]
    fn file_headers_and_binary_notices_do_not_move_or_hide_a_line() {
        let named = |path: &str, status, diff: &str| DiffFile {
            path: path.try_into().unwrap(),
            old_path: None,
            status,
            diff: diff.into(),
        };
        // The changed lines look like headers themselves.
        let files = [
            file("--- a/before.rs\n+++ b/client.rs\n@@ -1,2 +1,2 @@\n same\n--- old\n+++ new\n"),
            named(
                "added.rs",
                FileStatus::Added,
                "--- /dev/null\n+++ b/added.rs\n@@ -0,0 +1 @@\n+a\n",
            ),
            named(
                "gone.rs",
                FileStatus::Deleted,
                "--- a/gone.rs\n+++ /dev/null\n@@ -1 +0,0 @@\n-a\n",
            ),
            named(
                "logo.png",
                FileStatus::Modified,
                "Binary files a/logo.png and b/logo.png differ\n",
            ),
        ];
        for (side, changed) in [(Side::Old, "-- old"), (Side::New, "++ new")] {
            let found = locate(&files, &at(side, 2)).unwrap().unwrap();
            assert_eq!(
                found.lines().collect::<Vec<_>>(),
                [(1, "same"), (2, changed)]
            );
        }
        let mut image = at(Side::New, 1);
        image.path = "logo.png".try_into().unwrap();
        assert!(locate(&files, &image).unwrap().is_none());

        for text in [
            "--- a/client.rs\n@@ -1 +1 @@\n-a\n+b\n",
            "+++ b/client.rs\n@@ -1 +1 @@\n-a\n+b\n",
            "+++ b/client.rs\n--- a/client.rs\n@@ -1 +1 @@\n-a\n+b\n",
            "diff --git a/client.rs b/client.rs\n@@ -1 +1 @@\n-a\n+b\n",
            "@@ -1 +1 @@\n-a\n+b\n--- a/other.rs\n+++ b/other.rs\n@@ -9 +9 @@\n-a\n+b\n",
            "Binary files a/x and b/x differ\n@@ -1 +1 @@\n-a\n+b\n",
            "Binary files a/x and b/x",
        ] {
            assert_eq!(Index::new(&[file(text)]).err(), Some(Invalid), "{text}");
        }
    }

    #[test]
    fn check_unselected_files_and_the_tail_before_showing_a_line() {
        let mut within = file("@@ -1 +1 @@\n-a\n+b");
        let left = MAX_BYTES - within.path.as_str().len() - within.diff.len();
        within.old_path = Some("a".repeat(left).try_into().unwrap());
        assert!(Index::new(std::slice::from_ref(&within)).is_ok());
        within.old_path = Some("a".repeat(left + 1).try_into().unwrap());
        assert_eq!(Index::new(&[within]).err(), Some(Limit));
        let first = file("@@ -1 +1 @@\n-a\n+b");
        let pos = at(Side::Old, 1);
        assert!(
            locate(std::slice::from_ref(&first), &pos)
                .unwrap()
                .is_some()
        );
        for (path, diff, err) in [
            ("other.rs", "@@ -1 +1 @@\n-c", Invalid),
            ("client.rs", "@@ -1 +1 @@\n-a\n+b", Invalid),
            ("../elsewhere", "", Invalid),
            ("other.rs", "x".repeat(MAX_BYTES).as_str(), Limit),
        ] {
            let mut next = file(diff);
            next.path = path.try_into().unwrap();
            assert_eq!(locate(&[first.clone(), next], &pos).err(), Some(err));
        }
        let mut broken = first;
        broken.diff.push_str("\n@@ -1 +1 @@\n-x\n+y");
        assert_eq!(locate(&[broken], &pos).err(), Some(Invalid));
    }

    #[test]
    fn a_large_header_never_supplies_rows_or_drives_allocation() {
        for text in [
            "@@ -1,4000000000 +1 @@\n-old\n+new",
            "@@ -4294967295 +4294967295 @@\n-x\n+y",
            "@@ -1 +1 @@\n-old\n+new\n\\ No newline at end of file\n\\ No newline at end of file",
        ] {
            assert_eq!(Index::new(&[file(text)]).err(), Some(Invalid));
        }
        let mut big = file(&format!(
            "@@ -0,0 +1,{MAX_ROWS} @@\n{}",
            "+\n".repeat(MAX_ROWS)
        ));
        big.status = FileStatus::Added;
        assert!(Index::new(std::slice::from_ref(&big)).is_ok());
        assert_eq!(
            Index::new(&[big, file("@@ -1 +0,0 @@\n-z")]).err(),
            Some(Limit)
        );
    }
}
