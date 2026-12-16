//! One program in a terminal: alacritty_terminal's `Term`, its PTY, and its reader thread
//! (`EventLoop`), which parses the program's output into the `Term` off GPUI's threads.
//!
//! Queries the program makes (device attributes, the cursor's position, the colours, the text
//! area's size) are answered here, on the reader's side, so they never wait for a frame. What
//! the view needs (new content, the title, a clipboard write, the program's exit) goes to it
//! through a channel.

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;

use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::event_loop::{EventLoop, EventLoopSender, Msg};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::{Config, Term};
use alacritty_terminal::tty;
use alacritty_terminal::vte::ansi::Rgb;
use anyhow::{Context as _, Result};

use crate::theme::Palette;

/// The terminal's size: its cells, and each cell's size in pixels (for the PTY's winsize).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Size {
    pub cols: u16,
    pub rows: u16,
    pub cell_width: u16,
    pub cell_height: u16,
}

impl Size {
    pub fn window_size(self) -> WindowSize {
        WindowSize {
            num_lines: self.rows,
            num_cols: self.cols,
            cell_width: self.cell_width,
            cell_height: self.cell_height,
        }
    }
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.screen_lines()
    }
    fn screen_lines(&self) -> usize {
        usize::from(self.rows.max(1))
    }
    fn columns(&self) -> usize {
        usize::from(self.cols.max(2))
    }
}

/// What the reader's side needs to answer queries.
struct Shared {
    palette: Palette,
    size: Size,
}

/// Takes the `Term`'s events on the reader's thread.
#[derive(Clone)]
pub struct Listener {
    to_view: flume::Sender<Event>,
    to_pty: Arc<OnceLock<EventLoopSender>>,
    shared: Arc<Mutex<Shared>>,
}

impl Listener {
    fn reply(&self, text: String) {
        if let Some(tx) = self.to_pty.get() {
            let _ = tx.send(Msg::Input(Cow::Owned(text.into_bytes())));
        }
    }
}

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        match event {
            Event::PtyWrite(text) => self.reply(text),
            Event::ColorRequest(index, format) => {
                let rgb = self
                    .shared
                    .lock()
                    .map(|s| color_for(&s.palette, index))
                    .unwrap_or(Rgb { r: 0, g: 0, b: 0 });
                self.reply(format(rgb));
            }
            Event::TextAreaSizeRequest(format) => {
                let size = self.shared.lock().map(|s| s.size.window_size());
                if let Ok(size) = size {
                    self.reply(format(size));
                }
            }
            // Reading the clipboard for the program (OSC 52 read) is refused: it would hand
            // the person's clipboard to whatever runs in the terminal.
            Event::ClipboardLoad(..) => {}
            other => {
                let _ = self.to_view.send(other);
            }
        }
    }
}

/// The colour OSC 4, 10, 11 and 12 ask for.
fn color_for(p: &Palette, index: usize) -> Rgb {
    match index {
        256 => p.foreground,
        257 => p.background,
        258 => p.cursor,
        i => u8::try_from(i).map_or(p.foreground, |i| p.indexed(i)),
    }
}

pub struct Session {
    pub term: Arc<FairMutex<Term<Listener>>>,
    /// The view's side of the events.
    pub events: flume::Receiver<Event>,
    to_pty: EventLoopSender,
    shared: Arc<Mutex<Shared>>,
    size: Size,
    reader: Option<JoinHandle<()>>,
}

impl Session {
    /// Starts `program` on a new PTY with exactly `env` (through `env -i`: alacritty's PTY
    /// passes its own process's environment on, and adds to it), in `cwd`.
    pub fn spawn(
        program: &str,
        args: &[String],
        env: &[(String, String)],
        cwd: Option<&Path>,
        size: Size,
        palette: Palette,
    ) -> Result<Self> {
        let (to_view, events) = flume::unbounded();
        let to_pty = Arc::new(OnceLock::new());
        let shared = Arc::new(Mutex::new(Shared { palette, size }));
        let listener = Listener {
            to_view,
            to_pty: to_pty.clone(),
            shared: shared.clone(),
        };
        let config = Config {
            kitty_keyboard: true,
            ..Config::default()
        };
        let term = Arc::new(FairMutex::new(Term::new(config, &size, listener.clone())));
        let mut argv: Vec<String> = vec!["-i".into()];
        argv.extend(env.iter().map(|(k, v)| format!("{k}={v}")));
        argv.push(program.to_owned());
        argv.extend(args.iter().cloned());
        let options = tty::Options {
            shell: Some(tty::Shell::new("/usr/bin/env".into(), argv)),
            working_directory: cwd.map(Path::to_path_buf),
            drain_on_exit: true,
            env: HashMap::new(),
        };
        let pty = tty::new(&options, size.window_size(), 0).context("can't open a PTY")?;
        let event_loop = EventLoop::new(term.clone(), listener, pty, true, false)
            .context("can't start the reader")?;
        let sender = event_loop.channel();
        let _ = to_pty.set(sender.clone());
        let handle = event_loop.spawn();
        let reader = std::thread::Builder::new()
            .name("s2-term-join".into())
            .spawn(move || {
                let _ = handle.join();
            })
            .context("can't start the join thread")?;
        Ok(Self {
            term,
            events,
            to_pty: sender,
            shared,
            size,
            reader: Some(reader),
        })
    }

    pub fn write(&self, bytes: Vec<u8>) {
        if !bytes.is_empty() {
            let _ = self.to_pty.send(Msg::Input(Cow::Owned(bytes)));
        }
    }

    pub fn size(&self) -> Size {
        self.size
    }

    /// The grid reflows, then the PTY's winsize changes, which sends the program SIGWINCH.
    pub fn resize(&mut self, size: Size) {
        if size == self.size {
            return;
        }
        self.size = size;
        if let Ok(mut s) = self.shared.lock() {
            s.size = size;
        }
        self.term.lock().resize(size);
        let _ = self.to_pty.send(Msg::Resize(size.window_size()));
    }

    pub fn set_palette(&self, palette: Palette) {
        if let Ok(mut s) = self.shared.lock() {
            s.palette = palette;
        }
    }

    /// Scrolls the view through the scrollback, by lines (up is positive).
    pub fn scroll(&self, lines: i32) {
        self.term.lock().scroll_display(Scroll::Delta(lines));
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // The reader stops; dropping its PTY sends the program SIGHUP and reaps it.
        let _ = self.to_pty.send(Msg::Shutdown);
        if let Some(r) = self.reader.take() {
            let _ = r.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Mode;

    #[test]
    fn colour_queries_get_our_palette() {
        let p = Palette::of(Mode::Dark);
        assert_eq!(color_for(&p, 257), p.background);
        assert_eq!(color_for(&p, 256), p.foreground);
        assert_eq!(color_for(&p, 1), p.ansi[1]);
        assert_eq!(color_for(&p, 196), p.indexed(196));
    }
}
