//! Lightweight Markdown parser and renderer for agent messages.
//!
//! Only used for agent prose (The Sorting Hat, Lead, Subagents). Approval cards
//! and raw provider payloads deliberately stay on plain/verbatim rendering so
//! nothing being approved or audited can be hidden or altered by formatting.
use super::*;
use std::ops::Range;
use url::Url;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Style<'a> {
    bold: bool,
    italic: bool,
    code: bool,
    strike: bool,
    /// The web address that it opens.
    link: Option<&'a str>,
}

#[derive(Debug, PartialEq, Eq)]
struct Span<'a> {
    text: String,
    style: Style<'a>,
}

#[derive(Debug, PartialEq, Eq)]
enum Block {
    Paragraph(String),
    Heading {
        level: u8,
        text: String,
    },
    Code {
        lang: String,
        body: String,
    },
    ListItem {
        indent: usize,
        marker: String,
        text: String,
    },
    Quote(String),
    Rule,
    Table {
        headers: Vec<String>,
        rows: Vec<Vec<String>>,
    },
}

/// Renders Markdown into `p` starting at `(x, y)` within `w`, returning the
/// bottom `y` coordinate.
#[allow(clippy::too_many_arguments)]
pub fn markdown<'a>(
    ink: impl Into<Ink<'a>>,
    t: &Theme,
    x: f32,
    y: f32,
    w: f32,
    s: &str,
    size: f32,
    c: Color32,
) -> f32 {
    let ink = ink.into();
    let p = ink.painter();
    if s.is_empty() {
        return y;
    }
    let blocks = parse_blocks(s);
    if blocks.is_empty() {
        return y;
    }
    let mut cursor = y;
    let gap = (size * 0.55).round();
    for (i, b) in blocks.iter().enumerate() {
        if i > 0 {
            let prev = blocks.get(i - 1);
            let spacing = match (prev, b) {
                (Some(Block::ListItem { .. }), Block::ListItem { .. }) => (size * 0.25).round(),
                (_, Block::Heading { .. }) => (size * 0.85).round(),
                (Some(Block::Heading { .. }), _) => (size * 0.35).round(),
                _ => gap,
            };
            cursor += spacing;
        }
        cursor = match b {
            Block::Paragraph(text) => render_inline(ink, t, x, cursor, w, text, size, c, false),
            Block::Heading { level, text } => {
                let h_size = match level {
                    1 => size + 5.,
                    2 => size + 3.,
                    3 => size + 1.5,
                    _ => size,
                };
                render_inline(ink, t, x, cursor, w, text, h_size, t.text, true)
            }
            Block::Code { lang, body } => render_code_block(ink, t, x, cursor, w, lang, body, size),
            Block::ListItem {
                indent,
                marker,
                text,
            } => render_list_item(ink, t, x, cursor, w, *indent, marker, text, size, c),
            Block::Quote(text) => render_quote(ink, t, x, cursor, w, text, size),
            Block::Rule => {
                let mid = cursor + 6.;
                t.rule(p, x, mid, w);
                cursor + 12.
            }
            Block::Table { headers, rows } => {
                render_table(ink, t, x, cursor, w, headers, rows, size, c)
            }
        };
    }
    cursor
}

/// Strips inline Markdown syntax from a single-line preview (e.g. a question row).
pub fn plain_text(s: &str) -> String {
    let trimmed = s.trim_start();
    let line = strip_heading_prefix(trimmed)
        .map(|(_, rest)| rest)
        .or_else(|| strip_quote_prefix(trimmed))
        .or_else(|| strip_list_prefix(trimmed).map(|(_, _, rest)| rest))
        .unwrap_or(trimmed);
    let spans = parse_inline(line);
    let mut out = String::with_capacity(line.len());
    for span in spans {
        out.push_str(&span.text);
    }
    out
}

fn render_inline(
    ink: Ink,
    t: &Theme,
    x: f32,
    y: f32,
    w: f32,
    text: &str,
    size: f32,
    c: Color32,
    force_bold: bool,
) -> f32 {
    let p = ink.painter();
    let spans = parse_inline(text);
    lay_out(p, t, &spans, w, size, c, force_bold).paint(ink, pos2(x, y), c)
}

/// Lays spans out in order, each with its own look and what it links to.
fn lay_out(
    p: &Painter,
    t: &Theme,
    spans: &[Span],
    width: f32,
    size: f32,
    color: Color32,
    force_bold: bool,
) -> Prose {
    let line_height = Some(size * 1.52);
    let mut job = text::LayoutJob {
        wrap: text::TextWrapping::wrap_at_width(width),
        ..Default::default()
    };
    let mut links: Vec<(Range<usize>, Url)> = Vec::new();
    let mut chars = 0;
    for span in spans {
        if span.text.is_empty() {
            continue;
        }
        let format = text_format(t, span.style, size, color, line_height, force_bold);
        let mut part = text::LayoutJob::single_section(span.text.clone(), format);
        part.wrap.max_width = width;
        characters::order(p, &mut part);
        let (offset, start) = (job.text.len(), chars);
        chars += part.text.chars().count();
        job.text.push_str(&part.text);
        for mut section in part.sections {
            section.byte_range.start.0 += offset;
            section.byte_range.end.0 += offset;
            job.sections.push(section);
        }
        if let Some(url) = span.style.link.and_then(links::web) {
            match links.last_mut() {
                // One link, with code or bold words in it.
                Some((range, last)) if range.end == start && *last == url => range.end = chars,
                _ => links.push((start..chars, url)),
            }
        }
    }
    Prose::new(p.layout_job(job), links, t.orange)
}

/// Text as it was written, in which only web addresses become links.
pub fn linked(p: &Painter, t: &Theme, s: &str, width: f32, size: f32, c: Color32) -> Prose {
    let mut spans = Vec::new();
    let (mut rest, mut before) = (s, None);
    while !rest.is_empty() {
        let (style, len) = match links::address(rest).filter(|_| is_word_boundary(before)) {
            Some(url) => (link_to(url), url.len()),
            None => (Style::default(), plain_len(rest, &[])),
        };
        let (part, after) = rest.split_at_checked(len).unwrap_or((rest, ""));
        push_span(&mut spans, part, style);
        (rest, before) = (after, part.chars().next_back());
    }
    lay_out(p, t, &spans, width, size, c, false)
}

fn text_format(
    t: &Theme,
    style: Style,
    size: f32,
    color: Color32,
    line_height: Option<f32>,
    force_bold: bool,
) -> text::TextFormat {
    let link = style.link.is_some();
    let underline = if link {
        Stroke::new(1., t.orange)
    } else {
        Stroke::NONE
    };
    if style.code {
        return text::TextFormat {
            font_id: FontId::new((size * 0.88).max(12.), FontFamily::Monospace),
            color: if link { t.orange } else { t.text },
            background: t.hover,
            underline,
            line_height,
            ..Default::default()
        };
    }
    let bold = force_bold || style.bold;
    let family = if bold { "B" } else { "R" };
    let fg = if link { t.orange } else { color };
    text::TextFormat {
        font_id: font(size, family),
        color: fg,
        italics: style.italic,
        underline,
        strikethrough: if style.strike {
            Stroke::new(1., fg)
        } else {
            Stroke::NONE
        },
        line_height,
        ..Default::default()
    }
}

#[allow(clippy::too_many_arguments)]
fn render_code_block(
    ink: Ink,
    t: &Theme,
    x: f32,
    y: f32,
    w: f32,
    lang: &str,
    body: &str,
    size: f32,
) -> f32 {
    let p = ink.painter();
    let pad_x = 12.;
    let pad_y = 10.;
    let code_size = (size - 1.5).max(12.);
    let inner_w = (w - pad_x * 2.).max(40.);
    let mut job = text::LayoutJob::simple(
        body.to_owned(),
        FontId::new(code_size, FontFamily::Monospace),
        t.ink,
        inner_w,
    );
    if let Some(first) = job.sections.first_mut() {
        first.format.line_height = Some(code_size * 1.48);
    }
    characters::separate(&mut job);
    let galley = p.layout_job(job);
    let header_h = if lang.is_empty() { 0. } else { 18. };
    let box_h = galley.size().y + pad_y * 2. + header_h;
    let r = rect(x, y, w, box_h);
    p.rect(r, 8, t.side, (1., t.line), StrokeKind::Inside);
    if !lang.is_empty() {
        label(p, x + pad_x, y + pad_y + 5., lang, 11.5, "M", t.subtle);
    }
    ink.galley(pos2(x + pad_x, y + pad_y + header_h), galley, t.ink);
    r.bottom()
}

#[allow(clippy::too_many_arguments)]
fn render_list_item(
    ink: Ink,
    t: &Theme,
    x: f32,
    y: f32,
    w: f32,
    indent: usize,
    marker: &str,
    text: &str,
    size: f32,
    c: Color32,
) -> f32 {
    let p = ink.painter();
    let level = indent.min(4) as f32;
    let base_indent = level * 16.;
    let marker_w = (measure(p, marker, size, "M") + 8.).max(18.);
    let text_x = x + base_indent + marker_w;
    let text_w = (w - base_indent - marker_w).max(40.);
    let marker_y = y + size * 0.76;
    label(p, x + base_indent, marker_y, marker, size, "M", t.muted);
    render_inline(ink, t, text_x, y, text_w, text, size, c, false)
}

fn render_quote(ink: Ink, t: &Theme, x: f32, y: f32, w: f32, text: &str, size: f32) -> f32 {
    let bar_w = 3.;
    let pad_l = 14.;
    let text_x = x + pad_l;
    let text_w = (w - pad_l).max(40.);
    let bottom = render_inline(ink, t, text_x, y, text_w, text, size, t.muted, false);
    ink.painter().rect_filled(
        rect(x, y + 2., bar_w, (bottom - y - 4.).max(12.)),
        2,
        t.line,
    );
    bottom
}

#[allow(clippy::too_many_arguments)]
fn render_table(
    ink: Ink,
    t: &Theme,
    x: f32,
    y: f32,
    w: f32,
    headers: &[String],
    rows: &[Vec<String>],
    size: f32,
    c: Color32,
) -> f32 {
    let p = ink.painter();
    let cols = headers
        .len()
        .max(rows.iter().map(Vec::len).max().unwrap_or(0));
    if cols == 0 {
        return y;
    }
    let cell_size = (size - 1.).max(12.);
    let pad_x = 8.;
    let pad_y = 6.;
    let col_w = (w / cols as f32).max(40.);
    let inner_w = (col_w - pad_x * 2.).max(20.);
    let mut cursor = y;

    let draw_row = |cells: &[String], top: f32, bold: bool, fg: Color32| -> f32 {
        let mut row_h = cell_size * 1.52;
        let mut galleys = Vec::with_capacity(cols);
        for idx in 0..cols {
            let cell = cells.get(idx).map(String::as_str).unwrap_or_default();
            let spans = parse_inline(cell);
            let g = lay_out(p, t, &spans, inner_w, cell_size, fg, bold);
            row_h = row_h.max(g.size().y);
            galleys.push(g);
        }
        for (idx, g) in galleys.into_iter().enumerate() {
            g.paint(ink, pos2(x + idx as f32 * col_w + pad_x, top + pad_y), fg);
        }
        top + row_h + pad_y * 2.
    };

    cursor = draw_row(headers, cursor, true, t.text);
    t.rule(p, x, cursor, w);
    for row in rows {
        cursor = draw_row(row, cursor, false, c);
        t.rule(p, x, cursor, w);
    }
    cursor
}

// ---------------------------------------------------------------------------
// Block parser
// ---------------------------------------------------------------------------

fn parse_blocks(input: &str) -> Vec<Block> {
    let lines: Vec<&str> = input.lines().collect();
    let mut blocks = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines.get(i).copied().unwrap_or_default();
        if line.trim().is_empty() {
            i += 1;
            continue;
        }
        if let Some((fence_char, fence_len, lang)) = parse_fence_open(line) {
            i += 1;
            let mut body_lines = Vec::new();
            while let Some(&next) = lines.get(i) {
                if is_fence_close(next, fence_char, fence_len) {
                    i += 1;
                    break;
                }
                body_lines.push(next);
                i += 1;
            }
            blocks.push(Block::Code {
                lang: lang.to_owned(),
                body: body_lines.join("\n"),
            });
            continue;
        }
        if is_horizontal_rule(line) {
            blocks.push(Block::Rule);
            i += 1;
            continue;
        }
        if let Some((level, rest)) = strip_heading_prefix(line.trim_start()) {
            blocks.push(Block::Heading {
                level,
                text: rest.trim_end().trim_end_matches('#').trim_end().to_owned(),
            });
            i += 1;
            continue;
        }
        if let Some(next) = lines.get(i + 1)
            && is_table_header(line, next)
        {
            let headers = split_table_row(line);
            i += 2;
            let mut rows = Vec::new();
            while let Some(&row_line) = lines.get(i) {
                if row_line.trim().is_empty() || !row_line.contains('|') {
                    break;
                }
                rows.push(split_table_row(row_line));
                i += 1;
            }
            blocks.push(Block::Table { headers, rows });
            continue;
        }
        if strip_quote_prefix(line.trim_start()).is_some() {
            let mut quote_lines = Vec::new();
            while let Some(&next) = lines.get(i) {
                let Some(rest) = strip_quote_prefix(next.trim_start()) else {
                    break;
                };
                quote_lines.push(rest);
                i += 1;
            }
            blocks.push(Block::Quote(quote_lines.join("\n")));
            continue;
        }
        if let Some((indent, marker, rest)) = strip_list_prefix(line) {
            let mut item = rest.to_owned();
            i += 1;
            while let Some(&next) = lines.get(i) {
                if next.trim().is_empty() || starts_new_block(next, lines.get(i + 1).copied()) {
                    break;
                }
                item.push('\n');
                item.push_str(next.trim_start());
                i += 1;
            }
            blocks.push(Block::ListItem {
                indent,
                marker,
                text: item,
            });
            continue;
        }
        let mut para_lines = vec![line];
        i += 1;
        while let Some(&next) = lines.get(i) {
            if next.trim().is_empty() || starts_new_block(next, lines.get(i + 1).copied()) {
                break;
            }
            para_lines.push(next);
            i += 1;
        }
        let text = para_lines.join("\n");
        // Merge consecutive plain paragraphs with `\n\n` so simple multi-paragraph
        // prose stays in a single galley (preserving layout & RTL expectations).
        if let Some(Block::Paragraph(prev)) = blocks.last_mut() {
            prev.push_str("\n\n");
            prev.push_str(&text);
        } else {
            blocks.push(Block::Paragraph(text));
        }
    }
    blocks
}

fn starts_new_block(line: &str, next: Option<&str>) -> bool {
    let trimmed = line.trim_start();
    parse_fence_open(line).is_some()
        || is_horizontal_rule(line)
        || strip_heading_prefix(trimmed).is_some()
        || strip_quote_prefix(trimmed).is_some()
        || strip_list_prefix(line).is_some()
        || next.is_some_and(|n| is_table_header(line, n))
}

fn parse_fence_open(line: &str) -> Option<(char, usize, &str)> {
    let trimmed = line.trim_start();
    let first = trimmed.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|&c| c == first).count();
    if count < 3 {
        return None;
    }
    let rest = trimmed.get(count..)?.trim();
    if first == '`' && rest.contains('`') {
        return None;
    }
    Some((first, count, rest))
}

fn is_fence_close(line: &str, fence_char: char, fence_len: usize) -> bool {
    let trimmed = line.trim();
    trimmed.len() >= fence_len && trimmed.chars().all(|c| c == fence_char)
}

fn is_horizontal_rule(line: &str) -> bool {
    let trimmed = line.trim();
    let mut chars = trimmed.chars().filter(|c| !c.is_whitespace());
    let Some(first) = chars.next() else {
        return false;
    };
    if !matches!(first, '-' | '*' | '_') {
        return false;
    }
    let mut count = 1usize;
    for c in chars {
        if c != first {
            return false;
        }
        count += 1;
    }
    count >= 3
}

fn strip_heading_prefix(trimmed: &str) -> Option<(u8, &str)> {
    let level = trimmed.chars().take_while(|&c| c == '#').count();
    if !(1..=6).contains(&level) {
        return None;
    }
    let rest = trimmed.get(level..)?;
    if let Some(after_space) = rest.strip_prefix(' ') {
        Some((level as u8, after_space.trim_start()))
    } else {
        None
    }
}

fn strip_quote_prefix(trimmed: &str) -> Option<&str> {
    let rest = trimmed.strip_prefix('>')?;
    Some(rest.strip_prefix(' ').unwrap_or(rest))
}

fn strip_list_prefix(line: &str) -> Option<(usize, String, &str)> {
    let spaces = line
        .chars()
        .take_while(|&c| c == ' ' || c == '\t')
        .map(|c| if c == '\t' { 2 } else { 1 })
        .sum::<usize>();
    let indent = spaces / 2;
    let trimmed = line.trim_start();
    for bullet in ["- ", "* ", "+ "] {
        if let Some(rest) = trimmed.strip_prefix(bullet) {
            let glyph = if indent == 0 { "•" } else { "◦" };
            return Some((indent, glyph.to_owned(), rest));
        }
    }
    let digits = trimmed.chars().take_while(char::is_ascii_digit).count();
    if (1..=4).contains(&digits) {
        let after_digits = trimmed.get(digits..)?;
        if let Some(rest) = after_digits
            .strip_prefix(". ")
            .or_else(|| after_digits.strip_prefix(") "))
        {
            let num = trimmed.get(..digits)?;
            return Some((indent, format!("{num}."), rest));
        }
    }
    None
}

fn is_table_header(header: &str, sep: &str) -> bool {
    if !header.contains('|') || !sep.contains('|') {
        return false;
    }
    let cells = split_table_row(sep);
    if cells.is_empty() {
        return false;
    }
    cells.iter().all(|cell| {
        let s = cell.trim();
        let s = s.strip_prefix(':').unwrap_or(s);
        let s = s.strip_suffix(':').unwrap_or(s);
        !s.is_empty() && s.chars().all(|c| c == '-')
    })
}

fn split_table_row(line: &str) -> Vec<String> {
    let trimmed = line.trim();
    let trimmed = trimmed.strip_prefix('|').unwrap_or(trimmed);
    let trimmed = trimmed.strip_suffix('|').unwrap_or(trimmed);
    trimmed
        .split('|')
        .map(|cell| cell.trim().to_owned())
        .collect()
}

// ---------------------------------------------------------------------------
// Inline parser
// ---------------------------------------------------------------------------

fn parse_inline(input: &str) -> Vec<Span<'_>> {
    let mut out = Vec::new();
    parse_inline_into(input, Style::default(), &mut out);
    out
}

fn link_to(url: &str) -> Style<'_> {
    Style {
        link: Some(url),
        ..Default::default()
    }
}

/// How much of a text passes until something in it may need another look.
fn plain_len(s: &str, special: &[char]) -> usize {
    s.char_indices()
        .skip(1)
        .find(|(i, c)| special.contains(c) || *c == 'h' && s.get(*i..).is_some_and(links::starts))
        .map_or(s.len(), |(i, _)| i)
}

fn push_span<'a>(out: &mut Vec<Span<'a>>, text: &str, style: Style<'a>) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = out.last_mut()
        && last.style == style
    {
        last.text.push_str(text);
    } else {
        out.push(Span {
            text: text.to_owned(),
            style,
        });
    }
}

fn parse_inline_into<'a>(input: &'a str, style: Style<'a>, out: &mut Vec<Span<'a>>) {
    let mut rest = input;
    let mut prev_char: Option<char> = None;
    while !rest.is_empty() {
        // Backslash escape for ASCII punctuation.
        if let Some(after_slash) = rest.strip_prefix('\\')
            && let Some(c) = after_slash.chars().next()
            && is_escapable(c)
        {
            let mut buf = [0u8; 4];
            push_span(out, c.encode_utf8(&mut buf), style);
            rest = after_slash.get(c.len_utf8()..).unwrap_or_default();
            prev_char = Some(c);
            continue;
        }

        // Inline code: one or more backticks matched by the exact same run.
        if rest.starts_with('`') {
            let ticks = rest.bytes().take_while(|&b| b == b'`').count();
            let after_open = rest.get(ticks..).unwrap_or_default();
            if let Some((code, after_close)) = find_closing_ticks(after_open, ticks) {
                let cleaned = strip_code_padding(code);
                let mut code_style = style;
                code_style.code = true;
                push_span(out, cleaned, code_style);
                rest = after_close;
                prev_char = Some('`');
                continue;
            }
            let literal = rest.get(..ticks).unwrap_or_default();
            push_span(out, literal, style);
            rest = after_open;
            prev_char = Some('`');
            continue;
        }

        // Links: [label](url). What a browser doesn't open is only a label.
        if rest.starts_with('[')
            && let Some((label_text, url, after)) = parse_link(rest)
        {
            let to = links::web(url);
            let mut link_style = style;
            link_style.link = style.link.or(to.as_ref().map(|_| url));
            parse_inline_into(label_text, link_style, out);
            if to.is_some_and(|to| links::misleads(&plain_text(label_text), &to)) {
                push_span(out, &format!(" ({url})"), style);
            }
            rest = after;
            prev_char = Some(')');
            continue;
        }

        // Addresses by themselves: https://… or <https://…>
        if is_word_boundary(prev_char) {
            let inner = rest.strip_prefix('<');
            if let Some(url) = links::address(inner.unwrap_or(rest)) {
                let after = inner.unwrap_or(rest).get(url.len()..).unwrap_or_default();
                let after = match inner {
                    Some(_) => after.strip_prefix('>'),
                    None => Some(after),
                };
                if let Some(after) = after {
                    let mut link_style = style;
                    // In a label, it leads where the label does.
                    link_style.link = style.link.or(Some(url));
                    push_span(out, url, link_style);
                    rest = after;
                    prev_char = url.chars().next_back();
                    continue;
                }
            }
        }

        // Strikethrough: ~~text~~
        if let Some(after_open) = rest.strip_prefix("~~")
            && !after_open.starts_with('~')
            && let Some((inner, after_close)) = find_closing_delim(after_open, "~~", false)
        {
            let mut s = style;
            s.strike = true;
            parse_inline_into(inner, s, out);
            rest = after_close;
            prev_char = Some('~');
            continue;
        }

        // Bold + italic: ***text*** or ___text___
        let mut matched = false;
        for (delim, word_bound) in [("***", false), ("___", true)] {
            if let Some(after_open) = rest.strip_prefix(delim)
                && (!word_bound || is_word_boundary(prev_char))
                && let Some((inner, after_close)) =
                    find_closing_delim(after_open, delim, word_bound)
            {
                let mut s = style;
                s.bold = true;
                s.italic = true;
                parse_inline_into(inner, s, out);
                rest = after_close;
                prev_char = delim.chars().next();
                matched = true;
                break;
            }
        }
        if matched {
            continue;
        }

        // Bold: **text** or __text__
        for (delim, word_bound) in [("**", false), ("__", true)] {
            if let Some(after_open) = rest.strip_prefix(delim)
                && (!word_bound || is_word_boundary(prev_char))
                && let Some((inner, after_close)) =
                    find_closing_delim(after_open, delim, word_bound)
            {
                let mut s = style;
                s.bold = true;
                parse_inline_into(inner, s, out);
                rest = after_close;
                prev_char = delim.chars().next();
                matched = true;
                break;
            }
        }
        if matched {
            continue;
        }

        // Italic: *text* or _text_
        for (delim, word_bound) in [("*", false), ("_", true)] {
            if let Some(after_open) = rest.strip_prefix(delim)
                && !after_open.starts_with(delim)
                && (!word_bound || is_word_boundary(prev_char))
                && let Some((inner, after_close)) =
                    find_closing_delim(after_open, delim, word_bound)
            {
                let mut s = style;
                s.italic = true;
                parse_inline_into(inner, s, out);
                rest = after_close;
                prev_char = delim.chars().next();
                matched = true;
                break;
            }
        }
        if matched {
            continue;
        }

        // Consume one character and advance to the next potential delimiter.
        let advance = plain_len(rest, &['\\', '`', '[', '<', '~', '*', '_']);
        let chunk = rest.get(..advance).unwrap_or_default();
        push_span(out, chunk, style);
        prev_char = chunk.chars().next_back();
        rest = rest.get(advance..).unwrap_or_default();
    }
}

fn is_escapable(c: char) -> bool {
    matches!(
        c,
        '\\' | '`'
            | '*'
            | '_'
            | '{'
            | '}'
            | '['
            | ']'
            | '('
            | ')'
            | '#'
            | '+'
            | '-'
            | '.'
            | '!'
            | '~'
            | '|'
    )
}

fn is_word_boundary(c: Option<char>) -> bool {
    c.is_none_or(|ch| !ch.is_alphanumeric())
}

fn find_closing_ticks(s: &str, ticks: usize) -> Option<(&str, &str)> {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes.get(i) == Some(&b'`') {
            let start = i;
            while bytes.get(i) == Some(&b'`') {
                i += 1;
            }
            if i - start == ticks {
                let code = s.get(..start)?;
                let after = s.get(i..)?;
                return Some((code, after));
            }
        } else {
            i += 1;
        }
    }
    None
}

fn strip_code_padding(code: &str) -> &str {
    if code.len() >= 2
        && code.starts_with(' ')
        && code.ends_with(' ')
        && code.bytes().any(|b| b != b' ')
    {
        code.get(1..code.len() - 1).unwrap_or(code)
    } else {
        code
    }
}

fn parse_link(s: &str) -> Option<(&str, &str, &str)> {
    let after_open = s.strip_prefix('[')?;
    let mut depth = 1usize;
    let mut close_bracket = None;
    for (i, c) in after_open.char_indices() {
        match c {
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth == 0 {
                    close_bracket = Some(i);
                    break;
                }
            }
            '\n' => return None,
            _ => {}
        }
    }
    let close_bracket = close_bracket?;
    let label = after_open.get(..close_bracket)?;
    if label.is_empty() {
        return None;
    }
    let after_bracket = after_open.get(close_bracket + 1..)?;
    let after_paren = after_bracket.strip_prefix('(')?;
    let mut paren_depth = 1usize;
    let mut close_paren = None;
    for (i, c) in after_paren.char_indices() {
        match c {
            '(' => paren_depth += 1,
            ')' => {
                paren_depth -= 1;
                if paren_depth == 0 {
                    close_paren = Some(i);
                    break;
                }
            }
            '\n' => return None,
            _ => {}
        }
    }
    let close_paren = close_paren?;
    let target = after_paren.get(..close_paren)?.trim();
    // [label](<url>) and [label](url "title")
    let url = match target.strip_prefix('<').and_then(|t| t.split_once('>')) {
        Some((url, _)) => url,
        None => match target.split_once(char::is_whitespace) {
            Some((url, title)) if title.trim_start().starts_with(['"', '\'', '(']) => url,
            _ => target,
        },
    };
    let after = after_paren.get(close_paren + 1..)?;
    Some((label, url, after))
}

fn find_closing_delim<'a>(s: &'a str, delim: &str, word_bound: bool) -> Option<(&'a str, &'a str)> {
    let first = s.chars().next()?;
    if first.is_whitespace() {
        return None;
    }
    let delim_char = delim.chars().next()?;
    let dlen = delim.len();
    let mut i = 0;
    while i < s.len() {
        let rest = s.get(i..)?;
        if rest.starts_with('\\')
            && let Some(c) = rest.get(1..).and_then(|r| r.chars().next())
        {
            i += 1 + c.len_utf8();
            continue;
        }
        if rest.starts_with('`') {
            let ticks = rest.bytes().take_while(|&b| b == b'`').count();
            let after_open = rest.get(ticks..).unwrap_or_default();
            if let Some((code, _)) = find_closing_ticks(after_open, ticks) {
                i += ticks + code.len() + ticks;
                continue;
            }
            i += ticks;
            continue;
        }
        if rest.starts_with(delim) {
            let inner = s.get(..i)?;
            let after = rest.get(dlen..)?;
            let ends_clean = inner
                .chars()
                .next_back()
                .is_some_and(|c| !c.is_whitespace());
            let next_char = after.chars().next();
            let not_longer_run = next_char != Some(delim_char);
            let bound_ok = !word_bound || is_word_boundary(next_char);
            if !inner.is_empty() && ends_clean && not_longer_run && bound_ok {
                return Some((inner, after));
            }
        }
        let c = rest.chars().next()?;
        i += c.len_utf8();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_inline_bold_italic_code_and_escapes() {
        let spans = parse_inline("Hello **bold** and *italic* and `code` and \\*lit\\*");
        let parts: Vec<(&str, bool, bool, bool)> = spans
            .iter()
            .map(|s| (s.text.as_str(), s.style.bold, s.style.italic, s.style.code))
            .collect();
        assert_eq!(
            parts,
            vec![
                ("Hello ", false, false, false),
                ("bold", true, false, false),
                (" and ", false, false, false),
                ("italic", false, true, false),
                (" and ", false, false, false),
                ("code", false, false, true),
                (" and *lit*", false, false, false),
            ]
        );
    }

    #[test]
    fn preserves_underscores_inside_identifiers() {
        let spans = parse_inline("Check `my_func` and some_snake_case_name and _italic_");
        let parts: Vec<(&str, bool, bool)> = spans
            .iter()
            .map(|s| (s.text.as_str(), s.style.italic, s.style.code))
            .collect();
        assert_eq!(
            parts,
            vec![
                ("Check ", false, false),
                ("my_func", false, true),
                (" and some_snake_case_name and ", false, false),
                ("italic", true, false),
            ]
        );
    }

    #[test]
    fn parses_code_with_nested_backticks() {
        let spans = parse_inline("Use `` `foo` `` here");
        let parts: Vec<(&str, bool)> = spans
            .iter()
            .map(|s| (s.text.as_str(), s.style.code))
            .collect();
        assert_eq!(
            parts,
            vec![("Use ", false), ("`foo`", true), (" here", false)]
        );
    }

    #[test]
    fn parses_links_and_addresses() {
        let to = "https://gitlab.test/a_b_c/_d_/12";
        for (text, parts) in [
            (format!("See [MR !12]({to})."), vec!["See ", "MR !12", "."]),
            (format!("[MR !12]({to} \"Fix\")"), vec!["MR !12"]),
            (format!("[MR !12](<{to}>)"), vec!["MR !12"]),
            (format!("[{to}]({to})"), vec![to]),
            (format!("See {to}, *now*"), vec!["See ", to, ", ", "now"]),
            (format!("(<{to}>)"), vec!["(", to, ")"]),
            (format!("**{to}**"), vec![to]),
            (format!("**MR: {to}**"), vec!["MR: ", to]),
        ] {
            let spans = parse_inline(&text);
            let texts: Vec<_> = spans.iter().map(|s| s.text.as_str()).collect();
            assert_eq!(texts, parts, "{text}");
            let links: Vec<_> = spans.iter().filter_map(|s| s.style.link).collect();
            assert_eq!(links, [to], "{text}");
        }
    }

    #[test]
    fn only_web_addresses_become_links() {
        for text in [
            "[retry.rs](src/checkout/retry.rs)",
            "[run](javascript:alert(1))",
            "[open](file:///etc/passwd)",
            "`https://a.test/x`",
            "xhttps://a.test/x",
            "a < b and <b>",
        ] {
            let spans = parse_inline(text);
            assert!(spans.iter().all(|s| s.style.link.is_none()), "{text}");
        }
    }

    #[test]
    fn a_label_that_names_another_site_shows_where_it_leads() {
        assert_eq!(
            plain_text("[https://bank.test](https://evil.test/x)"),
            "https://bank.test (https://evil.test/x)"
        );
        assert_eq!(
            plain_text("[**bank.test/login**](https://evil.test/x)"),
            "bank.test/login (https://evil.test/x)"
        );
    }

    #[test]
    fn parses_headings_lists_code_blocks_quotes_and_tables() {
        let doc = "\
## Summary

Intro line.

- First item
- Second item

```rust
let x = 1;
```

> Quoted note

| Event | Target |
| --- | --- |
| #1 | Checkout |
";
        let blocks = parse_blocks(doc);
        assert_eq!(
            blocks,
            vec![
                Block::Heading {
                    level: 2,
                    text: "Summary".into(),
                },
                Block::Paragraph("Intro line.".into()),
                Block::ListItem {
                    indent: 0,
                    marker: "•".into(),
                    text: "First item".into(),
                },
                Block::ListItem {
                    indent: 0,
                    marker: "•".into(),
                    text: "Second item".into(),
                },
                Block::Code {
                    lang: "rust".into(),
                    body: "let x = 1;".into(),
                },
                Block::Quote("Quoted note".into()),
                Block::Table {
                    headers: vec!["Event".into(), "Target".into()],
                    rows: vec![vec!["#1".into(), "Checkout".into()]],
                },
            ]
        );
    }

    #[test]
    fn plain_text_strips_markdown_markers() {
        assert_eq!(
            plain_text("**Should I** check `checkout/retry.rs`?"),
            "Should I check checkout/retry.rs?"
        );
        assert_eq!(plain_text("## Quick question"), "Quick question");
    }
}
