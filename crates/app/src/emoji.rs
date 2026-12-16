//! Colour emoji on Linux.
//!
//! The app bundles Noto Color Emoji (CBDT bitmaps, which GPUI's rasteriser draws; the COLRv1
//! version many distributions ship draws as nothing). Two things stand between that file and the
//! screen, and [`prepare`] fixes both on the copy in memory; the file in the repository stays
//! byte for byte as upstream ships it.
//!
//! 1. GPUI skips any face with no glyph for "m" when it loads a family, fallbacks included:
//!    gpui_renderer_wgpu 0.3.0, `cosmic_text_system.rs:425` ("the editor measures layout with
//!    the width of 'm'"). Emoji fonts have no "m", so naming one as a fallback did nothing. We map
//!    "m" to the font's blank space glyph. **When GPUI is upgraded, try removing this:** if an
//!    emoji font without "m" draws as a fallback, it's no longer needed.
//! 2. GPUI hands the fallback to cosmic-text by family name, and Fedora's own (COLRv1) emoji font
//!    is also called "Noto Color Emoji", so either could be chosen. Our copy gets a name of its
//!    own, [`FAMILY`].
//!
//! The font is read as untrusted input: anything malformed or truncated leaves it as it was, and
//! the app runs on without colour emoji.

use std::borrow::Cow;

/// The family name of the app's emoji font, once prepared.
pub const FAMILY: &str = "Armageddon Emoji";

/// Noto Color Emoji 2.047, as upstream ships it (see `assets/fonts/SOURCES.md`).
#[cfg(target_os = "linux")]
pub const NOTO_COLOR_EMOJI: &[u8] = include_bytes!("../assets/fonts/NotoColorEmoji.ttf");

/// The font, renamed to [`FAMILY`] and with "m" mapped if it had none; or the font as it was, if
/// it can't be read.
pub fn prepare(font: &[u8]) -> Cow<'_, [u8]> {
    match patch(font) {
        Some(patched) => Cow::Owned(patched),
        None => Cow::Borrowed(font),
    }
}

const CMAP: [u8; 4] = *b"cmap";
const NAME: [u8; 4] = *b"name";
const MAXP: [u8; 4] = *b"maxp";
const M: u32 = 'm' as u32;

fn patch(font: &[u8]) -> Option<Vec<u8>> {
    let tables = Tables::read(font)?;
    let cmap = tables.data(font, CMAP)?;
    let new_cmap = match lookup(cmap, M)? {
        Some(_) => None,
        None => {
            let blank = lookup(cmap, ' ' as u32)?.filter(|g| *g != 0).or_else(|| {
                let glyphs = be16(tables.data(font, MAXP)?, 4)?;
                (glyphs > 1).then_some(1)
            })?;
            Some(add_mapping(cmap, M, blank)?)
        }
    };
    tables.data(font, NAME)?;
    let mut out = font.to_vec();
    if let Some(cmap) = new_cmap {
        tables.replace(&mut out, CMAP, &cmap)?;
    }
    tables.replace(&mut out, NAME, &name_table())?;
    Some(out)
}

// ---- The table directory ------------------------------------------------------------------------

struct Tables {
    /// Tag, offset, length, and where the record is.
    records: Vec<([u8; 4], usize, usize, usize)>,
}

impl Tables {
    fn read(font: &[u8]) -> Option<Self> {
        let version = be32(font, 0)?;
        if version != 0x0001_0000
            && &version.to_be_bytes() != b"true"
            && &version.to_be_bytes() != b"OTTO"
        {
            return None;
        }
        let count = usize::from(be16(font, 4)?);
        let mut records = Vec::with_capacity(count);
        for i in 0..count {
            let at = 12 + 16 * i;
            let tag: [u8; 4] = font.get(at..at + 4)?.try_into().ok()?;
            let offset = be32(font, at + 8)? as usize;
            let length = be32(font, at + 12)? as usize;
            font.get(offset..offset.checked_add(length)?)?;
            records.push((tag, offset, length, at));
        }
        Some(Self { records })
    }

    fn data<'a>(&self, font: &'a [u8], tag: [u8; 4]) -> Option<&'a [u8]> {
        let (_, offset, length, _) = self.records.iter().find(|r| r.0 == tag)?;
        font.get(*offset..offset + length)
    }

    /// Appends `table` at the end of `font` and points `tag`'s record at it.
    fn replace(&self, font: &mut Vec<u8>, tag: [u8; 4], table: &[u8]) -> Option<()> {
        let (_, _, _, record) = *self.records.iter().find(|r| r.0 == tag)?;
        font.resize(font.len().next_multiple_of(4), 0);
        let offset = u32::try_from(font.len()).ok()?;
        font.extend_from_slice(table);
        font.resize(font.len().next_multiple_of(4), 0);
        font[record + 4..record + 8].copy_from_slice(&checksum(table).to_be_bytes());
        font[record + 8..record + 12].copy_from_slice(&offset.to_be_bytes());
        font[record + 12..record + 16]
            .copy_from_slice(&u32::try_from(table.len()).ok()?.to_be_bytes());
        Some(())
    }
}

fn checksum(table: &[u8]) -> u32 {
    table.chunks(4).fold(0u32, |sum, chunk| {
        let mut word = [0; 4];
        word[..chunk.len()].copy_from_slice(chunk);
        sum.wrapping_add(u32::from_be_bytes(word))
    })
}

// ---- cmap ---------------------------------------------------------------------------------------

/// The subtables, by offset in the table: (platform, encoding, offset).
fn encodings(cmap: &[u8]) -> Option<Vec<(u16, u16, usize)>> {
    let count = usize::from(be16(cmap, 2)?);
    (0..count)
        .map(|i| {
            let at = 4 + 8 * i;
            Some((
                be16(cmap, at)?,
                be16(cmap, at + 2)?,
                be32(cmap, at + 4)? as usize,
            ))
        })
        .collect()
}

/// Whether the encoding is Unicode, as swash and cosmic-text read it.
fn is_unicode(platform: u16, encoding: u16) -> bool {
    platform == 0 || (platform == 3 && (encoding == 1 || encoding == 10))
}

/// The format-12 Unicode subtable's groups: (first, last, first glyph). Swash reads this one
/// when it is there, so it is the one we change.
fn groups(cmap: &[u8], offset: usize) -> Option<Vec<(u32, u32, u32)>> {
    let length = be32(cmap, offset + 4)? as usize;
    let table = cmap.get(offset..offset.checked_add(length)?)?;
    let count = be32(table, 12)? as usize;
    if 16 + count.checked_mul(12)? > table.len() {
        return None;
    }
    let groups: Vec<_> = (0..count)
        .map(|i| {
            let at = 16 + 12 * i;
            Some((be32(table, at)?, be32(table, at + 4)?, be32(table, at + 8)?))
        })
        .collect::<Option<_>>()?;
    let ordered = groups.iter().all(|(first, last, _)| first <= last)
        && groups.windows(2).all(|w| w[0].1 < w[1].0);
    ordered.then_some(groups)
}

/// The format-12 Unicode subtable, if the font has one.
fn format12(cmap: &[u8]) -> Option<usize> {
    encodings(cmap)?
        .into_iter()
        .find(|(p, e, offset)| is_unicode(*p, *e) && be16(cmap, *offset) == Some(12))
        .map(|(.., offset)| offset)
}

/// `Some(glyph)` when `ch` maps in the format-12 subtable, `Some(None)` when it doesn't, and
/// `None` when there's no such subtable or it can't be read.
fn lookup(cmap: &[u8], ch: u32) -> Option<Option<u16>> {
    let groups = groups(cmap, format12(cmap)?)?;
    Some(
        groups
            .iter()
            .find(|(first, last, _)| (*first..=*last).contains(&ch))
            .and_then(|(first, _, glyph)| u16::try_from(glyph + (ch - first)).ok()),
    )
}

/// The cmap with `ch` → `glyph` added to its format-12 Unicode subtable. Every other subtable
/// (format 14's variation sequences among them) is copied as it is.
fn add_mapping(cmap: &[u8], ch: u32, glyph: u16) -> Option<Vec<u8>> {
    let target = format12(cmap)?;
    let mut groups = groups(cmap, target)?;
    let at = groups.partition_point(|(first, ..)| *first < ch);
    groups.insert(at, (ch, ch, u32::from(glyph)));

    let encodings = encodings(cmap)?;
    let mut offsets: Vec<usize> = encodings.iter().map(|(.., o)| *o).collect();
    offsets.sort_unstable();
    offsets.dedup();

    let mut out = cmap.get(..4 + 8 * encodings.len())?.to_vec();
    let mut moved = Vec::new();
    for offset in offsets {
        moved.push((offset, out.len()));
        if offset == target {
            let length = 16 + 12 * groups.len();
            out.extend_from_slice(&12u16.to_be_bytes());
            out.extend_from_slice(&0u16.to_be_bytes());
            out.extend_from_slice(&u32::try_from(length).ok()?.to_be_bytes());
            out.extend_from_slice(cmap.get(offset + 8..offset + 12)?); // language
            out.extend_from_slice(&u32::try_from(groups.len()).ok()?.to_be_bytes());
            for (first, last, glyph) in &groups {
                for v in [first, last, glyph] {
                    out.extend_from_slice(&v.to_be_bytes());
                }
            }
        } else {
            out.extend_from_slice(cmap.get(offset..offset + subtable_length(cmap, offset)?)?);
        }
    }
    for (i, (.., offset)) in encodings.iter().enumerate() {
        let (_, new) = moved.iter().find(|(old, _)| old == offset)?;
        out[8 + 8 * i..12 + 8 * i].copy_from_slice(&u32::try_from(*new).ok()?.to_be_bytes());
    }
    Some(out)
}

fn subtable_length(cmap: &[u8], offset: usize) -> Option<usize> {
    match be16(cmap, offset)? {
        0 | 2 | 4 | 6 => be16(cmap, offset + 2).map(usize::from),
        8 | 10 | 12 | 13 => be32(cmap, offset + 4).map(|l| l as usize),
        14 => be32(cmap, offset + 2).map(|l| l as usize),
        _ => None,
    }
}

// ---- name ---------------------------------------------------------------------------------------

/// A name table that calls the font [`FAMILY`], Regular.
fn name_table() -> Vec<u8> {
    let names: [(u16, &str); 4] = [
        (1, FAMILY),
        (2, "Regular"),
        (4, FAMILY),
        (6, "ArmageddonEmoji-Regular"),
    ];
    let strings: Vec<Vec<u8>> = names
        .iter()
        .map(|(_, s)| s.encode_utf16().flat_map(u16::to_be_bytes).collect())
        .collect();
    let mut out = Vec::new();
    let header = 6 + 12 * names.len();
    for v in [0, names.len(), header] {
        out.extend_from_slice(&(v as u16).to_be_bytes());
    }
    let mut offset = 0;
    for ((id, _), s) in names.iter().zip(&strings) {
        // Windows, Unicode BMP, US English.
        for v in [3, 1, 0x409, *id, s.len() as u16, offset as u16] {
            out.extend_from_slice(&v.to_be_bytes());
        }
        offset += s.len();
    }
    strings.iter().for_each(|s| out.extend_from_slice(s));
    out
}

fn be16(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(
        data.get(at..at.checked_add(2)?)?.try_into().ok()?,
    ))
}

fn be32(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(
        data.get(at..at.checked_add(4)?)?.try_into().ok()?,
    ))
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    fn face(font: &[u8]) -> Result<ttf_parser::Face<'_>, ttf_parser::FaceParsingError> {
        ttf_parser::Face::parse(font, 0)
    }

    fn family(font: &[u8]) -> Option<String> {
        face(font)
            .ok()?
            .names()
            .into_iter()
            .find(|n| n.name_id == ttf_parser::name_id::FAMILY)
            .and_then(|n| n.to_string())
    }

    #[test]
    fn m_maps_after_the_patch_and_not_before() {
        assert_eq!(face(NOTO_COLOR_EMOJI).unwrap().glyph_index('m'), None);
        let patched = prepare(NOTO_COLOR_EMOJI);
        let m = face(&patched).unwrap().glyph_index('m').unwrap();
        assert_ne!(m.0, 0);
        assert_eq!(Some(m), face(NOTO_COLOR_EMOJI).unwrap().glyph_index(' '));
        assert_eq!(family(&patched).as_deref(), Some(FAMILY));
        assert_eq!(
            family(NOTO_COLOR_EMOJI).as_deref(),
            Some("Noto Color Emoji")
        );
    }

    #[test]
    fn every_other_mapping_is_unchanged() {
        let patched = prepare(NOTO_COLOR_EMOJI);
        let (before, after) = (face(NOTO_COLOR_EMOJI).unwrap(), face(&patched).unwrap());
        let mut count = 0;
        for subtable in before.tables().cmap.unwrap().subtables {
            subtable.codepoints(|c| {
                let ch = char::from_u32(c).unwrap();
                assert_eq!(after.glyph_index(ch), before.glyph_index(ch), "U+{c:04X}");
                count += 1;
            });
        }
        assert!(count > 1000, "{count}");
        // Variation sequences (format 14) too: ☺ with VS16 asks for its emoji form.
        let (smiley, vs16) = ('\u{263A}', '\u{FE0F}');
        assert_eq!(
            after.glyph_variation_index(smiley, vs16),
            before.glyph_variation_index(smiley, vs16)
        );
        assert!(before.glyph_variation_index(smiley, vs16).is_some());
        assert_eq!(after.number_of_glyphs(), before.number_of_glyphs());
    }

    #[test]
    fn a_font_with_an_m_keeps_its_cmap() {
        let inter = crate::assets::FONT_FILES[1];
        let patched = prepare(inter);
        let (before, after) = (face(inter).unwrap(), face(&patched).unwrap());
        assert_eq!(after.glyph_index('m'), before.glyph_index('m'));
        let cmap = |f: &[u8]| Tables::read(f).unwrap().data(f, CMAP).unwrap().to_vec();
        assert_eq!(cmap(&patched), cmap(inter));
    }

    #[test]
    fn a_truncated_or_malformed_font_is_left_as_it_was() {
        let font = NOTO_COLOR_EMOJI;
        let tables = Tables::read(font).unwrap();
        let (_, cmap_at, cmap_len, record) = *tables.records.iter().find(|r| r.0 == CMAP).unwrap();
        // The file cut short inside the cmap, and at a spread of other points.
        for cut in [cmap_at + 10, cmap_at + cmap_len / 2, 3, 40, font.len() / 2] {
            assert!(
                matches!(prepare(&font[..cut]), Cow::Borrowed(_)),
                "cut at {cut}"
            );
        }
        // The cmap's own length cut short: its format-12 groups run past it.
        let mut short = font.to_vec();
        short[record + 12..record + 16].copy_from_slice(&40u32.to_be_bytes());
        assert!(matches!(prepare(&short), Cow::Borrowed(_)));
        // A group count far larger than the table.
        let mut huge = font.to_vec();
        let f12 = cmap_at + format12(&font[cmap_at..cmap_at + cmap_len]).unwrap();
        huge[f12 + 12..f12 + 16].copy_from_slice(&u32::MAX.to_be_bytes());
        assert!(matches!(prepare(&huge), Cow::Borrowed(_)));
        // Groups out of order.
        let mut shuffled = font.to_vec();
        let first = shuffled[f12 + 16..f12 + 28].to_vec();
        let second = shuffled[f12 + 28..f12 + 40].to_vec();
        shuffled[f12 + 16..f12 + 28].copy_from_slice(&second);
        shuffled[f12 + 28..f12 + 40].copy_from_slice(&first);
        assert!(matches!(prepare(&shuffled), Cow::Borrowed(_)));
        assert!(matches!(prepare(b"not a font"), Cow::Borrowed(_)));
    }

    /// Through the text system the app draws with: each emoji lays out in a glyph of the emoji
    /// font, not an empty run. Without the patch GPUI drops the fallback and this fails.
    #[test]
    fn emoji_lay_out_in_the_emoji_font() {
        use gpui::{Font, FontFallbacks, FontRun, font, px};

        let platform = gpui_platform::current_platform(true);
        let text = platform.text_system();
        let mut fonts: Vec<Cow<'static, [u8]>> = crate::assets::FONT_FILES
            .iter()
            .map(|f| Cow::Borrowed(*f))
            .collect();
        fonts.push(prepare(NOTO_COLOR_EMOJI));
        text.add_fonts(fonts).unwrap();

        let emoji_font = text.font_id(&font(FAMILY)).unwrap();
        let inter = Font {
            fallbacks: Some(FontFallbacks::from_fonts(vec![FAMILY.to_string()])),
            ..font(crate::assets::SANS)
        };
        let inter_id = text.font_id(&inter).unwrap();
        for emoji in ["👀", "🚀", "🫨"] {
            for size in [13., 15.] {
                let line = format!("a {emoji} b");
                let layout = text.layout_line(
                    &line,
                    px(size),
                    &[FontRun {
                        len: line.len(),
                        font_id: inter_id,
                    }],
                );
                let glyphs: Vec<_> = layout
                    .runs
                    .iter()
                    .flat_map(|run| run.glyphs.iter().map(move |g| (run.font_id, g)))
                    .filter(|(_, g)| g.index == 2)
                    .collect();
                assert_eq!(glyphs.len(), 1, "{emoji} at {size}: {:?}", layout.runs);
                let (font_id, glyph) = glyphs[0];
                assert_eq!(font_id, emoji_font, "{emoji} at {size}");
                assert_ne!(glyph.id.0, 0, "{emoji} at {size}");
                assert!(glyph.is_emoji, "{emoji} at {size}");
            }
        }
    }
}
