//! The terminal in a window, as Open live's frame shows it: for the pictures and the costs.
//! Dev-only, and Linux only (its platform is a Linux dev-dependency); on macOS `main` is empty.
//!
//! ```text
//! term [--appearance light|dark] [--panel WxH] [--cwd DIR]
//!      [--bench|--bench-natural SECONDS] [--send-after SECONDS TEXT]…
//!      (--fixture FILE | -- PROGRAM ARGS…)
//! ```
//!
//! - `--fixture` plays a file's bytes and leaves the cursor where they end.
//! - `--panel` is the panel's size: 1120×660 is the frame's (a 150×31 grid); 1100×753 is S2's
//!   window (147×36).
//! - `--bench` asks for every frame, `--bench-natural` draws only when something changed; either
//!   prints one JSON line after SECONDS and quits.
//! - `--send-after` types TEXT (`\r` is Enter) SECONDS after the start, a key at a time.

#[cfg(target_os = "linux")]
mod frames;

/// The app's emoji font, as the app prepares it: dev-only, so Claude Code's screen shows its emoji
/// in the pictures as the app will. The crate itself takes the family as a parameter.
#[cfg(target_os = "linux")]
#[path = "../../../app/src/emoji.rs"]
#[allow(dead_code)]
mod emoji;

#[cfg(target_os = "linux")]
fn main() -> Result<(), String> {
    linux::main()
}

#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
mod linux {
    use std::borrow::Cow;
    use std::ffi::OsString;
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    use armageddon_term::{
        Appearance, Palette, Spawn, Style, Terminal, TerminalEvent, fonts, init, keeps_cmd,
    };
    use gpui::{
        App, AppContext as _, Bounds, Context, Entity, Focusable as _, IntoElement, Keystroke,
        Modifiers, ParentElement as _, Render, Styled as _, TitlebarOptions, Window,
        WindowAppearance, WindowBounds, WindowOptions, canvas, div, px, rgb, size,
    };

    use crate::emoji;
    use crate::frames::{Meter, cpu_seconds};

    /// The app's JetBrains Mono Regular, by its path in the repository (dev-only): the crate
    /// ships only the other three faces.
    const REGULAR: &[u8] = include_bytes!("../../../app/assets/fonts/JetBrainsMono-Regular.ttf");

    #[derive(Debug, Clone, Copy)]
    struct Bench {
        seconds: u64,
        natural: bool,
    }

    #[derive(Debug)]
    struct Args {
        appearance: Option<Appearance>,
        panel: (f32, f32),
        cwd: PathBuf,
        bench: Option<Bench>,
        sends: Vec<(Duration, String)>,
        program: Vec<String>,
    }

    fn parse(args: impl IntoIterator<Item = String>) -> Result<Args, String> {
        let mut a = Args {
            appearance: None,
            panel: (1120.0, 660.0),
            cwd: std::env::current_dir().map_err(|e| e.to_string())?,
            bench: None,
            sends: Vec::new(),
            program: Vec::new(),
        };
        let mut it = args.into_iter();
        while let Some(arg) = it.next() {
            let mut value = || it.next().ok_or(format!("{arg} needs a value"));
            match arg.as_str() {
                "--appearance" => {
                    a.appearance = Some(match value()?.as_str() {
                        "light" => Appearance::Light,
                        "dark" => Appearance::Dark,
                        other => return Err(format!("--appearance {other}")),
                    });
                }
                "--panel" => {
                    let v = value()?;
                    let (w, h) = v.split_once('x').ok_or("--panel WxH")?;
                    let n = |s: &str| s.parse::<f32>().map_err(|e| format!("--panel: {e}"));
                    a.panel = (n(w)?, n(h)?);
                }
                "--cwd" => a.cwd = value()?.into(),
                "--bench" | "--bench-natural" => {
                    let seconds = value()?.parse().map_err(|e| format!("{arg}: {e}"))?;
                    a.bench = Some(Bench {
                        seconds,
                        natural: arg == "--bench-natural",
                    });
                }
                "--send-after" => {
                    let after: f64 = value()?.parse().map_err(|e| format!("{arg}: {e}"))?;
                    let text = value()?.replace("\\r", "\r");
                    a.sends.push((Duration::from_secs_f64(after), text));
                }
                "--fixture" => {
                    let file = value()?;
                    let script = "stty -echo; cat \"$1\"; exec sleep 86400";
                    a.program = ["/bin/sh", "-c", script, "sh", &file]
                        .map(str::to_owned)
                        .to_vec();
                }
                "--" => {
                    a.program = it.collect();
                    break;
                }
                other => return Err(format!("unknown argument {other}")),
            }
        }
        if a.program.is_empty() {
            return Err("name a program after --, or --fixture FILE".into());
        }
        Ok(a)
    }

    pub fn main() -> Result<(), String> {
        let args = parse(std::env::args().skip(1))?;
        let _ = tracing_subscriber::fmt()
            .with_writer(std::io::stderr)
            .with_max_level(tracing::Level::INFO)
            .try_init();
        gpui_platform::application().run(move |cx| {
            if let Err(e) = start(args, cx) {
                eprintln!("term: {e}");
                cx.quit();
            }
        });
        Ok(())
    }

    /// The page, `code-background` and `border-subtle`, as the frame's PNG has them.
    fn tokens(appearance: Appearance) -> (u32, u32, u32) {
        match appearance {
            Appearance::Dark => (0x19191b, 0x1f1f21, 0x262628),
            Appearance::Light => (0xffffff, 0xf7f7f9, 0xececee),
        }
    }

    fn style(appearance: Appearance) -> Style {
        Style {
            family: "JetBrains Mono".into(),
            emoji: Some(emoji::FAMILY.into()),
            size: px(12.0),
            line: px(20.0),
            palette: Palette::new(appearance),
        }
    }

    fn of(window: &Window) -> Appearance {
        match window.appearance() {
            WindowAppearance::Light | WindowAppearance::VibrantLight => Appearance::Light,
            _ => Appearance::Dark,
        }
    }

    fn start(args: Args, cx: &mut App) -> Result<(), String> {
        let mut faces: Vec<Cow<'static, [u8]>> = vec![Cow::Borrowed(REGULAR)];
        faces.extend(fonts().map(Cow::Borrowed));
        faces.push(Cow::Owned(
            emoji::prepare(emoji::NOTO_COLOR_EMOJI).into_owned(),
        ));
        cx.text_system()
            .add_fonts(faces)
            .map_err(|e| e.to_string())?;
        init(cx, keeps_cmd);
        // At quit (the window closing quits), the terminal's session is ended before the
        // process goes: what ignores SIGHUP still gets its SIGKILL.
        cx.on_app_quit(|_| {
            armageddon_term::end_all();
            async {}
        })
        .detach();
        let margin = 24.0;
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(
                    px(args.panel.0 + 2.0 * margin),
                    px(args.panel.1 + 2.0 * margin),
                ),
                cx,
            ))),
            titlebar: Some(TitlebarOptions {
                title: Some("Terminal".into()),
                ..Default::default()
            }),
            app_id: Some("dev.armageddon.term".into()),
            ..Default::default()
        };
        let opened = cx.open_window(options, move |window, cx| {
            cx.new(|cx| Frame::new(args, margin, window, cx))
        });
        cx.spawn(async move |cx| {
            if let Err(e) = opened.await {
                eprintln!("term: no window: {e:#}");
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
        cx.activate(true);
        Ok(())
    }

    struct Frame {
        terminal: Option<Entity<Terminal>>,
        pinned: Option<Appearance>,
        appearance: Appearance,
        panel: (f32, f32),
        margin: f32,
        bench: Option<(Bench, Meter, f64)>,
        started: Option<Instant>,
    }

    impl Frame {
        fn new(args: Args, margin: f32, window: &mut Window, cx: &mut Context<Self>) -> Self {
            let appearance = args.appearance.unwrap_or_else(|| of(window));
            let (program, rest) = args
                .program
                .split_first()
                .map(|(p, r)| (p.clone(), r.to_vec()))
                .unwrap_or_default();
            let spawn = Spawn {
                program: program.into(),
                args: rest.into_iter().map(OsString::from).collect(),
                cwd: args.cwd,
                env: Vec::new(),
            };
            let terminal = match Terminal::spawn(spawn, style(appearance), window, cx) {
                Ok(t) => Some(t),
                Err(e) => {
                    eprintln!("term: can't start the program: {e}");
                    cx.quit();
                    None
                }
            };
            if let Some(t) = &terminal {
                window.focus(&t.focus_handle(cx), cx);
                cx.subscribe(t, |_, _, e: &TerminalEvent, _| {
                    eprintln!("term: {e:?}");
                })
                .detach();
            }
            cx.observe_window_appearance(window, |f, window, cx| {
                if f.pinned.is_none() {
                    f.appearance = of(window);
                    if let Some(t) = f.terminal.clone() {
                        let s = style(f.appearance);
                        t.update(cx, |t, cx| t.set_style(s, window, cx));
                    }
                    cx.notify();
                }
            })
            .detach();
            for (after, text) in args.sends {
                cx.spawn_in(window, async move |_, cx| {
                    cx.background_executor().timer(after).await;
                    let _ = cx.update(|window, cx| {
                        for c in text.chars() {
                            window.dispatch_keystroke(keystroke(c), cx);
                        }
                    });
                })
                .detach();
            }
            if let Some(b) = args.bench {
                cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(Duration::from_secs(b.seconds))
                        .await;
                    let _ = this.update(cx, |f, cx| f.finish_bench(cx));
                })
                .detach();
            }
            Self {
                terminal,
                pinned: args.appearance,
                appearance,
                panel: args.panel,
                margin,
                bench: args.bench.map(|b| (b, Meter::default(), cpu_seconds())),
                started: None,
            }
        }

        fn finish_bench(&mut self, cx: &mut Context<Self>) {
            if let Some((b, meter, cpu0)) = self.bench.take() {
                let cpu = cpu_seconds() - cpu0;
                #[allow(clippy::cast_precision_loss)]
                let share = cpu / b.seconds as f64 * 100.0;
                let json = serde_json::json!({
                    "seconds": b.seconds,
                    "natural": b.natural,
                    "cpu_seconds": (cpu * 100.0).round() / 100.0,
                    "cpu_percent_of_one_core": (share * 10.0).round() / 10.0,
                    "frames": meter.report(30.0),
                    "panel": [self.panel.0, self.panel.1],
                });
                println!("{json}");
                cx.quit();
            }
        }
    }

    /// A key as the screen would send it: Enter for `\r`, else the character.
    fn keystroke(c: char) -> Keystroke {
        let (key, key_char) = match c {
            '\r' => ("enter".to_owned(), None),
            ' ' => ("space".to_owned(), Some(" ".to_owned())),
            c => (c.to_string(), Some(c.to_string())),
        };
        Keystroke {
            modifiers: Modifiers::default(),
            key,
            key_char,
        }
    }

    impl Render for Frame {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            self.started = Some(Instant::now());
            if self.bench.as_ref().is_some_and(|(b, ..)| !b.natural) {
                window.request_animation_frame();
            }
            let (page, code, border) = tokens(self.appearance);
            let entity = cx.entity();
            // The panel: radius 12, padding 16/20, `code-background`, and a 1 px inset
            // `border-subtle`. GPUI's border is inside the box and the padding inside it, so
            // the padding is a pixel less than the CSS's (whose border is an inset shadow).
            let mut panel = div()
                .w(px(self.panel.0))
                .h(px(self.panel.1))
                .rounded(px(12.0))
                .bg(rgb(code))
                .border_1()
                .border_color(rgb(border))
                .px(px(19.0))
                .py(px(15.0))
                .overflow_hidden();
            if let Some(t) = &self.terminal {
                panel = panel.child(t.clone());
            }
            div()
                .size_full()
                .bg(rgb(page))
                .p(px(self.margin))
                .child(panel)
                // Last, so it paints after the terminal: the frame's work ends here.
                .child(
                    canvas(
                        |_, _, _| {},
                        move |_, _, _, cx| {
                            entity.update(cx, |f, _| {
                                let now = Instant::now();
                                if let (Some((_, meter, _)), Some(s)) =
                                    (f.bench.as_mut(), f.started)
                                {
                                    meter.frame(now, now - s);
                                }
                            });
                        },
                    )
                    .size_0(),
                )
        }
    }
}
