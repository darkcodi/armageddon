//! The terminal as a GPUI view: the grid painted from `Term` each frame, the cursor, the
//! selection, and keys, mouse and paste turned into the program's bytes.

use std::time::{Duration, Instant};

use alacritty_terminal::event::Event;
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Point as GridPoint, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{TermMode, point_to_viewport, viewport_to_point};
use alacritty_terminal::vte::ansi::{CursorShape, Rgb};
use gpui::{
    App, Bounds, ClipboardItem, Context, FocusHandle, Font, FontStyle, FontWeight, Hsla,
    InteractiveElement as _, IntoElement, KeyDownEvent, Modifiers, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ParentElement as _, Pixels, Render, Rgba, ScrollDelta,
    ScrollEvent, ShapedLine, SharedString, StrikethroughStyle, Styled as _, TextRun,
    UnderlineStyle, Window, canvas, div, fill, font, outline, point, px, size,
};

use s2_term::frames::{self, Meter};
use s2_term::input::{self, Button, Mods, MouseAction};
use s2_term::term::{Session, Size};
use s2_term::theme::{Mode, Palette};

const FONT_SIZE: f32 = 12.0;
const LINE_HEIGHT: f32 = 20.0;
/// The frame's terminal padding: 16 px top and bottom, 20 px at the sides.
const PAD_X: f32 = 20.0;
const PAD_Y: f32 = 16.0;
const BLINK: Duration = Duration::from_millis(530);

/// `--bench`: draw every frame for this long, then print the report and quit. Natural
/// (`--bench-natural`): draw only when something changed, as in use, for the CPU it costs.
#[derive(Debug, Clone, Copy)]
pub struct Bench {
    pub seconds: u64,
    pub natural: bool,
}

/// What to type into the program, and when (for the streaming bench); each one is a write
/// of its own, as a key press is.
#[derive(Debug, Clone)]
pub struct SendAfter {
    pub after: Duration,
    pub text: String,
}

pub struct TerminalView {
    session: Session,
    focus: FocusHandle,
    mode: Mode,
    pinned: Option<Mode>,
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
    exited: Option<String>,
    /// An IME's or a dead key's text not yet committed, drawn at the cursor.
    marked: Option<String>,
    logged: Option<(TermMode, CursorShape, bool)>,
    started: Instant,
    bench: Option<(Bench, Meter, f64)>,
    frame_started: Option<Instant>,
}

fn rgba(c: Rgb) -> Rgba {
    Rgba {
        r: f32::from(c.r) / 255.0,
        g: f32::from(c.g) / 255.0,
        b: f32::from(c.b) / 255.0,
        a: 1.0,
    }
}

fn hsla(c: Rgb) -> Hsla {
    rgba(c).into()
}

/// JetBrains Mono without its ligatures (a terminal shows what the program wrote: `!=` is
/// two characters), falling back to Noto Emoji for emoji.
fn mono() -> Font {
    let mut f = font("JetBrains Mono");
    f.features = gpui::FontFeatures::disable_ligatures();
    f.fallbacks = Some(gpui::FontFallbacks::from_fonts(vec!["Noto Emoji".into()]));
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

impl TerminalView {
    pub fn new(
        session: Session,
        pinned: Option<Mode>,
        bench: Option<Bench>,
        sends: Vec<SendAfter>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let text = window.text_system();
        let font_id = text.resolve_font(&mono());
        let width = text
            .advance(font_id, px(FONT_SIZE), 'm')
            .map(|a| a.width)
            .unwrap_or(px(7.2));
        let cell = size(width, px(LINE_HEIGHT));
        let mode = pinned.unwrap_or_else(|| appearance_mode(window));
        session.set_palette(Palette::of(mode));

        // The reader's events, drained on GPUI's side: new content, the title, the exit.
        let events = session.events.clone();
        cx.spawn_in(window, async move |this, cx| {
            while let Ok(first) = events.recv_async().await {
                let batch: Vec<Event> = std::iter::once(first).chain(events.try_iter()).collect();
                let alive = this.update_in(cx, |v, window, cx| {
                    for e in batch {
                        v.on_event(e, window, cx);
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
        // The window's focus: the cursor goes hollow, and the program hears of it (1004).
        cx.observe_window_activation(window, |v, window, cx| {
            let active = window.is_window_active();
            let mode = *v.session.term.lock().mode();
            if let Some(bytes) = input::focus(active, mode) {
                v.session.write(bytes.to_vec());
            }
            cx.notify();
        })
        .detach();
        cx.observe_window_appearance(window, |v, window, cx| {
            if v.pinned.is_none() {
                v.mode = appearance_mode(window);
                v.session.set_palette(Palette::of(v.mode));
                cx.notify();
            }
        })
        .detach();
        for send in sends {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(send.after).await;
                let _ = this.update(cx, |v, _| {
                    eprintln!(
                        "s2: +{:.1}s typed {:?}",
                        v.started.elapsed().as_secs_f64(),
                        send.text
                    );
                    v.session.write(send.text.clone().into_bytes());
                });
            })
            .detach();
        }
        let mut view = Self {
            session,
            focus,
            mode,
            pinned,
            cell,
            origin: point(px(PAD_X), px(PAD_Y)),
            blink_on: true,
            blink_epoch: 0,
            scroll_rest: 0.0,
            selecting: false,
            last_cell: None,
            exited: None,
            marked: None,
            logged: None,
            started: Instant::now(),
            bench: bench.map(|b| (b, Meter::default(), frames::cpu_seconds())),
            frame_started: None,
        };
        view.restart_blink(cx);
        if let Some((b, ..)) = view.bench {
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_secs(b.seconds))
                    .await;
                let _ = this.update(cx, |v, cx| v.finish_bench(cx));
            })
            .detach();
        }
        view
    }

    fn finish_bench(&mut self, cx: &mut Context<Self>) {
        if let Some((b, meter, cpu0)) = self.bench.take() {
            let cpu = frames::cpu_seconds() - cpu0;
            let report = meter.report(60.0);
            let json = serde_json::json!({
                "seconds": b.seconds,
                "cpu_seconds": (cpu * 100.0).round() / 100.0,
                "cpu_percent_of_one_core": (cpu / b.seconds as f64 * 1000.0).round() / 10.0,
                "natural": b.natural,
                "frames": report,
                "screen_tail": self.screen_tail(),
                "cols": self.session.size().cols,
                "rows": self.session.size().rows,
            });
            println!("{json}");
            cx.quit();
        }
    }

    /// The screen's last three lines with text, to read what a bench's program printed last.
    fn screen_tail(&self) -> Vec<String> {
        let t = self.session.term.lock();
        let grid = t.grid();
        let mut lines: Vec<String> = (0..t.screen_lines())
            .map(|l| {
                let row = &grid[alacritty_terminal::index::Line(l as i32)];
                let s: String = (0..t.columns()).map(|c| row[Column(c)].c).collect();
                s.trim_end().to_owned()
            })
            .filter(|l| !l.is_empty())
            .collect();
        let keep = lines.len().saturating_sub(3);
        lines.drain(..keep);
        lines
    }

    fn on_event(&mut self, e: Event, window: &mut Window, cx: &mut Context<Self>) {
        match e {
            Event::Wakeup | Event::MouseCursorDirty => {
                self.log_modes();
                cx.notify();
            }
            Event::Title(t) => window.set_window_title(&t),
            Event::ResetTitle => window.set_window_title("S2"),
            // OSC 52 store: the program copies (Claude Code's /copy does).
            Event::ClipboardStore(_, text) => {
                eprintln!("s2: OSC 52 store, {} bytes", text.len());
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
            Event::CursorBlinkingChange => self.restart_blink(cx),
            Event::Bell => eprintln!("s2: bell"),
            Event::ChildExit(status) => {
                eprintln!("s2: the program exited: {status}");
                self.exited = Some(status.to_string());
                cx.notify();
            }
            Event::Exit => {
                self.exited.get_or_insert_with(|| "exited".into());
                cx.notify();
            }
            _ => {}
        }
    }

    /// Logs what the program asks of the terminal, each time it changes: the checklist's
    /// "does Claude Code ask for it".
    fn log_modes(&mut self) {
        let t = self.session.term.lock();
        let watched = TermMode::ALT_SCREEN
            | TermMode::BRACKETED_PASTE
            | TermMode::MOUSE_MODE
            | TermMode::SGR_MOUSE
            | TermMode::FOCUS_IN_OUT
            | TermMode::APP_CURSOR
            | TermMode::SHOW_CURSOR
            | TermMode::KITTY_KEYBOARD_PROTOCOL
            | TermMode::ALTERNATE_SCROLL;
        let style = t.cursor_style();
        let now = (*t.mode() & watched, style.shape, style.blinking);
        if self.logged != Some(now) {
            eprintln!(
                "s2: +{:.3}s modes {:?} cursor {:?} blinking {}",
                self.started.elapsed().as_secs_f64(),
                now.0,
                now.1,
                now.2
            );
            self.logged = Some(now);
        }
    }

    fn restart_blink(&mut self, cx: &mut Context<Self>) {
        self.blink_epoch += 1;
        self.blink_on = true;
        let epoch = self.blink_epoch;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(BLINK).await;
                let go_on = this.update(cx, |v, cx| {
                    if v.blink_epoch != epoch {
                        return false;
                    }
                    if v.session.term.lock().cursor_style().blinking {
                        v.blink_on = !v.blink_on;
                        cx.notify();
                    } else {
                        v.blink_on = true;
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
        self.origin = bounds.origin + point(px(PAD_X), px(PAD_Y));
        let cols = ((bounds.size.width - px(2.0 * PAD_X)) / self.cell.width)
            .floor()
            .max(2.0);
        let rows = ((bounds.size.height - px(2.0 * PAD_Y)) / self.cell.height)
            .floor()
            .max(1.0);
        let new = Size {
            cols: cols as u16,
            rows: rows as u16,
            cell_width: f32::from(self.cell.width).round() as u16,
            cell_height: f32::from(self.cell.height).round() as u16,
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
        let col = (x.max(0.0) as usize).min(usize::from(size.cols) - 1);
        let line = (y.max(0.0) as usize).min(usize::from(size.rows.max(1)) - 1);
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

    fn copy(&self, cx: &mut Context<Self>) {
        if let Some(text) = self.session.term.lock().selection_to_string() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn paste(&mut self, text: String) {
        let mode = *self.session.term.lock().mode();
        self.session.write(input::paste(&text, mode));
    }

    fn key_down(&mut self, e: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let k = &e.keystroke;
        let m = k.modifiers;
        // The app's own keys: Ctrl-Shift on Linux, ⌘ on macOS. Ctrl-C goes to the program.
        let app = if cfg!(target_os = "macos") {
            m.platform && !m.control && !m.alt
        } else {
            m.control && m.shift && !m.alt
        };
        if app {
            match k.key.as_str() {
                "c" => return self.copy(cx),
                "v" => {
                    if let Some(text) = cx.read_from_clipboard().and_then(|i| i.text()) {
                        self.paste(text);
                    }
                    return;
                }
                "q" => return cx.quit(),
                _ => {}
            }
        }
        if m.shift && !m.control && !m.alt {
            let page = i32::from(self.session.size().rows.max(2)) - 1;
            match k.key.as_str() {
                "pageup" => {
                    self.session.scroll(page);
                    return cx.notify();
                }
                "pagedown" => {
                    self.session.scroll(-page);
                    return cx.notify();
                }
                _ => {}
            }
        }
        let mode = *self.session.term.lock().mode();
        if let Some(bytes) = input::key(&k.key, k.key_char.as_deref(), mods(m), mode) {
            {
                let mut t = self.session.term.lock();
                t.scroll_display(Scroll::Bottom);
                t.selection = None;
            }
            self.session.write(bytes);
            self.restart_blink(cx);
        }
        cx.stop_propagation();
    }

    fn mouse_down(&mut self, e: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        let button = match e.button {
            MouseButton::Left => Button::Left,
            MouseButton::Middle => Button::Middle,
            MouseButton::Right => Button::Right,
            _ => return,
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
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            Button::Middle => {
                if let Some(text) = cx.read_from_primary().and_then(|i| i.text()) {
                    self.paste(text);
                }
            }
            _ => {}
        }
    }

    fn mouse_move(&mut self, e: &MouseMoveEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let button = match e.pressed_button {
            Some(MouseButton::Left) => Button::Left,
            Some(MouseButton::Middle) => Button::Middle,
            Some(MouseButton::Right) => Button::Right,
            _ => Button::None,
        };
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
        let button = match e.button {
            MouseButton::Left => Button::Left,
            MouseButton::Middle => Button::Middle,
            MouseButton::Right => Button::Right,
            _ => return,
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
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            if let Some(text) = text {
                cx.write_to_primary(ClipboardItem::new_string(text));
            }
            #[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
            let _ = text;
            cx.notify();
        }
    }

    fn scroll(&mut self, e: &ScrollEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let lines = match e.delta {
            ScrollDelta::Lines(p) => p.y,
            ScrollDelta::Pixels(p) => f32::from(p.y) / LINE_HEIGHT,
        } + self.scroll_rest;
        let whole = lines.trunc();
        self.scroll_rest = lines - whole;
        let n = whole as i32;
        if n == 0 {
            return;
        }
        let up = n > 0;
        let mode = *self.session.term.lock().mode();
        let wheel = if up {
            Button::WheelUp
        } else {
            Button::WheelDown
        };
        if !e.modifiers.shift && input::wants_mouse(MouseAction::Press, wheel, mode) {
            for _ in 0..n.unsigned_abs() {
                self.report_mouse(wheel, MouseAction::Press, e.position, e.modifiers);
                self.last_cell = None;
            }
            return;
        }
        if mode.contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL) && !e.modifiers.shift {
            let key = if up { "up" } else { "down" };
            for _ in 0..n.unsigned_abs() {
                if let Some(b) = input::key(key, None, Mods::NONE, mode) {
                    self.session.write(b);
                }
            }
            return;
        }
        self.session.scroll(n);
        cx.notify();
    }

    /// The frame: each line's runs shaped, the backgrounds, the selection and the cursor.
    fn frame(&mut self, bounds: Bounds<Pixels>, window: &mut Window) -> Painted {
        self.layout(bounds);
        let palette = Palette::of(self.mode);
        let focused = self.focus.is_focused(window) && window.is_window_active();
        let t = self.session.term.lock();
        let content = t.renderable_content();
        let offset = content.display_offset;
        let colors = content.colors;
        let cols = t.columns();
        let rows = t.screen_lines();
        let sel = content.selection;
        let mut lines: Vec<Vec<Cell>> = vec![Vec::with_capacity(cols); rows];
        for ix in content.display_iter {
            let Some(vp) = point_to_viewport(offset, ix.point) else {
                continue;
            };
            let cell = ix.cell;
            if cell.flags.contains(Flags::WIDE_CHAR_SPACER)
                || cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER)
            {
                continue;
            }
            let mut fg = palette.resolve(cell.fg, colors);
            let mut bg = palette.resolve(cell.bg, colors);
            if cell.flags.contains(Flags::INVERSE) {
                std::mem::swap(&mut fg, &mut bg);
            }
            if cell.flags.contains(Flags::DIM) {
                fg = s2_term::theme::mix(fg, bg, 0.66);
            }
            if cell.flags.contains(Flags::HIDDEN) {
                fg = bg;
            }
            if sel.is_some_and(|s| s.contains(ix.point)) {
                bg = palette.selection;
            }
            if let Some(line) = lines.get_mut(vp.line) {
                line.push(Cell {
                    col: vp.column.0,
                    c: cell.c,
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
        let cw = self.cell.width;
        let ch = self.cell.height;
        let mut quads = Vec::new();
        let mut texts = Vec::new();
        for (row, cells) in lines.iter().enumerate() {
            let y = origin.y + ch * row as f32;
            // Backgrounds, merged along the row.
            let mut i = 0;
            while i < cells.len() {
                let c = &cells[i];
                let mut end = c.col + if c.wide { 2 } else { 1 };
                let mut j = i + 1;
                while j < cells.len() && cells[j].bg == c.bg && cells[j].col == end {
                    end = cells[j].col + if cells[j].wide { 2 } else { 1 };
                    j += 1;
                }
                if c.bg != palette.background {
                    let x = origin.x + cw * c.col as f32;
                    quads.push((
                        Bounds::new(point(x, y), size(cw * (end - c.col) as f32, ch)),
                        c.bg,
                    ));
                }
                i = j;
            }
            // Text runs: one style, no wide character inside.
            let mut i = 0;
            while i < cells.len() {
                let c = &cells[i];
                let mut j = i + 1;
                if !c.wide {
                    while j < cells.len()
                        && !cells[j].wide
                        && cells[j].fg == c.fg
                        && style_flags(cells[j].flags) == style_flags(c.flags)
                        && cells[j].col == cells[j - 1].col + 1
                    {
                        j += 1;
                    }
                }
                let text: String = cells[i..j].iter().map(|c| c.c).collect();
                if !text.trim().is_empty()
                    || c.flags.intersects(Flags::ALL_UNDERLINES | Flags::STRIKEOUT)
                {
                    let x = origin.x + cw * c.col as f32;
                    texts.push((point(x, y), text, c.fg, c.flags, c.wide));
                }
                i = j;
            }
        }
        let shaped: Vec<(gpui::Point<Pixels>, ShapedLine)> = texts
            .into_iter()
            .map(|(at, text, fg, flags, wide)| {
                let line = shape_text(window, text, fg, flags, if wide { None } else { Some(cw) });
                (at, line)
            })
            .collect();

        // The cursor: its shape, hollow when the window isn't focused, hidden in its blink.
        let mut cursor_quads = Vec::new();
        let mut cursor_text = None;
        if let Some((col, row)) = cursor
            && shape != CursorShape::Hidden
            && (self.blink_on || !blinking || !focused)
        {
            let at = point(origin.x + cw * col as f32, origin.y + ch * row as f32);
            let cell_bounds = Bounds::new(at, size(cw, ch));
            let shape = if focused {
                shape
            } else {
                CursorShape::HollowBlock
            };
            match shape {
                CursorShape::Block => {
                    cursor_quads.push(CursorQuad::Fill(cell_bounds));
                    if let Some(c) = lines.get(row).and_then(|l| l.iter().find(|c| c.col == col))
                        && !c.c.is_whitespace()
                    {
                        cursor_text =
                            Some((at, shape_char(window, c.c, palette.background, c.flags, cw)));
                    }
                }
                CursorShape::Beam => {
                    cursor_quads.push(CursorQuad::Fill(Bounds::new(at, size(px(2.0), ch))))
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
            let at = point(origin.x + cw * col as f32, origin.y + ch * row as f32);
            let line = shape_text(window, text, palette.foreground, Flags::UNDERLINE, None);
            quads.push((Bounds::new(at, size(line.width(), ch)), palette.background));
            marked = Some((at, line));
            cursor_quads.clear();
            cursor_text = None;
        }
        let exited = self.exited.as_ref().map(|s| {
            let text = format!("The program exited ({s}).");
            let at = point(origin.x, origin.y + ch * rows as f32 - ch);
            (
                at,
                shape_text(window, text, palette.ansi[8], Flags::empty(), Some(cw)),
            )
        });
        Painted {
            background: palette.background,
            bounds,
            quads,
            texts: shaped,
            cursor: palette.cursor,
            cursor_quads,
            cursor_text,
            marked,
            exited,
        }
    }
}

fn appearance_mode(window: &Window) -> Mode {
    match window.appearance() {
        gpui::WindowAppearance::Light | gpui::WindowAppearance::VibrantLight => Mode::Light,
        _ => Mode::Dark,
    }
}

/// The flags that change how text is drawn.
fn style_flags(f: Flags) -> Flags {
    f & (Flags::BOLD | Flags::ITALIC | Flags::ALL_UNDERLINES | Flags::STRIKEOUT)
}

fn shape_text(
    window: &mut Window,
    text: String,
    fg: Rgb,
    flags: Flags,
    cell: Option<Pixels>,
) -> ShapedLine {
    let mut f = mono();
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
        .shape_line(SharedString::from(text), px(FONT_SIZE), &[run], cell)
}

fn shape_char(window: &mut Window, c: char, fg: Rgb, flags: Flags, cell: Pixels) -> ShapedLine {
    shape_text(window, c.to_string(), fg, flags, Some(cell))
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

struct Painted {
    background: Rgb,
    bounds: Bounds<Pixels>,
    quads: Vec<(Bounds<Pixels>, Rgb)>,
    texts: Vec<(gpui::Point<Pixels>, ShapedLine)>,
    cursor: Rgb,
    cursor_quads: Vec<CursorQuad>,
    cursor_text: Option<(gpui::Point<Pixels>, ShapedLine)>,
    marked: Option<(gpui::Point<Pixels>, ShapedLine)>,
    exited: Option<(gpui::Point<Pixels>, ShapedLine)>,
}

fn paint(p: Painted, window: &mut Window, cx: &mut App) {
    window.paint_quad(fill(p.bounds, hsla(p.background)));
    for (b, c) in p.quads {
        window.paint_quad(fill(b, hsla(c)));
    }
    let lh = px(LINE_HEIGHT);
    for (at, line) in &p.texts {
        let _ = line.paint(*at, lh, gpui::TextAlign::Left, None, window, cx);
    }
    for q in p.cursor_quads {
        match q {
            CursorQuad::Fill(b) => window.paint_quad(fill(b, hsla(p.cursor))),
            CursorQuad::Outline(b) => {
                window.paint_quad(outline(b, hsla(p.cursor), gpui::BorderStyle::Solid))
            }
        }
    }
    if let Some((at, line)) = p.cursor_text {
        let _ = line.paint(at, lh, gpui::TextAlign::Left, None, window, cx);
    }
    if let Some((at, line)) = p.marked {
        let _ = line.paint(at, lh, gpui::TextAlign::Left, None, window, cx);
    }
    if let Some((at, line)) = p.exited {
        let _ = line.paint(at, lh, gpui::TextAlign::Left, None, window, cx);
    }
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let started = Instant::now();
        self.frame_started = Some(started);
        if self.bench.as_ref().is_some_and(|(b, ..)| !b.natural) {
            window.request_animation_frame();
        }
        let entity = cx.entity();
        let bg = hsla(Palette::of(self.mode).background);
        div()
            .size_full()
            .bg(bg)
            .track_focus(&self.focus)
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
                        move |bounds, window, cx| entity.update(cx, |v, _| v.frame(bounds, window))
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
                        entity.update(cx, |v, _| {
                            let now = Instant::now();
                            if let (Some((_, meter, _)), Some(s)) =
                                (v.bench.as_mut(), v.frame_started)
                            {
                                meter.frame(now);
                                meter.work_took(now - s);
                            }
                        });
                    },
                )
                .size_full(),
            )
    }
}

/// The terminal takes text, never edits it: what's committed goes to the program, and what's
/// being composed is only shown.
impl gpui::EntityInputHandler for TerminalView {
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
        self.marked = None;
        eprintln!("s2: text input {text:?}");
        {
            let mut t = self.session.term.lock();
            t.scroll_display(Scroll::Bottom);
            t.selection = None;
        }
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
        let t = self.session.term.lock();
        let c = t.grid().cursor.point;
        let at = point(
            self.origin.x + self.cell.width * c.column.0 as f32,
            self.origin.y + self.cell.height * c.line.0.max(0) as f32,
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
