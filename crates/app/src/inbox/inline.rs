//! A line comment's supplied evidence. The packet can outlive a retarget.
//! ContextDiff has no MR ref, so require a matching object as well as the
//! checked head. Nothing here fetches newer code for an older comment.
use std::{collections::HashSet, ops::Range};

use super::look;
use crate::theme::States;
use crate::ui::StyledExt as _;
use armageddon_proto::{
    CommitSha, FieldValue, PayloadHash, Ref,
    local_api::bounds::gist,
    local_api::proposals::{Proposal, What, check_preview_fields},
    payloads::{Position, Side, StandardPayload},
    requests::{DiffFile, FileStatus},
};
use gpui::prelude::FluentBuilder as _;
use gpui::{App, ParentElement as _, Styled as _, div, px};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};
use serde_json::Value;

// Keep in step with agents/playbook/review.rs. Never allocate from a hunk count.
const MAX_FILES: usize = 64;
const MAX_ROWS: usize = 4096;
const MAX_BYTES: usize = 96 * 1024;
pub(super) const MAX_SHOWN: usize = 8192;

pub(super) const TARGET: &str = "The comment’s destination doesn’t match the review.";
const HEAD: &str = "The change and the diff couldn’t be verified at the required commit.";
const MISSING: &str = "The code for this comment is missing.";
const INVALID: &str = "The diff doesn’t identify this line reliably.";
const LIMIT: &str = "The code is too large to show reliably.";

pub(super) type Review = Result<Option<Excerpt>, &'static str>;

#[derive(Debug, PartialEq)]
pub(super) struct Excerpt {
    pub position: Position,
    pub reply: Option<Ref>,
    pub head: CommitSha,
    pub base: CommitSha,
    pub lines: Vec<(u32, String)>,
    // Group confirmation also compares the undisplayed part of this file.
    pub file: DiffFile,
}

pub(super) fn check(p: &Proposal, original: Option<&Value>) -> Review {
    let What::Action(a) = &p.brief.what else {
        return Ok(None);
    };
    let Some(d) = p.action.as_ref() else {
        return Ok(None);
    };
    let base = original.unwrap_or(&d.payload);
    if a.kind.as_str() != "change.comment"
        || (d.payload["position"].is_null()
            && base["position"].is_null()
            && a.gist["position"].is_null())
    {
        return Ok(None);
    }
    let StandardPayload::ChangeComment(comment) =
        StandardPayload::parse(a.kind.standard().ok_or(TARGET)?, &d.payload).map_err(|_| TARGET)?
    else {
        return Err(TARGET);
    };
    let at = comment.position.ok_or(TARGET)?;
    if ["change", "position", "in_reply_to"]
        .iter()
        .any(|k| base[*k] != d.payload[*k])
        || check_preview_fields(&a.kind, &d.payload).is_err()
        || p.brief
            .place
            .as_ref()
            .and_then(|l| l.r#ref.as_ref())
            .is_some_and(|r| *r != comment.change)
    {
        return Err(TARGET);
    }
    let patch = d.context.diff.as_ref().ok_or(MISSING)?;
    let head = d
        .preconditions
        .change_head_sha()
        .and_then(Result::ok)
        .ok_or(HEAD)?;
    let mut objects = d
        .context
        .objects
        .iter()
        .filter(|o| o.bridge == a.bridge && o.object.r#ref == comment.change);
    let object = &objects.next().ok_or(TARGET)?.object;
    if objects.next().is_some()
        || patch.bridge != a.bridge
        || patch.diff.head_sha != head
        || !matches!(object.fields.get("head_sha"), Some(FieldValue::String(s)) if s.as_str() == head.as_str())
    {
        return Err(HEAD);
    }
    let files = &patch.diff.files;
    if files.len() > MAX_FILES {
        return Err(LIMIT);
    }
    let mut paths = HashSet::new();
    let mut bytes = MAX_BYTES;
    let mut remaining = MAX_ROWS;
    let mut found = None;
    for file in files {
        // RepoPath has no wire length limit. Count both paths before hashing,
        // splitting or retaining any part of a file.
        for path in std::iter::once(&file.path).chain(&file.old_path) {
            bytes = bytes.checked_sub(path.as_str().len()).ok_or(LIMIT)?;
        }
        bytes = bytes.checked_sub(file.diff.len()).ok_or(LIMIT)?;
        if !paths.insert(&file.path)
            || std::iter::once(&file.path)
                .chain(&file.old_path)
                .any(|path| {
                    path.as_str()
                        .split('/')
                        .any(|s| matches!(s, "" | "." | ".."))
                        || path
                            .as_str()
                            .chars()
                            .any(armageddon_proto::text::is_escaped)
                })
        {
            return Err(INVALID);
        }
        let rows = excerpt(file, at.line.get(), at.side, &mut remaining)?;
        if file.path == at.path {
            found = Some((file, rows));
        }
    }
    let (file, rows) = found.ok_or(MISSING)?;
    if rows.is_empty() {
        return Err(INVALID);
    }
    if gist(base) != (a.gist.clone(), a.gist_cut)
        || PayloadHash::of(a.kind.as_str(), base, d.preconditions.as_map()).ok()
            != Some(d.payload_hash)
    {
        return Err("The comment doesn’t match the supplied revision.");
    }
    if file.path.as_str().len() + file.old_path.as_ref().map_or(0, |p| p.as_str().len()) > MAX_SHOWN
    {
        return Err(LIMIT);
    }
    let mut space = MAX_SHOWN;
    let mut lines = Vec::new();
    for (number, text) in rows {
        space = space.checked_sub(text.len()).ok_or(LIMIT)?;
        lines.push((number, text.to_owned()));
    }
    Ok(Some(Excerpt {
        position: at,
        reply: comment.in_reply_to,
        head,
        base: patch.diff.base_sha.clone(),
        lines,
        file: file.clone(),
    }))
}

// A zero-length side starts just beyond the named line. All ranges are exclusive at the end.
fn span(s: &str, prefix: char) -> Option<Range<u32>> {
    let s = s.strip_prefix(prefix)?;
    let (start, count) = s.split_once(',').unwrap_or((s, "1"));
    let number = |n: &str| {
        n.bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| n.parse::<u32>().ok())
            .flatten()
    };
    let count = number(count)?;
    let start = number(start)?.checked_add(u32::from(count == 0))?;
    (start != 0).then_some(start..start.checked_add(count)?)
}

// Validate both sides to the end, keeping only the requested side of one hunk.
// A rename still uses file.path on both sides. old_path is descriptive only.
fn excerpt<'a>(
    file: &'a DiffFile,
    line: u32,
    side: Side,
    remaining: &mut usize,
) -> Result<Vec<(u32, &'a str)>, &'static str> {
    let mut input = file.diff.lines().peekable();
    let mut shown = Vec::new();
    let (mut left, mut right) = (1, 1);
    while let Some(header) = input.next() {
        let (ranges, title) = header
            .strip_prefix("@@ ")
            .and_then(|s| s.split_once(" @@"))
            .ok_or(INVALID)?;
        let (a, b) = ranges.split_once(' ').ok_or(INVALID)?;
        let old = span(a, '-').ok_or(INVALID)?;
        let new = span(b, '+').ok_or(INVALID)?;
        if (!title.is_empty() && !title.starts_with(' '))
            || old.start.checked_sub(left).ok_or(INVALID)?
                != new.start.checked_sub(right).ok_or(INVALID)?
            || (file.status == FileStatus::Added && old != (1..1))
            || (file.status == FileStatus::Deleted && new != (1..1))
        {
            return Err(INVALID);
        }
        let range = if side == Side::Old { &old } else { &new };
        let first = line
            .saturating_sub(4)
            .min(range.end.saturating_sub(9))
            .max(range.start);
        let mut changed = false;
        let mut after_row = false;
        left = old.start;
        right = new.start;
        while let Some(row) = input.next_if(|s| !s.starts_with("@@ ")) {
            *remaining = remaining.checked_sub(1).ok_or(LIMIT)?;
            if after_row && row == "\\ No newline at end of file" {
                after_row = false;
                continue;
            }
            let prefix = *row.as_bytes().first().ok_or(INVALID)?;
            match prefix {
                b' ' => {}
                b'+' | b'-' => changed = true,
                _ => return Err(INVALID),
            }
            after_row = true;
            let (number, opposite) = match side {
                Side::Old => (left, b'+'),
                Side::New => (right, b'-'),
            };
            if prefix != opposite && range.contains(&line) && number >= first && number - first < 9
            {
                shown.push((number, row.get(1..).ok_or(INVALID)?));
            }
            if prefix != b'+' {
                left = left.checked_add(1).ok_or(INVALID)?;
            }
            if prefix != b'-' {
                right = right.checked_add(1).ok_or(INVALID)?;
            }
        }
        if !changed || left != old.end || right != new.end {
            return Err(INVALID);
        }
    }
    Ok(shown)
}

pub(super) fn positioned(p: &Proposal) -> bool {
    matches!(&p.brief.what, What::Action(a) if a.kind.as_str()=="change.comment")
        && p.action.as_ref().is_some_and(|d| {
            !d.payload["position"].is_null()
                || d.draft
                    .as_ref()
                    .is_some_and(|draft| !draft.payload["position"].is_null())
        })
}

impl Excerpt {
    fn location(&self) -> String {
        let short = |c: &CommitSha| c.as_str().chars().take(7).collect::<String>();
        let path = self.position.path.as_str();
        let number = self.position.line;
        let head = short(&self.head);
        let mut label = match self.position.side {
            Side::New => format!("{path}:{number} · New · {head}"),
            Side::Old => format!(
                "{path}:{number} · Old · {} · Head {head}",
                short(&self.base)
            ),
        };
        if let Some(old) = &self.file.old_path {
            label.push_str(&format!(" · Previously {old}"));
        }
        if let Some(note) = &self.reply {
            label.push_str(&format!(" · Reply to {note}"));
        }
        label
    }

    pub(super) fn draw(&self, sheet: bool, compact_history: bool, cx: &App) -> gpui::Div {
        let theme = cx.theme();
        let states = States::current(cx);
        let mut col = v_flex()
            .w_full()
            .gap(px(8.))
            .mb(px(if sheet {
                16.
            } else if compact_history {
                8.
            } else {
                20.
            }))
            .child(look::verbatim(&self.location(), theme.muted_foreground, cx));
        if !compact_history {
            let line = self.position.line.get();
            let rows = self.lines.iter().filter(|(n, _)| {
                !sheet || (line.saturating_sub(2)..=line.saturating_add(1)).contains(n)
            });
            let indent = rows
                .clone()
                .filter(|(_, s)| !s.trim().is_empty())
                .map(|(_, s)| s.bytes().take_while(|&c| c == b' ').count())
                .min()
                .unwrap_or_default();
            let gutter = if line > 999_990 {
                96.
            } else if line > 999 {
                66.
            } else {
                48.
            };
            let code = v_flex()
                .w_full()
                .py(px(8.))
                .rounded(px(8.))
                .bg(states.code_background.0)
                .children(rows.map(|(n, text)| {
                    let hl = *n == line;
                    h_flex()
                        .w_full()
                        .items_start()
                        .when(hl, |s| s.bg(states.line_highlight.0))
                        .child(
                            div()
                                .w(px(gutter))
                                .flex_none()
                                .pr(px(16.))
                                .flex()
                                .justify_end()
                                .text_color(if hl {
                                    theme.foreground
                                } else {
                                    states.foreground_subtle.0
                                })
                                .mono()
                                .text_size(px(12.))
                                .line_height(px(20.))
                                .child(n.to_string()),
                        )
                        .child(div().flex_1().min_w_0().child(look::verbatim(
                            text.get(indent..).unwrap_or(text),
                            theme.foreground,
                            cx,
                        )))
                }));
            #[cfg(test)]
            let code = gpui::InteractiveElement::debug_selector(code, || "inline-code".into());
            col = col.child(code);
        }
        col
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn card(change: impl FnOnce(&mut Value)) -> Proposal {
        let mut p: Value =
            serde_json::from_str(include_str!("../../../../fixtures/app/cards.json")).unwrap();
        let mut item = p["proposals"][6].take();
        change(&mut item);
        serde_json::from_value(item).unwrap()
    }

    #[test]
    fn the_excerpt_names_the_commit_of_its_side() {
        let new = check(&card(|_| {}), None).unwrap().unwrap();
        assert!(new.location().contains("New · a41c9e2"));
        assert_eq!(new.lines.len(), 9);
        assert!(new.lines[5].1.contains("budget.take"));
        let mut old = card(|p| {
            p["action"]["payload"]["position"]["side"] = json!("old");
            let f = &mut p["action"]["context"]["diff"]["diff"]["files"][0];
            f["status"] = json!("renamed");
            f["old_path"] = json!("old/client.rs");
        });
        let d = old.action.as_ref().unwrap();
        let What::Action(a) = &mut old.brief.what else {
            panic!()
        };
        (a.gist, a.gist_cut) = gist(&d.payload);
        old.action.as_mut().unwrap().payload_hash = old.payload_hash().unwrap().unwrap();
        let old = check(&old, None).unwrap().unwrap();
        assert_eq!(
            old.location(),
            "src/client.rs:118 · Old · 5e0f2a7 · Head a41c9e2 · Previously old/client.rs"
        );
        assert!(old.lines[5].1.contains("max_retries"));
        assert!(!old.lines[5].1.contains("budget.take"));
    }

    fn lines(diff: &str, n: u32, side: Side) -> Result<Vec<u32>, &'static str> {
        let f: DiffFile =
            serde_json::from_value(json!({"path":"x","status":"modified","diff":diff})).unwrap();
        let mut remaining = MAX_ROWS;
        Ok(excerpt(&f, n, side, &mut remaining)?
            .iter()
            .map(|r| r.0)
            .collect())
    }

    #[test]
    fn a_comment_on_the_old_side_is_on_its_line() {
        let diff = "@@ -116,4 +116,5 @@ fn retry\n a\n b\n-old 118\n+new 118\n+new 119\n c\n";
        assert_eq!(lines(diff, 118, Side::Old).unwrap(), [116, 117, 118, 119]);
        assert_eq!(
            lines(diff, 118, Side::New).unwrap(),
            [116, 117, 118, 119, 120]
        );
        let insertion = "@@ -0,0 +1 @@\n+x\n\\ No newline at end of file\n";
        assert!(lines(insertion, 1, Side::Old).unwrap().is_empty());
        assert_eq!(lines(insertion, 1, Side::New).unwrap(), [1]);
    }

    #[test]
    fn bad_or_unbounded_hunks_never_supply_a_position() {
        for bad in [
            "@@ broken @@\n+foo",
            "@@ -1 +1 @@\n a",
            "@@ -1 +1 @@\n-x\n+y\n+extra",
            "@@ -1 +1 @@\n-x\n+y\n@@ -1 +1 @@\n-x\n+y",
            "@@ -1 +2 @@\n-x\n+y",
            "@@ -1,4294967295 +1 @@\n-x\n+y",
            "@@ -4294967295 +4294967295 @@\n-x\n+y",
        ] {
            assert!(lines(bad, 1, Side::New).is_err(), "{bad}");
        }
        let long = card(|p| {
            p["action"]["context"]["diff"]["diff"]["files"][0]["diff"] =
                json!(format!("@@ -117,0 +118 @@\n+{}", "x".repeat(MAX_SHOWN + 1)));
        });
        assert_eq!(check(&long, None), Err(LIMIT));
        let rename = card(|p| {
            let file = &mut p["action"]["context"]["diff"]["diff"]["files"][0];
            file["status"] = json!("renamed");
            file["old_path"] = json!("x".repeat(MAX_SHOWN));
        });
        assert_eq!(check(&rename, None), Err(LIMIT));
        let rows = format!("@@ -0,0 +1,4097 @@\n{}", "+line\n".repeat(4097));
        assert_eq!(lines(&rows, 1, Side::New), Err(LIMIT));
        let rows = format!("@@ -0,0 +1,4096 @@\n{}", "+line\n".repeat(4096));
        assert_eq!(
            lines(&rows, 4096, Side::New).unwrap(),
            (4088..=4096).collect::<Vec<_>>()
        );
    }

    #[test]
    fn missing_or_contradictory_evidence_never_substitutes_other_code() {
        for (path, value) in [
            ("/action/context/diff/bridge", json!("other")),
            ("/action/context/objects/0/bridge", json!("other")),
            (
                "/action/context/objects/0/object/ref",
                json!("gitlab:mr:pay/api!119"),
            ),
            (
                "/action/context/objects/0/object/fields/head_sha",
                json!("wrong"),
            ),
            ("/brief/place/ref", json!("gitlab:mr:pay/api!119")),
            ("/action/preconditions", json!({})),
            ("/action/payload/position/line", json!(122)),
            ("/action/payload/position", Value::Null),
            ("/action/payload/text", json!("different text")),
            ("/brief/what/gist/position/side", json!("old")),
            ("/action/payload_hash", json!("0".repeat(64))),
            (
                "/action/context/diff/diff/files/0/path",
                json!("another.rs"),
            ),
        ] {
            let p = card(|item| *item.pointer_mut(path).unwrap() = value);
            assert!(check(&p, None).is_err(), "{path}");
        }
        let p = card(|item| {
            let files = item["action"]["context"]["diff"]["diff"]["files"]
                .as_array_mut()
                .unwrap();
            files.push(files[0].clone());
        });
        assert_eq!(check(&p, None), Err(INVALID));
    }
}
