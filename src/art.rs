use eframe::egui::*;
pub fn rgb(n: u32) -> Color32 {
    Color32::from_rgb((n >> 16) as u8, (n >> 8) as u8, n as u8)
}
pub fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect::from_min_size(pos2(x, y), vec2(w, h))
}
pub fn stroke(p: &Painter, points: Vec<Pos2>, width: f32, c: Color32) {
    p.add(Shape::line(points, Stroke::new(width, c)));
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Icon {
    Clock,
    To,
    Plus,
    Attach,
    Scan,
    Arrow,
    Unlink,
    Up,
    Down,
    Back,
    Check,
    Send,
    Queue,
    Events,
    Sidebar,
    Agents,
    Settings,
    Sun,
    Moon,
    Edit,
    Plug,
    Code,
    Search,
    /// To the source of something, outside the app.
    Link,
    Question,
    Archive,
    Guideline,
    /// A group of workstreams.
    Folder,
    Slack,
    Sentry,
    Splunk,
    Jira,
    GitLab,
    Custom,
}

impl Icon {
    pub fn from_source(source: crate::domain::Source) -> Self {
        use crate::domain::Source;
        match source {
            Source::GitLab => Self::GitLab,
            Source::Slack => Self::Slack,
            Source::Jira => Self::Jira,
            Source::Sentry => Self::Sentry,
            Source::Splunk => Self::Splunk,
            Source::Archived | Source::Protocol => Self::Custom,
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Clock => "clock",
            Self::To => "to",
            Self::Plus => "plus",
            Self::Attach => "attach",
            Self::Scan => "scan",
            Self::Arrow => "arrow",
            Self::Unlink => "unlink",
            Self::Up => "up",
            Self::Down => "down",
            Self::Back => "back",
            Self::Check => "check",
            Self::Send => "send",
            Self::Queue => "queue",
            Self::Events => "events",
            Self::Sidebar => "sidebar",
            Self::Agents => "agents",
            Self::Settings => "settings",
            Self::Sun => "sun",
            Self::Moon => "moon",
            Self::Edit => "edit",
            Self::Plug => "plug",
            Self::Code => "code",
            Self::Search => "search",
            Self::Link => "link",
            Self::Question => "question",
            Self::Archive => "Archive",
            Self::Guideline => "Guideline",
            Self::Folder => "folder",
            Self::Slack => "Slack",
            Self::Sentry => "Sentry",
            Self::Splunk => "Splunk",
            Self::Jira => "Jira",
            Self::GitLab => "GitLab",
            Self::Custom => "custom",
        }
    }
}

pub fn icon(p: &Painter, glyph: Icon, at: Pos2, size: f32, c: Color32) {
    let a = |x: f32, y: f32| at + vec2(x - 12., y - 12.) * size / 24.;
    let d = size / 24.;
    let path = |v: &[(f32, f32)]| stroke(p, v.iter().map(|(x, y)| a(*x, *y)).collect(), 1.8 * d, c);
    let circle = |x, y, r: f32| {
        p.circle_stroke(a(x, y), r * d, (1.8 * d, c));
    };
    let frame = |x, y, w, h, r: f32| {
        p.rect_stroke(
            Rect::from_min_max(a(x, y), a(w, h)),
            (r * d).round().max(1.) as u8,
            Stroke::new(1.8 * d, c),
            StrokeKind::Middle,
        );
    };
    let fill = |v: &[(f32, f32)], color| {
        p.add(Shape::convex_polygon(
            v.iter().map(|(x, y)| a(*x, *y)).collect(),
            color,
            Stroke::NONE,
        ));
    };
    match glyph {
        Icon::Clock => {
            circle(12., 12., 9.);
            path(&[(12., 6.), (12., 12.), (16., 14.)]);
        }
        Icon::To => {
            path(&[(3., 12.), (20., 12.)]);
            path(&[(14., 6.), (20., 12.), (14., 18.)]);
        }
        Icon::Plus | Icon::Attach => {
            path(&[(4., 12.), (20., 12.)]);
            path(&[(12., 4.), (12., 20.)])
        }
        Icon::Scan => {
            path(&[(21., 4.), (21., 10.), (15., 10.)]);
            path(&[(3., 20.), (3., 14.), (9., 14.)]);
            for sign in [-1., 1.] {
                let points = (0..=14)
                    .map(|i| {
                        let theta = 0.36 + i as f32 * 0.17;
                        a(
                            12. + sign * 8.5 * theta.cos(),
                            12. + sign * 8.5 * theta.sin(),
                        )
                    })
                    .collect();
                stroke(p, points, 1.8 * d, c);
            }
        }
        Icon::Arrow => path(&[(9., 6.), (15., 12.), (9., 18.)]),
        Icon::Link => {
            path(&[(6., 18.), (18., 6.)]);
            path(&[(8., 6.), (18., 6.), (18., 16.)]);
        }
        Icon::Unlink => {
            // Two diagonal chain-link halves separated by a crisp strike-through slash.
            for sign in [-1., 1.] {
                let pts = [
                    (11.5, 7.5),
                    (14.5, 4.5),
                    (17., 3.8),
                    (19.3, 4.7),
                    (20.2, 7.),
                    (19.5, 9.5),
                    (16.5, 12.5),
                ];
                let mirror = |(x, y): (f32, f32)| (12. + sign * (x - 12.), 12. + sign * (y - 12.));
                path(&pts.map(mirror));
            }
            path(&[(4., 4.), (20., 20.)]);
        }
        Icon::Up => path(&[(6., 15.), (12., 9.), (18., 15.)]),
        Icon::Down => path(&[(6., 9.), (12., 15.), (18., 9.)]),
        Icon::Back => {
            path(&[(10., 5.), (3., 12.), (10., 19.)]);
            path(&[(3., 12.), (21., 12.)]);
        }
        Icon::Check => path(&[(3., 12.), (9., 18.), (21., 5.)]),
        Icon::Send => {
            path(&[(4., 12.), (12., 4.), (20., 12.)]);
            path(&[(12., 4.), (12., 21.)])
        }
        Icon::Queue => {
            path(&[
                (2., 13.),
                (6., 4.),
                (18., 4.),
                (22., 13.),
                (22., 19.),
                (21., 20.),
                (3., 20.),
                (2., 19.),
                (2., 13.),
                (8., 13.),
                (10., 16.),
                (14., 16.),
                (16., 13.),
                (22., 13.),
            ]);
        }
        Icon::Events => path(&[
            (1., 12.),
            (6., 12.),
            (10., 3.),
            (14., 21.),
            (18., 12.),
            (23., 12.),
        ]),
        Icon::Sidebar => {
            frame(2., 4., 22., 20., 3.);
            path(&[(9., 4.), (9., 20.)]);
        }
        Icon::Agents => {
            circle(12., 5., 3.);
            circle(5., 19., 3.);
            circle(19., 19., 3.);
            path(&[(12., 8.), (12., 12.)]);
            path(&[(5., 16.), (5., 12.), (19., 12.), (19., 16.)]);
        }
        Icon::Settings => {
            let mut v = Vec::new();
            for j in 0..=48 {
                let f = j as f32 * std::f32::consts::TAU / 48.;
                let r = if matches!(j % 6, 1..=3) { 10.5 } else { 8.2 };
                v.push(a(12. + f.sin() * r, 12. + f.cos() * r))
            }
            stroke(p, v, 1.8 * d, c);
            circle(12., 12., 3.4);
        }
        Icon::Sun => {
            circle(12., 12., 4.5);
            for j in 0..8 {
                let f = j as f32 * std::f32::consts::TAU / 8.;
                let v = vec2(f.sin(), f.cos());
                stroke(p, vec![at + 7. * d * v, at + 11. * d * v], 1.8 * d, c);
            }
        }
        Icon::Moon => {
            let mut v = Vec::new();
            for i in 0..=24 {
                let t = 4.5 - i as f32 * 4.3 / 24.;
                v.push(a(12. + 9.5 * t.cos(), 12. + 9.5 * t.sin()));
            }
            for i in 0..=18 {
                let t = 1. + i as f32 * 2.8 / 18.;
                v.push(a(17. + 8.6 * t.cos(), 7. + 8.6 * t.sin()));
            }
            v.push(v[0]);
            stroke(p, v, 1.8 * d, c);
        }
        Icon::Edit => {
            path(&[
                (4., 20.),
                (5., 15.),
                (17., 3.),
                (21., 7.),
                (9., 19.),
                (4., 20.),
            ]);
            path(&[(14., 6.), (18., 10.)]);
        }
        Icon::Plug => {
            path(&[(8., 2.), (8., 8.)]);
            path(&[(16., 2.), (16., 8.)]);
            path(&[(3., 8.), (21., 8.)]);
            path(&[
                (5., 8.),
                (5., 13.),
                (6., 16.),
                (9., 18.),
                (15., 18.),
                (18., 16.),
                (19., 13.),
                (19., 8.),
            ]);
            path(&[(12., 18.), (12., 22.)]);
        }
        Icon::Code => {
            path(&[(8., 6.), (2., 12.), (8., 18.)]);
            path(&[(16., 6.), (22., 12.), (16., 18.)]);
        }
        Icon::Search => {
            circle(10., 10., 7.);
            path(&[(15., 15.), (21., 21.)]);
        }
        Icon::Question => {
            circle(12., 12., 9.);
            path(&[
                (9.2, 9.2),
                (9.6, 7.7),
                (11., 6.9),
                (12.8, 6.9),
                (14.3, 7.8),
                (14.7, 9.2),
                (14.1, 10.6),
                (12., 11.9),
                (12., 13.6),
            ]);
            p.circle_filled(a(12., 16.9), 1.1 * d, c);
        }
        Icon::Archive => {
            frame(2., 4., 22., 8., 1.5);
            path(&[(4., 8.), (4., 20.), (20., 20.), (20., 8.)]);
            path(&[(9., 12.), (15., 12.)]);
        }
        Icon::Folder => {
            path(&[
                (3., 6.),
                (3., 19.),
                (21., 19.),
                (21., 8.),
                (12., 8.),
                (10., 5.),
                (3., 5.),
                (3., 6.),
            ]);
        }
        Icon::Guideline => {
            frame(4., 3., 20., 21., 2.5);
            path(&[(8., 8.), (16., 8.)]);
            path(&[(8., 12.), (16., 12.)]);
            path(&[(8., 16.), (13., 16.)]);
        }
        Icon::Slack => {
            let mut v = vec2(1., 0.);
            for col in [0x36c5f0, 0x2eb67d, 0xecb22e, 0xe01e5a] {
                let w = vec2(-v.y, v.x);
                let u = at - 3.05 * d * w;
                let t = rgb(col);
                let l = u - 9. * d * v;
                let m = u - 3.05 * d * v;
                p.circle_filled(l, 2.5 * d, t);
                p.circle_filled(m, 2.5 * d, t);
                p.line_segment([l, m], (5. * d, t));
                let dot = at - 3.05 * d * v - 9. * d * w;
                p.circle_filled(dot, 2.5 * d, t);
                p.rect_filled(Rect::from_two_pos(dot, dot + (v + w) * 2.5 * d), 0, t);
                v = w;
            }
        }
        Icon::Sentry => {
            let col = if c.r() > 150 {
                rgb(0xc5a4ff)
            } else {
                rgb(0x473368)
            };
            let v = &[
                (2., 20.),
                (6., 20.),
                (5., 17.),
                (3.5, 16.),
                (5.5, 12.5),
                (8., 15.),
                (9.3, 17.),
                (10., 20.),
                (13.5, 20.),
                (13., 16.),
                (11., 12.),
                (7.4, 9.),
                (11.5, 2.5),
                (12.5, 2.5),
                (22.5, 20.),
                (16., 20.),
            ][..];
            stroke(p, v.iter().map(|(x, y)| a(*x, *y)).collect(), 2. * d, col);
        }
        Icon::Splunk => {
            p.circle_filled(at, 11.6 * d, rgb(0x191c1e));
            stroke(
                p,
                vec![a(6., 7.), a(18., 12.), a(6., 17.)],
                2.3 * d,
                rgb(0x8bd246),
            );
        }
        Icon::Jira => {
            for j in 0..3 {
                let l = j as f32 * 5.;
                fill(
                    &[
                        (3. + l, 12. - l),
                        (12. + l, 12. - l),
                        (12. + l, 21. - l),
                        (8. + l, 18. - l),
                        (8. + l, 16. - l),
                        (6. + l, 16. - l),
                    ],
                    rgb([0x2360c8, 0x2078ef, 0x479aff][j]),
                );
            }
        }
        Icon::GitLab => gitlab(p, at, size),
        Icon::Custom => {
            frame(2., 4., 22., 20., 3.);
            path(&[(5., 8.), (9., 12.), (5., 16.)]);
            path(&[(11., 16.), (17., 16.)]);
        }
    }
}

// GitLab RGB mark, centered on (190, 190) in the press kit SVG.
// https://about.gitlab.com/images/press/gitlab-logo-500-rgb.svg
// Keep each fill convex. The ears overlap the face to avoid seams at small sizes.
fn gitlab(p: &Painter, at: Pos2, size: f32) {
    let paint = |points: &[(f32, f32)], side: f32, color| {
        let mut vertices: Vec<_> = points
            .iter()
            .map(|&(x, y)| at + vec2(side * x, y) * (size / 156.))
            .collect();
        if side < 0. {
            vertices.reverse();
        }
        p.add(Shape::convex_polygon(vertices, rgb(color), Stroke::NONE));
    };
    let red = 0xe24329;
    paint(
        &[
            (-70.5, -28.),
            (70.5, -28.),
            (75., -16.),
            (73., 9.),
            (55., 32.),
            (0., 66.),
            (-55., 32.),
            (-73., 9.),
            (-75., -16.),
        ],
        1.,
        red,
    );
    for side in [-1., 1.] {
        paint(
            &[
                (25., -16.),
                (43.3, -70.9),
                (45.1, -73.8),
                (48.4, -75.),
                (51.7, -74.1),
                (53.9, -71.5),
                (75., -16.),
            ],
            side,
            red,
        );
        paint(
            &[
                (0., 31.8),
                (46.6, -3.4),
                (60., -11.),
                (75., -16.2),
                (77.5, -7.),
                (77.5, 3.),
                (74.9, 13.),
                (69.5, 22.5),
                (62.2, 29.9),
                (29.65, 54.2),
            ],
            side,
            0xfc6d26,
        );
    }
    paint(
        &[
            (0., 31.8),
            (29.65, 54.2),
            (4., 73.7),
            (0., 75.),
            (-4., 73.7),
            (-29.65, 54.2),
        ],
        1.,
        0xfca326,
    );
}
// Each workstream keeps its own tiny pixel character.
pub fn sorting_hat(p: &Painter, at: Pos2, unit: f32, dark: bool) {
    let purple = rgb(if dark { 0xc1a5ff } else { 0x7950c0 });
    let shadow = rgb(if dark { 0x9068dd } else { 0x50368e });
    let mut mesh = Mesh::default();
    for (y, row) in [
        "        ppp    ",
        "      pppp     ",
        "     pppd    * ",
        " *   ppdd   ***",
        "    pppppd   * ",
        "    pppppd     ",
        "   ppppppdd    ",
        "   dd*****d    ",
        "  ddd**d**dd   ",
        " ppppppppppppd ",
        "ddddddddddddddd",
        "   ddpdpdpdd   ",
        "    dpppppd    ",
    ]
    .iter()
    .enumerate()
    {
        for (x, pixel) in row.bytes().enumerate() {
            let color = match pixel {
                b'p' => purple,
                b'd' => shadow,
                b'*' => rgb(0xffac39),
                _ => continue,
            };
            let pt = at + vec2(x as f32 - 7.5, y as f32 - 6.5) * unit;
            mesh.add_colored_rect(Rect::from_min_size(pt, Vec2::splat(unit)), color);
        }
    }
    p.add(Shape::mesh(mesh));
}

pub fn sprite(p: &Painter, index: usize, at: Pos2, unit: f32, dark: bool) {
    let masks = [
        [
            0b00100000100,
            0b00010001000,
            0b00111111100,
            0b01111111110,
            0b11101110111,
            0b11111111111,
            0b10111111101,
            0b10100000101,
            0b00011011000,
        ],
        [
            0,
            0b00001110000,
            0b00111111100,
            0b01111111110,
            0b01101110110,
            0b11111111111,
            0b10111111101,
            0b00100100100,
            0b01001000010,
        ],
        [
            0b01000000010,
            0b01100000110,
            0b01111111110,
            0b11111111111,
            0b11001110011,
            0b11111111111,
            0b01111111110,
            0b00110001100,
            0,
        ],
        [
            0b00000100000,
            0b00001110000,
            0b01111111110,
            0b11111111111,
            0b11001110011,
            0b11111111111,
            0b10111111101,
            0b00010001000,
            0b00110001100,
        ],
        [
            0,
            0b00001110000,
            0b00111111100,
            0b11111111111,
            0b10101110101,
            0b10111111101,
            0b00111111100,
            0b01100100110,
            0b01000100010,
        ],
        [
            0b10000000001,
            0b01000000010,
            0b01111111110,
            0b01001110010,
            0b01111111110,
            0b11111111111,
            0b01010101010,
            0b11000000011,
            0,
        ],
        [
            0b00010001000,
            0b00111111100,
            0b01111111110,
            0b11111111111,
            0b11001110011,
            0b01111111110,
            0b00111111100,
            0b01100000110,
            0,
        ],
    ];
    let i = index % 7;
    let color = rgb(if dark {
        [
            0xff8553, 0xb09afa, 0x54c6a6, 0x72abfa, 0xe59bd0, 0xeeb85e, 0x86b9be,
        ]
    } else {
        [
            0xef5727, 0x8867d6, 0x269c80, 0x4681db, 0xc96194, 0xd99624, 0x5b8898,
        ]
    }[i]);
    for (y, row) in masks[i].iter().enumerate() {
        for x in 0..11 {
            if row & (1 << x) != 0 {
                let pt = at + vec2(x as f32 - 5.5, y as f32 - 4.5) * unit;
                p.add(Shape::mesh({
                    let mut m = Mesh::default();
                    m.add_colored_rect(Rect::from_min_size(pt, vec2(unit, unit)), color);
                    m
                }));
            }
        }
    }
}

// Hand-shaped silhouettes, stippled light and fir trees on a two-point pixel grid.
pub fn landscape(dark: bool) -> ColorImage {
    let sky = if dark { 0x202123 } else { 0xf6f6f4 };
    let mut img = ColorImage::filled([132, 88], rgb(sky));
    let mut seed = 7453u32;
    let mut rnd = || {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        (seed >> 16) as i32
    };
    let layers = [
        [
            46, 47, 41, 45, 42, 39, 45, 43, 38, 36, 40, 35, 32, 34, 39, 42, 38, 34, 36, 33, 35, 34,
            38,
        ],
        [
            36, 32, 28, 23, 26, 32, 37, 33, 39, 43, 46, 44, 49, 48, 44, 42, 41, 39, 35, 32, 27, 30,
            26,
        ],
        [
            31, 36, 33, 37, 40, 43, 44, 41, 45, 49, 53, 56, 54, 51, 48, 44, 46, 41, 43, 46, 40, 37,
            35,
        ],
        [
            42, 46, 47, 51, 50, 55, 54, 56, 58, 60, 60, 63, 59, 58, 56, 54, 50, 48, 46, 46, 42, 43,
            42,
        ],
        [
            56, 53, 56, 57, 58, 61, 64, 62, 63, 65, 69, 70, 68, 64, 63, 65, 61, 62, 56, 54, 53, 49,
            50,
        ],
    ];
    let palette = if dark {
        [0x755449, 0x56454a, 0x443b42, 0x36333a, 0x2a2a30, 0x191a1e]
    } else {
        [0xf5d4bd, 0xe7b298, 0xc38b7d, 0x916972, 0x53495a, 0x292a37]
    };
    for x in 0..132 {
        for y in 0..54 {
            let r = (x - 76i32).pow(2) + (y - 31i32).pow(2);
            if r < 17 * 17 {
                img[(x as usize, y as usize)] = rgb(if y < 26 {
                    0xff6835
                } else if y < 33 {
                    0xff8243
                } else {
                    0xffa258
                });
            } else if r < 32 * 32 && rnd() % 60 < ((32. - (r as f32).sqrt()) * 0.35) as i32 {
                img[(x as usize, y as usize)] = rgb(palette[0]);
            }
        }
    }
    for (x, y, n) in [
        (34, 20, 21),
        (36, 19, 12),
        (85, 24, 16),
        (58, 31, 18),
        (57, 30, 6),
        (78, 35, 20),
        (99, 17, 6),
        (9, 15, 8),
    ] {
        for i in x..x + n {
            img[(i, y)] = rgb(sky);
        }
    }
    for (x, y) in [
        (26, 11),
        (105, 9),
        (117, 19),
        (49, 24),
        (83, 5),
        (8, 26),
        (48, 7),
    ] {
        for (dx, dy) in [(0, 0), (1, 0), (0, 1), (2, 1), (1, 2)] {
            if dx + dy != 0 {
                img[(x + dx, y + dy)] = rgb(palette[1]);
            }
        }
        img[(x + 1, y + 1)] = rgb(0xff7946);
    }
    for (k, heights) in layers.iter().enumerate() {
        for x in 0..132 {
            let i = x / 6;
            let top =
                (heights[i] * (6 - x % 6) + heights[i + 1] * (x % 6)) / 6 + rnd() as usize % 3;
            for y in top..88 {
                let mut tone = k;
                if k > 0
                    && y - top < 12
                    && heights[i] < heights[i + 1]
                    && rnd() % 16 > (y - top) as i32 + 6
                {
                    tone -= 1;
                }
                img[(x, y)] = rgb(palette[tone]);
            }
        }
    }
    for x in 0..132usize {
        let gap = x.abs_diff(68);
        let base = 80 - gap / 4 + rnd() as usize % 4;
        let ht = 3 + rnd() as usize % (3 + gap / 4);
        for y in base - ht..88 {
            let spread = if y >= base { 0 } else { (y + ht - base) / 5 };
            for u in x.saturating_sub(spread)..=(x + spread).min(131) {
                if x == u || rnd() % 5 > 0 {
                    img[(u, y)] = rgb(palette[5]);
                }
            }
        }
    }
    img
}

pub fn logo(ctx: &Context, p: &Painter, at: Pos2, size: f32) {
    let id = Id::NULL.with("armageddon::logo");
    let texture = ctx.data(|d| d.get_temp::<TextureHandle>(id)).or_else(|| {
        let image = app_icon()?;
        let texture = ctx.load_texture("armageddon-logo", image, TextureOptions::LINEAR);
        ctx.data_mut(|d| d.insert_temp(id, texture.clone()));
        Some(texture)
    });
    let Some(texture) = texture else {
        return;
    };
    // The 1024px app icon canvas holds an 824px rounded tile centered on it.
    let rect = Rect::from_center_size(at, Vec2::splat(size * (1024. / 824.)));
    p.image(
        texture.id(),
        rect,
        Rect::from_min_max(pos2(0., 0.), pos2(1., 1.)),
        Color32::WHITE,
    );
}

fn app_icon() -> Option<ColorImage> {
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon/256.png")).ok()?;
    Some(ColorImage::from_rgba_unmultiplied(
        [icon.width as usize, icon.height as usize],
        &icon.rgba,
    ))
}

#[test]
fn question_icon_and_scaled_frames_stay_consistent() {
    let ctx = Context::default();
    let mut out = ctx.run_ui(RawInput::default(), |ui| {
        icon(
            ui.painter(),
            Icon::Question,
            pos2(50., 50.),
            26.,
            Color32::WHITE,
        );
    });
    out.textures_delta.clear();
    assert!(
        out.shapes
            .iter()
            .any(|s| matches!(&s.shape, Shape::Circle(c) if c.fill == Color32::TRANSPARENT))
    );
    assert!(
        out.shapes
            .iter()
            .any(|s| matches!(&s.shape, Shape::Circle(c) if c.fill == Color32::WHITE))
    );
    assert!(
        out.shapes
            .iter()
            .any(|s| matches!(&s.shape, Shape::Path(_)))
    );

    let radius_for = |size| {
        let mut out = ctx.run_ui(RawInput::default(), |ui| {
            icon(
                ui.painter(),
                Icon::Sidebar,
                pos2(50., 50.),
                size,
                Color32::WHITE,
            );
        });
        out.textures_delta.clear();
        out.shapes
            .iter()
            .find_map(|s| match &s.shape {
                Shape::Rect(r) => Some(r.corner_radius.nw),
                _ => None,
            })
            .unwrap()
    };
    assert!(radius_for(40.) > radius_for(16.));
}

#[test]
fn app_logo_uses_the_comet_icon_texture() {
    let ctx = Context::default();
    let mut out = ctx.run_ui(RawInput::default(), |ui| {
        logo(ui.ctx(), ui.painter(), pos2(50., 50.), 32.);
    });
    assert!(out.shapes.iter().any(
        |shape| matches!(&shape.shape, Shape::Mesh(mesh) if mesh.texture_id != TextureId::default())
    ));
    let image = app_icon().unwrap();
    assert_eq!(image.resolution(), [256, 256]);
    // Dark rounded tile near top-left inside the 100..924 tile area.
    let tile = image[(64, 64)];
    assert!(tile.a() == 255 && tile.r() < 60 && tile.g() < 60 && tile.b() < 60);
    // Bright orange/gold flame plume near the center of the comet.
    let flame = image[(132, 118)];
    assert!(flame.a() == 255 && flame.r() > 200 && flame.g() > 90 && flame.b() < 100);
    out.textures_delta.clear();
}

#[test]
fn gitlab_mark_has_separate_ears_and_a_gold_chin() {
    let ctx = Context::default();
    for size in [16., 20., 23., 24., 26.] {
        let center = pos2(50., 50.);
        let mut out = ctx.run_ui(RawInput::default(), |ui| {
            icon(ui.painter(), Icon::GitLab, center, size, Color32::WHITE);
        });
        out.textures_delta.clear();
        let mut paths = vec![];
        for shape in &out.shapes {
            if let Shape::Path(path) = &shape.shape {
                // Every filled polygon sent to egui must be convex.
                let mut points = path.points.iter().cycle().take(path.points.len() + 2);
                let mut a = *points.next().unwrap();
                let mut b = *points.next().unwrap();
                let mut turns = vec![];
                for &c in points {
                    turns.push((b - a).rot90().dot(c - b));
                    a = b;
                    b = c;
                }
                assert!(turns.iter().all(|&v| v >= -0.001) || turns.iter().all(|&v| v <= 0.001));
                paths.push(path);
            }
        }
        let color_at = |x: f32, y: f32| {
            let point = center + vec2(x, y) * size;
            paths
                .iter()
                .rev()
                .find(|path| {
                    let edges = path.points.iter().zip(path.points.iter().cycle().skip(1));
                    let mut sides = edges.map(|(&a, &b)| (b - a).rot90().dot(point - a));
                    sides.clone().all(|v| v >= 0.) || sides.all(|v| v <= 0.)
                })
                .map(|path| path.fill)
        };
        assert_eq!(color_at(0., -0.35), None);
        for sign in [-1., 1.] {
            assert_eq!(color_at(0.31 * sign, -0.35), Some(rgb(0xe24329)));
            assert_eq!(color_at(0.36 * sign, 0.04), Some(rgb(0xfc6d26)));
        }
        assert_eq!(color_at(0., 0.), Some(rgb(0xe24329)));
        assert_eq!(color_at(0., 0.39), Some(rgb(0xfca326)));
    }
}

#[test]
fn unlink_icon_renders_two_chain_halves_and_slash() {
    let ctx = Context::default();
    let mut out = ctx.run_ui(RawInput::default(), |ui| {
        icon(
            ui.painter(),
            Icon::Unlink,
            pos2(50., 50.),
            17.,
            Color32::WHITE,
        );
    });
    out.textures_delta.clear();
    let paths: Vec<_> = out
        .shapes
        .iter()
        .filter_map(|s| match &s.shape {
            Shape::Path(p) => Some(p),
            _ => None,
        })
        .collect();
    assert_eq!(paths.len(), 3);
    assert!(paths.iter().any(|p| p.points.len() == 2));
    assert_eq!(paths.iter().filter(|p| p.points.len() > 2).count(), 2);
}
