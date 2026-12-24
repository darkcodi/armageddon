//! Every character of a text shows: in its own script, as a box, or spelled out.
use super::*;
use eframe::egui::{cache::FramePublisher, text::LayoutJob};
use std::{ops::Range, sync::Arc};

const FAMILIES: [&str; 3] = ["R", "M", "B"];

/// What a row of `text` leaves on the screen: how many of its glyphs have ink.
fn ink(ctx: &Context, text: &str, family: &str) -> usize {
    ctx.fonts_mut(|f| {
        let job = LayoutJob::simple_singleline(text.into(), font(16., family), Color32::WHITE);
        let g = f.layout_job(job);
        let atlas = f.image();
        g.rows
            .iter()
            .flat_map(|r| &r.glyphs)
            .filter(|g| {
                let ([l, t], [r, b]) = (g.uv_rect.min, g.uv_rect.max);
                (t..b).any(|y| (l..r).any(|x| atlas[(x.into(), y.into())].a() > 0))
            })
            .count()
    })
}

fn galleys(h: &mut Harness) -> Vec<Arc<Galley>> {
    let input = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, h.size)),
        ..Default::default()
    };
    let mut output = h
        .ctx
        .run_ui(input, |ui| h.live.show(ui, &h.state, &mut |_| {}));
    output.textures_delta.clear();
    output
        .shapes
        .into_iter()
        .filter_map(|s| match s.shape {
            Shape::Text(t) => Some(t.galley),
            _ => None,
        })
        .collect()
}

/// The rows of a text as they stand on the screen, from left to right.
fn seen(g: &Galley) -> Vec<String> {
    g.rows
        .iter()
        .map(|r| {
            let mut glyphs: Vec<_> = r.glyphs.iter().filter(|g| g.advance_width > 0.).collect();
            glyphs.sort_by(|a, b| a.pos.x.total_cmp(&b.pos.x));
            glyphs.iter().map(|g| g.chr).collect()
        })
        .collect()
}

fn reversed(s: &str) -> String {
    s.chars().rev().collect()
}

/// A message from Lead, as the conversation shows it.
fn message(text: &str) -> Vec<String> {
    let mut s = state();
    s.messages.push(Message {
        id: 6,
        stream: 5,
        author: "Lead".into(),
        text: text.into(),
        ..Default::default()
    });
    let mut h = Harness::new(s);
    h.live.go(Chat(5));
    let mut all = galleys(&mut h);
    let at = all.iter().position(|g| g.text() == "Lead").unwrap();
    // The name, the time, then the text.
    seen(&all.swap_remove(at + 2))
}

/// The texts of the card for `q`.
fn card(q: Proposal) -> Vec<String> {
    let mut s = state();
    s.proposals.push(Proposal {
        id: 6,
        stream: 5,
        revision: 1,
        ..q
    });
    let mut h = Harness::new(s);
    h.live.go(Review(6));
    h.frame(vec![]).into_iter().map(|(text, _)| text).collect()
}

#[test]
fn a_character_no_font_has_shows_as_a_box() {
    let ctx = Context::default();
    setup(&ctx);
    ctx.run_ui(RawInput::default(), |_| {})
        .textures_delta
        .clear();
    for family in FAMILIES {
        for c in [
            '🚀', '合', 'の', '한', 'ع', 'ש', 'ह', 'ก', '\u{e000}', '\u{378}',
        ] {
            if ctx.fonts_mut(|f| f.has_glyph(&font(16., family), c)) {
                continue;
            }
            assert_eq!(ink(&ctx, &c.to_string(), family), 1, "{c:?} in {family}");
            assert_eq!(ink(&ctx, &format!("a{c}b"), family), 3, "{c:?} in {family}");
        }
        // Space stays empty, also where one row shows a text of several lines.
        for c in ['\n', '\t', ' ', '\u{a0}', '\u{2009}', '\u{3000}'] {
            assert_eq!(ink(&ctx, &format!("a{c}b"), family), 2, "{c:?} in {family}");
        }
    }
}

/// Whether this computer has a font for a character. It is asked past the app, so only that can
/// skip one.
fn installed() -> impl Fn(char) -> bool {
    let fonts = egui_system_font_provider::SystemFontProvider::new();
    move |c| {
        let found = fonts.font_for(&FallbackRequest {
            cluster: &c.to_string(),
            family: &FontFamily::Proportional,
        });
        if found.is_none() {
            println!("Skipped {c:?}: no font on this computer has it");
        }
        found.is_some()
    }
}

/// The font for emoji is found a moment after the window opens.
fn wait_for_emoji(ctx: &Context) {
    let started = std::time::Instant::now();
    let own = |name: &String| !name.starts_with("system:");
    while ctx.fonts(|f| f.definitions().font_data.keys().all(own)) {
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "No font for emoji"
        );
        std::thread::sleep(Duration::from_millis(5));
        ctx.run_ui(RawInput::default(), |_| {})
            .textures_delta
            .clear();
    }
}

#[test]
fn other_scripts_and_emoji_show_in_the_fonts_of_this_computer() {
    let has_font = installed();
    let ctx = Context::default();
    setup(&ctx);
    system_fonts(&ctx);
    ctx.run_ui(RawInput::default(), |_| {})
        .textures_delta
        .clear();
    for c in ['合', 'の', '한', 'ع', 'ש', 'ह', 'ก', '─']
        .into_iter()
        .filter(|c| has_font(*c))
    {
        for family in FAMILIES {
            assert!(
                ctx.fonts_mut(|f| f.has_glyph(&font(16., family), c)),
                "{c:?} in {family}"
            );
            assert_eq!(ink(&ctx, &c.to_string(), family), 1, "{c:?} in {family}");
        }
    }
    // A variable font has the weight of the text around it.
    for (font, family) in ctx.fonts(|f| {
        let found = f.discovered_fonts().iter();
        let found = found.map(|f| (f.data.clone(), f.families[0].family.clone()));
        found.collect::<Vec<_>>()
    }) {
        let wanted = FAMILIES
            .iter()
            .position(|k| family == FontFamily::Name((*k).into()));
        if let Some(axis) = font.variation_axes().iter().find(|a| a.tag == *b"wght") {
            let weight = axis.range.clamp([430., 590., 695.][wanted.unwrap()]);
            assert!(
                font.tweak.coords.as_ref().contains(&(axis.tag, weight)),
                "{family:?}"
            );
        }
    }
    if has_font('🫠') {
        // Then all emoji come from it.
        wait_for_emoji(&ctx);
        for family in FAMILIES {
            let color = |text: &str| {
                ctx.fonts_mut(|f| {
                    let g = f.layout_no_wrap(text.into(), font(16., family), Color32::WHITE);
                    g.rows[0].glyphs[0].is_color
                })
            };
            for text in ["🚀", "👍", "😀", "✅"] {
                assert_eq!(ink(&ctx, text, family), 1, "{text} in {family}");
                assert_eq!(color(text), color("🫠"), "{text} in {family}");
            }
        }
    }
}

#[test]
fn the_window_uses_the_fonts_of_this_computer() {
    // Previews and tests don't, so that they look the same everywhere.
    assert!(include_str!("../../main.rs").contains("ui::system_fonts(&cc.egui_ctx);"));
}

#[test]
fn approvals_spell_out_characters_that_do_not_show() {
    let hidden =
        "\u{202e}a\u{2066}b\u{200b}c\u{200d}\u{7f}\u{9b}\u{ad}\u{3164}\u{fe0f}\u{e0041}\u{feff}";
    let named = "\\u{202e}a\\u{2066}b\\u{200b}c\\u{200d}\\u{7f}\\u{9b}\\u{ad}\\u{3164}\\u{fe0f}\\u{e0041}\\u{feff}";
    for change in [
        Change::Action("message.reply".into()),
        Change::Read("search".into()),
        Change::Permission(9),
        Change::Tool("Bash".into()),
        Change::Push,
        Change::AddFolder,
        Change::Guideline(3),
        Change::Create,
        Change::Rename(5),
        Change::Delegate,
        Change::Promise,
    ] {
        let shown = card(Proposal {
            change: change.clone(),
            target: format!("target{hidden}"),
            original: format!("original{hidden}"),
            body: format!("line\n\tbody{hidden}"),
            note: format!("note{hidden}"),
            ..Default::default()
        });
        for text in ["target", "original", "line\n\tbody", "note"] {
            let text = format!("{text}{named}");
            assert!(shown.contains(&text), "{change:?}: {text:?} in {shown:?}");
        }
    }
}

#[test]
fn a_mark_that_no_font_can_draw_is_spelled_out() {
    // Without its font a mark leaves no trace after the character before it.
    for change in [
        Change::Permission(9),
        Change::Action("message.reply".into()),
    ] {
        let shown = card(Proposal {
            change,
            body: "rm build/\u{336} a\u{301} e\u{20e3} x\u{93e} y\u{1f3fd}".into(),
            // Also between characters that look different side by side, or in another direction.
            target:
                "$\u{93e}(a) !\u{336}= -\u{17d2}> \"\u{336}c (\u{5b0}d) \u{200b}\u{5b0}\n$\u{e33}"
                    .into(),
            note: format!("a{}", "\u{301}".repeat(17)),
            ..Default::default()
        });
        let named = "rm build/\\u{336} a\u{301} e\\u{20e3} x\\u{93e} y\\u{1f3fd}";
        assert!(shown.contains(&named.to_owned()), "{shown:?}");
        let named = "$\\u{93e}(a) !\\u{336}= -\\u{17d2}> \"\\u{336}c (\\u{5b0}d) \\u{200b}\\u{5b0}\n$\\u{e33}";
        assert!(shown.contains(&named.to_owned()), "{shown:?}");
        // A pile of marks can't be told apart.
        let named = format!("a{}\\u{{301}}\\u{{301}}", "\u{301}".repeat(15));
        assert!(shown.contains(&named), "{shown:?}");
    }
}

#[test]
fn whatever_leaves_no_ink_is_spelled_out() {
    // A mark without a character before it, also after one that is spelled out itself, a vowel
    // sign that doesn't attach, and a space that isn't one to a shell.
    let body = "\u{336}rm\n\u{93e}-rf\u{200b}\u{336} a\u{1a61}b\u{a0}c\u{3000}d";
    let shown = |change| {
        let q = Proposal {
            change,
            body: body.into(),
            ..Default::default()
        };
        card(q).into_iter().find(|s| s.contains("-rf")).unwrap()
    };
    let command = "\\u{336}rm\n\\u{93e}-rf\\u{200b}\\u{336} a\\u{1a61}b\\u{a0}c\\u{3000}d";
    assert_eq!(shown(Change::Permission(9)), command);
    assert_eq!(shown(Change::Action("x.echo.mark".into())), command);
    // In a message such spaces are common, and look like what they are.
    let message = command
        .replace("\\u{a0}", "\u{a0}")
        .replace("\\u{3000}", "\u{3000}");
    assert_eq!(shown(Change::Action("message.reply".into())), message);
}

#[test]
fn words_of_other_scripts_stay_readable_in_an_approval() {
    let has_font = installed();
    let ctx = Context::default();
    setup(&ctx);
    system_fonts(&ctx);
    let shown = |text: &str| {
        let mut shown = String::new();
        let show = |ui: &mut Ui| shown = visible(ui.painter(), text, true).into();
        ctx.run_ui(RawInput::default(), show).textures_delta.clear();
        shown
    };
    // Their marks change, join or follow the letters before them.
    for word in [
        "tiê\u{301}ng",
        "か\u{3099}",
        "\u{1112}\u{1161}\u{11ab}",
        "हिन्दी",
        "দুঃখ",
        "தமிழ்",
        "മലയാളം",
        "ខ្ញុំ",
        "မြန်မာ",
        "ภาษาไทย",
        "น้ำ",
        "العَرَبِيَّةُ",
        "שָׁלוֹם",
    ] {
        if word.chars().all(&has_font) {
            assert_eq!(shown(word), word);
        }
    }
    // A sign that shows by itself is lost after the brace of an escape.
    if has_font('\u{93e}') {
        assert_eq!(shown("\u{200b}\u{93e}"), "\\u{200b}\\u{93e}");
    }
}

#[test]
fn a_draft_keeps_what_emoji_and_joined_letters_are_made_of() {
    let body = "⚠️ 👩‍💻 👍🏽 ❤️‍🔥 🇩🇪 1️⃣ می‌خواهم क्‍ष ന്‍ ខ្ញុំ\u{200b}ស\r\nend";
    let draft = |change| {
        card(Proposal {
            change,
            body: body.into(),
            ..Default::default()
        })
    };
    let shown = draft(Change::Action("message.reply".into()));
    assert!(
        !shown.iter().any(|s| s.contains("\\u{")),
        "Unreadable draft: {shown:?}"
    );
    // A command is shown to the letter.
    let shown = draft(Change::Permission(9)).join("");
    for name in [
        "\\u{fe0f}",
        "\\u{200d}",
        "\\u{200c}",
        "\\u{200b}",
        "\\u{d}\nend",
    ] {
        assert!(shown.contains(name), "{name} in {shown}");
    }
    // The same characters hide nothing where they have no such use.
    let shown = card(Proposal {
        change: Change::Action("message.reply".into()),
        body: "a\u{200d}b\u{fe0f} 1\u{fe0f} 👍\u{fe0f}\u{fe0f} 🔥\u{200d} م\u{200c}\u{200c}م \
               ⚠\u{fe0f}\u{20e3}"
            .into(),
        ..Default::default()
    });
    let named = "a\\u{200d}b\\u{fe0f} 1\\u{fe0f} 👍\u{fe0f}\\u{fe0f} 🔥\\u{200d} م\u{200c}\\u{200c}م \
                 ⚠\u{fe0f}\\u{20e3}";
    assert!(shown.contains(&named.to_owned()), "{shown:?}");
}

/// The glyphs with ink on the card for a draft, as pictures.
fn pictures(h: &mut Harness, body: &str) -> Vec<Vec<Color32>> {
    h.state.proposals.clear();
    h.state.proposals.push(Proposal {
        id: 6,
        stream: 5,
        change: Change::Action("message.reply".into()),
        body: format!("Thanks {body} team"),
        ..Default::default()
    });
    h.live.go(Review(6));
    let card = galleys(h);
    let text = card.iter().find(|g| g.text().starts_with("Thanks"));
    let atlas = h.ctx.fonts_mut(|f| f.image());
    let glyphs = text.unwrap().rows.iter().flat_map(|r| &r.glyphs);
    let pictures = glyphs.map(|g| {
        let ([l, t], [r, b]) = (g.uv_rect.min, g.uv_rect.max);
        let row = |y: u16| (l..r).map(move |x| (x.into(), y.into()));
        (t..b).flat_map(row).map(|at| atlas[at]).collect()
    });
    pictures
        .filter(|p: &Vec<Color32>| p.iter().any(|c| c.a() > 0))
        .collect()
}

#[test]
fn a_draft_hides_no_part_of_an_emoji() {
    // What is sent, and what the card shows if a part of it leaves no ink.
    let all = [
        ("❤️\u{200d}🖕", "❤️"),
        ("❤\u{200d}🔥", "❤"),
        ("🔥\u{200d}❤️", "🔥"),
        ("🔥\u{200d}©", "🔥"),
        ("👩\u{200d}💻", "👩"),
        ("👩\u{200d}❤️\u{200d}👨", "👩\u{200d}❤️"),
        // No font has the first one.
        ("\u{1faff}\u{200d}🖕", "\u{1faff}"),
        // These aren't joined, but end up in one piece.
        ("→\u{200d}🖕", "→"),
        ("م\u{200d}🖕", "م"),
        ("👍🏽", "👍"),
        ("❤🏽", "❤"),
        ("❤️🏽", "❤️"),
        ("🇩🇪", "🇩"),
        ("1️\u{20e3}", "1"),
        ("#\u{20e3}", "#"),
        ("*️\u{20e3}", "*"),
        ("🏴\u{e0067}\u{e0062}\u{e007f}", "🏴"),
    ];
    let mut h = Harness::new(state());
    for fonts in [false, true] {
        if fonts {
            if !installed()('🫠') {
                return;
            }
            system_fonts(&h.ctx);
            wait_for_emoji(&h.ctx);
        }
        let mut hidden = all.to_vec();
        hidden.retain(|(sent, less)| pictures(&mut h, sent) == pictures(&mut h, less));
        assert!(hidden.is_empty(), "With fonts {fonts}: {hidden:?}");
    }
}

#[test]
fn a_mark_does_not_take_the_place_of_a_box() {
    // From right to left, epaint draws only the mark after a letter that no font has.
    for change in [
        Change::Permission(9),
        Change::Action("message.reply".into()),
    ] {
        let shown = card(Proposal {
            change,
            body: "rm م\u{301} x".into(),
            ..Default::default()
        });
        let named = "rm م\\u{301} x";
        assert!(shown.contains(&named.to_owned()), "{shown:?}");
    }
}

/// What git prints for a change of a file, with the options of a push.
fn diff(old: &str, new: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    for (name, text) in [("old", old), ("new", new)] {
        std::fs::write(dir.path().join(name), text).unwrap();
    }
    let output = std::process::Command::new("/usr/bin/git")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir.path())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .current_dir(dir.path())
        .args(["diff", "--no-index", "--no-color", "--text", "old", "new"])
        .output()
        .unwrap();
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn a_push_shows_line_ends_only_where_they_differ() {
    let shown = |diff: &str| {
        let shown = card(Proposal {
            change: Change::Push,
            original: diff.into(),
            ..Default::default()
        });
        shown.into_iter().find(|s| s.contains("@@")).unwrap()
    };
    // A file from Windows, one with a line that looks like a name in a diff, one that had no
    // end in its last line, and a new one.
    let same = [
        diff("a\r\nb\r\n", "a\r\nB\r\n"),
        diff("-- a\r\nb\r\n", "b\r\n"),
        diff("a\r\nb", "a\r\nb\r\n"),
        diff("", "a\r\n"),
    ];
    for diff in &same {
        assert!(diff.contains('\r'), "{diff}");
        assert_eq!(shown(diff), diff.replace('\r', ""));
    }
    let differ = [
        diff("a\r\nb\r\n", "a\r\nb\n"),
        diff("a\nb\n", "a\r\nb\r\n"),
        diff("-- a\nb\r\n", "b\r\n"),
    ];
    let named = |diff: &str| diff.replace('\r', "\\u{d}");
    for diff in &differ {
        assert_eq!(shown(diff), named(diff));
    }
    // Each file for itself.
    let [clean, changed] = [&same[0], &differ[0]];
    assert_eq!(
        shown(&format!("{clean}{changed}{clean}")),
        format!("{0}{1}{0}", clean.replace('\r', ""), named(changed))
    );
    // One that doesn't end a line.
    for (new, odd) in [
        ("a\r\nb\r\r\n", "b\r"),
        ("a\r\nb\r", "b\r"),
        ("a\r\nb\rc\r\n", "b\rc"),
    ] {
        let shown = shown(&diff("a\r\nb\r\n", new));
        let lines: Vec<_> = shown.lines().filter(|l| l.contains("\\u{d}")).collect();
        assert_eq!(lines, [format!("+{}", named(odd))], "{shown}");
    }
}

#[test]
fn arabic_and_hebrew_read_from_right_to_left() {
    // In an English sentence.
    assert_eq!(
        message("abc שלום עולם def"),
        [format!("abc {} def", reversed("שלום עולם"))]
    );
    // From the right edge, with numbers and Latin words from left to right and brackets that
    // still enclose what they did.
    assert_eq!(
        message("אבג (דהו) 12.50 GitLab!"),
        [format!(
            "!GitLab 12.50 ({}) {}",
            reversed("דהו"),
            reversed("אבג")
        )]
    );
    // Digits of other scripts run from left to right too, and a comma follows its word.
    assert_eq!(
        message("اليوم، ۱۴۰۳ غدا"),
        [format!("{} ۱۴۰۳ {}", reversed("غدا"), reversed("اليوم،"))]
    );
    // Emoji of several characters stay whole.
    assert_eq!(
        message("אב 👍🏽 גד"),
        [format!("{} 👍 {}", reversed("גד"), reversed("אב"))]
    );
    // Lines keep their own direction and their order.
    assert_eq!(
        message("אב גד\n\none two\nהו"),
        [
            reversed("אב גד"),
            "".into(),
            "one two".into(),
            reversed("הו")
        ]
    );
}

#[test]
fn the_settings_of_a_bridge_have_their_names_from_right_to_left_too() {
    let name = "כתובת GitLab שלך";
    let hello = serde_json::json!({
        "protocol": "1.0",
        "bridge": {"name": "Mock", "version": "0.1.0"},
        "base_url": "http://127.0.0.1:47900",
        "system": "slack",
        "state": "ok",
        "scopes": [],
        "event_kinds": [],
        "action_kinds": [],
        "request_kinds": [],
        "settings_schema": {"type": "object", "properties": {
            "account": {"type": "string", "title": name},
            "token": {"type": "string", "format": "secret", "title": name},
            "threads": {"type": "boolean", "title": name},
        }},
    });
    let settings = serde_json::json!({"revision": "r1"});
    let mut s = state();
    s.connections.push(Connection {
        id: 6,
        source: Source::Protocol,
        enabled: true,
        wire: Some(Box::new(domain::Registration {
            hello: serde_json::from_value(hello).unwrap(),
            settings: serde_json::from_value(settings).unwrap(),
            online: true,
            ..Default::default()
        })),
        ..Default::default()
    });
    let mut h = Harness::new(s);
    h.live.go(Bridge(6));
    h.live.bridge = BridgeEdit::from_connection(&h.state.connections[0]);
    h.live.bridge.tab = bridge::Tab::Settings;
    let names: Vec<_> = galleys(&mut h)
        .iter()
        .map(|g| seen(g).concat())
        .filter(|name| name.contains('ש'))
        .collect();
    let read = format!("{} GitLab {}", reversed("שלך"), reversed("כתובת"));
    assert_eq!(names, vec![read; 3]);
}

#[test]
fn text_cannot_change_the_direction_it_is_read_in() {
    for c in [
        '\u{202a}', '\u{202b}', '\u{202d}', '\u{202e}', '\u{2067}', '\u{2068}',
    ] {
        assert_eq!(
            message(&format!("a{c}bc אב")),
            [format!("abc {}", reversed("אב"))]
        );
    }
}

#[test]
fn a_long_right_to_left_text_wraps_from_its_start_and_loses_nothing() {
    let words: Vec<_> = (0..90)
        .map(|i| {
            let letter = |n: u32| char::from_u32(0x5d0 + n).unwrap();
            format!("{}{}{}", letter(i % 22), letter(i / 22), letter(i % 5))
        })
        .collect();
    let rows = message(&words.join(" "));
    assert!(rows.len() > 1, "{rows:?}");
    let read: Vec<_> = rows
        .iter()
        .flat_map(|r| {
            reversed(r)
                .split(' ')
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .collect();
    assert_eq!(read, words);
    // A word wider than the page is broken, not cut.
    let rows = message(&format!("אב {} גד", "ה".repeat(300)));
    let count = |c| rows.concat().chars().filter(|x| *x == c).count();
    assert_eq!((count('א'), count('ה'), count('ד')), (1, 300, 1));
}

#[test]
fn right_to_left_text_is_put_in_order_once() {
    // It takes a moment, and a conversation shows up to a hundred long messages in each frame.
    type Kept = FramePublisher<(String, Vec<Range<usize>>), Arc<Vec<String>>>;
    let line = "שלום world";
    let mut s = state();
    s.messages.push(Message {
        id: 1,
        stream: 5,
        author: "Lead".into(),
        text: line.into(),
        ..Default::default()
    });
    let mut h = Harness::new(s);
    let mut kept = |screen| {
        h.live.go(screen);
        h.frame(vec![]);
        let key = (line.to_owned(), Vec::from_iter(Some(0..line.len())));
        h.ctx
            .memory_mut(|m| m.caches.cache::<Kept>().get(&key).cloned())
    };
    let first = kept(Chat(5)).expect("Nothing is kept");
    assert_eq!(first.concat(), "world שלום");
    assert!(kept(Chat(5)).is_some_and(|next| Arc::ptr_eq(&first, &next)));
    // It goes when it is no longer shown.
    assert!(kept(Queue).is_none());
}

#[test]
fn a_right_to_left_title_is_cut_at_its_end() {
    let words = "אבג דהו ".repeat(60);
    let mut s = state();
    s.streams[0].name = words.clone();
    s.proposals.push(Proposal {
        id: 6,
        stream: 5,
        ..Default::default()
    });
    let mut h = Harness::new(s);
    h.live.go(Review(6));
    let titles: Vec<_> = galleys(&mut h)
        .iter()
        .filter(|g| g.text().contains('א'))
        .map(|g| seen(g).concat())
        .collect();
    assert!(!titles.is_empty());
    for title in titles {
        let title = reversed(&title);
        let read = title.strip_suffix('…').expect("Not cut at the left end");
        assert!(read.len() > 10 && words.starts_with(read), "{title}");
    }
}

#[test]
fn a_command_keeps_its_words_in_the_order_they_run() {
    let shown = |command: &str| {
        let mut s = state();
        s.proposals.push(Proposal {
            id: 6,
            stream: 5,
            change: Change::Permission(9),
            body: command.into(),
            ..Default::default()
        });
        let mut h = Harness::new(s);
        h.live.go(Review(6));
        let all = galleys(&mut h);
        seen(all.iter().find(|g| g.text().contains("cp -r")).unwrap()).concat()
    };
    let [first, second] = ["אב", "גד"].map(reversed);
    assert_eq!(shown("cp -r אב גד"), format!("cp -r {first} {second}"));
    // The first letter doesn't turn the rest around, also if no font has it.
    assert_eq!(
        shown("אב cp -r 12 (גד)"),
        format!("{first} cp -r 12 ({second})")
    );
}

#[test]
fn right_to_left_text_can_be_typed_and_edited() {
    let mut h = Harness::new(state());
    h.live.go(Chat(5));
    h.frame(vec![]);
    h.click(pos2(600., 745.));
    let key = |key, modifiers| Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers,
    };
    h.frame(vec![Event::Text("שלום עולם مرحبا ۱۲ 👩‍💻 abc".into())]);
    for modifiers in [Modifiers::NONE, Modifiers::SHIFT] {
        for k in [
            Key::Home,
            Key::ArrowRight,
            Key::ArrowRight,
            Key::End,
            Key::ArrowLeft,
        ] {
            h.frame(vec![key(k, modifiers)]);
        }
    }
    h.frame(vec![key(Key::Backspace, Modifiers::NONE)]);
    h.click(pos2(500., 745.));
    h.frame(vec![Event::Text("ש".into())]);
    let typed = h.commands.iter().rev().find_map(|c| match c {
        Command::Draft(5, text, _) => Some(text.clone()),
        _ => None,
    });
    assert!(
        typed.as_deref().is_some_and(|t| t.contains("עולם")),
        "{typed:?}"
    );
}
