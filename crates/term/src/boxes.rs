//! Box drawing and blocks (U+2500–U+259F) as shapes, not glyphs: a font's lines stop short of
//! the cell's edges and its blocks of the line's height, so a box's sides wouldn't join across
//! rows. Each shape is in pixels from the cell's top left; [`snap`] puts it on device pixels.

/// A cell's size, and how thick a light line is, in pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Cell {
    pub(crate) w: f32,
    pub(crate) h: f32,
    /// A light line's width: a whole number of device pixels. Heavy is twice it.
    pub(crate) stroke: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Shape {
    /// A rectangle in the cell's colour, at `alpha` (a shade is less than 1).
    Rect {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        alpha: f32,
    },
    /// A quarter circle's curve from `from` to `to`, bending toward `ctrl`, `width` wide.
    Curve {
        from: (f32, f32),
        ctrl: (f32, f32),
        to: (f32, f32),
        width: f32,
    },
    /// A straight line, `width` wide.
    Line {
        from: (f32, f32),
        to: (f32, f32),
        width: f32,
    },
}

const fn rect(x: f32, y: f32, w: f32, h: f32) -> Shape {
    Shape::Rect {
        x,
        y,
        w,
        h,
        alpha: 1.0,
    }
}

/// An arm's weight.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum W {
    No,
    Light,
    Heavy,
    Double,
}

/// U+2500–U+257F: each character's arms, left, up, right, down, as `.` none, `l` light, `h`
/// heavy, `d` double. `-` marks those drawn otherwise: dashes, arcs and diagonals.
const ARMS: [&[u8; 4]; 128] = [
    b"l.l.", b"h.h.", b".l.l", b".h.h", b"----", b"----", b"----", b"----", // 2500
    b"----", b"----", b"----", b"----", b"..ll", b"..hl", b"..lh", b"..hh", // 2508
    b"l..l", b"h..l", b"l..h", b"h..h", b".ll.", b".lh.", b".hl.", b".hh.", // 2510
    b"ll..", b"hl..", b"lh..", b"hh..", b".lll", b".lhl", b".hll", b".llh", // 2518
    b".hlh", b".hhl", b".lhh", b".hhh", b"ll.l", b"hl.l", b"lh.l", b"ll.h", // 2520
    b"lh.h", b"hh.l", b"hl.h", b"hh.h", b"l.ll", b"h.ll", b"l.hl", b"h.hl", // 2528
    b"l.lh", b"h.lh", b"l.hh", b"h.hh", b"lll.", b"hll.", b"llh.", b"hlh.", // 2530
    b"lhl.", b"hhl.", b"lhh.", b"hhh.", b"llll", b"hlll", b"llhl", b"hlhl", // 2538
    b"lhll", b"lllh", b"lhlh", b"hhll", b"lhhl", b"hllh", b"llhh", b"hhhl", // 2540
    b"hlhh", b"hhlh", b"lhhh", b"hhhh", b"----", b"----", b"----", b"----", // 2548
    b"d.d.", b".d.d", b"..dl", b"..ld", b"..dd", b"d..l", b"l..d", b"d..d", // 2550
    b".ld.", b".dl.", b".dd.", b"dl..", b"ld..", b"dd..", b".ldl", b".dld", // 2558
    b".ddd", b"dl.l", b"ld.d", b"dd.d", b"d.dl", b"l.ld", b"d.dd", b"dld.", // 2560
    b"ldl.", b"ddd.", b"dldl", b"ldld", b"dddd", b"----", b"----", b"----", // 2568
    b"----", b"----", b"----", b"----", b"l...", b".l..", b"..l.", b"...l", // 2570
    b"h...", b".h..", b"..h.", b"...h", b"l.h.", b".l.h", b"h.l.", b".h.l", // 2578
];

fn arms(c: char) -> Option<[W; 4]> {
    let i = (c as usize).checked_sub(0x2500)?;
    let row = **ARMS.get(i)?;
    if row[0] == b'-' {
        return None;
    }
    Some(row.map(|b| match b {
        b'l' => W::Light,
        b'h' => W::Heavy,
        b'd' => W::Double,
        _ => W::No,
    }))
}

/// The shapes that draw `c`, or `None` to leave it to the font.
pub(crate) fn shapes(c: char, cell: Cell) -> Option<Vec<Shape>> {
    match c {
        '\u{2504}'..='\u{250b}' | '\u{254c}'..='\u{254f}' => Some(dashes(c, cell)),
        '\u{256d}'..='\u{2570}' => Some(arc(c, cell)),
        '\u{2571}'..='\u{2573}' => Some(diagonals(c, cell)),
        '\u{2500}'..='\u{257f}' => arms(c).map(|a| lines(a, cell)),
        '\u{2580}'..='\u{259f}' => Some(block(c, cell)),
        _ => None,
    }
}

/// How wide an arm of weight `w` is (a double's two lines and the gap between them).
fn span(w: W, s: f32) -> f32 {
    match w {
        W::No => 0.0,
        W::Light => s,
        W::Heavy => 2.0 * s,
        W::Double => 3.0 * s,
    }
}

/// Lines from the centre to the edges, one per arm: [left, up, right, down].
fn lines(a: [W; 4], cell: Cell) -> Vec<Shape> {
    let s = cell.stroke;
    let (cx, cy) = (cell.w / 2.0, cell.h / 2.0);
    let mut out = Vec::new();
    // Each arm runs from the far edge to just past the centre, so it covers the widest arm
    // across it and corners close.
    let across_h = span(a[1], s).max(span(a[3], s));
    let across_v = span(a[0], s).max(span(a[2], s));
    for (dir, w) in a.iter().enumerate() {
        if *w == W::No {
            continue;
        }
        let horizontal = dir % 2 == 0;
        let (c, len, across) = if horizontal {
            (cx, cell.w, across_h)
        } else {
            (cy, cell.h, across_v)
        };
        // Where the arm's lines sit across it, from the line's centre, and how far each
        // reaches past the centre toward the other side.
        let offsets: Vec<(f32, f32)> = if *w == W::Double {
            // Each of the two lines stops at a perpendicular arm on its own side, else runs
            // to the far side of whatever crosses the centre.
            let (before, after) = if horizontal {
                (a[1], a[3])
            } else {
                (a[0], a[2])
            };
            [(-s, before), (s, after)]
                .into_iter()
                .map(|(off, side)| {
                    let reach = match side {
                        W::No => across / 2.0,
                        W::Double => -s + s / 2.0,
                        W::Light | W::Heavy => span(side, s) / 2.0,
                    };
                    (off, reach)
                })
                .collect()
        } else {
            vec![(0.0, across / 2.0)]
        };
        let thick = if *w == W::Heavy { 2.0 * s } else { s };
        for (off, reach) in offsets {
            let (from, to) = if dir < 2 {
                (0.0, c + reach)
            } else {
                (c - reach, len)
            };
            let centre = if horizontal { cy } else { cx } + off;
            let (start, extent) = (centre - thick / 2.0, thick);
            out.push(if horizontal {
                rect(from, start, to - from, extent)
            } else {
                rect(start, from, extent, to - from)
            });
        }
    }
    out
}

fn dashes(c: char, cell: Cell) -> Vec<Shape> {
    let (n, heavy, horizontal) = match c {
        '\u{2504}' => (3, false, true),
        '\u{2505}' => (3, true, true),
        '\u{2506}' => (3, false, false),
        '\u{2507}' => (3, true, false),
        '\u{2508}' => (4, false, true),
        '\u{2509}' => (4, true, true),
        '\u{250a}' => (4, false, false),
        '\u{250b}' => (4, true, false),
        '\u{254c}' => (2, false, true),
        '\u{254d}' => (2, true, true),
        '\u{254e}' => (2, false, false),
        _ => (2, true, false),
    };
    let thick = if heavy {
        2.0 * cell.stroke
    } else {
        cell.stroke
    };
    let len = if horizontal { cell.w } else { cell.h };
    let step = len / n as f32;
    // A dash and half a gap on each side, so a run of cells keeps an even rhythm.
    let gap = step / 4.0;
    (0..n)
        .map(|i| {
            let from = i as f32 * step + gap / 2.0;
            let dash = step - gap;
            if horizontal {
                rect(from, cell.h / 2.0 - thick / 2.0, dash, thick)
            } else {
                rect(cell.w / 2.0 - thick / 2.0, from, thick, dash)
            }
        })
        .collect()
}

/// ╭ ╮ ╯ ╰: a quarter circle through the centre's corner, with straight runs to the edges.
fn arc(c: char, cell: Cell) -> Vec<Shape> {
    let (cx, cy) = (cell.w / 2.0, cell.h / 2.0);
    let r = cx.min(cy);
    // Which way the horizontal run goes (right +1, left -1), and the vertical (down +1, up -1).
    let (dx, dy) = match c {
        '\u{256d}' => (1.0, 1.0),
        '\u{256e}' => (-1.0, 1.0),
        '\u{256f}' => (-1.0, -1.0),
        _ => (1.0, -1.0),
    };
    let s = cell.stroke;
    let from = (cx + dx * r, cy);
    let to = (cx, cy + dy * r);
    let mut out = vec![Shape::Curve {
        from,
        ctrl: (cx, cy),
        to,
        width: s,
    }];
    // The horizontal run, from the curve's end to the edge.
    let (x0, x1) = if dx > 0.0 {
        (from.0, cell.w)
    } else {
        (0.0, from.0)
    };
    if x1 > x0 {
        out.push(rect(x0, cy - s / 2.0, x1 - x0, s));
    }
    let (y0, y1) = if dy > 0.0 {
        (to.1, cell.h)
    } else {
        (0.0, to.1)
    };
    if y1 > y0 {
        out.push(rect(cx - s / 2.0, y0, s, y1 - y0));
    }
    out
}

fn diagonals(c: char, cell: Cell) -> Vec<Shape> {
    let up = Shape::Line {
        from: (0.0, cell.h),
        to: (cell.w, 0.0),
        width: cell.stroke,
    };
    let down = Shape::Line {
        from: (0.0, 0.0),
        to: (cell.w, cell.h),
        width: cell.stroke,
    };
    match c {
        '\u{2571}' => vec![up],
        '\u{2572}' => vec![down],
        _ => vec![up, down],
    }
}

fn block(c: char, cell: Cell) -> Vec<Shape> {
    let (w, h) = (cell.w, cell.h);
    let eighth = |n: u32| n as f32 / 8.0;
    let shade = |alpha: f32| Shape::Rect {
        x: 0.0,
        y: 0.0,
        w,
        h,
        alpha,
    };
    let code = c as u32;
    match code {
        0x2580 => vec![rect(0.0, 0.0, w, h / 2.0)],
        // ▁ … █: the lower n eighths.
        0x2581..=0x2588 => {
            let part = h * eighth(code - 0x2580);
            vec![rect(0.0, h - part, w, part)]
        }
        // ▉ … ▏: the left n eighths, seven down to one.
        0x2589..=0x258f => vec![rect(0.0, 0.0, w * eighth(0x2590 - code), h)],
        0x2590 => vec![rect(w / 2.0, 0.0, w / 2.0, h)],
        0x2591 => vec![shade(0.25)],
        0x2592 => vec![shade(0.5)],
        0x2593 => vec![shade(0.75)],
        0x2594 => vec![rect(0.0, 0.0, w, h / 8.0)],
        0x2595 => vec![rect(w * 7.0 / 8.0, 0.0, w / 8.0, h)],
        _ => {
            // The quadrants, as upper left 1, upper right 2, lower left 4, lower right 8.
            let mask = match code {
                0x2596 => 4,
                0x2597 => 8,
                0x2598 => 1,
                0x2599 => 1 | 4 | 8,
                0x259a => 1 | 8,
                0x259b => 1 | 2 | 4,
                0x259c => 1 | 2 | 8,
                0x259d => 2,
                0x259e => 2 | 4,
                _ => 2 | 4 | 8,
            };
            let (hw, hh) = (w / 2.0, h / 2.0);
            [(1, 0.0, 0.0), (2, hw, 0.0), (4, 0.0, hh), (8, hw, hh)]
                .into_iter()
                .filter(|(bit, ..)| mask & bit != 0)
                .map(|(_, x, y)| rect(x, y, hw, hh))
                .collect()
        }
    }
}

/// A rectangle at `origin` (the cell's top left, in pixels), with each edge put on the device
/// pixel nearest it. Two cells' shared edge lands on the same device pixel, so lines join.
pub(crate) fn snap(x: f32, y: f32, w: f32, h: f32, origin: (f32, f32), scale: f32) -> [f32; 4] {
    let at = |v: f32| (v * scale).round() / scale;
    let (left, top) = (at(origin.0 + x), at(origin.1 + y));
    let (right, bottom) = (at(origin.0 + x + w), at(origin.1 + y + h));
    [left, top, right - left, bottom - top]
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    /// JetBrains Mono 12 px's cell: 7.2 by 20.
    const CELL: Cell = Cell {
        w: 7.2,
        h: 20.0,
        stroke: 1.0,
    };

    fn rects(c: char, cell: Cell) -> Vec<[f32; 4]> {
        shapes(c, cell)
            .unwrap()
            .into_iter()
            .filter_map(|s| match s {
                Shape::Rect { x, y, w, h, .. } => Some([x, y, w, h]),
                _ => None,
            })
            .collect()
    }

    fn close(a: &[[f32; 4]], b: &[[f32; 4]]) -> bool {
        a.len() == b.len()
            && a.iter()
                .zip(b)
                .all(|(x, y)| x.iter().zip(y).all(|(p, q)| (p - q).abs() < 1e-4))
    }

    #[test]
    fn a_table_of_characters_and_their_shapes() {
        let (cx, cy) = (3.6, 10.0);
        let cases: &[(char, Vec<[f32; 4]>)] = &[
            // ─: two halves meeting at the centre.
            (
                '─',
                vec![[0.0, cy - 0.5, cx, 1.0], [cx, cy - 0.5, 7.2 - cx, 1.0]],
            ),
            // │
            (
                '│',
                vec![[cx - 0.5, 0.0, 1.0, cy], [cx - 0.5, cy, 1.0, 20.0 - cy]],
            ),
            // ━: heavy is twice the stroke.
            (
                '━',
                vec![[0.0, cy - 1.0, cx, 2.0], [cx, cy - 1.0, 7.2 - cx, 2.0]],
            ),
            // ┌: right and down, each reaching back over the other's half width.
            (
                '┌',
                vec![
                    [cx - 0.5, cy - 0.5, 7.2 - cx + 0.5, 1.0],
                    [cx - 0.5, cy - 0.5, 1.0, 20.0 - cy + 0.5],
                ],
            ),
            // ┍: down light, right heavy.
            (
                '┍',
                vec![
                    [cx - 0.5, cy - 1.0, 7.2 - cx + 0.5, 2.0],
                    [cx - 0.5, cy - 1.0, 1.0, 20.0 - cy + 1.0],
                ],
            ),
            // ╴ ╷: a half line, to the centre.
            ('╴', vec![[0.0, cy - 0.5, cx, 1.0]]),
            ('╷', vec![[cx - 0.5, cy, 1.0, 20.0 - cy]]),
            // ═: two lines a stroke either side of the centre.
            (
                '═',
                vec![
                    [0.0, cy - 1.5, cx, 1.0],
                    [0.0, cy + 0.5, cx, 1.0],
                    [cx, cy - 1.5, 7.2 - cx, 1.0],
                    [cx, cy + 0.5, 7.2 - cx, 1.0],
                ],
            ),
            // ╔: the outer lines meet at the outer corner, the inner at the inner one.
            (
                '╔',
                vec![
                    [cx - 1.5, cy - 1.5, 7.2 - cx + 1.5, 1.0],
                    [cx + 0.5, cy + 0.5, 7.2 - cx - 0.5, 1.0],
                    [cx - 1.5, cy - 1.5, 1.0, 20.0 - cy + 1.5],
                    [cx + 0.5, cy + 0.5, 1.0, 20.0 - cy - 0.5],
                ],
            ),
            // ╓: a light right arm reaching across the double down arm.
            (
                '╓',
                vec![
                    [cx - 1.5, cy - 0.5, 7.2 - cx + 1.5, 1.0],
                    [cx - 1.5, cy - 0.5, 1.0, 20.0 - cy + 0.5],
                    [cx + 0.5, cy - 0.5, 1.0, 20.0 - cy + 0.5],
                ],
            ),
            // █ ▀ ▐ ▏
            ('█', vec![[0.0, 0.0, 7.2, 20.0]]),
            ('▀', vec![[0.0, 0.0, 7.2, 10.0]]),
            ('▄', vec![[0.0, 10.0, 7.2, 10.0]]),
            ('▁', vec![[0.0, 17.5, 7.2, 2.5]]),
            ('▐', vec![[3.6, 0.0, 3.6, 20.0]]),
            ('▉', vec![[0.0, 0.0, 6.3, 20.0]]),
            ('▏', vec![[0.0, 0.0, 0.9, 20.0]]),
            ('▔', vec![[0.0, 0.0, 7.2, 2.5]]),
            ('▕', vec![[6.3, 0.0, 0.9, 20.0]]),
            // ▚: upper left and lower right.
            ('▚', vec![[0.0, 0.0, 3.6, 10.0], [3.6, 10.0, 3.6, 10.0]]),
            (
                '▟',
                vec![
                    [3.6, 0.0, 3.6, 10.0],
                    [0.0, 10.0, 3.6, 10.0],
                    [3.6, 10.0, 3.6, 10.0],
                ],
            ),
        ];
        for (c, want) in cases {
            let got = rects(*c, CELL);
            assert!(close(&got, want), "{c}: {got:?}");
        }
    }

    #[test]
    fn shades_fill_the_cell_at_a_quarter_a_half_and_three_quarters() {
        for (c, want) in [('░', 0.25), ('▒', 0.5), ('▓', 0.75)] {
            let s = shapes(c, CELL).unwrap();
            assert_eq!(
                s,
                vec![Shape::Rect {
                    x: 0.0,
                    y: 0.0,
                    w: 7.2,
                    h: 20.0,
                    alpha: want
                }]
            );
        }
    }

    #[test]
    fn dashes_are_n_even_pieces() {
        for (c, n) in [('┄', 3), ('┈', 4), ('╌', 2), ('┆', 3), ('┊', 4), ('╎', 2)] {
            let got = rects(c, CELL);
            assert_eq!(got.len(), n, "{c}");
            let gaps: Vec<f32> = got
                .windows(2)
                .map(|p| {
                    if p[0][1] == p[1][1] {
                        p[1][0] - p[0][0]
                    } else {
                        p[1][1] - p[0][1]
                    }
                })
                .collect();
            assert!(
                gaps.iter().all(|g| (g - gaps[0]).abs() < 1e-4),
                "{c}: {gaps:?}"
            );
        }
        // Each piece is three quarters of its step, centred in it: 7.2 / 3 = 2.4, a dash of 1.8.
        let mid = 10.0 - 0.5;
        let want = [
            [0.3, mid, 1.8, 1.0],
            [2.7, mid, 1.8, 1.0],
            [5.1, mid, 1.8, 1.0],
        ];
        assert!(close(&rects('┄', CELL), &want), "{:?}", rects('┄', CELL));
        // Heavy is twice as thick.
        assert_eq!(rects('┅', CELL)[0][3], 2.0);
        assert_eq!(rects('┇', CELL)[0][2], 2.0);
    }

    #[test]
    fn arcs_curve_through_the_centres_corner_and_run_to_two_edges() {
        let (cx, cy, r) = (3.6, 10.0, 3.6);
        let s = shapes('╭', CELL).unwrap();
        assert_eq!(
            s[0],
            Shape::Curve {
                from: (cx + r, cy),
                ctrl: (cx, cy),
                to: (cx, cy + r),
                width: 1.0
            }
        );
        // The curve already reaches the right edge; the run down goes on to the bottom.
        assert!(close(
            &rects('╭', CELL),
            &[[cx - 0.5, cy + r, 1.0, 20.0 - cy - r]]
        ));
        let s = shapes('╯', CELL).unwrap();
        assert_eq!(
            s[0],
            Shape::Curve {
                from: (cx - r, cy),
                ctrl: (cx, cy),
                to: (cx, cy - r),
                width: 1.0
            }
        );
        assert!(close(&rects('╯', CELL), &[[cx - 0.5, 0.0, 1.0, cy - r]]));
        // Each corner bends toward its own two edges.
        for (c, from, to) in [
            ('╭', (cx + r, cy), (cx, cy + r)),
            ('╮', (cx - r, cy), (cx, cy + r)),
            ('╯', (cx - r, cy), (cx, cy - r)),
            ('╰', (cx + r, cy), (cx, cy - r)),
        ] {
            let ctrl = (cx, cy);
            let curve = Shape::Curve {
                from,
                ctrl,
                to,
                width: 1.0,
            };
            assert_eq!(shapes(c, CELL).unwrap()[0], curve, "{c}");
        }
    }

    #[test]
    fn quadrants_fill_their_quarters() {
        let (hw, hh) = (3.6, 10.0);
        let [tl, tr, bl, br] = [
            [0.0, 0.0, hw, hh],
            [hw, 0.0, hw, hh],
            [0.0, hh, hw, hh],
            [hw, hh, hw, hh],
        ];
        let table: [(char, &[[f32; 4]]); 10] = [
            ('▖', &[bl]),
            ('▗', &[br]),
            ('▘', &[tl]),
            ('▙', &[tl, bl, br]),
            ('▚', &[tl, br]),
            ('▛', &[tl, tr, bl]),
            ('▜', &[tl, tr, br]),
            ('▝', &[tr]),
            ('▞', &[tr, bl]),
            ('▟', &[tr, bl, br]),
        ];
        for (c, want) in table {
            assert!(close(&rects(c, CELL), want), "{c}: {:?}", rects(c, CELL));
        }
    }

    #[test]
    fn snapping_rounds_each_edge_to_the_nearest_device_pixel() {
        // At 2×, 0.3 is 0.6 device px: nearest is 1, so 0.5. Flooring would give 0.
        assert_eq!(
            snap(0.3, 0.8, 1.0, 1.0, (0.0, 0.0), 2.0),
            [0.5, 1.0, 1.0, 1.0]
        );
        // The origin counts: 10.1 + 0.3 is 10.4 at 1×, so 10, and the right edge 11.4 is 11.
        assert_eq!(
            snap(0.3, 0.0, 1.0, 1.0, (10.1, 0.0), 1.0),
            [10.0, 0.0, 1.0, 1.0]
        );
    }

    #[test]
    fn diagonals_run_corner_to_corner() {
        let line = |from, to| Shape::Line {
            from,
            to,
            width: 1.0,
        };
        assert_eq!(
            shapes('╱', CELL).unwrap(),
            vec![line((0.0, 20.0), (7.2, 0.0))]
        );
        assert_eq!(
            shapes('╲', CELL).unwrap(),
            vec![line((0.0, 0.0), (7.2, 20.0))]
        );
        assert_eq!(shapes('╳', CELL).unwrap().len(), 2);
    }

    /// The device-pixel rows (or columns) a character's rects cover at `origin`.
    fn covered(c: char, origin: (f32, f32), scale: f32, vertical: bool) -> (f32, f32) {
        let snapped: Vec<[f32; 4]> = rects(c, CELL)
            .into_iter()
            .map(|[x, y, w, h]| snap(x, y, w, h, origin, scale))
            .collect();
        let lo = snapped
            .iter()
            .map(|r| if vertical { r[1] } else { r[0] })
            .fold(f32::MAX, f32::min);
        let hi = snapped
            .iter()
            .map(|r| if vertical { r[1] + r[3] } else { r[0] + r[2] })
            .fold(f32::MIN, f32::max);
        (lo, hi)
    }

    #[test]
    fn a_vertical_line_meets_the_one_below_at_1x_and_2x() {
        for scale in [1.0, 2.0] {
            for col in [0.0, 1.0, 7.0, 13.0] {
                let x = 20.0 + 7.2 * col;
                let upper = covered('│', (x, 16.0), scale, true);
                let lower = covered('│', (x, 36.0), scale, true);
                assert_eq!(upper.1, lower.0, "{scale}× col {col}");
                assert_eq!(upper.0, 16.0);
            }
        }
    }

    #[test]
    fn a_horizontal_line_meets_the_one_beside_it_at_1x_and_2x() {
        for scale in [1.0, 2.0] {
            for col in [0.0, 1.0, 7.0, 13.0] {
                let left = covered('─', (20.0 + 7.2 * col, 16.0), scale, false);
                let right = covered('─', (20.0 + 7.2 * (col + 1.0), 16.0), scale, false);
                assert_eq!(left.1, right.0, "{scale}× col {col}");
            }
        }
    }

    #[test]
    fn a_cross_meets_at_the_centre() {
        let r = rects('┼', CELL);
        // Each arm covers the centre point's stroke: the four together are a plus with no gap.
        let (cx, cy) = (3.6, 10.0);
        for [x, y, w, h] in r {
            assert!(x <= cx + 0.5 && x + w >= cx - 0.5, "{x} {w}");
            assert!(y <= cy + 0.5 && y + h >= cy - 0.5, "{y} {h}");
        }
        for c in ['┼', '╋', '╬', '╪', '╫'] {
            let snapped: Vec<[f32; 4]> = rects(c, CELL)
                .into_iter()
                .map(|[x, y, w, h]| snap(x, y, w, h, (0.0, 0.0), 1.0))
                .collect();
            // Whole device pixels, none of zero size.
            assert!(
                snapped.iter().all(|r| r[2] > 0.0 && r[3] > 0.0),
                "{c}: {snapped:?}"
            );
        }
    }

    #[test]
    fn every_character_in_the_range_is_drawn_and_nothing_else() {
        for c in '\u{2500}'..='\u{259f}' {
            let s = shapes(c, CELL).unwrap_or_else(|| panic!("{c} U+{:04X}", c as u32));
            assert!(!s.is_empty(), "{c}");
            for shape in s {
                if let Shape::Rect { x, y, w, h, .. } = shape {
                    assert!(w > 0.0 && h > 0.0, "{c}: {shape:?}");
                    assert!(x >= 0.0 && y >= 0.0, "{c}: {shape:?}");
                    assert!(
                        x + w <= CELL.w + 1e-4 && y + h <= CELL.h + 1e-4,
                        "{c}: {shape:?}"
                    );
                }
            }
        }
        for c in ['a', '\u{24ff}', '\u{25a0}', '日', ' '] {
            assert_eq!(shapes(c, CELL), None, "{c}");
        }
    }

    #[test]
    fn the_arms_table_matches_the_characters_names() {
        // A few by name, from the Unicode chart.
        let a = |c| arms(c).unwrap();
        use W::{Double as D, Heavy as H, Light as L, No as N};
        assert_eq!(a('┞'), [N, H, L, L]); // up heavy and right down light
        assert_eq!(a('┢'), [N, L, H, H]); // up light and right down heavy
        assert_eq!(a('┣'), [N, H, H, H]);
        assert_eq!(a('┩'), [H, H, N, L]); // down light and left up heavy
        assert_eq!(a('┭'), [H, N, L, L]); // left heavy and right down light
        assert_eq!(a('╃'), [H, H, L, L]); // left up heavy and right down light
        assert_eq!(a('╆'), [L, L, H, H]); // right down heavy and left up light
        assert_eq!(a('┠'), [N, H, L, H]); // vertical heavy and right light
        assert_eq!(a('╒'), [N, N, D, L]);
        assert_eq!(a('╟'), [N, D, L, D]);
        assert_eq!(a('╪'), [D, L, D, L]);
        assert_eq!(a('╼'), [L, N, H, N]);
        assert_eq!(a('╿'), [N, H, N, L]);
    }
}
