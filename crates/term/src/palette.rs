//! The terminal's colours (DESIGN, Agents: the terminal), and how a cell's colour becomes RGB.
//!
//! Each of the 16 is a token's colour, picked so text on `code-background` reads (the table in
//! DESIGN gives each one's token and contrast). 16–255 are xterm's cube and greys. A program's
//! own colours (OSC 4, 10, 11, 12) come first.

use alacritty_terminal::term::color::Colors;
use alacritty_terminal::vte::ansi::{Color, NamedColor, Rgb};

/// Which of the two palettes, as the window's appearance says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Appearance {
    Light,
    Dark,
}

/// The colours a terminal needs, in one appearance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    pub(crate) background: Rgb,
    pub(crate) foreground: Rgb,
    /// SGR 2 on the foreground: `foreground.subtle`.
    pub(crate) dim_foreground: Rgb,
    pub(crate) cursor: Rgb,
    /// `selection.background` composited over `code-background`.
    pub(crate) selection: Rgb,
    /// ANSI 0–15.
    pub(crate) ansi: [Rgb; 16],
}

const fn rgb(hex: u32) -> Rgb {
    let [_, r, g, b] = hex.to_be_bytes();
    Rgb { r, g, b }
}

/// Dim on any colour but the foreground: two-thirds the colour, a third of the way to the
/// background.
const DIM: f32 = 0.66;

impl Palette {
    pub const fn new(appearance: Appearance) -> Self {
        match appearance {
            Appearance::Dark => Self {
                background: rgb(0x1f1f21),
                foreground: rgb(0xececee),
                dim_foreground: rgb(0x95959b),
                cursor: rgb(0xececee),
                selection: rgb(0x193660),
                ansi: [
                    rgb(0x3c3c40), // input.border
                    rgb(0xff453a), // base.red
                    rgb(0x30d158), // base.green
                    rgb(0xff9f0a), // base.yellow
                    rgb(0x3d8bff), // ring
                    rgb(0xbf5af2), // base.magenta
                    rgb(0x66d4cf), // terminal.cyan (base.cyan)
                    rgb(0xa0a0a6), // muted.foreground
                    rgb(0x6e6e73), // quiet-solid
                    rgb(0xff6961), // fail-fg
                    rgb(0x4cd471), // good-fg
                    rgb(0xffb340), // needs-fg
                    rgb(0x5ea2ff), // link
                    rgb(0xcf8cff), // degr-fg
                    rgb(0x66d4cf), // terminal.cyan
                    rgb(0xececee), // foreground
                ],
            },
            Appearance::Light => Self {
                background: rgb(0xf7f7f9),
                foreground: rgb(0x1d1d1f),
                dim_foreground: rgb(0x6e6e73),
                cursor: rgb(0x1d1d1f),
                selection: rgb(0xc6dcf5),
                ansi: [
                    rgb(0x1d1d1f), // foreground
                    rgb(0xd70015), // fail-fg
                    rgb(0x1f8238), // base.green
                    rgb(0xa05300), // needs-fg
                    rgb(0x0066cc), // link
                    rgb(0x9a45c4), // base.magenta
                    rgb(0x0b7a70), // terminal.cyan
                    rgb(0x8a8a8f), // quiet-solid
                    rgb(0x626267), // muted.foreground
                    rgb(0xd70015), // fail-fg
                    rgb(0x1d7a34), // good-fg
                    rgb(0xa05300), // needs-fg
                    rgb(0x0066cc), // link
                    rgb(0x8944ab), // degr-fg
                    rgb(0x0b7a70), // terminal.cyan
                    rgb(0xd2d2d6), // input.border
                ],
            },
        }
    }

    /// A cell's colour: the program's own first, then ours, the 256 cube and the greys, or the
    /// true colour as sent.
    pub(crate) fn resolve(&self, color: Color, set: &Colors) -> Rgb {
        match color {
            Color::Spec(c) => c,
            Color::Indexed(i) => set[usize::from(i)].unwrap_or_else(|| self.indexed(i)),
            Color::Named(n) => set[n].unwrap_or_else(|| self.named(n)),
        }
    }

    /// A dim (SGR 2) cell's colour. The eight and the foreground have dim colours of their own
    /// (a program can set them too); any other is two-thirds of the way from the background.
    pub(crate) fn dim(&self, color: Color, set: &Colors) -> Rgb {
        let named = match color {
            Color::Named(n) => Some(n),
            Color::Indexed(i) if i < 8 => Some(eight(i)),
            _ => None,
        };
        // vte's `to_dim` takes a bright to its base, which isn't dim: only these have one.
        let has_dim = |n: NamedColor| (n as usize) < 8 || n == NamedColor::Foreground;
        if let Some(n) = named.filter(|n| has_dim(*n)) {
            let d = n.to_dim();
            // The program set the colour but not its dim: dim what it set.
            if set[d].is_some() || set[n].is_none() {
                return self.resolve(Color::Named(d), set);
            }
        }
        let background = self.resolve(Color::Named(NamedColor::Background), set);
        mix(self.resolve(color, set), background, DIM)
    }

    pub(crate) fn indexed(&self, i: u8) -> Rgb {
        match i {
            0..=15 => self.ansi[usize::from(i)],
            16..=231 => {
                let i = i - 16;
                let level = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
                Rgb {
                    r: level(i / 36),
                    g: level((i / 6) % 6),
                    b: level(i % 6),
                }
            }
            232..=255 => {
                let v = 8 + (i - 232) * 10;
                Rgb { r: v, g: v, b: v }
            }
        }
    }

    pub(crate) fn named(&self, n: NamedColor) -> Rgb {
        use NamedColor as N;
        match n {
            N::Foreground | N::BrightForeground => self.foreground,
            N::Background => self.background,
            N::Cursor => self.cursor,
            N::DimForeground => self.dim_foreground,
            N::DimBlack
            | N::DimRed
            | N::DimGreen
            | N::DimYellow
            | N::DimBlue
            | N::DimMagenta
            | N::DimCyan
            | N::DimWhite => {
                let base = self.ansi[n as usize - N::DimBlack as usize];
                mix(base, self.background, DIM)
            }
            _ => self
                .ansi
                .get(n as usize)
                .copied()
                .unwrap_or(self.foreground),
        }
    }
}

/// The named colour of 0–7.
fn eight(i: u8) -> NamedColor {
    use NamedColor as N;
    [
        N::Black,
        N::Red,
        N::Green,
        N::Yellow,
        N::Blue,
        N::Magenta,
        N::Cyan,
        N::White,
    ]
    .get(usize::from(i))
    .copied()
    .unwrap_or(N::Foreground)
}

/// `a` weighted `wa`, the rest `b`.
pub(crate) fn mix(a: Rgb, b: Rgb, wa: f32) -> Rgb {
    let m = |x: u8, y: u8| {
        let v = (f32::from(x) * wa + f32::from(y) * (1.0 - wa)).round();
        // In 0–255: both ends are, and `wa` is in 0–1.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let v = v.clamp(0.0, 255.0) as u8;
        v
    };
    Rgb {
        r: m(a.r, b.r),
        g: m(a.g, b.g),
        b: m(a.b, b.b),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    /// WCAG 2.x contrast ratio.
    fn contrast(a: Rgb, b: Rgb) -> f64 {
        fn lum(c: Rgb) -> f64 {
            let ch = |v: u8| {
                let v = f64::from(v) / 255.0;
                if v <= 0.03928 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * ch(c.r) + 0.7152 * ch(c.g) + 0.0722 * ch(c.b)
        }
        let (x, y) = (lum(a), lum(b));
        let (hi, lo) = if x > y { (x, y) } else { (y, x) };
        (hi + 0.05) / (lo + 0.05)
    }

    #[test]
    fn the_sixteen_are_designs() {
        let hex = |p: Palette| p.ansi.map(|c| u32::from_be_bytes([0, c.r, c.g, c.b]));
        assert_eq!(
            hex(Palette::new(Appearance::Dark)),
            [
                0x3c3c40, 0xff453a, 0x30d158, 0xff9f0a, 0x3d8bff, 0xbf5af2, 0x66d4cf, 0xa0a0a6,
                0x6e6e73, 0xff6961, 0x4cd471, 0xffb340, 0x5ea2ff, 0xcf8cff, 0x66d4cf, 0xececee,
            ]
        );
        assert_eq!(
            hex(Palette::new(Appearance::Light)),
            [
                0x1d1d1f, 0xd70015, 0x1f8238, 0xa05300, 0x0066cc, 0x9a45c4, 0x0b7a70, 0x8a8a8f,
                0x626267, 0xd70015, 0x1d7a34, 0xa05300, 0x0066cc, 0x8944ab, 0x0b7a70, 0xd2d2d6,
            ]
        );
    }

    #[test]
    fn colours_meant_to_read_meet_aa_on_the_background() {
        for appearance in [Appearance::Dark, Appearance::Light] {
            let p = Palette::new(appearance);
            // Kept under 4.5, as in every palette: black on dark, the whites on light, and
            // dark's bright black, kept apart from white.
            let faint: &[usize] = match appearance {
                Appearance::Dark => &[0, 8],
                Appearance::Light => &[7, 15],
            };
            for (i, c) in p.ansi.iter().enumerate() {
                let ratio = contrast(*c, p.background);
                assert_eq!(
                    ratio >= 4.5,
                    !faint.contains(&i),
                    "{appearance:?} {i}: {ratio:.2}"
                );
            }
            assert!(contrast(p.foreground, p.background) > 7.0);
            assert!(contrast(p.dim_foreground, p.background) >= 4.5);
            assert!(contrast(p.foreground, p.selection) >= 4.5);
        }
    }

    #[test]
    fn the_cube_and_the_greys() {
        let p = Palette::new(Appearance::Dark);
        assert_eq!(p.indexed(16), rgb(0x000000));
        assert_eq!(p.indexed(196), rgb(0xff0000));
        assert_eq!(p.indexed(21), rgb(0x0000ff));
        assert_eq!(p.indexed(110), rgb(0x87afd7));
        assert_eq!(p.indexed(231), rgb(0xffffff));
        assert_eq!(p.indexed(232), rgb(0x080808));
        assert_eq!(p.indexed(255), rgb(0xeeeeee));
        assert_eq!(p.indexed(9), rgb(0xff6961));
    }

    #[test]
    fn true_colour_is_kept_and_the_programs_own_colours_come_first() {
        let p = Palette::new(Appearance::Light);
        let mut set = Colors::default();
        assert_eq!(p.resolve(Color::Spec(rgb(0x123456)), &set), rgb(0x123456));
        assert_eq!(
            p.resolve(Color::Named(NamedColor::Background), &set),
            rgb(0xf7f7f9)
        );
        set[1] = Some(rgb(0xabcdef));
        assert_eq!(p.resolve(Color::Indexed(1), &set), rgb(0xabcdef));
        assert_eq!(
            p.resolve(Color::Named(NamedColor::Red), &set),
            rgb(0xabcdef)
        );
        set[NamedColor::Foreground] = Some(rgb(0x010203));
        assert_eq!(
            p.resolve(Color::Named(NamedColor::Foreground), &set),
            rgb(0x010203)
        );
    }

    #[test]
    fn dim_foreground_is_subtle_and_any_other_dim_two_thirds_the_colour() {
        let p = Palette::new(Appearance::Dark);
        let set = Colors::default();
        let fg = Color::Named(NamedColor::Foreground);
        assert_eq!(p.dim(fg, &set), rgb(0x95959b));
        let two_thirds = |c: u32| mix(rgb(c), rgb(0x1f1f21), 0.66);
        assert_eq!(
            p.dim(Color::Named(NamedColor::Red), &set),
            two_thirds(0xff453a)
        );
        assert_eq!(p.dim(Color::Indexed(1), &set), two_thirds(0xff453a));
        assert_eq!(p.dim(Color::Indexed(9), &set), two_thirds(0xff6961));
        assert_eq!(
            p.dim(Color::Named(NamedColor::BrightRed), &set),
            two_thirds(0xff6961)
        );
        assert_eq!(
            p.dim(Color::Named(NamedColor::BrightForeground), &set),
            two_thirds(0xececee)
        );
        assert_eq!(p.dim(Color::Indexed(196), &set), two_thirds(0xff0000));
        assert_eq!(
            p.dim(Color::Spec(rgb(0x808080)), &set),
            two_thirds(0x808080)
        );
        let l = Palette::new(Appearance::Light);
        assert_eq!(l.dim(fg, &set), rgb(0x6e6e73));
    }

    #[test]
    fn a_programs_colour_is_dimmed_as_it_set_it() {
        let p = Palette::new(Appearance::Dark);
        let mut set = Colors::default();
        set[NamedColor::Red] = Some(rgb(0x00ff00));
        set[NamedColor::Background] = Some(rgb(0x000000));
        let red = Color::Named(NamedColor::Red);
        assert_eq!(p.dim(red, &set), mix(rgb(0x00ff00), rgb(0x000000), 0.66));
        set[NamedColor::DimRed] = Some(rgb(0x00aa00));
        assert_eq!(p.dim(red, &set), rgb(0x00aa00));
        set[NamedColor::Foreground] = Some(rgb(0xffffff));
        let fg = Color::Named(NamedColor::Foreground);
        assert_eq!(p.dim(fg, &set), mix(rgb(0xffffff), rgb(0x000000), 0.66));
    }

    #[test]
    fn the_selection_is_the_token_over_the_background() {
        // selection.background at its alpha, over the terminal's background.
        let over = |fg: u32, a: f32, bg: Rgb| mix(rgb(fg), bg, a);
        let d = Palette::new(Appearance::Dark);
        let l = Palette::new(Appearance::Light);
        assert_eq!(
            d.selection,
            over(0x0a6cf0, f32::from(0x4d_u8) / 255.0, d.background)
        );
        assert_eq!(
            l.selection,
            over(0x0071e3, f32::from(0x33_u8) / 255.0, l.background)
        );
    }
}
