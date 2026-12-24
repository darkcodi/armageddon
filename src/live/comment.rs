//! GitLab-style rendering for `change.comment` proposals, including inline diff
//! context from a prior lookup or a read for this review.
use super::*;
use armageddon_proto::{
    RepoPath,
    payloads::{Position, Side},
    requests::{ChangeDiffResult, DiffFile, FileStatus},
    review_diff,
};
use std::num::NonZeroU32;

/// Maximum number of preceding diff rows shown above the commented line.
const MAX_CONTEXT_BEFORE: usize = 4;
/// Maximum characters shown from the original comment being replied to.
const MAX_PARENT_COMMENT_CHARS: usize = 500;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CommentDraft {
    pub text: String,
    pub position: Option<Position>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ReplyContext {
    pub author: String,
    pub text: String,
    pub position: Option<Position>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DiffLineKind {
    Context,
    Added,
    Removed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DiffRow {
    pub old_line: Option<u32>,
    pub new_line: Option<u32>,
    pub kind: DiffLineKind,
    pub text: String,
    pub target: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DiffExcerpt {
    pub path: String,
    pub old_path: Option<String>,
    pub status: FileStatus,
    pub rows: Vec<DiffRow>,
}

/// Parses a `change.comment` proposal's body into its text and optional diff
/// position. Returns `None` for non-comment proposals or unexpected JSON shapes
/// so the caller falls back to verbatim rendering and nothing approved is hidden.
pub(super) fn parse_comment(q: &Proposal) -> Option<CommentDraft> {
    if !matches!(&q.change, Change::Action(k) if k == "change.comment") {
        return None;
    }
    if q.reply.is_none() && q.body.trim_start().starts_with('{') {
        let obj: serde_json::Map<String, serde_json::Value> = serde_json::from_str(&q.body).ok()?;
        if obj
            .keys()
            .any(|k| !matches!(k.as_str(), "text" | "position"))
        {
            return None;
        }
        let text = obj.get("text")?.as_str()?.to_owned();
        let position = match obj.get("position") {
            None | Some(serde_json::Value::Null) => None,
            Some(v) => Some(serde_json::from_value::<Position>(v.clone()).ok()?),
        };
        return Some(CommentDraft { text, position });
    }
    Some(CommentDraft {
        text: q.body.clone(),
        position: None,
    })
}

/// Re-encodes edited comment prose back into the proposal body format expected
/// by the backend, preserving any diff `position`.
pub(super) fn encode_edited(q: &Proposal, draft: &CommentDraft, edited_text: &str) -> String {
    let trimmed = edited_text.trim();
    if let Some(position) = &draft.position {
        let form = serde_json::json!({
            "position": position,
            "text": trimmed,
        });
        serde_json::to_string_pretty(&form).unwrap_or_else(|_| trimmed.to_owned())
    } else if q.reply.is_none() && trimmed.starts_with('{') {
        serde_json::json!({ "text": trimmed }).to_string()
    } else {
        trimmed.to_owned()
    }
}

/// Finds the original comment (and its diff position, if any) that a reply
/// proposal is answering.
pub(super) fn find_reply_context(s: &State, q: &Proposal) -> Option<ReplyContext> {
    let reply = q.reply.as_ref()?;
    let carrier = s.carrier(q);
    let event = q.target_event().and_then(|id| s.event(id)).or_else(|| {
        s.events
            .iter()
            .rev()
            .find(|e| Some(e.connection) == carrier && e.data.key == reply.id)
    })?;
    let v1 = &event.data.target["v1"];
    let position = position_from_fields(&v1["fields"]);
    let (author, text) = if event.data.key == reply.id
        || (event.data.key.is_empty() && q.target_event() == Some(event.id))
    {
        let body = if !event.data.body.trim().is_empty() {
            event.data.body.as_str()
        } else {
            v1["text"].as_str().unwrap_or_default()
        };
        (actor_display(&v1["actor"]), body.trim().to_owned())
    } else {
        let row = v1["context"].as_array().and_then(|rows| {
            rows.iter()
                .find(|r| r["id"].as_str() == Some(reply.id.as_str()))
        })?;
        (
            actor_display(&row["actor"]),
            row["text"].as_str().unwrap_or_default().trim().to_owned(),
        )
    };
    if text.is_empty() && position.is_none() {
        return None;
    }
    Some(ReplyContext {
        author,
        text,
        position,
    })
}

fn position_from_fields(fields: &serde_json::Value) -> Option<Position> {
    let path_str = fields["path"].as_str()?;
    let path = RepoPath::try_from(path_str).ok()?;
    let line = fields["line"]
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .and_then(NonZeroU32::new)?;
    let side = match fields["side"].as_str() {
        Some("old") => Side::Old,
        _ => Side::New,
    };
    Some(Position { path, line, side })
}

fn actor_display(actor: &serde_json::Value) -> String {
    if actor["is_me"] == true {
        return "You".into();
    }
    for key in ["name", "handle"] {
        if let Some(name) = actor[key].as_str().map(str::trim).filter(|s| !s.is_empty()) {
            return name.to_owned();
        }
    }
    "Comment".into()
}

fn clip_parent_text(text: &str) -> std::borrow::Cow<'_, str> {
    if text.chars().count() <= MAX_PARENT_COMMENT_CHARS {
        return std::borrow::Cow::Borrowed(text);
    }
    let mut clipped: String = text.chars().take(MAX_PARENT_COMMENT_CHARS).collect();
    while clipped.ends_with(|c: char| c.is_whitespace()) {
        clipped.pop();
    }
    clipped.push('…');
    std::borrow::Cow::Owned(clipped)
}

fn excerpt(
    diff: &ChangeDiffResult,
    target: &domain::ReviewTarget,
    pos: &Position,
) -> Option<DiffExcerpt> {
    if !target.matches_head(diff.head_sha.as_str()) {
        return None;
    }
    let selection = review_diff::locate(&diff.files, pos).ok()??;
    extract_hunk_excerpt(selection.file, pos)
}

/// Prefer a completed agent lookup, including one that arrived while the card was open.
fn find_diff_excerpt(
    s: &State,
    target: &domain::ReviewTarget,
    pos: &Position,
) -> Option<DiffExcerpt> {
    for p in s.proposals.iter().rev() {
        if p.status != Status::Sent || !matches!(&p.change, Change::Read(k) if k == "change.diff") {
            continue;
        }
        let wire = &p.payload["wire"];
        if wire["bridge"].as_u64() != Some(target.bridge)
            || wire["request"]["params"]["ref"].as_str() != Some(&target.subject)
        {
            continue;
        }
        let result = &wire["outcome"]["result"];
        if result["head_sha"]
            .as_str()
            .is_some_and(|sha| target.matches_head(sha))
            && let Ok(diff) = serde::Deserialize::deserialize(result)
            && let Some(found) = excerpt(&diff, target, pos)
        {
            return Some(found);
        }
    }
    None
}

impl Desktop<'_> {
    pub(super) fn comment_excerpt(
        &mut self,
        b: &mut Page,
        q: &Proposal,
        pos: &Position,
    ) -> Option<DiffExcerpt> {
        use domain::DiffState;
        let target = self.s.review_target(q)?;
        if let Some(found) = find_diff_excerpt(self.s, &target, pos) {
            return Some(found);
        }
        let cached = self
            .s
            .review_diffs
            .iter()
            .find(|d| d.target == target)
            .map(|d| &d.state);
        if let Some(DiffState::Ready(diff)) = cached {
            let found = excerpt(diff, &target, pos);
            if found.is_none() {
                b.note("This line isn’t in the diff.");
                b.y += 8.;
            }
            return found;
        }
        let policy = self.s.review_permission(q)?;
        let request = |explicit| Command::ReviewDiff {
            id: q.id,
            revision: q.revision,
            explicit,
        };
        let at = domain::now();
        let button = match cached {
            Some(DiffState::Loading { until }) if *until > at => {
                b.ui.ctx()
                    .request_repaint_after(Duration::from_secs((*until - at) as u64));
                b.note("Loading diff…");
                b.y += 8.;
                return None;
            }
            Some(DiffState::HeadChanged) => {
                b.note("The current diff is for a different commit.");
                b.y += 8.;
                return None;
            }
            Some(_) => "Retry loading diff",
            None if policy == Policy::Always && self.v.requested_diffs.insert(target) => {
                (self.send)(request(false));
                return None;
            }
            None => "Load diff",
        };
        if b.t
            .ghost_button(b.ui, b.x, b.y, BTN_SM, button, Some(Icon::Code))
        {
            (self.send)(request(true));
        }
        b.y += BTN_SM + 6.;
        None
    }
}

fn extract_hunk_excerpt(file: &DiffFile, pos: &Position) -> Option<DiffExcerpt> {
    let target_line = pos.line.get();
    let mut lines = file.diff.lines().peekable();
    while let Some(header) = lines.next() {
        let Some((old_start, new_start)) = parse_hunk_starts(header) else {
            continue;
        };
        let mut old_no = old_start;
        let mut new_no = new_start;
        let mut hunk_rows = Vec::new();
        let mut target_idx = None;
        while let Some(line) = lines.next_if(|l| !l.starts_with("@@ ")) {
            if line.starts_with('\\') {
                continue;
            }
            let (kind, rest, old_line, new_line) = if let Some(rest) = line.strip_prefix(' ') {
                let row = (DiffLineKind::Context, rest, Some(old_no), Some(new_no));
                old_no = old_no.saturating_add(1);
                new_no = new_no.saturating_add(1);
                row
            } else if let Some(rest) = line.strip_prefix('-') {
                let row = (DiffLineKind::Removed, rest, Some(old_no), None);
                old_no = old_no.saturating_add(1);
                row
            } else if let Some(rest) = line.strip_prefix('+') {
                let row = (DiffLineKind::Added, rest, None, Some(new_no));
                new_no = new_no.saturating_add(1);
                row
            } else {
                continue;
            };
            let is_target = match pos.side {
                Side::New => new_line == Some(target_line),
                Side::Old => old_line == Some(target_line),
            };
            if is_target {
                target_idx = Some(hunk_rows.len());
            }
            hunk_rows.push(DiffRow {
                old_line,
                new_line,
                kind,
                text: rest.to_owned(),
                target: is_target,
            });
        }
        if let Some(idx) = target_idx {
            let start = idx.saturating_sub(MAX_CONTEXT_BEFORE);
            let rows = hunk_rows.drain(start..=idx).collect();
            return Some(DiffExcerpt {
                path: file.path.as_str().to_owned(),
                old_path: file.old_path.as_ref().map(|p| p.as_str().to_owned()),
                status: file.status,
                rows,
            });
        }
    }
    None
}

fn parse_hunk_starts(header: &str) -> Option<(u32, u32)> {
    let (positions, _) = header.strip_prefix("@@ ")?.split_once(" @@")?;
    let (left, right) = positions.split_once(' ')?;
    let parse_start = |raw: &str, sign: char| -> Option<u32> {
        let raw = raw.strip_prefix(sign)?;
        let (start, count) = raw.split_once(',').unwrap_or((raw, "1"));
        let start = start.parse::<u32>().ok()?;
        let count = count.parse::<u32>().ok()?;
        start.checked_add(u32::from(count == 0))
    };
    Some((parse_start(left, '-')?, parse_start(right, '+')?))
}

fn diff_colors(t: &Theme, kind: DiffLineKind) -> (Color32, Color32, Color32) {
    match kind {
        DiffLineKind::Added => {
            if t.dark {
                (rgb(0x1b2e25), rgb(0x1f392c), t.green)
            } else {
                (rgb(0xeaf7ee), rgb(0xdaf0e2), t.green)
            }
        }
        DiffLineKind::Removed => {
            if t.dark {
                (rgb(0x351f22), rgb(0x452529), t.danger)
            } else {
                (rgb(0xfdeced), rgb(0xfad7da), t.danger)
            }
        }
        DiffLineKind::Context => (t.bg, t.side, t.subtle),
    }
}

fn account_label(s: &State, q: &Proposal) -> Option<String> {
    let cid = s.carrier(q)?;
    let acct = s.connection(cid)?.account.trim();
    if acct.is_empty() {
        return None;
    }
    if acct.starts_with('@') {
        Some(acct.to_owned())
    } else {
        Some(format!("@{acct}"))
    }
}

/// Renders the diff and/or parent comment on their own: above the Draft editor of
/// an inline comment or reply, and for a thread to resolve.
#[allow(clippy::too_many_arguments)]
pub(super) fn render_context(
    p: &Painter,
    t: &Theme,
    x: f32,
    y: f32,
    w: f32,
    pos: Option<&Position>,
    excerpt: Option<&DiffExcerpt>,
    reply_ctx: Option<&ReplyContext>,
) -> f32 {
    let has_parent = reply_ctx.is_some_and(|r| !r.text.is_empty());
    let mut cursor = y;
    if let Some(pos) = pos {
        let header_last = excerpt.is_none() && !has_parent;
        cursor = draw_file_header(p, t, x, cursor, w, pos, excerpt, header_last);
        if let Some(ex) = excerpt {
            cursor = draw_diff_rows(p, t, x, cursor, w, pos, &ex.rows, !has_parent);
            if has_parent {
                t.rule(p, x, cursor, w);
            }
        }
    }
    if let Some(parent) = reply_ctx
        && !parent.text.is_empty()
    {
        cursor = draw_parent_comment(p, t, x, cursor, w, parent, pos.is_none(), true);
    }
    if cursor > y {
        let frame = rect(x, y, w, cursor - y);
        p.rect_stroke(frame, RADIUS_MD, (1., t.line), StrokeKind::Inside);
    }
    cursor
}

/// Renders a GitLab-style merge request comment card (with optional file header,
/// diff code snippet, and original comment when replying).
#[allow(clippy::too_many_arguments)]
pub(super) fn render_comment(
    p: &Painter,
    t: &Theme,
    s: &State,
    q: &Proposal,
    draft: &CommentDraft,
    pos: Option<&Position>,
    excerpt: Option<&DiffExcerpt>,
    reply_ctx: Option<&ReplyContext>,
    x: f32,
    y: f32,
    w: f32,
) -> f32 {
    let mut cursor = y;
    let account = account_label(s, q);
    let has_parent = reply_ctx.is_some_and(|r| !r.text.is_empty());
    if let Some(pos) = pos {
        cursor = draw_file_header(p, t, x, cursor, w, pos, excerpt, false);
        if let Some(ex) = excerpt {
            cursor = draw_diff_rows(p, t, x, cursor, w, pos, &ex.rows, false);
            t.rule(p, x, cursor, w);
        }
    }
    if let Some(parent) = reply_ctx
        && !parent.text.is_empty()
    {
        cursor = draw_parent_comment(p, t, x, cursor, w, parent, pos.is_none(), false);
        t.rule(p, x, cursor, w);
    }
    if has_parent {
        cursor = draw_reply_body(p, t, x, cursor, w, account.as_deref(), &draft.text);
    } else if let Some(pos) = &draft.position {
        cursor = draw_comment_body(
            p,
            t,
            x,
            cursor,
            w,
            account.as_deref(),
            Some(pos),
            false,
            &draft.text,
        );
    } else {
        let is_reply = q.reply.is_some();
        let has_header = account.is_some();
        if let Some(acct) = account.as_deref() {
            cursor = draw_note_header(p, t, x, cursor, w, acct, is_reply, pos.is_none());
        }
        cursor = draw_comment_body(
            p,
            t,
            x,
            cursor,
            w,
            None,
            None,
            pos.is_none() && !has_header,
            &draft.text,
        );
    }
    let frame = rect(x, y, w, cursor - y);
    p.rect_stroke(frame, RADIUS_MD, (1., t.line), StrokeKind::Inside);
    cursor
}

#[allow(clippy::too_many_arguments)]
fn draw_file_header(
    p: &Painter,
    t: &Theme,
    x: f32,
    y: f32,
    w: f32,
    pos: &Position,
    excerpt: Option<&DiffExcerpt>,
    round_bottom: bool,
) -> f32 {
    let h = 34.;
    let r = rect(x, y, w, h);
    let radii = CornerRadius {
        nw: RADIUS_MD,
        ne: RADIUS_MD,
        sw: if round_bottom { RADIUS_MD } else { 0 },
        se: if round_bottom { RADIUS_MD } else { 0 },
    };
    p.rect_filled(r, radii, t.side);
    if !round_bottom {
        t.rule(p, x, r.bottom(), w);
    }
    let cy = r.center().y;
    icon(p, Icon::Code, pos2(x + 17., cy), 14., t.muted);

    let line_badge = match pos.side {
        Side::New => format!("Line {}", pos.line),
        Side::Old => format!("Old line {}", pos.line),
    };
    let badge_text_w = measure(p, &line_badge, 12., "M");
    let badge_w = badge_text_w + 14.;
    let badge_h = 20.;
    let badge_r = rect(x + w - 10. - badge_w, cy - badge_h / 2., badge_w, badge_h);
    p.rect_filled(badge_r, RADIUS_SM, t.hover);
    label(p, badge_r.left() + 7., cy, &line_badge, 12., "M", t.muted);

    let raw_path = match excerpt.and_then(|ex| ex.old_path.as_deref()) {
        Some(old) if old != pos.path.as_str() => format!("{old} → {}", pos.path.as_str()),
        _ => pos.path.as_str().to_owned(),
    };
    let shown_path = visible(p, &raw_path, true);
    let path_x = x + 31.;
    let path_w = (badge_r.left() - path_x - 10.).max(40.);
    let mut path_job = text::LayoutJob::simple_singleline(
        shown_path.into_owned(),
        FontId::new(12.5, FontFamily::Monospace),
        t.text,
    );
    path_job.wrap = text::TextWrapping::truncate_at_width(path_w);
    separate(&mut path_job);
    let path_galley = p.layout_job(path_job);
    p.galley(
        pos2(path_x, cy - path_galley.size().y / 2.),
        path_galley,
        t.text,
    );
    r.bottom()
}

#[allow(clippy::too_many_arguments)]
fn draw_note_header(
    p: &Painter,
    t: &Theme,
    x: f32,
    y: f32,
    w: f32,
    account: &str,
    is_reply: bool,
    round_top: bool,
) -> f32 {
    let h = 28.;
    let r = rect(x, y, w, h);
    let radii = CornerRadius {
        nw: if round_top { RADIUS_MD } else { 0 },
        ne: if round_top { RADIUS_MD } else { 0 },
        sw: 0,
        se: 0,
    };
    p.rect_filled(r, radii, t.side);
    t.rule(p, x, r.bottom(), w);
    let cy = r.center().y;
    icon(p, Icon::GitLab, pos2(x + 17., cy), 14., t.muted);
    let mut cursor_x = x + 30.;
    let shown = visible(p, account, false);
    let aw = label(p, cursor_x, cy, &shown, 12.5, "M", t.text);
    cursor_x += aw + 6.;
    let verb = if is_reply { "replied" } else { "commented" };
    label(p, cursor_x, cy, verb, 12.5, "R", t.muted);
    r.bottom()
}

#[allow(clippy::too_many_arguments)]
fn draw_parent_comment(
    p: &Painter,
    t: &Theme,
    x: f32,
    y: f32,
    w: f32,
    parent: &ReplyContext,
    round_top: bool,
    round_bottom: bool,
) -> f32 {
    let pad_x = 14.;
    let pad_top = 10.;
    let pad_bottom = 11.;
    let bg = p.add(Shape::Noop);
    let mut cursor = y + pad_top;
    let cy = cursor + 8.;
    let shown_author = visible(p, &parent.author, false);
    let aw = label(p, x + pad_x, cy, &shown_author, 12.5, "M", t.text);
    let phrase = match &parent.position {
        Some(pos) => match pos.side {
            Side::New => format!("commented on line {}", pos.line),
            Side::Old => format!("commented on old line {}", pos.line),
        },
        None => "commented".into(),
    };
    label(p, x + pad_x + aw + 6., cy, &phrase, 12.5, "R", t.muted);
    cursor += 21.;
    let clipped = clip_parent_text(&parent.text);
    let shown = visible(p, &clipped, false);
    cursor = para(
        p,
        x + pad_x,
        cursor,
        (w - pad_x * 2.).max(40.),
        &shown,
        14.,
        t.ink,
    );
    cursor += pad_bottom;
    let r = rect(x, y, w, cursor - y);
    let radii = CornerRadius {
        nw: if round_top { RADIUS_MD } else { 0 },
        ne: if round_top { RADIUS_MD } else { 0 },
        sw: if round_bottom { RADIUS_MD } else { 0 },
        se: if round_bottom { RADIUS_MD } else { 0 },
    };
    p.set(bg, Shape::rect_filled(r, radii, t.side));
    cursor
}

fn draw_reply_body(
    p: &Painter,
    t: &Theme,
    x: f32,
    y: f32,
    w: f32,
    account: Option<&str>,
    text: &str,
) -> f32 {
    let pad_x = 14.;
    let pad_top = 11.;
    let pad_bottom = 12.;
    let bg = p.add(Shape::Noop);
    let mut cursor = y + pad_top;
    let cy = cursor + 8.;
    icon(p, Icon::GitLab, pos2(x + pad_x + 6., cy), 13., t.muted);
    let mut cx = x + pad_x + 19.;
    if let Some(acct) = account {
        let shown = visible(p, acct, false);
        let aw = label(p, cx, cy, &shown, 12.5, "M", t.text);
        cx += aw + 6.;
        label(p, cx, cy, "replied", 12.5, "R", t.muted);
    } else {
        label(p, cx, cy, "Your reply", 12.5, "M", t.muted);
    }
    cursor += 22.;
    let shown = visible(p, text, false);
    cursor = para(
        p,
        x + pad_x,
        cursor,
        (w - pad_x * 2.).max(40.),
        &shown,
        15.,
        t.text,
    );
    cursor += pad_bottom;
    let body_r = rect(x, y, w, cursor - y);
    let radii = CornerRadius {
        nw: 0,
        ne: 0,
        sw: RADIUS_MD,
        se: RADIUS_MD,
    };
    p.set(bg, Shape::rect_filled(body_r, radii, t.bg));
    cursor
}

#[allow(clippy::too_many_arguments)]
fn draw_diff_rows(
    p: &Painter,
    t: &Theme,
    x: f32,
    y: f32,
    w: f32,
    pos: &Position,
    rows: &[DiffRow],
    round_bottom: bool,
) -> f32 {
    let max_no = rows
        .iter()
        .flat_map(|r| [r.old_line, r.new_line])
        .flatten()
        .max()
        .unwrap_or(pos.line.get());
    let digits = max_no.to_string().len().max(2);
    let col_w = (digits as f32 * 7.5 + 15.).ceil();
    let gutter_w = col_w * 2.;
    let sign_w = 18.;
    let pad_r = 12.;
    let code_x = x + gutter_w + sign_w;
    let code_w = (w - gutter_w - sign_w - pad_r).max(40.);
    let code_size = 12.5;
    let line_h = 19.;

    let mut cursor = y;
    let total = rows.len();
    for (idx, row) in rows.iter().enumerate() {
        let is_last = idx + 1 == total;
        let shown = visible(p, &row.text, true);
        let mut job = text::LayoutJob::simple(
            shown.into_owned(),
            FontId::new(code_size, FontFamily::Monospace),
            t.text,
            code_w,
        );
        if let Some(first) = job.sections.first_mut() {
            first.format.line_height = Some(line_h);
        }
        separate(&mut job);
        let galley = p.layout_job(job);
        let row_h = (galley.size().y + 4.).max(22.);
        let row_r = rect(x, cursor, w, row_h);
        let (row_bg, gutter_bg, sign_color) = diff_colors(t, row.kind);
        let radii = if round_bottom && is_last {
            CornerRadius {
                nw: 0,
                ne: 0,
                sw: RADIUS_MD,
                se: RADIUS_MD,
            }
        } else {
            CornerRadius::ZERO
        };
        p.rect_filled(row_r, radii, row_bg);
        let gutter_radii = if round_bottom && is_last {
            CornerRadius {
                nw: 0,
                ne: 0,
                sw: RADIUS_MD,
                se: 0,
            }
        } else {
            CornerRadius::ZERO
        };
        p.rect_filled(rect(x, cursor, gutter_w, row_h), gutter_radii, gutter_bg);
        if row.target {
            p.rect_filled(rect(x + 1., cursor, 3., row_h), 0, t.orange);
        }

        let num_y = cursor + 2. + line_h * 0.46;
        if let Some(n) = row.old_line {
            let color = if row.target && pos.side == Side::Old {
                t.orange
            } else {
                t.subtle
            };
            p.text(
                pos2(x + col_w - 6., num_y),
                Align2::RIGHT_CENTER,
                n.to_string(),
                FontId::new(11.5, FontFamily::Monospace),
                color,
            );
        }
        if let Some(n) = row.new_line {
            let color = if row.target && pos.side == Side::New {
                t.orange
            } else {
                t.subtle
            };
            p.text(
                pos2(x + gutter_w - 6., num_y),
                Align2::RIGHT_CENTER,
                n.to_string(),
                FontId::new(11.5, FontFamily::Monospace),
                color,
            );
        }
        let sign = match row.kind {
            DiffLineKind::Added => "+",
            DiffLineKind::Removed => "-",
            DiffLineKind::Context => "",
        };
        if !sign.is_empty() {
            p.text(
                pos2(x + gutter_w + sign_w / 2., num_y),
                Align2::CENTER_CENTER,
                sign,
                FontId::new(code_size, FontFamily::Monospace),
                sign_color,
            );
        }
        p.galley(pos2(code_x, cursor + 2.), galley, t.text);
        cursor += row_h;
    }
    // Hairline separating line-number gutter from code.
    p.vline(x + gutter_w, y..=cursor, (1., t.line));
    cursor
}

#[allow(clippy::too_many_arguments)]
fn draw_comment_body(
    p: &Painter,
    t: &Theme,
    x: f32,
    y: f32,
    w: f32,
    account: Option<&str>,
    pos: Option<&Position>,
    round_top: bool,
    text: &str,
) -> f32 {
    let pad_x = 14.;
    let pad_top = if pos.is_some() { 11. } else { 9. };
    let pad_bottom = if pos.is_some() { 12. } else { 10. };
    let bg = p.add(Shape::Noop);
    let mut cursor = y + pad_top;
    if let Some(pos) = pos {
        let cy = cursor + 8.;
        let mut cx = x + pad_x;
        if let Some(acct) = account {
            let shown = visible(p, acct, false);
            let aw = label(p, cx, cy, &shown, 12.5, "M", t.text);
            cx += aw + 6.;
            let phrase = match pos.side {
                Side::New => format!("commented on line {}", pos.line),
                Side::Old => format!("commented on old line {}", pos.line),
            };
            label(p, cx, cy, &phrase, 12.5, "R", t.muted);
        } else {
            let phrase = match pos.side {
                Side::New => format!("Comment on line {}", pos.line),
                Side::Old => format!("Comment on old line {}", pos.line),
            };
            label(p, cx, cy, &phrase, 12.5, "M", t.muted);
        }
        cursor += 22.;
    }
    let shown = visible(p, text, false);
    cursor = para(
        p,
        x + pad_x,
        cursor,
        (w - pad_x * 2.).max(40.),
        &shown,
        15.,
        t.text,
    );
    cursor += pad_bottom;
    let body_r = rect(x, y, w, cursor - y);
    let radii = CornerRadius {
        nw: if round_top { RADIUS_MD } else { 0 },
        ne: if round_top { RADIUS_MD } else { 0 },
        sw: RADIUS_MD,
        se: RADIUS_MD,
    };
    p.set(bg, Shape::rect_filled(body_r, radii, t.bg));
    cursor
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use serde_json::json;

    fn sample_diff_proposal(bridge: Id, mr_ref: &str, head_sha: &str, diff: &str) -> Proposal {
        Proposal {
            id: 10,
            stream: 1,
            change: Change::Read("change.diff".into()),
            status: Status::Sent,
            payload: json!({
                "wire": {
                    "bridge": bridge,
                    "request": { "kind": "change.diff", "params": { "ref": mr_ref } },
                    "outcome": {
                        "result": {
                            "head_sha": head_sha,
                            "base_sha": "0000000000000000000000000000000000000000",
                            "files": [{
                                "path": "src/checkout/retry.rs",
                                "old_path": null,
                                "status": "modified",
                                "diff": diff
                            }]
                        }
                    }
                }
            }),
            ..Default::default()
        }
    }

    #[test]
    fn parses_inline_plain_and_braced_comments_and_rejects_unknown_keys() {
        let inline = Proposal {
            change: Change::Action("change.comment".into()),
            body: json!({
                "position": { "path": "src/retry.rs", "line": 42, "side": "new" },
                "text": "Cap total wait too."
            })
            .to_string(),
            ..Default::default()
        };
        let draft = parse_comment(&inline).unwrap();
        assert_eq!(draft.text, "Cap total wait too.");
        let pos = draft.position.as_ref().unwrap();
        assert_eq!(pos.path.as_str(), "src/retry.rs");
        assert_eq!(pos.line.get(), 42);
        assert_eq!(pos.side, Side::New);

        let reencoded = encode_edited(&inline, &draft, "Updated text");
        let reparsed: serde_json::Value = serde_json::from_str(&reencoded).unwrap();
        assert_eq!(reparsed["text"], "Updated text");
        assert_eq!(reparsed["position"]["path"], "src/retry.rs");
        assert_eq!(reparsed["position"]["line"], 42);
        assert_eq!(reparsed["position"]["side"], "new");

        let braced = Proposal {
            change: Change::Action("change.comment".into()),
            body: json!({ "text": "{literal}" }).to_string(),
            ..Default::default()
        };
        let draft = parse_comment(&braced).unwrap();
        assert_eq!(draft.text, "{literal}");
        assert!(draft.position.is_none());
        assert_eq!(
            encode_edited(&braced, &draft, "{still}"),
            json!({ "text": "{still}" }).to_string()
        );

        let extra_key = Proposal {
            change: Change::Action("change.comment".into()),
            body: json!({ "text": "hi", "extra": 1 }).to_string(),
            ..Default::default()
        };
        assert!(parse_comment(&extra_key).is_none());

        let non_comment = Proposal {
            change: Change::Action("message.send".into()),
            body: "hello".into(),
            ..Default::default()
        };
        assert!(parse_comment(&non_comment).is_none());
    }

    #[test]
    fn finds_matching_diff_excerpt_and_rejects_stale_head_sha() {
        let sha = "a41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e";
        let diff = concat!(
            "@@ -38,5 +38,5 @@ fn send() {\n",
            " fn send(req: Request) -> Result<Response> {\n",
            "-    let deadline = Instant::now() + Duration::from_secs(5);\n",
            "     for attempt in 0..MAX_RETRIES {\n",
            "+        let deadline = Instant::now() + Duration::from_secs(5);\n",
            "         match try_once(&req, deadline) {\n",
            "             Ok(resp) => return Ok(resp),\n",
        );
        let mut s = State::default();
        s.proposals
            .push(sample_diff_proposal(7, "gitlab:mr:acme/web!312", sha, diff));

        let mut q = Proposal {
            id: 11,
            stream: 1,
            change: Change::Action("change.comment".into()),
            item: Some(domain::Item {
                connection: 7,
                id: "gitlab:mr:acme/web!312".into(),
                ..Default::default()
            }),
            payload: json!({
                "binding": { "basis": { "item": { "head_sha": sha } } }
            }),
            body: json!({
                "position": { "path": "src/checkout/retry.rs", "line": 40, "side": "new" },
                "text": "Good catch."
            })
            .to_string(),
            ..Default::default()
        };
        let draft = parse_comment(&q).unwrap();
        let pos = draft.position.as_ref().unwrap();
        let excerpt = find_diff_excerpt(&s, &s.review_target(&q).unwrap(), pos).unwrap();
        assert_eq!(excerpt.path, "src/checkout/retry.rs");
        assert_eq!(excerpt.rows.len(), 4);
        assert!(excerpt.rows.last().unwrap().target);
        assert_eq!(excerpt.rows.last().unwrap().new_line, Some(40));
        assert_eq!(excerpt.rows.last().unwrap().kind, DiffLineKind::Added);
        assert_eq!(
            excerpt.rows.last().unwrap().text,
            "        let deadline = Instant::now() + Duration::from_secs(5);"
        );

        // Stale commit must not show code from a different head_sha.
        q.payload["binding"]["basis"]["item"]["head_sha"] =
            json!("ffffffffffffffffffffffffffffffffffffffff");
        assert!(find_diff_excerpt(&s, &s.review_target(&q).unwrap(), pos).is_none());
    }

    #[test]
    fn old_side_position_targets_removed_line() {
        let sha = "a41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e";
        let diff = concat!(
            "@@ -38,3 +38,3 @@ fn send() {\n",
            " fn send(req: Request) -> Result<Response> {\n",
            "-    let deadline = Instant::now() + Duration::from_secs(5);\n",
            "+    let deadline = Instant::now() + Duration::from_secs(2);\n",
            "     for attempt in 0..MAX_RETRIES {\n",
        );
        let mut s = State::default();
        s.proposals
            .push(sample_diff_proposal(7, "gitlab:mr:acme/web!312", sha, diff));
        let q = Proposal {
            id: 12,
            stream: 1,
            change: Change::Action("change.comment".into()),
            item: Some(domain::Item {
                connection: 7,
                id: "gitlab:mr:acme/web!312".into(),
                ..Default::default()
            }),
            payload: json!({
                "binding": { "basis": { "item": { "head_sha": sha } } }
            }),
            body: json!({
                "position": { "path": "src/checkout/retry.rs", "line": 39, "side": "old" },
                "text": "Why shorten the timeout?"
            })
            .to_string(),
            ..Default::default()
        };
        let draft = parse_comment(&q).unwrap();
        let pos = draft.position.as_ref().unwrap();
        let excerpt = find_diff_excerpt(&s, &s.review_target(&q).unwrap(), pos).unwrap();
        assert_eq!(excerpt.rows.len(), 2);
        let target = excerpt.rows.last().unwrap();
        assert!(target.target);
        assert_eq!(target.old_line, Some(39));
        assert_eq!(target.new_line, None);
        assert_eq!(target.kind, DiffLineKind::Removed);
    }

    #[test]
    fn inline_comment_card_renders_code_lines_and_escapes_untrusted_text() {
        let sha = "a41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e";
        let diff = concat!(
            "@@ -38,4 +38,4 @@ fn send() {\n",
            " fn send(req: Request) -> Result<Response> {\n",
            "-    let deadline = old();\n",
            "     for attempt in 0..MAX_RETRIES {\n",
            "+        let deadline = new_\u{202e}timeout();\n",
            "         try_once(&req, deadline)?;\n",
        );
        let mut s = State::default();
        s.connections.push(Connection {
            id: 7,
            source: Source::GitLab,
            name: "GitLab".into(),
            account: "alice".into(),
            ..Default::default()
        });
        s.proposals
            .push(sample_diff_proposal(7, "gitlab:mr:acme/web!312", sha, diff));
        let q = Proposal {
            id: 20,
            stream: 1,
            revision: 2,
            change: Change::Action("change.comment".into()),
            item: Some(domain::Item {
                connection: 7,
                id: "gitlab:mr:acme/web!312".into(),
                ..Default::default()
            }),
            payload: json!({
                "binding": { "basis": { "item": { "head_sha": sha } } }
            }),
            target: "GitLab · !312".into(),
            body: json!({
                "position": { "path": "src/checkout/retry.rs", "line": 40, "side": "new" },
                "text": "Cap total wait \u{202e}here."
            })
            .to_string(),
            status: Status::Pending,
            ..Default::default()
        };

        for dark in [false, true] {
            let ctx = Context::default();
            setup(&ctx);
            let t = Theme::new(dark);
            let mut live = Live::new(&ctx);
            let mut send = |_cmd| {};
            let mut out = ctx.run_ui(RawInput::default(), |ui| {
                let mut page = Page {
                    ui,
                    t: &t,
                    x: 20.,
                    y: 20.,
                    w: 640.,
                };
                let mut desktop = Desktop {
                    v: &mut live,
                    s: &s,
                    send: &mut send,
                    reasons: BTreeMap::new(),
                };
                desktop.card(&mut page, &q);
            });
            out.textures_delta.clear();

            let texts: Vec<String> = out
                .shapes
                .iter()
                .filter_map(|cs| match &cs.shape {
                    Shape::Text(text) => Some(text.galley.text().to_owned()),
                    _ => None,
                })
                .collect();
            assert!(
                texts.iter().any(|s| s == "src/checkout/retry.rs"),
                "dark={dark}: {texts:?}"
            );
            assert!(
                texts.iter().any(|s| s == "Line 40"),
                "dark={dark}: {texts:?}"
            );
            assert!(
                texts.iter().any(|s| s.contains("new_\\u{202e}timeout()")),
                "code bidi must be escaped (dark={dark}): {texts:?}"
            );
            assert!(
                texts.iter().any(|s| s == "Cap total wait \\u{202e}here."),
                "comment bidi must be escaped (dark={dark}): {texts:?}"
            );
            assert!(
                texts.iter().any(|s| s == "@alice"),
                "dark={dark}: {texts:?}"
            );
            assert!(
                texts.iter().any(|s| s == "commented on line 40"),
                "dark={dark}: {texts:?}"
            );
            // Raw JSON must not be displayed.
            assert!(
                !texts.iter().any(|s| s.contains("\"position\"")),
                "raw JSON leaked (dark={dark}): {texts:?}"
            );
        }
    }

    #[test]
    fn editing_inline_comment_edits_prose_and_preserves_position_json() {
        let ctx = Context::default();
        setup(&ctx);
        let t = Theme::new(false);
        let mut live = Live::new(&ctx);
        let s = State::default();
        let q = Proposal {
            id: 30,
            stream: 1,
            revision: 4,
            change: Change::Action("change.comment".into()),
            target: "GitLab · !312".into(),
            body: json!({
                "position": { "path": "src/checkout/retry.rs", "line": 40, "side": "new" },
                "text": "Original note."
            })
            .to_string(),
            status: Status::Pending,
            ..Default::default()
        };

        // Simulate clicking Edit by checking pre-populated draft text via render + Save draft.
        live.edits.insert(
            30,
            TextEditState {
                revision: 4,
                body: "Updated note.".into(),
                scope: None,
            },
        );
        let mut sent = Vec::new();
        let mut save_rect = None;
        let mut out = ctx.run_ui(RawInput::default(), |ui| {
            let mut page = Page {
                ui,
                t: &t,
                x: 20.,
                y: 20.,
                w: 640.,
            };
            let mut desktop = Desktop {
                v: &mut live,
                s: &s,
                send: &mut |cmd| sent.push(cmd),
                reasons: BTreeMap::new(),
            };
            desktop.card(&mut page, &q);
        });
        out.textures_delta.clear();
        for cs in &out.shapes {
            if let Shape::Text(text) = &cs.shape
                && text.galley.text() == "Save draft"
            {
                save_rect = Some(Rect::from_min_size(text.pos, text.galley.size()));
            }
        }
        let pos = save_rect.unwrap().center();
        for pressed in [true, false] {
            let mut input = RawInput::default();
            input.events.push(Event::PointerMoved(pos));
            input.events.push(Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            });
            let mut out = ctx.run_ui(input, |ui| {
                let mut page = Page {
                    ui,
                    t: &t,
                    x: 20.,
                    y: 20.,
                    w: 640.,
                };
                let mut desktop = Desktop {
                    v: &mut live,
                    s: &s,
                    send: &mut |cmd| sent.push(cmd),
                    reasons: BTreeMap::new(),
                };
                desktop.card(&mut page, &q);
            });
            out.textures_delta.clear();
        }
        let Some(Command::Edit { id, revision, body }) = sent.pop() else {
            panic!("expected Command::Edit");
        };
        assert_eq!((id, revision), (30, 4));
        let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(parsed["text"], "Updated note.");
        assert_eq!(parsed["position"]["path"], "src/checkout/retry.rs");
        assert_eq!(parsed["position"]["line"], 40);
        assert_eq!(parsed["position"]["side"], "new");
    }

    #[test]
    fn reply_card_renders_original_comment_and_attached_code_for_direct_and_thread_context() {
        let sha = "a41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e";
        let diff = concat!(
            "@@ -38,4 +38,4 @@ fn send() {\n",
            " fn send(req: Request) -> Result<Response> {\n",
            "-    let conn = pool.get()?;\n",
            "     for attempt in 0..MAX_RETRIES {\n",
            "+        let conn = pool.connect(timeout)?;\n",
            "         try_once(&conn, &req)?;\n",
        );
        let mut s = State::default();
        s.connections.push(Connection {
            id: 7,
            source: Source::GitLab,
            name: "GitLab".into(),
            account: "alex".into(),
            ..Default::default()
        });
        s.proposals
            .push(sample_diff_proposal(7, "gitlab:mr:acme/web!312", sha, diff));
        s.events.push(domain::Event {
            id: 50,
            connection: 7,
            source: Source::GitLab,
            data: domain::Delivery {
                key: "gitlab:note:acme/web!312:40719".into(),
                body: "Follow-up question.".into(),
                target: json!({
                    "v1": {
                        "id": "gitlab:note:acme/web!312:40719",
                        "kind": "change.commented",
                        "subject": "gitlab:mr:acme/web!312",
                        "actor": { "name": "Sam Patel" },
                        "fields": {
                            "head_sha": sha,
                            "path": "src/checkout/retry.rs",
                            "line": 40
                        },
                        "context": [{
                            "id": "gitlab:note:acme/web!312:40718",
                            "text": "Why open a fresh connection per retry?",
                            "actor": { "name": "Dana Kim" }
                        }]
                    }
                }),
                ..Default::default()
            }
            .into(),
            ..Default::default()
        });

        // Case 1: Replying to an earlier note in the thread context.
        let q = Proposal {
            id: 60,
            stream: 1,
            change: Change::Action("change.comment".into()),
            events: vec![50],
            reply: Some(domain::Reply {
                id: "gitlab:note:acme/web!312:40718".into(),
                title: "Reply to Dana Kim on Keep one connection per attempt".into(),
            }),
            target: "GitLab · !312".into(),
            body: "Two attempts sharing a connection share its timeout.".into(),
            status: Status::Pending,
            ..Default::default()
        };
        let parent = find_reply_context(&s, &q).unwrap();
        assert_eq!(parent.author, "Dana Kim");
        assert_eq!(parent.text, "Why open a fresh connection per retry?");
        assert_eq!(parent.position.as_ref().unwrap().line.get(), 40);

        let card = |q: &Proposal, dark: bool| {
            let ctx = Context::default();
            setup(&ctx);
            let t = Theme::new(dark);
            let mut live = Live::new(&ctx);
            let mut send = |_cmd| {};
            let mut out = ctx.run_ui(RawInput::default(), |ui| {
                let mut page = Page {
                    ui,
                    t: &t,
                    x: 20.,
                    y: 20.,
                    w: 640.,
                };
                let mut desktop = Desktop {
                    v: &mut live,
                    s: &s,
                    send: &mut send,
                    reasons: BTreeMap::new(),
                };
                desktop.card(&mut page, q);
            });
            out.textures_delta.clear();

            out.shapes
                .iter()
                .filter_map(|cs| match &cs.shape {
                    Shape::Text(text) => Some(text.galley.text().to_owned()),
                    _ => None,
                })
                .collect::<Vec<String>>()
        };
        for dark in [false, true] {
            let texts = card(&q, dark);
            for want in [
                "src/checkout/retry.rs",
                "Line 40",
                "Dana Kim",
                "commented on line 40",
                "Why open a fresh connection per retry?",
                "@alex",
                "replied",
                "Two attempts sharing a connection share its timeout.",
            ] {
                assert!(
                    texts.iter().any(|s| s == want),
                    "missing {want:?} (dark={dark}): {texts:?}"
                );
            }
            assert!(
                texts.iter().any(|s| s.contains("pool.connect(timeout)")),
                "missing diff code line (dark={dark}): {texts:?}"
            );
        }

        // Case 2: The same thread is to be resolved. There is no text to show or edit.
        let q = Proposal {
            change: Change::Action(gitlab_bridge::actions::RESOLVE.into()),
            reply: Some(domain::Reply {
                id: "gitlab:note:acme/web!312:40718".into(),
                title: "Resolve Dana Kim’s thread on Keep one connection per attempt".into(),
            }),
            body: "resolve".into(),
            ..q
        };
        for dark in [false, true] {
            let texts = card(&q, dark);
            for want in [
                "Resolve Dana Kim’s thread on Keep one connection per attempt",
                "acme/web!312",
                "src/checkout/retry.rs",
                "Line 40",
                "Why open a fresh connection per retry?",
                "Reject",
                "Approve",
            ] {
                assert!(
                    texts.iter().any(|s| s == want),
                    "missing {want:?} (dark={dark}): {texts:?}"
                );
            }
            for odd in ["resolve", "replied", "Edit"] {
                assert!(!texts.iter().any(|s| s == odd), "{odd:?} in {texts:?}");
            }
        }
    }
}
