//! Spike S1: the UI stack (GPUI 0.3.0, gpui-component 1.0.0) with our theme,
//! fonts and icons; and the GUI half of S4: pushes read on a thread, drained by
//! a GPUI task, with frame times measured.
//!
//! ```text
//! s1-ui [--show inbox|settings|dialog]
//!       [--bench RATE --seconds N [--scroll] [--refresh-hz HZ]]
//! S1_APPEARANCE=light|dark   pin the mode (screenshots only)
//! S1_CONTROLS=always         draw the Linux window controls under server-side
//!                            decorations too (screenshots only)
//! ```

mod assets;
mod dialog;
mod feed;
mod fixture;
mod frames;
mod settings;
mod shell;
mod theme;

use anyhow::{Context as _, Result, bail};
use gpui::{
    App, AppContext as _, Bounds, TitlebarOptions, WindowBounds, WindowDecorations, WindowOptions,
    point, px, size,
};
use gpui_component::Root;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Show {
    Inbox,
    Settings,
    Dialog,
}

#[derive(Debug, Clone, Copy)]
pub struct Bench {
    pub rate: u32,
    pub seconds: u64,
    pub scroll: bool,
    pub refresh_hz: f64,
}

#[derive(Debug)]
struct Args {
    show: Show,
    bench: Option<Bench>,
}

fn parse_args(args: impl IntoIterator<Item = String>) -> Result<Args> {
    let mut show = Show::Inbox;
    let mut rate = None;
    let mut seconds = 30;
    let mut scroll = false;
    let mut refresh_hz = 60.0;
    let mut it = args.into_iter();
    while let Some(arg) = it.next() {
        let mut value = || it.next().with_context(|| format!("{arg} needs a value"));
        match arg.as_str() {
            "--show" => {
                show = match value()?.as_str() {
                    "inbox" => Show::Inbox,
                    "settings" => Show::Settings,
                    "dialog" => Show::Dialog,
                    other => bail!("--show {other}: inbox, settings or dialog"),
                }
            }
            "--bench" => rate = Some(value()?.parse().context("--bench RATE")?),
            "--seconds" => seconds = value()?.parse().context("--seconds N")?,
            "--refresh-hz" => refresh_hz = value()?.parse().context("--refresh-hz HZ")?,
            "--scroll" => scroll = true,
            other => bail!("unknown argument {other}"),
        }
    }
    let bench = rate.map(|rate| Bench {
        rate,
        seconds,
        scroll,
        refresh_hz,
    });
    Ok(Args { show, bench })
}

fn main() -> Result<()> {
    let args = parse_args(std::env::args().skip(1))?;
    gpui_platform::application()
        .with_assets(assets::Assets)
        .run(move |cx| {
            if let Err(e) = start(args, cx) {
                eprintln!("s1: {e:#}");
                cx.quit();
            }
        });
    Ok(())
}

fn start(args: Args, cx: &mut App) -> Result<()> {
    gpui_component::init(cx);
    assets::load_fonts(cx)?;
    theme::init(cx)?;

    let Args { show, bench } = args;
    let opened = cx.open_window(window_options(cx), move |window, cx| {
        theme::follow_system(window, cx);
        report_platform(window);
        let view = cx.new(|cx| shell::Shell::new(show, bench, window, cx));
        cx.new(|cx| Root::new(view, window, cx))
    });
    cx.spawn(async move |cx| {
        if let Err(e) = opened.await {
            eprintln!("s1: no window: {e:#}");
            cx.update(|cx| cx.quit());
        }
    })
    .detach();
    cx.activate(true);
    Ok(())
}

fn window_options(cx: &App) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(1440.), px(900.)),
            cx,
        ))),
        window_min_size: Some(size(px(1024.), px(680.))),
        // macOS: no title strip; the traffic lights sit in the sidebar's top
        // 52 px, centred on it (unverified: no Mac here).
        titlebar: Some(TitlebarOptions {
            title: Some("Armageddon".into()),
            appears_transparent: true,
            traffic_light_position: Some(point(px(20.), px(20.))),
        }),
        // We move the window ourselves (`start_window_move`) from empty bar
        // space, so AppKit must not treat the top as its own drag region.
        app_owns_titlebar_drag: true,
        // Linux: we draw the frame and the window controls (frame inbox-linux).
        window_decorations: Some(WindowDecorations::Client),
        app_id: Some("dev.armageddon.S1".into()),
        ..Default::default()
    }
}

/// Spike only: what the platform gave us, for the S1 answer.
fn report_platform(window: &gpui::Window) {
    eprintln!(
        "s1: WAYLAND_DISPLAY={:?} DISPLAY={:?} decorations={:?} appearance={:?} scale={}",
        std::env::var("WAYLAND_DISPLAY").ok(),
        std::env::var("DISPLAY").ok(),
        window.window_decorations(),
        window.appearance(),
        window.scale_factor(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Args> {
        parse_args(args.iter().map(|s| s.to_string()))
    }

    #[test]
    fn arguments() {
        assert_eq!(parse(&[]).unwrap().show, Show::Inbox);
        assert_eq!(parse(&["--show", "dialog"]).unwrap().show, Show::Dialog);
        let bench = parse(&["--bench", "1000", "--seconds", "5", "--scroll"])
            .unwrap()
            .bench
            .unwrap();
        assert_eq!((bench.rate, bench.seconds, bench.scroll), (1000, 5, true));
        assert!(parse(&["--show", "board"]).is_err());
        assert!(parse(&["--bench"]).is_err());
        assert!(parse(&["--wat"]).is_err());
    }
}
