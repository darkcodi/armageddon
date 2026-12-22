//! Characters that the app's own font lacks or that can't be seen. Each one shows: in a font of
//! this computer, as a box if none has it, or spelled out where a text is approved.
use super::*;
use armageddon_proto::text::is_escaped;
use std::{borrow::Cow, collections::HashMap, ops::Range};
use unicode_bidi::{BidiClass, BidiDataSource, HardcodedBidiData, ParagraphBidiInfo};
use unicode_segmentation::UnicodeSegmentation;

/// Finds fonts for what the app's own lacks. Only for a window: a picture or test must not
/// depend on the fonts of this computer.
pub fn system_fonts(ctx: &Context) {
    let fonts = Arc::new(egui_system_font_provider::SystemFontProvider::new());
    let (provider, window) = (fonts.clone(), ctx.clone());
    ctx.add_font_provider(Arc::new(move |request: &FallbackRequest<'_>| {
        let font = provider.font_for(request)?;
        Some(weighted(font, request.family))
    }));
    // A text font may have a few emoji too, as outlines. The font with one of the latest has all
    // of them in color, and has to come first. The fonts take a moment to be read.
    let emoji = move || {
        let families = ["R", "M", "B"].map(|name| FontFamily::Name(name.into()));
        let latest = FallbackRequest {
            cluster: "🫠",
            family: &families[0],
        };
        if let Some(font) = fonts.font_for(&latest) {
            let mut font = weighted(font, &families[0]);
            let last = |family| InsertFontFamily {
                family,
                priority: FontPriority::Lowest,
            };
            font.families = families.map(last).into();
            window.add_font(font);
            window.request_repaint();
        }
    };
    // Without a thread, emoji come from whichever font has them.
    let _ = std::thread::Builder::new().spawn(emoji);
}

/// A variable font in the weight of the text around it. By itself it may be hairline thin.
fn weighted(mut font: FontInsert, family: &FontFamily) -> FontInsert {
    let weight = match family {
        FontFamily::Name(name) if name.as_ref() == "B" => 695.,
        FontFamily::Name(name) if name.as_ref() == "M" => 590.,
        _ => 430.,
    };
    let axes = font.data.variation_axes();
    if let Some(axis) = axes.iter().find(|axis| axis.tag == *b"wght") {
        let weight = axis.range.clamp(weight);
        font.data.tweak.coords.push(axis.tag, weight);
        font.name = format!("{} {weight}", font.name);
    }
    font
}

/// The box for a character that no font has. The `.notdef` glyph of the app's font is blank.
pub(super) fn missing(r: &GlyphRasterizerRequest<'_>) -> Option<RasterizedGlyph> {
    if r.cluster
        .chars()
        .all(|c| c.is_whitespace() || is_escaped(c))
    {
        return None;
    }
    let size = |part: f32| (r.font_size_px * part).round().max(1.);
    let (width, height, line, gap) = (size(0.5), size(0.7), size(0.07), size(0.1));
    let [w, h, line] = [width, height, line].map(|v| v as usize);
    let edge = |at, end| at < line || at + line >= end;
    let pixels = (0..w * h).map(|i| {
        if edge(i % w, w) || edge(i / w, h) {
            Color32::WHITE
        } else {
            Color32::TRANSPARENT
        }
    });
    Some(RasterizedGlyph {
        bitmap: GlyphBitmap {
            image: ColorImage::new([w, h], pixels.collect()),
            offset_px: vec2(gap, -height),
            is_color: false,
        },
        advance_px: width + 2. * gap,
    })
}

/// A text as an approval shows it: what would leave no trace on the screen, or move what is
/// around it, is spelled out. An `exact` text runs as written, so there everything is, also a
/// space that only looks like one. A message may keep those, and what emoji and joined letters
/// are made of.
pub fn visible<'a>(p: &Painter, text: &'a str, exact: bool) -> Cow<'a, str> {
    let space = |c: char| c.is_whitespace() && !is_escaped(c);
    let plain = |c: char| match c {
        '\n' | '\t' | ' ' => true,
        // Chinese and Korean, with too many different characters to check. All of them show.
        '\u{3400}'..='\u{9fff}' | '\u{ac00}'..='\u{d7a3}' => true,
        _ => c < '\u{300}' && !c.is_whitespace() && !is_escaped(c),
    };
    if text.chars().all(plain) {
        return text.into();
    }
    let mut shown = String::with_capacity(text.len() + 32);
    let mut starts = text.grapheme_indices(true).map(|(i, _)| i).peekable();
    let mut drawn = HashMap::new();
    // Where the character starts that others attach to, how many do, and the one before if it
    // isn't spelled out.
    let (mut start, mut attached, mut last) = (0, 0, None);
    let mut chars = text.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        let next = chars.peek().map(|(_, c)| *c);
        if starts.next_if_eq(&i).is_some() {
            (start, attached) = (shown.len(), 0);
        } else {
            attached += 1;
        }
        if c == '\r' && next == Some('\n') && !exact {
            continue;
        }
        let before = shown.get(start..).unwrap_or_default();
        let key = |c| matches!(c, '0'..='9' | '#' | '*');
        let part_of = |last| match c {
            '\u{fe0e}' | '\u{fe0f}' => is_symbol(last) || key(last) && next == Some('\u{20e3}'),
            '\u{20e3}' => (key(last) || last == '\u{fe0f}') && before.starts_with(key),
            // Between words, and for how letters join.
            '\u{200b}'..='\u{200d}' if is_shaped(last) => true,
            '\u{200d}' => (is_symbol(last) || last == '\u{fe0f}') && next.is_some_and(is_symbol),
            _ => attached > 0 && is_symbol(c) && (is_symbol(last) || last == '\u{200d}'),
        };
        // No script attaches more than 15, and each takes a moment.
        let shows = plain(c)
            || !exact && (space(c) || last.is_some_and(part_of))
            || !is_escaped(c)
                && attached < 16
                && *drawn
                    .entry((before.to_owned(), c))
                    .or_insert_with(|| is_drawn(p, before, c));
        if shows {
            shown.push(c);
        } else {
            shown.extend(c.escape_unicode());
        }
        last = shows.then_some(c);
    }
    shown.into()
}

fn is_symbol(c: char) -> bool {
    matches!(c, '\u{a9}' | '\u{ae}' | '\u{203c}'..='\u{20cf}' | '\u{2100}'..='\u{2bff}'
        | '\u{3030}' | '\u{303d}' | '\u{3297}' | '\u{3299}' | '\u{1f000}'..='\u{1faff}')
}

/// Whether `c` is in one of the scripts from Arabic to Mongolian that need such characters.
fn is_shaped(c: char) -> bool {
    matches!(c, '\u{600}'..='\u{109f}' | '\u{1780}'..='\u{18af}')
}

/// Whether a character makes a difference on the screen after those it attaches to. epaint drops
/// a mark if their font lacks it. What follows doesn't count: a dropped one can still change how
/// its neighbors look side by side. By itself it can also turn a bracket around, and after a
/// letter its script may not be recognized, so it has to show both times.
fn is_drawn(p: &Painter, before: &str, c: char) -> bool {
    let ink = |text: String| -> Vec<_> {
        let g = p.layout_no_wrap(text, font(16., "R"), Color32::WHITE);
        let glyphs = g.rows.iter().flat_map(|row| &row.glyphs);
        let ink = glyphs.map(|g| g.uv_rect).filter(|r| !r.is_nothing());
        ink.collect()
    };
    ["", "q"]
        .iter()
        .all(|first| ink(format!("{first}{before}{c}")) != ink(format!("{first}{before}")))
}

/// Unicode's classes, but text can't use invisible characters to turn itself around.
struct Classes;
impl BidiDataSource for Classes {
    fn bidi_class(&self, c: char) -> BidiClass {
        use BidiClass::*;
        match HardcodedBidiData.bidi_class(c) {
            LRE | RLE | LRO | RLO | PDF | LRI | RLI | FSI | PDI => BN,
            B => WS,
            class => class,
        }
    }
}

fn is_right_to_left(c: char) -> bool {
    matches!(c, '\u{590}'..='\u{8ff}' | '\u{fb1d}'..='\u{fdff}' | '\u{fe70}'..='\u{fefc}'
        | '\u{10800}'..='\u{10fff}' | '\u{1e800}'..='\u{1efff}')
}

/// Keeps the words of Arabic and Hebrew apart from the rest. epaint would turn that around too
/// if no font has their letters.
pub(super) fn separate(job: &mut text::LayoutJob) {
    if !job.text.chars().any(is_right_to_left) {
        return;
    }
    let Some(format) = job.sections.pop().map(|s| s.format) else {
        return;
    };
    let text = std::mem::take(&mut job.text);
    let turns = |s: &str| s.chars().any(is_right_to_left);
    let (mut start, mut turned) = (0, false);
    for (i, g) in text.grapheme_indices(true) {
        if turns(g) != turned {
            push(job, text.get(start..i).unwrap_or_default(), &format);
            (start, turned) = (i, !turned);
        }
    }
    push(job, text.get(start..).unwrap_or_default(), &format);
}

/// Puts Arabic and Hebrew in the order they are read in. By itself epaint only turns the letters
/// of each word around. Other text stays as it is.
pub(super) fn order(p: &Painter, job: &mut text::LayoutJob) {
    if !job.text.chars().any(is_right_to_left) {
        return;
    }
    let Some(format) = job.sections.pop().map(|s| s.format) else {
        return;
    };
    let text = std::mem::take(&mut job.text);
    if job.wrap.max_rows == 1 {
        cut(p, job, &text, &format);
        return;
    }
    for (i, line) in text.split('\n').enumerate() {
        if i > 0 {
            push(job, "\n", &format);
        }
        if !line.chars().any(is_right_to_left) {
            push(job, line, &format);
            continue;
        }
        let info = ParagraphBidiInfo::new_with_data_source(&Classes, line, None);
        let rows = rows(p, line, job.wrap.max_width, &format);
        for (i, row) in rows.into_iter().enumerate() {
            if i > 0 {
                push(job, "\n", &format);
            }
            place(job, &info, row, &format);
        }
    }
}

/// Breaks a line into rows of this width. Once it is in order, epaint would move its first words
/// to the next row instead of its last.
fn rows(p: &Painter, line: &str, width: f32, format: &text::TextFormat) -> Vec<Range<usize>> {
    let layout = |text| p.layout_no_wrap(text, format.font_id.clone(), format.color);
    // One word per row, to measure them all at once.
    let words = layout(line.replace(' ', "\n"));
    let space = layout(" ".into()).size().x;
    let mut rows = Vec::new();
    let (mut start, mut end, mut used) = (0, 0, 0.);
    for (word, row) in line.split(' ').zip(&words.rows) {
        if end > start && used + row.size.x > width {
            rows.push(start..end - 1);
            (start, used) = (end, 0.);
        }
        end += word.len() + 1;
        used += row.size.x + space;
    }
    rows.push(start..line.len());
    rows
}

/// Fits a text into one row. It is cut where it ends, not at the right edge.
fn cut(p: &Painter, job: &mut text::LayoutJob, text: &str, format: &text::TextFormat) {
    let row = |end: usize| {
        let mut shown = text.get(..end).unwrap_or_default().to_owned();
        if end < text.len() {
            shown.push('…');
        }
        let mut job = text::LayoutJob {
            break_on_newline: false,
            ..Default::default()
        };
        let info = ParagraphBidiInfo::new_with_data_source(&Classes, &shown, None);
        place(&mut job, &info, 0..shown.len(), format);
        job
    };
    let fits = |end: usize| p.layout_job(row(end)).size().x <= job.wrap.max_width;
    // No row holds more, however long the text is.
    let ends = text.grapheme_indices(true).map(|(i, _)| i);
    let ends: Vec<_> = ends.chain([text.len()]).take(400).collect();
    let end = match ends.last() {
        Some(&all) if all == text.len() && fits(all) => all,
        _ => {
            let fitting = ends.partition_point(|&end| fits(end));
            ends.get(fitting.saturating_sub(1)).copied().unwrap_or(0)
        }
    };
    let row = row(end);
    (job.text, job.sections) = (row.text, row.sections);
}

/// Appends a row of `line`, from its left end to its right end.
fn place(
    job: &mut text::LayoutJob,
    line: &ParagraphBidiInfo<'_>,
    row: Range<usize>,
    format: &text::TextFormat,
) {
    if row.is_empty() {
        return;
    }
    let (levels, runs) = line.visual_runs(row);
    for run in runs {
        let right_to_left = levels.get(run.start).is_some_and(|level| level.is_rtl());
        let mut pieces = Vec::<String>::new();
        let mut joined = false;
        for g in line.text.get(run).unwrap_or_default().graphemes(true) {
            // epaint turns a word of these scripts around, but also their digits.
            let first = g.chars().next().unwrap_or_default();
            let joins = if right_to_left {
                matches!(Classes.bidi_class(first), BidiClass::R | BidiClass::AL)
            } else {
                first.is_ascii() || !first.is_numeric()
            };
            match pieces.last_mut() {
                Some(piece) if joined && joins => piece.push_str(g),
                _ if right_to_left => pieces.push(g.chars().map(mirrored).collect()),
                _ => pieces.push(g.to_owned()),
            }
            joined = joins;
        }
        if right_to_left {
            pieces.reverse();
        }
        for piece in pieces {
            push(job, &piece, format);
        }
    }
}

fn mirrored(c: char) -> char {
    const PAIRS: &str = "()[]{}<>«»‹›≤≥";
    let at = PAIRS.chars().position(|pair| pair == c);
    at.and_then(|i| PAIRS.chars().nth(i ^ 1)).unwrap_or(c)
}

/// Appends a piece that is shaped by itself.
fn push(job: &mut text::LayoutJob, piece: &str, format: &text::TextFormat) {
    let start = text::ByteIndex(job.text.len());
    job.text.push_str(piece);
    let end = text::ByteIndex(job.text.len());
    let section = text::LayoutSection::new(start..end, format.clone());
    job.sections.push(section);
}
