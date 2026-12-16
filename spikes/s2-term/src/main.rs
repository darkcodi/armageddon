//! Spike S2: a full-screen TUI in our own GPUI element, through alacritty_terminal.
//!
//! ```text
//! s2-term [--cwd DIR] [--bench|--bench-natural SECONDS] [--send-after SECONDS TEXT]… [--palette] -- PROGRAM ARGS…
//! S2_APPEARANCE=light|dark   pin the mode (screenshots); otherwise it follows the system
//! ```
//!
//! The program gets only PATH, HOME, USER, LANG, the LC_ variables, TMPDIR,
//! CLAUDE_CONFIG_DIR and the display's variables from our environment, with TERM=xterm-256color and COLORTERM=truecolor:
//! nothing of the run that started us (CLAUDE*, OLO_ARMADA_*, ARMAGEDDON_*, ANTHROPIC_*).

mod view;

use std::borrow::Cow;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use gpui::{App, AppContext as _, Bounds, TitlebarOptions, WindowBounds, WindowOptions, px, size};

use s2_term::term::{Session, Size};
use s2_term::theme::{self, Mode, Palette};
use view::{Bench, SendAfter, TerminalView};

const FONTS: &[&[u8]] = &[include_bytes!(
    "../../../crates/app/assets/fonts/JetBrainsMono-Regular.ttf"
)];

#[derive(Debug, Default)]
struct Args {
    cwd: Option<PathBuf>,
    bench: Option<Bench>,
    sends: Vec<SendAfter>,
    palette: bool,
    program: Vec<String>,
}

fn parse_args(args: impl IntoIterator<Item = String>) -> Result<Args> {
    let mut a = Args::default();
    let mut it = args.into_iter();
    while let Some(arg) = it.next() {
        let mut value = || it.next().with_context(|| format!("{arg} needs a value"));
        match arg.as_str() {
            "--cwd" => a.cwd = Some(value()?.into()),
            "--bench" | "--bench-natural" => {
                a.bench = Some(Bench {
                    seconds: value()?.parse().context("--bench SECONDS")?,
                    natural: arg == "--bench-natural",
                })
            }
            "--send-after" => {
                let after: f64 = value()?.parse().context("--send-after SECONDS TEXT")?;
                let text = value()?.replace("\\r", "\r");
                a.sends.push(SendAfter {
                    after: Duration::from_secs_f64(after),
                    text,
                });
            }
            "--palette" => a.palette = true,
            "--" => {
                a.program = it.collect();
                break;
            }
            other => bail!("unknown argument {other}"),
        }
    }
    Ok(a)
}

/// What the program may have of our environment.
fn child_env(ours: impl IntoIterator<Item = (String, String)>) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = ours
        .into_iter()
        .filter(|(k, _)| {
            matches!(
                k.as_str(),
                "PATH"
                    | "HOME"
                    | "USER"
                    | "LANG"
                    | "TMPDIR"
                    | "CLAUDE_CONFIG_DIR"
                    | "WAYLAND_DISPLAY"
                    | "DISPLAY"
                    | "XDG_RUNTIME_DIR"
            ) || k.starts_with("LC_")
        })
        .collect();
    env.push(("TERM".into(), "xterm-256color".into()));
    env.push(("COLORTERM".into(), "truecolor".into()));
    env.sort();
    env
}

fn main() -> Result<()> {
    let args = parse_args(std::env::args().skip(1))?;
    if args.palette {
        print!("{}", theme::table());
        return Ok(());
    }
    if args.program.is_empty() {
        bail!("name a program after --");
    }
    gpui_platform::application().run(move |cx| {
        if let Err(e) = start(args, cx) {
            eprintln!("s2: {e:#}");
            cx.quit();
        }
    });
    Ok(())
}

fn start(args: Args, cx: &mut App) -> Result<()> {
    cx.text_system()
        .add_fonts(FONTS.iter().map(|f| Cow::Borrowed(*f)).collect())?;
    let pinned = match std::env::var("S2_APPEARANCE").ok().as_deref() {
        Some("light") => Some(Mode::Light),
        Some("dark") => Some(Mode::Dark),
        _ => None,
    };
    let env = child_env(std::env::vars());
    let Args {
        cwd,
        bench,
        sends,
        program,
        ..
    } = args;
    let (first, rest) = program.split_first().context("no program")?;
    let session = Session::spawn(
        first,
        rest,
        &env,
        cwd.as_deref(),
        Size {
            cols: 120,
            rows: 36,
            cell_width: 7,
            cell_height: 20,
        },
        Palette::of(pinned.unwrap_or(Mode::Dark)),
    )?;
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(1100.), px(760.)),
            cx,
        ))),
        titlebar: Some(TitlebarOptions {
            title: Some("S2".into()),
            ..Default::default()
        }),
        app_id: Some("dev.armageddon.S2".into()),
        ..Default::default()
    };
    let opened = cx.open_window(options, move |window, cx| {
        cx.new(|cx| TerminalView::new(session, pinned, bench, sends, window, cx))
    });
    cx.spawn(async move |cx| {
        if let Err(e) = opened.await {
            eprintln!("s2: no window: {e:#}");
            cx.update(|cx| cx.quit());
        }
    })
    .detach();
    cx.activate(true);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Args> {
        parse_args(args.iter().map(|s| s.to_string()))
    }

    #[test]
    fn arguments() {
        let a = parse(&["--bench", "30", "--", "claude", "--resume", "x"]).unwrap();
        assert_eq!(a.bench.unwrap().seconds, 30);
        assert_eq!(a.program, ["claude", "--resume", "x"]);
        let a = parse(&[
            "--send-after",
            "2.5",
            "hi",
            "--send-after",
            "3",
            "\\r",
            "--",
            "sh",
        ])
        .unwrap();
        assert_eq!(a.sends.len(), 2);
        assert_eq!(a.sends[1].text, "\r");
        let s = &a.sends[0];
        assert_eq!(
            (s.after, s.text.as_str()),
            (Duration::from_millis(2500), "hi")
        );
        assert!(parse(&["--wat"]).is_err());
        assert!(parse(&["--bench"]).is_err());
    }

    #[test]
    fn the_program_gets_none_of_our_runs_variables() {
        let ours = [
            ("PATH", "/bin"),
            ("HOME", "/h"),
            ("LC_ALL", "C.UTF-8"),
            ("CLAUDE_CONFIG_DIR", "/c"),
            ("CLAUDECODE", "1"),
            ("CLAUDE_CODE_ENTRYPOINT", "cli"),
            ("OLO_ARMADA_TREE", "t"),
            ("ARMAGEDDON_DATA", "d"),
            ("ANTHROPIC_API_KEY", "k"),
            ("TERM", "dumb"),
            ("WAYLAND_DISPLAY", "wayland-1"),
        ]
        .map(|(k, v)| (k.to_owned(), v.to_owned()));
        let keys: Vec<String> = child_env(ours).into_iter().map(|(k, _)| k).collect();
        assert_eq!(
            keys,
            [
                "CLAUDE_CONFIG_DIR",
                "COLORTERM",
                "HOME",
                "LC_ALL",
                "PATH",
                "TERM",
                "WAYLAND_DISPLAY"
            ]
        );
    }
}
