//! The terminal's colours, taken from our tokens (DESIGN names no terminal palette: this is the
//! spike's proposal), and how a cell's colour becomes an RGB value.

use alacritty_terminal::term::color::Colors;
use alacritty_terminal::vte::ansi::{Color, NamedColor, Rgb};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Light,
    Dark,
}

/// The colours a terminal needs, in one mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    pub background: Rgb,
    pub foreground: Rgb,
    pub cursor: Rgb,
    /// `selection.background` composited over `background`.
    pub selection: Rgb,
    /// ANSI 0–15.
    pub ansi: [Rgb; 16],
}

pub const fn rgb(hex: u32) -> Rgb {
    Rgb {
        r: (hex >> 16) as u8,
        g: (hex >> 8) as u8,
        b: hex as u8,
    }
}

/// Where each of the 16 comes from, for the README.
pub const SOURCES: [&str; 16] = [
    "black",
    "red: base.red",
    "green: base.green",
    "yellow: base.yellow",
    "blue: base.blue",
    "magenta: base.magenta",
    "cyan: base.cyan",
    "white",
    "bright black",
    "bright red: fail-fg",
    "bright green: good-fg",
    "bright yellow: needs-fg",
    "bright blue: work-fg (link)",
    "bright magenta: degr-fg",
    "bright cyan: base.cyan",
    "bright white",
];

impl Palette {
    pub const fn of(mode: Mode) -> Self {
        match mode {
            Mode::Dark => Self {
                // The frame's terminal: code-background and foreground.
                background: rgb(0x1f1f21),
                foreground: rgb(0xececee),
                cursor: rgb(0xececee),
                // #0a6cf04d over #1f1f21.
                selection: rgb(0x193660),
                ansi: [
                    rgb(0x3c3c40), // border-strong
                    rgb(0xff453a),
                    rgb(0x30d158),
                    rgb(0xff9f0a),
                    rgb(0x0a6cf0),
                    rgb(0xbf5af2),
                    rgb(0x66d4cf),
                    rgb(0xa0a0a6), // muted-foreground
                    rgb(0x6e6e73), // quiet-solid
                    rgb(0xff6961),
                    rgb(0x4cd471),
                    rgb(0xffb340),
                    rgb(0x5ea2ff),
                    rgb(0xcf8cff),
                    rgb(0x66d4cf),
                    rgb(0xececee), // foreground
                ],
            },
            Mode::Light => Self {
                background: rgb(0xf7f7f9),
                foreground: rgb(0x1d1d1f),
                cursor: rgb(0x1d1d1f),
                // #0071e333 over #f7f7f9.
                selection: rgb(0xc6dcf5),
                ansi: [
                    rgb(0x1d1d1f), // foreground
                    rgb(0xe0281f),
                    rgb(0x1f8238),
                    rgb(0xd97e00),
                    rgb(0x0071e3),
                    rgb(0x9a45c4),
                    rgb(0x0f9488),
                    rgb(0x8a8a8f), // quiet-solid
                    rgb(0x626267), // muted-foreground
                    rgb(0xd70015),
                    rgb(0x1d7a34),
                    rgb(0xa05300),
                    rgb(0x0066cc),
                    rgb(0x8944ab),
                    rgb(0x0f9488),
                    rgb(0xd2d2d6), // border-strong
                ],
            },
        }
    }

    /// A cell's colour: the program's own (OSC 4/10/11) first, then ours, the 256 cube and
    /// the greys, or the true colour as sent.
    pub fn resolve(&self, color: Color, set: &Colors) -> Rgb {
        match color {
            Color::Spec(c) => c,
            Color::Indexed(i) => set[usize::from(i)].unwrap_or_else(|| self.indexed(i)),
            Color::Named(n) => set[n].unwrap_or_else(|| self.named(n)),
        }
    }

    pub fn indexed(&self, i: u8) -> Rgb {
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

    pub fn named(&self, n: NamedColor) -> Rgb {
        use NamedColor as N;
        let i = n as usize;
        match n {
            N::Foreground | N::BrightForeground => self.foreground,
            N::Background => self.background,
            N::Cursor => self.cursor,
            N::DimForeground => mix(self.foreground, self.background, 0.66),
            N::DimBlack
            | N::DimRed
            | N::DimGreen
            | N::DimYellow
            | N::DimBlue
            | N::DimMagenta
            | N::DimCyan
            | N::DimWhite => {
                let base = self.ansi[i - N::DimBlack as usize];
                mix(base, self.background, 0.66)
            }
            _ => self.ansi.get(i).copied().unwrap_or(self.foreground),
        }
    }
}

/// `a` weighted `wa`, the rest `b`.
pub fn mix(a: Rgb, b: Rgb, wa: f32) -> Rgb {
    let m = |x: u8, y: u8| (f32::from(x) * wa + f32::from(y) * (1.0 - wa)).round() as u8;
    Rgb {
        r: m(a.r, b.r),
        g: m(a.g, b.g),
        b: m(a.b, b.b),
    }
}

/// WCAG 2.x contrast ratio.
pub fn contrast(a: Rgb, b: Rgb) -> f64 {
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

/// The 16, both modes, with each one's contrast on its background: a Markdown table.
pub fn table() -> String {
    let hex = |c: Rgb| format!("#{:02x}{:02x}{:02x}", c.r, c.g, c.b);
    let (d, l) = (Palette::of(Mode::Dark), Palette::of(Mode::Light));
    let mut out = String::from(
        "| # | Colour | Dark | Contrast | Light | Contrast |\n| --- | --- | --- | --- | --- | --- |\n",
    );
    for (i, source) in SOURCES.iter().enumerate() {
        let (a, b) = (d.ansi[i], l.ansi[i]);
        out.push_str(&format!(
            "| {i} | {source} | `{}` | {:.2} | `{}` | {:.2} |\n",
            hex(a),
            contrast(a, d.background),
            hex(b),
            contrast(b, l.background)
        ));
    }
    for (name, a, b) in [
        ("foreground", d.foreground, l.foreground),
        ("selection (behind foreground)", d.selection, l.selection),
    ] {
        let (ca, cb) = if name == "foreground" {
            (contrast(a, d.background), contrast(b, l.background))
        } else {
            (contrast(d.foreground, a), contrast(l.foreground, b))
        };
        out.push_str(&format!(
            "| | {name} | `{}` | {ca:.2} | `{}` | {cb:.2} |\n",
            hex(a),
            hex(b)
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cube_and_the_greys() {
        let p = Palette::of(Mode::Dark);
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
        let p = Palette::of(Mode::Light);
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
    fn dim_is_two_thirds_of_the_way_to_the_colour() {
        let p = Palette::of(Mode::Dark);
        let dim = p.named(NamedColor::DimRed);
        assert_eq!(dim, mix(rgb(0xff453a), rgb(0x1f1f21), 0.66));
        assert_ne!(dim, p.ansi[1]);
    }

    #[test]
    fn the_selection_is_the_token_over_the_background() {
        // selection.background at its alpha, over the terminal's background.
        let over = |fg: u32, a: f32, bg: Rgb| mix(rgb(fg), bg, a);
        let d = Palette::of(Mode::Dark);
        let l = Palette::of(Mode::Light);
        assert_eq!(
            d.selection,
            over(0x0a6cf0, 0x4d as f32 / 255.0, d.background)
        );
        assert_eq!(
            l.selection,
            over(0x0071e3, 0x33 as f32 / 255.0, l.background)
        );
    }

    #[test]
    fn text_on_the_background_meets_aa() {
        for mode in [Mode::Dark, Mode::Light] {
            let p = Palette::of(mode);
            assert!(contrast(p.foreground, p.background) > 7.0, "{mode:?}");
            assert!(contrast(p.foreground, p.selection) >= 4.5, "{mode:?}");
        }
        assert!((contrast(rgb(0xffffff), rgb(0x000000)) - 21.0).abs() < 1e-9);
    }
}
