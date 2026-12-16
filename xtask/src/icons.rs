//! The app icon: PNGs rendered from `docs/design/icon/`, the SVGs the frame `app-icon` draws,
//! and macOS's `.icns` made from them.
//!
//! - `icons` writes `crates/app/assets/icon/<n>.png` at each of [`SIZES`]: 16 and 32 from
//!   `armageddon-small.svg` (its full-bleed tile and heavier strokes), the rest from
//!   `armageddon-app.svg`.
//! - `icons --check` renders them again and fails where a committed PNG differs by more than
//!   [`TOLERANCE`] in any channel of any pixel: rounding may differ between hosts (tiny-skia's
//!   SIMD on aarch64 and on x86_64), a changed pixel doesn't hide in it.

use std::fs;
use std::path::{Path, PathBuf};

use resvg::{tiny_skia, usvg};

/// The sizes rendered and committed.
pub const SIZES: [u32; 8] = [16, 32, 48, 64, 128, 256, 512, 1024];
/// Up to this size the small drawing is used.
const SMALL_UP_TO: u32 = 32;
/// The most any channel of a pixel may differ from the render before `--check` fails.
pub const TOLERANCE: u8 = 2;

/// The `.icns` entries: each type and the PNG's size it holds (Apple's `iconutil` set).
const ICNS: [(&[u8; 4], u32); 11] = [
    (b"icp4", 16),
    (b"icp5", 32),
    (b"icp6", 64),
    (b"ic07", 128),
    (b"ic08", 256),
    (b"ic09", 512),
    (b"ic10", 1024),
    (b"ic11", 32),
    (b"ic12", 64),
    (b"ic13", 256),
    (b"ic14", 512),
];

/// Where the committed PNGs are.
pub fn dir(root: &Path) -> PathBuf {
    root.join("crates/app/assets/icon")
}

/// The committed PNG of `size`.
pub fn png(root: &Path, size: u32) -> PathBuf {
    dir(root).join(format!("{size}.png"))
}

/// The SVG drawn at `size`.
fn source(root: &Path, size: u32) -> PathBuf {
    let name = if size <= SMALL_UP_TO {
        "armageddon-small.svg"
    } else {
        "armageddon-app.svg"
    };
    root.join("docs/design/icon").join(name)
}

/// `svg` drawn on a `size` × `size` canvas.
pub fn render(svg: &[u8], size: u32) -> Result<tiny_skia::Pixmap, String> {
    let tree = usvg::Tree::from_data(svg, &usvg::Options::default())
        .map_err(|e| format!("the icon's SVG doesn't read: {e}"))?;
    let mut pixmap =
        tiny_skia::Pixmap::new(size, size).ok_or_else(|| format!("no {size} px canvas"))?;
    let drawn = tree.size();
    let scale =
        tiny_skia::Transform::from_scale(size as f32 / drawn.width(), size as f32 / drawn.height());
    resvg::render(&tree, scale, &mut pixmap.as_mut());
    Ok(pixmap)
}

fn render_size(root: &Path, size: u32) -> Result<tiny_skia::Pixmap, String> {
    let path = source(root, size);
    let svg = fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    render(&svg, size)
}

/// Writes every size's PNG.
pub fn write(root: &Path) -> Result<(), String> {
    let dir = dir(root);
    fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for size in SIZES {
        let bytes = render_size(root, size)?
            .encode_png()
            .map_err(|e| format!("{size} px: {e}"))?;
        let path = png(root, size);
        fs::write(&path, bytes).map_err(|e| format!("{}: {e}", path.display()))?;
        eprintln!("xtask: wrote {}", path.display());
    }
    Ok(())
}

/// Fails, naming each, where a committed PNG isn't what the SVGs render.
pub fn check(root: &Path) -> Result<(), String> {
    let mut wrong = Vec::new();
    for size in SIZES {
        let path = png(root, size);
        let committed = match fs::read(&path) {
            Ok(bytes) => tiny_skia::Pixmap::decode_png(&bytes)
                .map_err(|e| format!("{}: {e}", path.display()))?,
            Err(e) => {
                wrong.push(format!("{}: {e}", path.display()));
                continue;
            }
        };
        if let Some(why) = differs(&render_size(root, size)?, &committed) {
            wrong.push(format!("{}: {why}", path.display()));
        }
    }
    if wrong.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "the icon's PNGs aren't what docs/design/icon/ renders (run `cargo xtask icons`):\n  {}",
            wrong.join("\n  ")
        ))
    }
}

/// How `got` differs from `want` beyond [`TOLERANCE`], if it does.
pub fn differs(want: &tiny_skia::Pixmap, got: &tiny_skia::Pixmap) -> Option<String> {
    if (want.width(), want.height()) != (got.width(), got.height()) {
        return Some(format!(
            "{}×{}, not {}×{}",
            got.width(),
            got.height(),
            want.width(),
            want.height()
        ));
    }
    let mut first = None;
    let mut count = 0usize;
    let (want_px, got_px) = (
        want.data().as_chunks::<4>().0,
        got.data().as_chunks::<4>().0,
    );
    for (ix, (a, b)) in want_px.iter().zip(got_px).enumerate() {
        if a.iter().zip(b).any(|(a, b)| a.abs_diff(*b) > TOLERANCE) {
            count += 1;
            first.get_or_insert(ix);
        }
    }
    let ix = first? as u32;
    Some(format!(
        "{count} pixels differ, the first at ({}, {})",
        ix % want.width(),
        ix / want.width()
    ))
}

/// An `.icns` entry: its type and its PNG.
pub type Entry = ([u8; 4], Vec<u8>);

/// macOS's icon file, from the committed PNGs.
pub fn icns(root: &Path) -> Result<Vec<u8>, String> {
    let mut entries = Vec::new();
    for (kind, size) in ICNS {
        let path = png(root, size);
        let png = fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        entries.push((*kind, png));
    }
    Ok(icns_of(&entries))
}

/// The `.icns` container: "icns" and the file's length, then each entry's type, its length
/// with its 8-byte header, and its PNG. Lengths are big-endian.
pub fn icns_of(entries: &[Entry]) -> Vec<u8> {
    let length = 8 + entries.iter().map(|(_, png)| 8 + png.len()).sum::<usize>();
    let mut out = Vec::with_capacity(length);
    out.extend_from_slice(b"icns");
    out.extend_from_slice(&(length as u32).to_be_bytes());
    for (kind, png) in entries {
        out.extend_from_slice(kind);
        out.extend_from_slice(&((8 + png.len()) as u32).to_be_bytes());
        out.extend_from_slice(png);
    }
    out
}

/// Each entry of an `.icns`: its type and its data.
#[cfg(test)]
pub fn icns_entries(data: &[u8]) -> Result<Vec<Entry>, String> {
    let head = |at: usize| -> Result<([u8; 4], usize), String> {
        let kind: [u8; 4] = data
            .get(at..at + 4)
            .and_then(|k| k.try_into().ok())
            .ok_or("cut short")?;
        let len: [u8; 4] = data
            .get(at + 4..at + 8)
            .and_then(|l| l.try_into().ok())
            .ok_or("cut short")?;
        Ok((kind, u32::from_be_bytes(len) as usize))
    };
    let (magic, total) = head(0)?;
    if &magic != b"icns" || total != data.len() {
        return Err(format!("not an icns of {} bytes", data.len()));
    }
    let mut entries = Vec::new();
    let mut at = 8;
    while at < total {
        let (kind, len) = head(at)?;
        let body = data
            .get(at + 8..at + len)
            .filter(|_| len >= 8)
            .ok_or("an entry runs past the end")?;
        entries.push((kind, body.to_vec()));
        at += len;
    }
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> PathBuf {
        crate::root()
    }

    #[test]
    fn the_committed_pngs_are_what_the_svgs_render() {
        check(&root()).unwrap();
        for size in SIZES {
            let bytes = fs::read(png(&root(), size)).unwrap();
            let png = tiny_skia::Pixmap::decode_png(&bytes).unwrap();
            assert_eq!((png.width(), png.height()), (size, size));
        }
    }

    /// One pixel changed past the tolerance fails the check; one within it doesn't.
    #[test]
    fn a_changed_pixel_is_found() {
        let want = render_size(&root(), 64).unwrap();
        let mut got = want.clone();
        let at = (40 * 64 + 30) * 4;
        got.data_mut()[at] = got.data()[at].wrapping_add(TOLERANCE);
        assert_eq!(differs(&want, &got), None);
        got.data_mut()[at] = got.data()[at].wrapping_add(40);
        assert_eq!(
            differs(&want, &got).as_deref(),
            Some("1 pixels differ, the first at (30, 40)")
        );
    }

    #[test]
    fn small_sizes_draw_the_small_svg() {
        assert!(source(&root(), 16).ends_with("armageddon-small.svg"));
        assert!(source(&root(), 32).ends_with("armageddon-small.svg"));
        assert!(source(&root(), 48).ends_with("armageddon-app.svg"));
    }

    /// Every entry Apple's set has, each the committed PNG of its size, and the lengths add up.
    #[test]
    fn the_icns_holds_each_size_as_its_png() {
        let data = icns(&root()).unwrap();
        let entries = icns_entries(&data).unwrap();
        let kinds: Vec<&[u8]> = entries.iter().map(|(k, _)| &k[..]).collect();
        assert_eq!(
            kinds,
            [
                &b"icp4"[..],
                b"icp5",
                b"icp6",
                b"ic07",
                b"ic08",
                b"ic09",
                b"ic10",
                b"ic11",
                b"ic12",
                b"ic13",
                b"ic14"
            ]
        );
        for ((kind, body), (_, size)) in entries.iter().zip(ICNS) {
            assert_eq!(body, &fs::read(png(&root(), size)).unwrap(), "{kind:?}");
            assert_eq!(&body[..8], b"\x89PNG\r\n\x1a\n");
        }
        assert_eq!(
            u32::from_be_bytes(data[4..8].try_into().unwrap()) as usize,
            data.len()
        );
    }

    #[test]
    fn a_damaged_icns_is_refused() {
        let data = icns_of(&[(*b"icp4", vec![1, 2, 3])]);
        assert_eq!(icns_entries(&data).unwrap().len(), 1);
        assert!(icns_entries(&data[..data.len() - 1]).is_err());
        let mut long = data.clone();
        long[15] = 200;
        assert!(icns_entries(&long).is_err());
    }
}
