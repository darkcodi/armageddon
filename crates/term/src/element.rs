//! The terminal as a GPUI entity: the grid painted from `Term` each frame, the cursor, the
//! selection, box drawing as shapes, and keys, mouse and paste turned into the program's bytes.

use std::io;
use std::time::{Duration, Instant};

use alacritty_terminal::event::Event;
use alacritty_terminal::grid::{Dimensions as _, Scroll};
use alacritty_terminal::index::{Column, Point as GridPoint, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{TermMode, point_to_viewport, viewport_to_point};
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor, Rgb};
use gpui::{
    App, AppContext as _, Bounds, ClipboardItem, Context, Entity, EventEmitter, FocusHandle,
    Focusable, Font, FontStyle, FontWeight, Hsla, InteractiveElement as _, IntoElement,
    KeyDownEvent, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    ParentElement as _, PathBuilder, Pixels, Render, Rgba, ScrollDelta, ScrollEvent, ShapedLine,
    SharedString, StrikethroughStyle, Styled as _, TextRun, UnderlineStyle, Window, canvas, div,
    fill, font, outline, point, px, size,
};

use crate::Spawn;
use crate::boxes::{self, Shape};
use crate::input::{self, Button, Mods, MouseAction};
use crate::keys::{self, KEY_CONTEXT};
use crate::palette::Palette;
use crate::pty::{self, Session, Size};

const BLINK: Duration = Duration::from_millis(530);

/// How the terminal draws its text.
#[derive(Debug, Clone, PartialEq)]
pub struct Style {
    /// The monospace family, its four faces registered ([`crate::fonts`] has three of them).
    pub family: SharedString,
    /// A family for what the monospace one lacks: emoji.
    pub emoji: Option<SharedString>,
    pub size: Pixels,
    /// The line's height, which is a cell's.
    pub line: Pixels,
    pub palette: Palette,
}

/// Where a program's copy (OSC 52) and the terminal's own Copy go.
pub trait Clipboard: 'static {
    fn write(&mut self, text: String, cx: &mut App);
}

/// GPUI's clipboard: the system's.
struct System;

impl Clipboard for System {
    fn write(&mut self, text: String, cx: &mut App) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalEvent {
    Bell,
    /// The program has ended: its exit code, or `None` when a signal ended it or no status
    /// came. Always sent, once.
    Exited(Option<i32>),
}

pub struct Terminal {
    session: Session,
    focus: FocusHandle,
    style: Style,
    cell: gpui::Size<Pixels>,
    /// The grid's top left in the window, from the last layout.
    origin: gpui::Point<Pixels>,
    blink_on: bool,
    blink_epoch: usize,
    /// Wheel motion not yet a whole line.
    scroll_rest: f32,
    selecting: bool,
    /// The last mouse cell reported, so motion reports only on a new cell.
    last_cell: Option<(usize, usize)>,
    code: Option<i32>,
    exited: bool,
    /// An IME's or a dead key's text not yet committed, drawn at the cursor.
    marked: Option<String>,
    clipboard: Box<dyn Clipboard>,
    /// When the person last pressed a key or clicked in the terminal: a program's clipboard
    /// write is honoured only within [`COPY_AFTER_INPUT`] of it.
    last_input: Option<Instant>,
}

/// How long after the person's own key or click a program may write the clipboard (OSC 52):
/// long enough for `/copy` typed and entered, too short for a write out of the blue, which
/// would change what the person pastes next.
pub(crate) const COPY_AFTER_INPUT: Duration = Duration::from_secs(1);

/// Maximum UTF-8 byte size a program may write to the clipboard via OSC 52.
pub(crate) const MAX_OSC52_BYTES: usize = 1024 * 1024;

impl EventEmitter<TerminalEvent> for Terminal {}

impl Focusable for Terminal {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

fn rgba(c: Rgb, alpha: f32) -> Rgba {
    Rgba {
        r: f32::from(c.r) / 255.0,
        g: f32::from(c.g) / 255.0,
        b: f32::from(c.b) / 255.0,
        a: alpha,
    }
}

fn hsla(c: Rgb) -> Hsla {
    rgba(c, 1.0).into()
}

/// The style's family, ligatures off (a terminal shows what the program wrote: `!=` is two
/// characters), falling back to the emoji family.
fn mono(style: &Style) -> Font {
    let mut f = font(style.family.clone());
    f.features = gpui::FontFeatures::disable_ligatures();
    if let Some(emoji) = &style.emoji {
        f.fallbacks = Some(gpui::FontFallbacks::from_fonts(vec![emoji.to_string()]));
    }
    f
}

fn mods(m: Modifiers) -> Mods {
    Mods {
        shift: m.shift,
        alt: m.alt,
        ctrl: m.control,
        sup: m.platform,
    }
}

fn button(b: MouseButton) -> Option<Button> {
    match b {
        MouseButton::Left => Some(Button::Left),
        MouseButton::Middle => Some(Button::Middle),
        MouseButton::Right => Some(Button::Right),
        _ => None,
    }
}

/// A count of cells or pixels as the PTY's `u16`, at least `min`.
fn cells(v: f32, min: u16) -> u16 {
    let v = v.floor();
    if v >= f32::from(u16::MAX) {
        u16::MAX
    } else if v >= f32::from(min) {
        // In range: checked above.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let n = v as u16;
        n
    } else {
        min
    }
}

/// A count as `f32`, for pixel arithmetic (a grid is far below `f32`'s exact range).
#[allow(clippy::cast_precision_loss)]
fn f(n: usize) -> f32 {
    n as f32
}

impl Terminal {
    /// Starts `spawn` in a terminal drawn in `style`. The program gets the kept part of the
    /// app's environment and the caller's own variables ([`crate::child_env`]). The grid is
    /// 80 by 24 until the first frame sizes it to its bounds.
    pub fn spawn(
        spawn: Spawn,
        style: Style,
        window: &mut Window,
        cx: &mut App,
    ) -> io::Result<Entity<Self>> {
        let size = Self::initial_size(&style, window);
        let session = pty::start(&spawn, std::env::vars_os(), size, style.palette)?;
        Ok(cx.new(|cx| Self::new(session, style, window, cx)))
    }

    /// Start the daemon's exact handover. Report [`crate::LiveProcess::pid`]
    /// immediately. On error hand back immediately, otherwise close the view
    /// as needed and hand back after [`crate::LiveProcess::wait`] succeeds.
    pub fn spawn_live(
        handover: &armageddon_proto::local_api::agents::live::LiveHandover,
        style: Style,
        window: &mut Window,
        cx: &mut App,
    ) -> io::Result<(Entity<Self>, crate::LiveProcess)> {
        let size = Self::initial_size(&style, window);
        let (session, process) = pty::live::start(handover, size, style.palette)?;
        Ok((cx.new(|cx| Self::new(session, style, window, cx)), process))
    }

    fn initial_size(style: &Style, window: &Window) -> Size {
        let cell = cell_size(style, window);
        Size {
            cols: 80,
            rows: 24,
            cell_width: cells(f32::from(cell.width).round(), 1),
            cell_height: cells(f32::from(cell.height).round(), 1),
        }
    }

    fn new(session: Session, style: Style, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        // The reader's events, drained on GPUI's side: new content, the bell, the exit.
        let events = session.events.clone();
        cx.spawn_in(window, async move |this, cx| {
            while let Ok(first) = events.recv_async().await {
                let batch: Vec<Event> = std::iter::once(first).chain(events.try_iter()).collect();
                let alive = this.update_in(cx, |t, _window, cx| {
                    for e in batch {
                        t.on_event(e, cx);
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
        // The window's focus: the cursor goes hollow, and the program hears of it (1004).
        cx.observe_window_activation(window, |t, window, cx| {
            let mode = *t.session.term.lock().mode();
            if let Some(bytes) = input::focus(window.is_window_active(), mode) {
                t.session.write(bytes.to_vec());
            }
            cx.notify();
        })
        .detach();
        let mut terminal = Self {
            session,
            focus,
            cell: cell_size(&style, window),
            style,
            origin: point(px(0.0), px(0.0)),
            blink_on: true,
            blink_epoch: 0,
            scroll_rest: 0.0,
            selecting: false,
            last_cell: None,
            code: None,
            exited: false,
            marked: None,
            clipboard: Box::new(System),
            last_input: None,
        };
        terminal.restart_blink(cx);
        terminal
    }

    /// A terminal with no program: what it writes comes out of the returned channel.
    #[cfg(test)]
    pub(crate) fn detached(
        style: Style,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Self, flume::Receiver<Vec<u8>>) {
        let cell = cell_size(&style, window);
        let size = Size {
            cols: 80,
            rows: 24,
            cell_width: cells(f32::from(cell.width).round(), 1),
            cell_height: cells(f32::from(cell.height).round(), 1),
        };
        let (session, written) = Session::detached(size, style.palette, pty::config());
        (Self::new(session, style, window, cx), written)
    }

    /// Parses `bytes` as if the program had written them.
    #[cfg(test)]
    pub(crate) fn feed(&self, bytes: &[u8]) {
        self.session.feed(bytes);
    }

    /// The text a frame in `bounds` paints, a string a row, top to bottom.
    #[cfg(test)]
    pub(crate) fn painted_text(
        &mut self,
        bounds: Bounds<Pixels>,
        window: &mut Window,
    ) -> Vec<String> {
        let mut rows: std::collections::BTreeMap<i64, Vec<(i64, String)>> = Default::default();
        for (at, line) in self.frame(bounds, window).texts {
            #[allow(clippy::cast_possible_truncation)]
            let (x, y) = (
                f32::from(at.x).round() as i64,
                f32::from(at.y).round() as i64,
            );
            rows.entry(y).or_default().push((x, line.text.to_string()));
        }
        rows.into_values()
            .map(|mut runs| {
                runs.sort();
                runs.into_iter()
                    .map(|(_, t)| t)
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn select(&self, selection: Selection) {
        self.session.term.lock().selection = Some(selection);
    }

    /// The program's pid, which leads its own process group: `None` once the program has
    /// exited (by [`TerminalEvent::Exited`]) or been closed, since its id may then be reused.
    pub fn pid(&self) -> Option<u32> {
        self.session.pid()
    }

    /// A new font, size or palette (the window's appearance changed). Colours the program set
    /// (OSC 4, 10, 11, 12) stay over the palette.
    pub fn set_style(&mut self, style: Style, window: &mut Window, cx: &mut Context<Self>) {
        self.cell = cell_size(&style, window);
        self.session.set_palette(style.palette);
        self.style = style;
        cx.notify();
    }

    /// Where a program's copy (OSC 52) and Copy go; the system's clipboard until this.
    pub fn set_clipboard(&mut self, clipboard: impl Clipboard) {
        self.clipboard = Box::new(clipboard);
    }

    /// Ends the program's session: SIGHUP (live: SIGTERM) to each group, and SIGKILL after two
    /// seconds to each still there. A process that called `setsid` itself has left the session
    /// and is left alone. Returns at once; [`TerminalEvent::Exited`] follows. Dropping the
    /// terminal does the same. Once the program has exited it does nothing: the terminal has
    /// already ended what was left of the session.
    pub fn close(&mut self, _cx: &mut Context<Self>) {
        self.session.close();
    }

    fn on_event(&mut self, e: Event, cx: &mut Context<Self>) {
        match e {
            Event::Wakeup | Event::MouseCursorDirty => cx.notify(),
            // OSC 52 store: the program copies (Claude Code's /copy does), honoured only just
            // after the person's own input and within `MAX_OSC52_BYTES`. Only its size is logged.
            Event::ClipboardStore(_, text) => {
                if text.len() > MAX_OSC52_BYTES {
                    tracing::debug!(
                        bytes = text.len(),
                        limit = MAX_OSC52_BYTES,
                        "refused a clipboard write (OSC 52): exceeds maximum byte limit"
                    );
                } else if self
                    .last_input
                    .is_some_and(|at| at.elapsed() <= COPY_AFTER_INPUT)
                {
                    tracing::debug!(bytes = text.len(), "the program copied (OSC 52)");
                    self.clipboard.write(text, cx);
                } else {
                    tracing::debug!(
                        bytes = text.len(),
                        "refused a clipboard write (OSC 52): no key or click just before"
                    );
                }
            }
            Event::CursorBlinkingChange => self.restart_blink(cx),
            Event::Bell => cx.emit(TerminalEvent::Bell),
            Event::ChildExit(status) => {
                tracing::info!(code = ?status.code(), "terminal's program exited");
                self.code = status.code();
            }
            Event::Exit if !self.exited => {
                self.exited = true;
                cx.emit(TerminalEvent::Exited(self.code));
                cx.notify();
            }
            _ => {}
        }
    }

    fn restart_blink(&mut self, cx: &mut Context<Self>) {
        self.blink_epoch += 1;
        self.blink_on = true;
        let epoch = self.blink_epoch;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(BLINK).await;
                let go_on = this.update(cx, |t, cx| {
                    if t.blink_epoch != epoch {
                        return false;
                    }
                    if t.session.term.lock().cursor_style().blinking {
                        t.blink_on = !t.blink_on;
                        cx.notify();
                    } else {
                        t.blink_on = true;
                    }
                    true
                });
                if !matches!(go_on, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    /// The grid that fits `bounds`; the session follows it.
    fn layout(&mut self, bounds: Bounds<Pixels>) {
        self.origin = bounds.origin;
        let new = Size {
            cols: cells(bounds.size.width / self.cell.width, 2),
            rows: cells(bounds.size.height / self.cell.height, 1),
            cell_width: cells(f32::from(self.cell.width).round(), 1),
            cell_height: cells(f32::from(self.cell.height).round(), 1),
        };
        if new != self.session.size() {
            self.session.resize(new);
        }
    }

    /// The cell under a window position, clamped to the grid, and which half of it.
    fn cell_at(&self, pos: gpui::Point<Pixels>) -> (usize, usize, Side) {
        let size = self.session.size();
        let x = (pos.x - self.origin.x) / self.cell.width;
        let y = (pos.y - self.origin.y) / self.cell.height;
        let col = usize::from(cells(x, 0).min(size.cols.saturating_sub(1)));
        let line = usize::from(cells(y, 0).min(size.rows.saturating_sub(1)));
        let side = if x - x.floor() < 0.5 {
            Side::Left
        } else {
            Side::Right
        };
        (col, line, side)
    }

    fn grid_point(&self, col: usize, line: usize) -> GridPoint {
        let offset = self.session.term.lock().grid().display_offset();
        viewport_to_point(offset, GridPoint::new(line, Column(col)))
    }

    fn report_mouse(
        &mut self,
        button: Button,
        action: MouseAction,
        pos: gpui::Point<Pixels>,
        m: Modifiers,
    ) -> bool {
        let mode = *self.session.term.lock().mode();
        // Shift keeps the mouse for selection, as in xterm.
        if m.shift || !input::wants_mouse(action, button, mode) {
            return false;
        }
        let (col, line, _) = self.cell_at(pos);
        if action == MouseAction::Motion && self.last_cell == Some((col, line)) {
            return true;
        }
        self.last_cell = Some((col, line));
        if let Some(bytes) = input::mouse(button, action, col, line, mods(m), mode) {
            self.session.write(bytes);
        }
        true
    }

    /// The person pressed a key or clicked in the terminal.
    fn input(&mut self) {
        self.last_input = Some(Instant::now());
    }

    /// When the person last gave input, as a test sets it.
    #[cfg(test)]
    pub(crate) fn set_last_input(&mut self, at: Option<Instant>) {
        self.last_input = at;
    }

    fn copy(&mut self, _: &keys::Copy, _window: &mut Window, cx: &mut Context<Self>) {
        self.input();
        let text = self.session.term.lock().selection_to_string();
        if let Some(text) = text {
            self.clipboard.write(text, cx);
        }
    }

    fn paste_action(&mut self, _: &keys::Paste, _window: &mut Window, cx: &mut Context<Self>) {
        self.input();
        if let Some(text) = cx.read_from_clipboard().and_then(|i| i.text()) {
            self.paste(&text);
        }
    }

    fn paste(&mut self, text: &str) {
        let mode = *self.session.term.lock().mode();
        self.to_bottom();
        self.session.write(input::paste(text, mode));
    }

    /// What's typed shows the live screen, without the selection.
    fn to_bottom(&self) {
        let mut t = self.session.term.lock();
        t.scroll_display(Scroll::Bottom);
        t.selection = None;
    }

    fn key_down(&mut self, e: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        self.input();
        let k = &e.keystroke;
        let m = k.modifiers;
        if m.shift && !m.control && !m.alt && !m.platform {
            let page = i32::from(self.session.size().rows.max(2)) - 1;
            let lines = match k.key.as_str() {
                "pageup" => Some(page),
                "pagedown" => Some(-page),
                _ => None,
            };
            if let Some(lines) = lines {
                self.session.scroll(lines);
                cx.stop_propagation();
                return cx.notify();
            }
        }
        let mode = *self.session.term.lock().mode();
        if let Some(bytes) = input::key(&k.key, k.key_char.as_deref(), mods(m), mode) {
            self.to_bottom();
            self.session.write(bytes);
            self.restart_blink(cx);
        }
        cx.stop_propagation();
    }

    fn mouse_down(&mut self, e: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.input();
        window.focus(&self.focus, cx);
        let Some(button) = button(e.button) else {
            return;
        };
        if self.report_mouse(button, MouseAction::Press, e.position, e.modifiers) {
            return;
        }
        match button {
            Button::Left => {
                let (col, line, side) = self.cell_at(e.position);
                let ty = match e.click_count {
                    2 => SelectionType::Semantic,
                    3 => SelectionType::Lines,
                    _ => SelectionType::Simple,
                };
                let p = self.grid_point(col, line);
                self.session.term.lock().selection = Some(Selection::new(ty, p, side));
                self.selecting = true;
                cx.notify();
            }
            // Linux's primary selection, as every terminal there pastes it.
            #[cfg(target_os = "linux")]
            Button::Middle => {
                if let Some(text) = cx.read_from_primary().and_then(|i| i.text()) {
                    self.paste(&text);
                }
            }
            _ => {}
        }
    }

    fn mouse_move(&mut self, e: &MouseMoveEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let button = e.pressed_button.and_then(button).unwrap_or(Button::None);
        if self.report_mouse(button, MouseAction::Motion, e.position, e.modifiers) {
            return;
        }
        if self.selecting && button == Button::Left {
            let (col, line, side) = self.cell_at(e.position);
            let p = self.grid_point(col, line);
            if let Some(s) = self.session.term.lock().selection.as_mut() {
                s.update(p, side);
            }
            cx.notify();
        }
    }

    fn mouse_up(&mut self, e: &MouseUpEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(button) = button(e.button) else {
            return;
        };
        if self.report_mouse(button, MouseAction::Release, e.position, e.modifiers) {
            return;
        }
        if button == Button::Left && self.selecting {
            self.selecting = false;
            let text = {
                let mut t = self.session.term.lock();
                if t.selection.as_ref().is_some_and(Selection::is_empty) {
                    t.selection = None;
                }
                t.selection_to_string()
            };
            #[cfg(target_os = "linux")]
            if let Some(text) = text {
                cx.write_to_primary(ClipboardItem::new_string(text));
            }
            #[cfg(not(target_os = "linux"))]
            let _ = text;
            cx.notify();
        }
    }

    fn scroll(&mut self, e: &ScrollEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let lines = match e.delta {
            ScrollDelta::Lines(p) => p.y,
            ScrollDelta::Pixels(p) => p.y / self.cell.height,
        } + self.scroll_rest;
        let whole = lines.trunc();
        self.scroll_rest = lines - whole;
        let n = i32::from(cells(whole.abs(), 0));
        if n == 0 {
            return;
        }
        let up = whole > 0.0;
        let mode = *self.session.term.lock().mode();
        let wheel = if up {
            Button::WheelUp
        } else {
            Button::WheelDown
        };
        if !e.modifiers.shift && input::wants_mouse(MouseAction::Press, wheel, mode) {
            for _ in 0..n {
                self.report_mouse(wheel, MouseAction::Press, e.position, e.modifiers);
                self.last_cell = None;
            }
            return;
        }
        if mode.contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL) && !e.modifiers.shift {
            let key = if up { "up" } else { "down" };
            for _ in 0..n {
                if let Some(b) = input::key(key, None, Mods::NONE, mode) {
                    self.session.write(b);
                }
            }
            return;
        }
        self.session.scroll(if up { n } else { -n });
        cx.notify();
    }

    /// The frame: each line's runs shaped, the backgrounds, the box drawing, the selection
    /// and the cursor.
    fn frame(&mut self, bounds: Bounds<Pixels>, window: &mut Window) -> Painted {
        self.layout(bounds);
        let palette = self.style.palette;
        let focused = self.focus.is_focused(window) && window.is_window_active();
        let scale = window.scale_factor();
        let cw = self.cell.width;
        let ch = self.cell.height;
        let metrics = boxes::Cell {
            w: f32::from(cw),
            h: f32::from(ch),
            // A light line is a logical pixel, in whole device pixels.
            stroke: scale.round().max(1.0) / scale,
        };
        let t = self.session.term.lock();
        let content = t.renderable_content();
        let offset = content.display_offset;
        let colors = *content.colors;
        let background = palette.resolve(Color::Named(NamedColor::Background), &colors);
        let rows = t.screen_lines();
        let sel = content.selection;
        let mut lines: Vec<Vec<Cell>> = vec![Vec::new(); rows];
        let mut shapes = Vec::new();
        for ix in content.display_iter {
            let Some(vp) = point_to_viewport(offset, ix.point) else {
                continue;
            };
            let cell = ix.cell;
            if cell
                .flags
                .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
            {
                continue;
            }
            let mut fg = if cell.flags.contains(Flags::DIM) {
                palette.dim(cell.fg, &colors)
            } else {
                palette.resolve(cell.fg, &colors)
            };
            let mut bg = palette.resolve(cell.bg, &colors);
            if cell.flags.contains(Flags::INVERSE) {
                std::mem::swap(&mut fg, &mut bg);
            }
            if cell.flags.contains(Flags::HIDDEN) {
                fg = bg;
            }
            if sel.is_some_and(|s| s.contains(ix.point)) {
                bg = palette.selection;
            }
            let mut c = cell.c;
            if let Some(s) = boxes::shapes(c, metrics) {
                let at = (
                    f32::from(self.origin.x) + f(vp.column.0) * metrics.w,
                    f32::from(self.origin.y) + f(vp.line) * metrics.h,
                );
                shapes.push((at, s, fg, (vp.column.0, vp.line)));
                c = ' ';
            }
            if let Some(line) = lines.get_mut(vp.line) {
                line.push(Cell {
                    col: vp.column.0,
                    c,
                    wide: cell.flags.contains(Flags::WIDE_CHAR),
                    fg,
                    bg,
                    flags: cell.flags,
                });
            }
        }
        let cursor = point_to_viewport(offset, content.cursor.point).map(|p| (p.column.0, p.line));
        let shape = content.cursor.shape;
        let blinking = t.cursor_style().blinking;
        drop(t);

        let origin = self.origin;
        let mut quads = Vec::new();
        let mut texts = Vec::new();
        for (row, cells) in lines.iter().enumerate() {
            let y = origin.y + ch * f(row);
            // Backgrounds, merged along the row.
            let mut i = 0;
            while let Some(c) = cells.get(i) {
                let mut end = c.col + if c.wide { 2 } else { 1 };
                let mut j = i + 1;
                while let Some(n) = cells.get(j).filter(|n| n.bg == c.bg && n.col == end) {
                    end = n.col + if n.wide { 2 } else { 1 };
                    j += 1;
                }
                if c.bg != background {
                    let x = origin.x + cw * f(c.col);
                    quads.push((
                        Bounds::new(point(x, y), size(cw * f(end - c.col), ch)),
                        c.bg,
                    ));
                }
                i = j;
            }
            // Text runs: one style, no wide character inside.
            let mut i = 0;
            while let Some(c) = cells.get(i) {
                let mut j = i + 1;
                if !c.wide {
                    let mut prev = c.col;
                    while let Some(n) = cells.get(j).filter(|n| {
                        !n.wide
                            && n.fg == c.fg
                            && style_flags(n.flags) == style_flags(c.flags)
                            && n.col == prev + 1
                    }) {
                        prev = n.col;
                        j += 1;
                    }
                }
                let text: String = cells.iter().skip(i).take(j - i).map(|c| c.c).collect();
                if !text.trim().is_empty()
                    || c.flags.intersects(Flags::ALL_UNDERLINES | Flags::STRIKEOUT)
                {
                    let x = origin.x + cw * f(c.col);
                    texts.push((point(x, y), text, c.fg, c.flags, c.wide));
                }
                i = j;
            }
        }
        let style = self.style.clone();
        let shaped: Vec<(gpui::Point<Pixels>, ShapedLine)> = texts
            .into_iter()
            .map(|(at, text, fg, flags, wide)| {
                let force = if wide { None } else { Some(cw) };
                (at, shape_text(window, &style, text, fg, flags, force))
            })
            .collect();

        // The cursor: its shape, hollow when the window isn't focused, hidden in its blink.
        let mut cursor_quads = Vec::new();
        let mut cursor_text = None;
        let mut cursor_shapes = None;
        if let Some((col, row)) = cursor
            && shape != CursorShape::Hidden
            && (self.blink_on || !blinking || !focused)
        {
            let at = point(origin.x + cw * f(col), origin.y + ch * f(row));
            let cell_bounds = Bounds::new(at, size(cw, ch));
            let shape = if focused {
                shape
            } else {
                CursorShape::HollowBlock
            };
            match shape {
                CursorShape::Block => {
                    cursor_quads.push(CursorQuad::Fill(cell_bounds));
                    let under = lines.get(row).and_then(|l| l.iter().find(|c| c.col == col));
                    // What's under the block, in the background's colour.
                    if let Some(s) = shapes.iter().find(|s| s.3 == (col, row)) {
                        cursor_shapes = Some((s.0, s.1.clone()));
                    } else if let Some(c) = under.filter(|c| !c.c.is_whitespace()) {
                        let text = c.c.to_string();
                        let force = Some(cw);
                        cursor_text = Some((
                            at,
                            shape_text(window, &style, text, background, c.flags, force),
                        ));
                    }
                }
                CursorShape::Beam => {
                    cursor_quads.push(CursorQuad::Fill(Bounds::new(at, size(px(2.0), ch))));
                }
                CursorShape::Underline => cursor_quads.push(CursorQuad::Fill(Bounds::new(
                    point(at.x, at.y + ch - px(2.0)),
                    size(cw, px(2.0)),
                ))),
                CursorShape::HollowBlock => cursor_quads.push(CursorQuad::Outline(cell_bounds)),
                CursorShape::Hidden => {}
            }
        }
        let mut marked = None;
        if let (Some(text), Some((col, row))) = (self.marked.clone(), cursor) {
            let at = point(origin.x + cw * f(col), origin.y + ch * f(row));
            let fg = palette.resolve(Color::Named(NamedColor::Foreground), &colors);
            let line = shape_text(window, &style, text, fg, Flags::UNDERLINE, None);
            quads.push((Bounds::new(at, size(line.width(), ch)), background));
            marked = Some((at, line));
            cursor_quads.clear();
            cursor_text = None;
            cursor_shapes = None;
        }
        Painted {
            background,
            bounds,
            quads,
            shapes: shapes.into_iter().map(|(at, s, c, _)| (at, s, c)).collect(),
            texts: shaped,
            line: self.style.line,
            cursor: palette.resolve(Color::Named(NamedColor::Cursor), &colors),
            cursor_quads,
            cursor_text,
            cursor_shapes,
            marked,
            scale,
        }
    }
}

/// A cell's size in `style`: the font's advance, and the line's height.
fn cell_size(style: &Style, window: &Window) -> gpui::Size<Pixels> {
    let text = window.text_system();
    let font_id = text.resolve_font(&mono(style));
    let width = text
        .advance(font_id, style.size, 'm')
        .map(|a| a.width)
        .unwrap_or(style.size * 0.6);
    size(width, style.line)
}

/// The flags that change how text is drawn.
fn style_flags(f: Flags) -> Flags {
    f & (Flags::BOLD | Flags::ITALIC | Flags::ALL_UNDERLINES | Flags::STRIKEOUT)
}

fn shape_text(
    window: &mut Window,
    style: &Style,
    text: String,
    fg: Rgb,
    flags: Flags,
    cell: Option<Pixels>,
) -> ShapedLine {
    let mut f = mono(style);
    if flags.contains(Flags::BOLD) {
        f.weight = FontWeight::BOLD;
    }
    if flags.contains(Flags::ITALIC) {
        f.style = FontStyle::Italic;
    }
    let color = hsla(fg);
    let run = TextRun {
        len: text.len(),
        font: f,
        color,
        background_color: None,
        underline: flags
            .intersects(Flags::ALL_UNDERLINES)
            .then_some(UnderlineStyle {
                thickness: px(1.0),
                color: Some(color),
                wavy: flags.contains(Flags::UNDERCURL),
            }),
        strikethrough: flags
            .contains(Flags::STRIKEOUT)
            .then_some(StrikethroughStyle {
                thickness: px(1.0),
                color: Some(color),
            }),
    };
    window
        .text_system()
        .shape_line(SharedString::from(text), style.size, &[run], cell)
}

#[derive(Clone)]
struct Cell {
    col: usize,
    c: char,
    wide: bool,
    fg: Rgb,
    bg: Rgb,
    flags: Flags,
}

enum CursorQuad {
    Fill(Bounds<Pixels>),
    Outline(Bounds<Pixels>),
}

type Shapes = ((f32, f32), Vec<Shape>);

struct Painted {
    background: Rgb,
    bounds: Bounds<Pixels>,
    quads: Vec<(Bounds<Pixels>, Rgb)>,
    shapes: Vec<((f32, f32), Vec<Shape>, Rgb)>,
    texts: Vec<(gpui::Point<Pixels>, ShapedLine)>,
    line: Pixels,
    cursor: Rgb,
    cursor_quads: Vec<CursorQuad>,
    cursor_text: Option<(gpui::Point<Pixels>, ShapedLine)>,
    cursor_shapes: Option<Shapes>,
    marked: Option<(gpui::Point<Pixels>, ShapedLine)>,
    scale: f32,
}

/// Paints one cell's box drawing at `at` (its top left, in pixels).
fn paint_shapes(at: (f32, f32), shapes: &[Shape], color: Rgb, scale: f32, window: &mut Window) {
    let p = |(x, y): (f32, f32)| point(px(at.0 + x), px(at.1 + y));
    for s in shapes {
        match *s {
            Shape::Rect { x, y, w, h, alpha } => {
                let [x, y, w, h] = boxes::snap(x, y, w, h, at, scale);
                let b = Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
                window.paint_quad(fill(b, rgba(color, alpha)));
            }
            Shape::Curve {
                from,
                ctrl,
                to,
                width,
            } => {
                let mut path = PathBuilder::stroke(px(width));
                path.move_to(p(from));
                path.curve_to(p(to), p(ctrl));
                if let Ok(path) = path.build() {
                    window.paint_path(path, hsla(color));
                }
            }
            Shape::Line { from, to, width } => {
                let mut path = PathBuilder::stroke(px(width));
                path.move_to(p(from));
                path.line_to(p(to));
                if let Ok(path) = path.build() {
                    window.paint_path(path, hsla(color));
                }
            }
        }
    }
}

fn paint(p: Painted, window: &mut Window, cx: &mut App) {
    window.paint_quad(fill(p.bounds, hsla(p.background)));
    for (b, c) in p.quads {
        window.paint_quad(fill(b, hsla(c)));
    }
    for (at, shapes, color) in &p.shapes {
        paint_shapes(*at, shapes, *color, p.scale, window);
    }
    let lh = p.line;
    for (at, line) in &p.texts {
        let _ = line.paint(*at, lh, gpui::TextAlign::Left, None, window, cx);
    }
    for q in p.cursor_quads {
        match q {
            CursorQuad::Fill(b) => window.paint_quad(fill(b, hsla(p.cursor))),
            CursorQuad::Outline(b) => {
                window.paint_quad(outline(b, hsla(p.cursor), gpui::BorderStyle::Solid));
            }
        }
    }
    if let Some((at, line)) = p.cursor_text {
        let _ = line.paint(at, lh, gpui::TextAlign::Left, None, window, cx);
    }
    if let Some((at, shapes)) = p.cursor_shapes {
        paint_shapes(at, &shapes, p.background, p.scale, window);
    }
    if let Some((at, line)) = p.marked {
        let _ = line.paint(at, lh, gpui::TextAlign::Left, None, window, cx);
    }
}

impl Render for Terminal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entity = cx.entity();
        div()
            .size_full()
            .key_context(KEY_CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::paste_action))
            .on_key_down(cx.listener(Self::key_down))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .on_mouse_down(MouseButton::Middle, cx.listener(Self::mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_mouse_up(MouseButton::Middle, cx.listener(Self::mouse_up))
            .on_mouse_up(MouseButton::Right, cx.listener(Self::mouse_up))
            .on_mouse_move(cx.listener(Self::mouse_move))
            .on_scroll(cx.listener(Self::scroll))
            .child(
                canvas(
                    {
                        let entity = entity.clone();
                        move |bounds, window, cx| entity.update(cx, |t, _| t.frame(bounds, window))
                    },
                    move |bounds, painted, window, cx| {
                        // Text that comes as text, not as a key: an IME's or compose's
                        // commit, a dead key's letter.
                        let focus = entity.read(cx).focus.clone();
                        window.handle_input(
                            &focus,
                            gpui::ElementInputHandler::new(bounds, entity.clone()),
                            cx,
                        );
                        paint(painted, window, cx);
                    },
                )
                .size_full(),
            )
    }
}

/// The terminal takes text, never edits it: what's committed goes to the program, and what's
/// being composed is only shown.
impl gpui::EntityInputHandler for Terminal {
    fn text_for_range(
        &mut self,
        _range: std::ops::Range<usize>,
        _adjusted: &mut Option<std::ops::Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        None
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<gpui::UTF16Selection> {
        Some(gpui::UTF16Selection {
            range: 0..0,
            reversed: false,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<std::ops::Range<usize>> {
        self.marked.as_ref().map(|m| 0..m.encode_utf16().count())
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.marked = None;
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        _range: Option<std::ops::Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.input();
        self.marked = None;
        self.to_bottom();
        self.session.write(text.as_bytes().to_vec());
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range: Option<std::ops::Range<usize>>,
        new_text: &str,
        _new_selected_range: Option<std::ops::Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked = (!new_text.is_empty()).then(|| new_text.to_owned());
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _range_utf16: std::ops::Range<usize>,
        _element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        // Where an IME puts its window: the cursor's cell.
        let c = self.session.term.lock().grid().cursor.point;
        let line = usize::try_from(c.line.0).unwrap_or(0);
        let at = point(
            self.origin.x + self.cell.width * f(c.column.0),
            self.origin.y + self.cell.height * f(line),
        );
        Some(Bounds::new(at, self.cell))
    }

    fn character_index_for_point(
        &mut self,
        _point: gpui::Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

#[cfg(test)]
mod tests;
