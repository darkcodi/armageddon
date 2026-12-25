use eframe::egui::*;

mod sprites;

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
    Close,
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
    Delete,
    Plug,
    Code,
    Search,
    /// To the source of something, outside the app.
    Link,
    Question,
    Archive,
    Guideline,
    Notes,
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
            Self::Close => "close",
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
            Self::Delete => "delete",
            Self::Plug => "plug",
            Self::Code => "code",
            Self::Search => "search",
            Self::Link => "link",
            Self::Question => "question",
            Self::Archive => "Archive",
            Self::Guideline => "Guideline",
            Self::Notes => "notes",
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
        Icon::Close => {
            path(&[(6., 6.), (18., 18.)]);
            path(&[(18., 6.), (6., 18.)])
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
        Icon::Delete => {
            path(&[(4., 6.), (20., 6.)]);
            path(&[(9., 6.), (9., 3.), (15., 3.), (15., 6.)]);
            path(&[(6., 6.), (7., 21.), (17., 21.), (18., 6.)]);
            path(&[(10., 10.), (10., 17.)]);
            path(&[(14., 10.), (14., 17.)]);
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
        Icon::Notes => {
            path(&[
                (14., 20.),
                (4., 20.),
                (4., 4.),
                (20., 4.),
                (20., 14.),
                (14., 20.),
                (14., 14.),
                (20., 14.),
            ]);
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
    let rows = [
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
    ];
    pixels(p, &rows, at, unit, |pixel| match pixel {
        b'p' => Some(purple),
        b'd' => Some(shadow),
        b'*' => Some(rgb(0xffac39)),
        _ => None,
    });
}

fn pixels(p: &Painter, rows: &[&str], at: Pos2, unit: f32, color: impl Fn(u8) -> Option<Color32>) {
    let corner = at - vec2(rows[0].len() as f32, rows.len() as f32) * unit / 2.;
    let mut mesh = Mesh::default();
    for (y, row) in rows.iter().enumerate() {
        for (x, pixel) in row.bytes().enumerate() {
            if let Some(color) = color(pixel) {
                let pt = corner + vec2(x as f32, y as f32) * unit;
                mesh.add_colored_rect(Rect::from_min_size(pt, Vec2::splat(unit)), color);
            }
        }
    }
    p.add(Shape::mesh(mesh));
}

pub fn sprite(p: &Painter, index: usize, at: Pos2, unit: f32, dark: bool) {
    let colors = if dark {
        [
            0xa9c74f, 0xcbb094, 0x54c6a6, 0x72abfa, 0xe59bd0, 0xeeb85e, 0x86b9be,
        ]
    } else {
        [
            0x6f8a1c, 0x8f7355, 0x269c80, 0x4681db, 0xc96194, 0xd99624, 0x5b8898,
        ]
    };
    let (shape, color) = (index % sprites::COUNT, rgb(colors[index % colors.len()]));
    let (width, height) = sprites::SIZE;
    for y in 0..height {
        for x in 0..width {
            if sprites::lit(shape, x, y) {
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
    for (x, y) in [(26, 11), (105, 9), (117, 19), (49, 24), (83, 5), (8, 26)] {
        for (dx, dy) in [(0, 0), (1, 0), (0, 1), (2, 1), (1, 2)] {
            if dx + dy != 0 {
                img[(x + dx, y + dy)] = rgb(palette[1]);
            }
        }
        img[(x + 1, y + 1)] = rgb(0xff7946);
    }
    // The comet of the logo, far away.
    for (y, row) in [
        "         t",
        "        t ",
        "       t  ",
        "     tt   ",
        "    ot t  ",
        "   oot    ",
        " oooo     ",
        "oyyo      ",
        "oyyo      ",
        " oo       ",
    ]
    .iter()
    .enumerate()
    {
        for (x, pixel) in row.bytes().enumerate() {
            img[(32 + x, 9 + y)] = rgb(match pixel {
                b't' => palette[1],
                b'o' => 0xff8243,
                b'y' => 0xffc27a,
                _ => continue,
            });
        }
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

/// The comet of the app icon in the pixels of the Hat and the Leads.
pub fn logo(p: &Painter, at: Pos2, unit: f32, dark: bool) {
    // On the dark sidebar the rock is lighter, or it would look like a hole.
    let [rock, light, crater] = if dark {
        [0x57483f, 0x85705f, 0x3a2f29]
    } else {
        [0x43362f, 0x75604f, 0x2a211c]
    };
    let rows = [
        "                r",
        "           r  rr ",
        "         rr  rr  ",
        "        ro orr   ",
        "      rooooor    ",
        "     rooyooo   r ",
        "    ooyyoooo rr  ",
        "   ooyyyyooorr   ",
        "  ooyyyyyyoor    ",
        " ooywwwyyyoo     ",
        " oywkkkwyyo      ",
        "oowkklkkwyo      ",
        "oywklkkkwyo      ",
        "oywkkkdkwo       ",
        "ooywkkkwyo       ",
        " ooywwwyo        ",
        "   ooooo         ",
    ];
    pixels(p, &rows, at, unit, |pixel| {
        Some(rgb(match pixel {
            b'r' => 0xd2361c,
            b'o' => 0xf56a1e,
            b'y' => 0xffac39,
            b'w' => 0xffe08a,
            b'k' => rock,
            b'l' => light,
            b'd' => crater,
            _ => return None,
        }))
    });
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

#[cfg(test)]
fn drawn(add: impl Fn(&Painter)) -> Vec<Mesh> {
    let mut out = Context::default().run_ui(RawInput::default(), |ui| add(ui.painter()));
    out.textures_delta.clear();
    let meshes = out.shapes.into_iter().filter_map(|s| match s.shape {
        Shape::Mesh(mesh) => Some((*mesh).clone()),
        _ => None,
    });
    meshes.collect()
}

#[test]
fn the_logo_is_a_comet_in_pixels_without_a_tile() {
    for dark in [false, true] {
        let meshes = drawn(|p| logo(p, pos2(50., 50.), 2., dark));
        let [mesh] = &meshes[..] else {
            panic!("the logo is one mesh");
        };
        assert_eq!(mesh.texture_id, TextureId::default());
        assert_eq!(mesh.calc_bounds(), rect(33., 33., 34., 34.));
        let color_at = |x: f32, y: f32| {
            let mut pixels = mesh.vertices.chunks(4);
            pixels
                .find(|v| v[0].pos == pos2(33. + x * 2., 33. + y * 2.))
                .map(|v| v[0].color)
        };
        // It falls to the lower left, as on the app icon, and nothing is behind it.
        assert_eq!(color_at(16., 0.), Some(rgb(0xd2361c)));
        assert_eq!(color_at(0., 0.), None);
        assert_eq!(color_at(16., 16.), None);
        assert!(color_at(5., 12.).is_some_and(|c| c.r() < 100));
    }
}

#[test]
fn no_lead_has_the_color_of_an_alert_or_of_the_hat() {
    let apart = |a: Color32, b: Color32| {
        let square = |a: u8, b: u8| (i32::from(a) - i32::from(b)).pow(2);
        square(a.r(), b.r()) + square(a.g(), b.g()) + square(a.b(), b.b()) > 50 * 50
    };
    for dark in [false, true] {
        let t = crate::ui::Theme::new(dark);
        let hat = drawn(|p| sorting_hat(p, pos2(50., 50.), 2., dark));
        let gold = rgb(0xffac39);
        let mut taken: Vec<_> = hat[0].vertices.iter().map(|v| v.color).collect();
        taken.retain(|&c| c != gold);
        taken.extend([t.orange, t.danger]);
        let every = 0..sprites::COUNT;
        let leads = drawn(|p| {
            every
                .clone()
                .for_each(|i| sprite(p, i, pos2(50., 50.), 2., dark))
        });
        let leads: std::collections::HashSet<_> =
            leads.iter().map(|m| m.vertices[0].color).collect();
        assert_eq!(leads.len(), 7);
        for lead in leads {
            for &other in &taken {
                assert!(apart(lead, other), "dark={dark}: {lead:?} {other:?}");
            }
        }
    }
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

#[test]
fn sprites_repeat_only_after_every_shape_has_had_every_color() {
    let ctx = Context::default();
    let mut seen = std::collections::HashSet::new();
    for index in 0..700 {
        let mut out = ctx.run_ui(RawInput::default(), |ui| {
            sprite(ui.painter(), index, pos2(50., 50.), 2., false);
        });
        out.textures_delta.clear();
        let pixels: Vec<_> = out
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                Shape::Mesh(m) => Some((m.vertices[0].pos, m.vertices[0].color)),
                _ => None,
            })
            .map(|(pos, color)| (pos.x as i32, pos.y as i32, color))
            .collect();
        assert!(!pixels.is_empty());
        assert!(
            seen.insert(pixels),
            "sprite {index} looks like an earlier one"
        );
    }
}
