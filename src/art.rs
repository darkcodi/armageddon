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
pub fn icon(p: &Painter, k: &str, at: Pos2, size: f32, c: Color32) {
    let a = |x: f32, y: f32| at + vec2(x - 12., y - 12.) * size / 24.;
    let d = size / 24.;
    let fill = |v: &[(f32, f32)], color| {
        p.add(Shape::convex_polygon(
            v.iter().map(|(x, y)| a(*x, *y)).collect(),
            color,
            Stroke::NONE,
        ));
    };
    match k {
        "Slack" => {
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
        "Sentry" => {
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
        "Splunk" => {
            p.circle_filled(at, 11.6 * d, rgb(0x191c1e));
            stroke(
                p,
                vec![a(6., 7.), a(18., 12.), a(6., 17.)],
                2.3 * d,
                rgb(0x8bd246),
            );
        }
        "Jira" => {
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
        "GitLab" => gitlab(p, at, size),
        _ => pixel_icon(p, pixel_glyph(k), at, size, c),
    }
}

/// Monochrome UI icons on a shared 13×13 pixel grid, matching the Sorting Hat and workstream sprites.
fn pixel_icon(p: &Painter, rows: &[&str; 13], at: Pos2, size: f32, c: Color32) {
    let unit = size / 13.;
    let mut mesh = Mesh::default();
    for (y, row) in rows.iter().enumerate() {
        for (x, pixel) in row.bytes().enumerate() {
            if pixel != b'#' {
                continue;
            }
            let pt = at + vec2(x as f32 - 6.5, y as f32 - 6.5) * unit;
            mesh.add_colored_rect(Rect::from_min_size(pt, Vec2::splat(unit)), c);
        }
    }
    p.add(Shape::mesh(mesh));
}

fn pixel_glyph(k: &str) -> &'static [&'static str; 13] {
    match k {
        "clock" => &[
            "....#####....",
            "..##.....##..",
            ".#.........#.",
            ".#....#....#.",
            "#.....#.....#",
            "#.....#.....#",
            "#.....####..#",
            "#...........#",
            "#...........#",
            ".#.........#.",
            ".#.........#.",
            "..##.....##..",
            "....#####....",
        ],
        "to" => &[
            ".............",
            ".............",
            ".......#.....",
            "........#....",
            ".........#...",
            "..........#..",
            ".###########.",
            "..........#..",
            ".........#...",
            "........#....",
            ".......#.....",
            ".............",
            ".............",
        ],
        "plus" | "attach" => &[
            ".............",
            "......#......",
            "......#......",
            "......#......",
            "......#......",
            "......#......",
            ".###########.",
            "......#......",
            "......#......",
            "......#......",
            "......#......",
            "......#......",
            ".............",
        ],
        "scan" => &[
            ".............",
            "....####...#.",
            "..##....##.#.",
            ".#.......###.",
            ".#......####.",
            ".............",
            ".............",
            ".............",
            ".####......#.",
            ".###.......#.",
            ".#.##....##..",
            ".#...####....",
            ".............",
        ],
        "arrow" => &[
            ".............",
            ".............",
            "....#........",
            ".....#.......",
            "......#......",
            ".......#.....",
            "........#....",
            ".......#.....",
            "......#......",
            ".....#.......",
            "....#........",
            ".............",
            ".............",
        ],
        "unlink" => &[
            "...#...###...",
            "...#..#...#..",
            ".....#.....#.",
            ".#...#.....#.",
            "..#........#.",
            "..........#..",
            ".............",
            "..#..........",
            ".#........#..",
            ".#.....#...#.",
            ".#.....#.....",
            "..#...#..#...",
            "...###...#...",
        ],
        "up" => &[
            ".............",
            ".............",
            ".............",
            ".............",
            "......#......",
            ".....#.#.....",
            "....#...#....",
            "...#.....#...",
            "..#.......#..",
            ".............",
            ".............",
            ".............",
            ".............",
        ],
        "down" => &[
            ".............",
            ".............",
            ".............",
            ".............",
            "..#.......#..",
            "...#.....#...",
            "....#...#....",
            ".....#.#.....",
            "......#......",
            ".............",
            ".............",
            ".............",
            ".............",
        ],
        "back" => &[
            ".............",
            ".............",
            ".....#.......",
            "....#........",
            "...#.........",
            "..#..........",
            ".###########.",
            "..#..........",
            "...#.........",
            "....#........",
            ".....#.......",
            ".............",
            ".............",
        ],
        "check" => &[
            ".............",
            ".............",
            "...........#.",
            "..........#..",
            ".........#...",
            "........#....",
            ".#.....#.....",
            "..#...#......",
            "...#.#.......",
            "....#........",
            ".............",
            ".............",
            ".............",
        ],
        "send" => &[
            ".............",
            "......#......",
            ".....###.....",
            "....#.#.#....",
            "...#..#..#...",
            "..#...#...#..",
            "......#......",
            "......#......",
            "......#......",
            "......#......",
            "......#......",
            "......#......",
            ".............",
        ],
        "queue" => &[
            ".............",
            "...#######...",
            "..#.......#..",
            "..#.......#..",
            ".#.........#.",
            ".#.........#.",
            ".####...####.",
            ".#...###...#.",
            ".#.........#.",
            ".#.........#.",
            ".#.........#.",
            "..#########..",
            ".............",
        ],
        "events" => &[
            ".............",
            ".............",
            ".....#.......",
            "....#.#......",
            "....#.#......",
            "...#...#.....",
            "###....#..###",
            ".......#.#...",
            ".......#.#...",
            "........#....",
            ".............",
            ".............",
            ".............",
        ],
        "sidebar" => &[
            ".............",
            ".###########.",
            "#...#.......#",
            "#...#.......#",
            "#...#.......#",
            "#...#.......#",
            "#...#.......#",
            "#...#.......#",
            "#...#.......#",
            "#...#.......#",
            "#...#.......#",
            ".###########.",
            ".............",
        ],
        "agents" => &[
            ".............",
            ".....###.....",
            "....#...#....",
            ".....###.....",
            "......#......",
            "......#......",
            "..#########..",
            "..#.......#..",
            ".###.....###.",
            "#...#...#...#",
            ".###.....###.",
            ".............",
            ".............",
        ],
        "settings" => &[
            ".....###.....",
            ".....#.#.....",
            "..##.###.##..",
            "..#.......#..",
            ".###.###.###.",
            "#...#...#...#",
            "#...#...#...#",
            "#...#...#...#",
            ".###.###.###.",
            "..#.......#..",
            "..##.###.##..",
            ".....#.#.....",
            ".....###.....",
        ],
        "sun" => &[
            "......#......",
            "..#...#...#..",
            "...#.....#...",
            ".....###.....",
            "....#...#....",
            "...#.....#...",
            "##.#.....#.##",
            "...#.....#...",
            "....#...#....",
            ".....###.....",
            "...#.....#...",
            "..#...#...#..",
            "......#......",
        ],
        "moon" => &[
            ".............",
            ".....###.....",
            "...##..#.....",
            "..#...#......",
            ".#....#......",
            ".#....#......",
            ".#.....#.....",
            ".#......##...",
            ".#........##.",
            "..#........#.",
            "...##....##..",
            ".....####....",
            ".............",
        ],
        "edit" => &[
            ".............",
            "........##...",
            ".......#..#..",
            "......#.#..#.",
            ".....#...##..",
            "....#....#...",
            "...#....#....",
            "..#....#.....",
            "..#...#......",
            ".#...#.......",
            ".#..#........",
            ".####........",
            ".............",
        ],
        "plug" => &[
            ".............",
            "....#...#....",
            "....#...#....",
            "....#...#....",
            "..#########..",
            "...#.....#...",
            "...#.....#...",
            "...#.....#...",
            "....#...#....",
            ".....###.....",
            "......#......",
            "......#......",
            ".............",
        ],
        "code" => &[
            ".............",
            ".............",
            ".............",
            "...#.....#...",
            "..#.......#..",
            ".#.........#.",
            "#...........#",
            ".#.........#.",
            "..#.......#..",
            "...#.....#...",
            ".............",
            ".............",
            ".............",
        ],
        "search" => &[
            ".............",
            "...#####.....",
            "..#.....#....",
            ".#.......#...",
            ".#.......#...",
            ".#.......#...",
            ".#.......#...",
            "..#.....#....",
            "...#####.#...",
            "..........#..",
            "...........#.",
            "............#",
            ".............",
        ],
        "question" => &[
            "....#####....",
            "..##.....##..",
            ".#...###...#.",
            ".#..#...#..#.",
            "#.......#...#",
            "#......#....#",
            "#.....#.....#",
            "#.....#.....#",
            "#...........#",
            ".#....#....#.",
            ".#.........#.",
            "..##.....##..",
            "....#####....",
        ],
        "Archive" | "archive" => &[
            ".............",
            ".###########.",
            "#...........#",
            ".###########.",
            "..#.......#..",
            "..#..###..#..",
            "..#.......#..",
            "..#.......#..",
            "..#.......#..",
            "..#.......#..",
            "..#.......#..",
            "..#########..",
            ".............",
        ],
        "Guideline" | "guideline" => &[
            ".............",
            "..#########..",
            ".#.........#.",
            ".#..#####..#.",
            ".#.........#.",
            ".#..#####..#.",
            ".#.........#.",
            ".#..###....#.",
            ".#.........#.",
            ".#.........#.",
            ".#.........#.",
            "..#########..",
            ".............",
        ],
        _ => &[
            ".............",
            ".###########.",
            "#...........#",
            "#...........#",
            "#..#........#",
            "#...#.......#",
            "#....#......#",
            "#...#.......#",
            "#..#..####..#",
            "#...........#",
            "#...........#",
            ".###########.",
            ".............",
        ],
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
fn pixel_ui_icons_render_as_uniform_grid_meshes() {
    let ctx = Context::default();
    for key in [
        "clock",
        "to",
        "plus",
        "attach",
        "scan",
        "arrow",
        "unlink",
        "up",
        "down",
        "back",
        "check",
        "send",
        "queue",
        "events",
        "sidebar",
        "agents",
        "settings",
        "sun",
        "moon",
        "edit",
        "plug",
        "code",
        "search",
        "question",
        "Archive",
        "Guideline",
        "Custom bridge",
    ] {
        let rows = pixel_glyph(key);
        assert!(
            rows.iter()
                .all(|row| row.len() == 13 && row.bytes().all(|b| matches!(b, b'.' | b'#'))),
            "pixel icon {key} must be a 13x13 grid of '.' and '#'"
        );
        let center = pos2(50., 50.);
        let size = 19.;
        let mut out = ctx.run_ui(RawInput::default(), |ui| {
            icon(ui.painter(), key, center, size, Color32::WHITE);
        });
        out.textures_delta.clear();
        let meshes: Vec<_> = out
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                Shape::Mesh(mesh) => Some(mesh),
                _ => None,
            })
            .collect();
        assert_eq!(meshes.len(), 1, "pixel icon {key} should emit one mesh");
        assert!(
            !meshes[0].vertices.is_empty(),
            "pixel icon {key} should not be empty"
        );
        let half = size / 2. + 0.01;
        assert!(
            meshes[0].vertices.iter().all(|v| {
                (v.pos.x - center.x).abs() <= half && (v.pos.y - center.y).abs() <= half
            }),
            "pixel icon {key} exceeds its bounding box"
        );
    }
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
            icon(ui.painter(), "GitLab", center, size, Color32::WHITE);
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
