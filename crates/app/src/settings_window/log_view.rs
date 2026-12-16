//! A bridge's log (frame `bridge-log`): a dialog over its page with the lines `bridges.log`
//! gives, then the `bridge_log:<id>` topic's. Each line is its time with milliseconds, its
//! level and its message, in mono. Search marks what it finds and says "n of m"; Enter and
//! ⇧Enter move between them. Copy copies what is shown. Scrolled to the top, older lines are
//! asked for; new lines are followed only while the view is at the bottom.

use std::ops::Range;

use armageddon_proto::BridgeId;
use armageddon_proto::local_api::Topic;
use armageddon_proto::local_api::bridges::{GetBridgeLog, LogLevel, LogLine};
use gpui::{
    AnyElement, App, AppContext as _, ClipboardItem, Context, Entity, FocusHandle, Focusable,
    HighlightStyle, InteractiveElement as _, IntoElement, ParentElement as _, Render, ScrollHandle,
    SharedString, StatefulInteractiveElement as _, Styled as _, StyledText, Subscription, Task,
    Window, div, point, prelude::FluentBuilder as _, px,
};
use gpui_component::input::{InputEvent, InputState};
use gpui_component::{ActiveTheme as _, WindowExt as _, h_flex, v_flex};
use jiff::tz::TimeZone;

use super::SettingsWindow;
use crate::api::store::Store;
use crate::assets::MONO;
use crate::bridges::words::{self, At};
use crate::clock::Clock;
use crate::dialogs;
use crate::keys;
use crate::theme::States;
use crate::ui::{self, FieldLook, icon, text};

/// The dialog's size, as the mock's `.dialog.log`.
const WIDTH: f32 = 880.;
const HEIGHT: f32 = 600.;
/// A line's height: 12/20 mono.
const LINE: f32 = 20.;
/// The body's padding above its first line and below its last.
const PAD: f32 = 12.;

/// A line as it is shown.
#[derive(Clone, Debug, PartialEq)]
pub struct Shown {
    pub seq: u64,
    /// `11:18:02.114`, in the system's time zone.
    pub time: String,
    /// The level's word, or nothing.
    pub level: &'static str,
    pub message: String,
}

impl Shown {
    fn new(line: &LogLine, at: At) -> Self {
        let zoned = line.at().as_jiff().to_zoned_datetime(at.tz.clone());
        let time = zoned.strftime("%H:%M:%S%.3f").to_string();
        let (level, message) = match line {
            LogLine::Stdout(l) | LogLine::Stderr(l) => (
                l.level.map_or("", level_word),
                if l.cut {
                    format!("{}…", l.text)
                } else {
                    l.text.clone()
                },
            ),
            LogLine::Daemon(l) => ("", words::daemon_line(&l.event, at)),
        };
        Shown {
            seq: line.seq(),
            time,
            level,
            message,
        }
    }

    /// What Copy puts on the clipboard for it.
    fn copied(&self) -> String {
        format!("{}  {:<5}  {}", self.time, self.level, self.message)
    }
}

fn level_word(level: LogLevel) -> &'static str {
    match level {
        LogLevel::Trace => "trace",
        LogLevel::Debug => "debug",
        LogLevel::Info => "info",
        LogLevel::Warn => "warn",
        LogLevel::Error => "error",
    }
}

/// Where `query` is in each line's message, ignoring ASCII case: (line, bytes), in order.
pub fn find(lines: &[Shown], query: &str) -> Vec<(usize, Range<usize>)> {
    if query.is_empty() {
        return Vec::new();
    }
    let query = query.to_ascii_lowercase();
    let mut found = Vec::new();
    for (ix, line) in lines.iter().enumerate() {
        let message = line.message.to_ascii_lowercase();
        let mut from = 0;
        while let Some(at) = message.get(from..).and_then(|rest| rest.find(&query)) {
            let start = from + at;
            found.push((ix, start..start + query.len()));
            from = start + query.len();
        }
    }
    found
}

/// The most lines the view holds, and the most text: the daemon's ring for a bridge's log
/// (`crates/core/src/bridge_run/log.rs`, `MAX_LINES` and `MAX_BYTES`), so a view left open on
/// a busy bridge holds no more than the daemon could give it. Text counts each message's bytes.
const MAX_LINES: usize = 10_000;
const MAX_BYTES: usize = 5 * 1024 * 1024;

/// Drops the oldest lines until `lines` is within the bounds; how many went.
fn bound(lines: &mut Vec<Shown>) -> usize {
    let mut bytes: usize = lines.iter().map(|l| l.message.len()).sum();
    let mut drop = lines.len().saturating_sub(MAX_LINES);
    bytes -= lines
        .iter()
        .take(drop)
        .map(|l| l.message.len())
        .sum::<usize>();
    while bytes > MAX_BYTES && drop < lines.len() {
        bytes -= lines[drop].message.len();
        drop += 1;
    }
    lines.drain(..drop);
    drop
}

/// How many of `older` (oldest first) fit before `lines` within the bounds: the newest of them.
fn room(lines: &[Shown], older: &[Shown]) -> usize {
    let mut bytes: usize = lines.iter().map(|l| l.message.len()).sum();
    let mut fit = 0;
    for line in older.iter().rev() {
        if lines.len() + fit + 1 > MAX_LINES || bytes + line.message.len() > MAX_BYTES {
            break;
        }
        bytes += line.message.len();
        fit += 1;
    }
    fit
}

pub struct LogView {
    id: BridgeId,
    name: String,
    lines: Vec<Shown>,
    /// Older lines than the first exist.
    more: bool,
    /// The client's count of this log's snapshots when the lines were last taken from it.
    seen: Option<u64>,
    /// Older lines are being asked for.
    loading: bool,
    search: Entity<InputState>,
    /// What the search has, as last typed.
    query: String,
    found: Vec<(usize, Range<usize>)>,
    /// The match Enter and ⇧Enter move from.
    current: Option<usize>,
    scroll: ScrollHandle,
    /// Scroll to the bottom at the next draw: the view was there when lines came.
    stick: bool,
    /// Scroll to the current match at the next draw.
    reveal: bool,
    /// Copy's and Close's focus.
    focus: [FocusHandle; 2],
    _subscriptions: Vec<Subscription>,
    _older: Option<Task<()>>,
}

impl LogView {
    pub fn new(id: BridgeId, name: String, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search"));
        let mut subscriptions =
            vec![
                cx.subscribe_in(&search, window, |this, _, e: &InputEvent, _, cx| match e {
                    InputEvent::Change => this.search_changed(cx),
                    InputEvent::PressEnter { shift, .. } => {
                        this.step(if *shift { -1 } else { 1 }, cx)
                    }
                    _ => {}
                }),
            ];
        if let Some(store) = Store::global(cx) {
            let topic = Topic::BridgeLog(id.clone());
            store.update(cx, |store, cx| store.watch(topic, cx));
            subscriptions.push(cx.observe(&store, |this, _, cx| this.take_lines(cx)));
            let release_id = id.clone();
            subscriptions.push(cx.on_release(move |_, cx| {
                if let Some(store) = Store::global(cx) {
                    let topic = Topic::BridgeLog(release_id.clone());
                    store.update(cx, |store, cx| store.unwatch(&topic, cx));
                }
            }));
        }
        let mut this = Self {
            id,
            name,
            lines: Vec::new(),
            more: false,
            seen: None,
            loading: false,
            search,
            query: String::new(),
            found: Vec::new(),
            current: None,
            scroll: ScrollHandle::new(),
            stick: true,
            reveal: false,
            focus: [cx.focus_handle(), cx.focus_handle()],
            _subscriptions: subscriptions,
            _older: None,
        };
        this.take_lines(cx);
        this
    }

    pub fn first_focus(&self, cx: &App) -> FocusHandle {
        self.search.focus_handle(cx)
    }

    pub fn lines(&self) -> &[Shown] {
        &self.lines
    }

    /// "n of m", or nothing with no search.
    pub fn count(&self) -> Option<String> {
        if self.query.is_empty() {
            return None;
        }
        let n = self.current.map_or(0, |c| c + 1);
        Some(format!("{n} of {}", self.found.len()))
    }

    fn at_bottom(&self) -> bool {
        let max = self.scroll.max_offset().y;
        self.scroll.offset().y <= -max + px(2.)
    }

    /// The client's log, after a change: a new snapshot replaces what is shown; otherwise the
    /// lines after the last shown are added, followed when the view is at the bottom.
    fn take_lines(&mut self, cx: &mut Context<Self>) {
        let Some(store) = Store::global(cx) else {
            return;
        };
        let (now, tz) = (Clock::current(cx), TimeZone::system());
        let at = At { now, tz: &tz };
        let store = store.read(cx);
        let snapshots = store.client().log_snapshots(&self.id);
        let Some(page) = store.client().data().logs.get(&self.id) else {
            return;
        };
        if self.seen != Some(snapshots) {
            self.seen = Some(snapshots);
            self.lines = page.lines.iter().map(|l| Shown::new(l, at)).collect();
            self.more = page.more;
            self.stick = true;
        } else {
            let last = self.lines.last().map(|l| l.seq);
            let new: Vec<Shown> = page
                .lines
                .iter()
                .filter(|l| last.is_none_or(|last| l.seq() > last))
                .map(|l| Shown::new(l, at))
                .collect();
            if new.is_empty() {
                return;
            }
            self.stick |= self.at_bottom();
            self.lines.extend(new);
            // Past the bounds the oldest go, to be asked for again; what is shown stays put.
            let dropped = bound(&mut self.lines);
            if dropped > 0 {
                self.more = true;
                if !self.stick {
                    let offset = self.scroll.offset();
                    let gone = px(LINE * dropped as f32);
                    self.scroll
                        .set_offset(point(offset.x, (offset.y + gone).min(px(0.))));
                }
            }
        }
        self.refind();
        cx.notify();
    }

    /// Asks for the lines before the first shown, once, while there are more and the view
    /// has room for them: at its bounds it stops going back.
    fn older(&mut self, cx: &mut Context<Self>) {
        if self.loading || !self.more {
            return;
        }
        let probe = Shown {
            seq: 0,
            time: String::new(),
            level: "",
            message: String::new(),
        };
        if room(&self.lines, std::slice::from_ref(&probe)) == 0 {
            return;
        }
        let (Some(store), Some(first)) = (Store::global(cx), self.lines.first().map(|l| l.seq))
        else {
            return;
        };
        let params = GetBridgeLog {
            id: self.id.clone(),
            before: Some(first),
            limit: None,
        };
        let answer = store.update(cx, |store, _| store.call(&params));
        self.loading = true;
        let asked = first;
        self._older = Some(cx.spawn(async move |this, cx| {
            let answer = answer.await;
            this.update(cx, |this, cx| {
                this.loading = false;
                let Ok(page) = answer else {
                    return;
                };
                let (now, tz) = (Clock::current(cx), TimeZone::system());
                let at = At { now, tz: &tz };
                // Lines dropped from the top meanwhile: this page no longer joins it.
                let first = this.lines.first().map_or(u64::MAX, |l| l.seq);
                if first != asked {
                    return;
                }
                let mut older: Vec<Shown> = page
                    .lines
                    .iter()
                    .filter(|l| l.seq() < first)
                    .map(|l| Shown::new(l, at))
                    .collect();
                let fit = room(&this.lines, &older);
                let cut = fit < older.len();
                older.drain(..older.len() - fit);
                // Cut at the bounds, there are more, though the view goes back no further.
                this.more = cut || (page.more && !older.is_empty());
                // What was shown stays where it was.
                let offset = this.scroll.offset();
                let added = px(LINE * older.len() as f32);
                this.lines.splice(0..0, older);
                this.scroll.set_offset(point(offset.x, offset.y - added));
                this.refind();
                cx.notify();
            })
            .ok();
        }));
    }

    fn search_changed(&mut self, cx: &mut Context<Self>) {
        let query = self.search.read(cx).value().to_string();
        // ⇧Enter says the text changed when it didn't: the match stays.
        if query == self.query {
            return;
        }
        self.query = query;
        self.found = find(&self.lines, &self.query);
        self.current = (!self.found.is_empty()).then_some(0);
        self.reveal = true;
        cx.notify();
    }

    /// The matches again, after the lines changed: the current one stays on its line.
    fn refind(&mut self) {
        let was = self
            .current
            .and_then(|c| self.found.get(c))
            .map(|(line, range)| (self.lines.get(*line).map(|l| l.seq), range.start));
        self.found = find(&self.lines, &self.query);
        self.current = match was {
            Some((seq, start)) => self
                .found
                .iter()
                .position(|(line, range)| {
                    self.lines.get(*line).map(|l| l.seq) == seq && range.start == start
                })
                .or((!self.found.is_empty()).then_some(0)),
            None => (!self.found.is_empty()).then_some(0),
        };
    }

    /// Enter: the next match; ⇧Enter: the one before. Both wrap.
    pub fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        let n = self.found.len() as isize;
        if n == 0 {
            return;
        }
        let at = self.current.map_or(0, |c| c as isize);
        self.current = Some((at + by).rem_euclid(n) as usize);
        self.reveal = true;
        cx.notify();
    }

    /// Sets the search to `query` and its current match to the `n`th (from 1), as typed and
    /// moved to (`--log`).
    pub fn search_for(
        &mut self,
        query: &str,
        n: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.search.update(cx, |input, cx| {
            input.set_value(query.to_owned(), window, cx)
        });
        self.search_changed(cx);
        for _ in 1..n {
            self.step(1, cx);
        }
    }

    /// Copy: what is shown, a line each.
    fn copy(&mut self, cx: &mut Context<Self>) {
        let text: Vec<String> = self.lines.iter().map(Shown::copied).collect();
        cx.write_to_clipboard(ClipboardItem::new_string(text.join("\n")));
    }

    pub fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.close_dialog(cx);
    }

    /// Scrolls the current match to the view's middle, or the view to its bottom.
    fn place(&mut self) {
        let view = self.scroll.bounds().size.height;
        if view <= px(0.) {
            return;
        }
        if self.reveal
            && let Some((line, _)) = self.current.and_then(|c| self.found.get(c))
        {
            let top = px(PAD + LINE * *line as f32);
            let want = -(top - (view - px(LINE)) / 2.);
            let max = self.scroll.max_offset().y;
            let y = want.min(px(0.)).max(-max);
            self.scroll.set_offset(point(px(0.), y));
            self.reveal = false;
            self.stick = false;
        } else if self.stick {
            // Clamped to the bottom as it lays out.
            self.scroll.set_offset(point(px(0.), px(-1e7)));
            self.stick = false;
        }
    }

    fn line(&self, ix: usize, line: &Shown, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let states = States::current(cx);
        let subtle = states.foreground_subtle.0;
        let level_colour = match line.level {
            "warn" => states.degraded.foreground.0,
            "error" => states.failed.foreground.0,
            _ => subtle,
        };
        let current = self
            .current
            .and_then(|c| self.found.get(c))
            .map(|(l, _)| *l);
        let marks: Vec<(Range<usize>, HighlightStyle)> = self
            .found
            .iter()
            .filter(|(l, _)| *l == ix)
            .map(|(_, range)| {
                (
                    range.clone(),
                    HighlightStyle {
                        background_color: Some(theme.selection),
                        ..Default::default()
                    },
                )
            })
            .collect();
        let message =
            StyledText::new(SharedString::from(line.message.clone())).with_highlights(marks);
        h_flex()
            .h(px(LINE))
            .px(px(24.))
            .when(current == Some(ix), |s| s.bg(states.line_highlight.0))
            .debug_selector(move || format!("log-line-{ix}"))
            .child(
                div()
                    .w(px(112.))
                    .flex_none()
                    .text_color(subtle)
                    .child(line.time.clone()),
            )
            .child(
                div()
                    .w(px(52.))
                    .flex_none()
                    .text_color(level_colour)
                    .child(line.level),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .text_color(theme.foreground)
                    .child(message),
            )
            .into_any_element()
    }
}

impl Render for LogView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // At the top, or all of it fits: what is before is asked for. Every line is as tall, so
        // whether they fit needs no layout.
        let tall = px(PAD * 2. + LINE * self.lines.len() as f32);
        let fits = tall <= self.scroll.bounds().size.height;
        let at_top = self.scroll.offset().y >= px(0.) || fits;
        if at_top && self.more && !self.loading && !self.lines.is_empty() {
            self.older(cx);
        }
        self.place();
        let theme = cx.theme();
        let (fg, subtle, border) = (
            theme.foreground,
            States::current(cx).foreground_subtle.0,
            theme.border,
        );
        let surface = theme.popover;
        let code = States::current(cx).code_background.0;
        let count = self
            .count()
            .map(|c| text(12., 400, subtle, c).into_any_element());
        let search = ui::text_field(
            &self.search,
            false,
            FieldLook::default(),
            Some(icon("search", 14, theme.muted_foreground).into_any_element()),
            count,
            window,
            cx,
        )
        .w(px(260.))
        .ml_auto()
        .debug_selector(|| "log-search".into());
        let copy = ui::icon_button("log-copy", "copy", &self.focus[0], surface, window, cx)
            .tooltip(|window, cx| {
                gpui_component::tooltip::Tooltip::new("Copy all")
                    .action(&keys::CopyAll, Some(keys::LOG))
                    .build(window, cx)
            })
            .debug_selector(|| "log-copy".into())
            .on_click(cx.listener(|this, _, _, cx| this.copy(cx)));
        let close = ui::icon_button("log-close", "x", &self.focus[1], surface, window, cx)
            .tooltip(|window, cx| {
                gpui_component::tooltip::Tooltip::new("Close")
                    .action(&keys::Dismiss, None)
                    .build(window, cx)
            })
            .debug_selector(|| "log-close".into())
            .on_click(cx.listener(|this, _, window, cx| this.close(window, cx)));
        let head = h_flex()
            .gap(px(12.))
            .pt(px(16.))
            .pb(px(16.))
            .pl(px(24.))
            .pr(px(16.))
            .child(
                text(15., 600, fg, format!("{} log", self.name))
                    .line_height(px(22.))
                    .flex_none(),
            )
            .child(search)
            .child(copy)
            .child(close);
        let lines: Vec<AnyElement> = self
            .lines
            .iter()
            .enumerate()
            .map(|(ix, line)| self.line(ix, line, cx))
            .collect();
        let body = v_flex()
            .id("log-body")
            .debug_selector(|| "log-body".into())
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .on_scroll(cx.listener(|_, _, _, cx| cx.notify()))
            .py(px(PAD))
            .bg(code)
            .border_t_1()
            .border_color(border)
            .font_family(MONO)
            .text_size(px(12.))
            .line_height(px(LINE))
            .children(lines);
        v_flex()
            .key_context(keys::LOG)
            .on_action(cx.listener(|this, _: &keys::CopyAll, _, cx| this.copy(cx)))
            .w(px(WIDTH))
            .h(px(HEIGHT))
            .overflow_hidden()
            .child(head)
            .child(body)
    }
}

impl SettingsWindow {
    /// Show log: the bridge's log, over its page.
    pub fn open_log(
        &mut self,
        id: BridgeId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<LogView>> {
        let name = self.bridges.iter().find(|b| b.id == id)?.name.clone();
        let view = cx.new(|cx| LogView::new(id, name, window, cx));
        let focus = view.read(cx).first_focus(cx);
        let escape = view.clone();
        let content = view.clone();
        window.open_dialog(cx, move |dialog, _, cx| {
            let theme = cx.theme();
            let escape = escape.clone();
            dialog
                .w(px(WIDTH))
                .close_button(false)
                .centered()
                .p_0()
                .bg(theme.popover)
                .border_0()
                .rounded(px(14.))
                .overflow_hidden()
                .shadow(dialogs::shadow(theme.mode.is_dark()))
                .overlay_closable(false)
                // Enter is the search's: it moves to the next match.
                .on_ok(|_, _, _| false)
                .on_cancel(move |_, window, cx| {
                    escape.update(cx, |view, cx| view.close(window, cx));
                    false
                })
                .child(content.clone())
        });
        focus.focus(window, cx);
        Some(view)
    }
}

#[cfg(test)]
mod tests {
    use gpui::{TestAppContext, VisualTestContext};
    use serde_json::{Value, json};

    use super::*;
    use crate::api::fake::FakeDaemon;
    use crate::settings_window::Page;
    use crate::settings_window::tests::{click, has_dialog, id, live, rooted, rooted_live, until};

    fn shown(message: &str) -> Shown {
        Shown {
            seq: 0,
            time: String::new(),
            level: "",
            message: message.into(),
        }
    }

    /// Every match counts, two on a line included, whatever its case.
    #[test]
    fn search_counts_every_match() {
        let lines = [shown("429 then 429"), shown("ok"), shown("Rate 429")];
        assert_eq!(find(&lines, "429"), vec![(0, 0..3), (0, 9..12), (2, 5..8)]);
        assert_eq!(find(&[shown("Too Many")], "too many"), vec![(0, 0..8)]);
        assert!(find(&lines, "").is_empty());
    }

    /// The daemon's own lines are the app's words, with no level; a cut line ends with "…".
    /// Times have their milliseconds, in the time zone given.
    #[test]
    fn a_line_shows_its_time_level_and_words() {
        let read = |line: Value| -> LogLine { serde_json::from_value(line).unwrap() };
        let tz = TimeZone::UTC;
        let at = At {
            now: "2026-12-15T11:30:00Z".parse().unwrap(),
            tz: &tz,
        };
        let daemon = read(
            json!({"seq": 1, "at": "2026-12-15T11:24:02.3Z", "stream": "daemon",
            "event": {"kind": "killed", "after_seconds": 5}}),
        );
        assert_eq!(
            Shown::new(&daemon, at),
            Shown {
                seq: 1,
                time: "11:24:02.300".into(),
                level: "",
                message: "Killed 5 s after it was asked to stop".into(),
            }
        );
        let cut = read(
            json!({"seq": 2, "at": "2026-12-15T11:24:02Z", "stream": "stderr",
            "level": "error", "text": "a long line", "cut": true}),
        );
        let cut = Shown::new(&cut, at);
        assert_eq!((cut.level, cut.message.as_str()), ("error", "a long line…"));
    }

    struct Open {
        _dir: tempfile::TempDir,
        daemon: FakeDaemon,
        log: Entity<LogView>,
    }

    /// The fake daemon, Settings at Slack's page, Show log pressed.
    async fn slack_log(cx: &mut TestAppContext) -> (Open, &mut VisualTestContext) {
        let dir = tempfile::tempdir().unwrap();
        let daemon = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
        let store = live(dir.path(), cx);
        until(&store, cx, |s| s.client().live() && !s.bridges().is_empty()).await;
        let (view, cx) = rooted(Page::Bridge(id("slack")), cx);
        let log =
            cx.update(|window, cx| view.update(cx, |v, cx| v.open_log(id("slack"), window, cx)));
        let log = log.expect("Slack's log");
        let open = Open {
            _dir: dir,
            daemon,
            log,
        };
        (open, cx)
    }

    fn seqs(open: &Open, cx: &mut VisualTestContext) -> Vec<u64> {
        open.log
            .read_with(cx, |l, _| l.lines.iter().map(|l| l.seq).collect())
    }

    fn send(daemon: &FakeDaemon, line: Value) {
        let mut line = serde_json::to_vec(&line).unwrap();
        line.push(b'\n');
        daemon.send(&line).unwrap();
    }

    /// Pushes lines `from..to` on Slack's log topic, whose snapshot is at 9120.
    fn push(daemon: &FakeDaemon, lines: Range<u64>) {
        for seq in lines {
            send(
                daemon,
                json!({"topic": "bridge_log:slack", "seq": seq, "data": {
                    "seq": seq, "at": "2026-12-15T11:24:02.3Z", "stream": "stdout",
                    "level": "info", "text": format!("line {seq}"),
                }}),
            );
        }
    }

    fn sent(daemon: &FakeDaemon, method: &str) -> Vec<Value> {
        daemon
            .received()
            .into_iter()
            .filter(|r| r.method == method)
            .map(|r| r.params)
            .collect()
    }

    /// Show log, or ⌘L wherever the focus is in the window (a field of the page, the sidebar,
    /// nothing: QA 86b5b95/02), opens the dialog; Escape closes it and stops watching.
    #[gpui::test]
    async fn show_log_opens_the_log(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let daemon = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
        let store = live(dir.path(), cx);
        until(&store, cx, |s| s.client().live() && !s.bridges().is_empty()).await;
        let (view, cx) = rooted_live("slack", cx).await;
        click(cx, "show-log");
        assert!(has_dialog(cx));
        assert!(cx.debug_bounds("log-search").is_some());
        cx.simulate_keystrokes("escape");
        assert!(!has_dialog(cx));
        assert!(daemon.wait(|r| {
            r.iter()
                .any(|r| r.method == "unsubscribe" && r.params["topic"] == "bridge_log:slack")
        }));

        let show_log = |cx: &mut VisualTestContext| {
            cx.simulate_keystrokes(if cfg!(target_os = "macos") {
                "cmd-l"
            } else {
                "ctrl-l"
            });
            cx.run_until_parked();
        };
        // From a field of the page.
        click(cx, "settings-json");
        show_log(cx);
        assert!(has_dialog(cx));
        cx.simulate_keystrokes("escape");
        // From the sidebar's row.
        cx.update(|window, cx| view.read(cx).row_focus[1].clone().focus(window, cx));
        show_log(cx);
        assert!(has_dialog(cx), "from the sidebar");
        cx.simulate_keystrokes("escape");
        // With nothing focused.
        cx.update(|window, cx| window.blur(cx));
        show_log(cx);
        assert!(has_dialog(cx), "with nothing focused");
    }

    /// The topic's snapshot shows, then the lines before it, asked for with `before` while the
    /// view is at its top and there are more: here, until a page adds none.
    #[gpui::test]
    async fn the_snapshot_shows_then_older_lines_are_asked_for(cx: &mut TestAppContext) {
        let (open, cx) = slack_log(cx).await;
        until(&open.log, cx, |l| {
            l.lines.len() == 6 && !l.loading && !l.more
        })
        .await;
        assert_eq!(seqs(&open, cx), (9115..=9120).collect::<Vec<_>>());
        let asked: Vec<Value> = sent(&open.daemon, "bridges.log")
            .into_iter()
            .map(|p| p["before"].clone())
            .collect();
        assert_eq!(asked, vec![json!(9118), json!(9115)]);
        let first = open.log.read_with(cx, |l, _| l.lines[0].clone());
        assert_eq!(first.level, "info");
        assert_eq!(first.message, "scan s-8816 dms complete, 1 event");
    }

    /// Live lines are followed while the view is at its bottom, and not once it is scrolled
    /// up. A lagged push subscribes again, and the new snapshot replaces what is shown.
    /// Live lines past the daemon's ring's size drop the oldest, which can be asked for again.
    #[gpui::test]
    async fn live_lines_are_bounded(cx: &mut TestAppContext) {
        let (open, cx) = slack_log(cx).await;
        until(&open.log, cx, |l| {
            l.lines.len() == 6 && !l.loading && !l.more
        })
        .await;
        for start in (9121..21121u64).step_by(400) {
            push(&open.daemon, start..start + 400);
            let last = start + 399;
            until(&open.log, cx, move |l| {
                l.lines.last().map(|x| x.seq) == Some(last)
            })
            .await;
        }
        let (n, first, more) = open
            .log
            .read_with(cx, |l, _| (l.lines.len(), l.lines[0].seq, l.more));
        assert!(n <= MAX_LINES, "the view holds {n} lines");
        assert_eq!((n, first), (MAX_LINES, 21120 - MAX_LINES as u64 + 1));
        assert!(more, "the dropped lines can be asked for again");
    }

    /// An older page at the bounds adds only what fits, its newest lines, and the view goes
    /// back no further.
    #[gpui::test]
    async fn an_older_page_keeps_the_view_within_its_bounds(cx: &mut TestAppContext) {
        let (open, cx) = slack_log(cx).await;
        until(&open.log, cx, |l| {
            l.lines.len() == 6 && !l.loading && !l.more
        })
        .await;
        let asked = sent(&open.daemon, "bridges.log").len();
        // Two short of full, the first after what bridges.log answers (9115 to 9117).
        open.log.update(cx, |l, _| {
            l.lines = (9118..9118 + MAX_LINES as u64 - 2)
                .map(|seq| Shown {
                    seq,
                    time: String::new(),
                    level: "info",
                    message: format!("line {seq}"),
                })
                .collect();
            l.more = true;
        });
        open.log.update(cx, |l, cx| l.older(cx));
        until(&open.log, cx, |l| !l.loading).await;
        let (n, first) = open
            .log
            .read_with(cx, |l, _| (l.lines.len(), l.lines[0].seq));
        assert_eq!((n, first), (MAX_LINES, 9116));
        assert_eq!(sent(&open.daemon, "bridges.log").len(), asked + 1);

        open.log.update(cx, |l, cx| l.older(cx));
        cx.run_until_parked();
        assert_eq!(
            sent(&open.daemon, "bridges.log").len(),
            asked + 1,
            "full: none asked"
        );
        assert_eq!(open.log.read_with(cx, |l, _| l.lines.len()), MAX_LINES);
    }

    /// Text counts too: past 5 MiB of messages, the oldest go.
    #[test]
    fn the_bounds_count_text_as_well_as_lines() {
        let line = |seq: u64| Shown {
            seq,
            time: String::new(),
            level: "",
            message: "x".repeat(1024 * 1024),
        };
        let mut lines: Vec<Shown> = (0..7).map(line).collect();
        assert_eq!(bound(&mut lines), 2);
        assert_eq!(lines[0].seq, 2);
        assert_eq!(room(&lines, &[line(9)]), 0);
        lines.pop();
        assert_eq!(room(&lines, &[line(8), line(9)]), 1);
    }

    #[gpui::test]
    async fn live_lines_follow_only_at_the_bottom_and_lagged_replaces(cx: &mut TestAppContext) {
        let (open, cx) = slack_log(cx).await;
        until(&open.log, cx, |l| {
            l.lines.len() == 6 && !l.loading && !l.more
        })
        .await;
        push(&open.daemon, 9121..9161);
        until(&open.log, cx, |l| l.lines.len() == 46).await;
        cx.run_until_parked();
        let (offset, max) = open
            .log
            .read_with(cx, |l, _| (l.scroll.offset().y, l.scroll.max_offset().y));
        assert!(max > px(0.), "the lines overflow the view");
        assert_eq!(offset, -max, "followed to the bottom");

        open.log.update(cx, |l, _| {
            l.scroll.set_offset(point(px(0.), -max + px(200.)))
        });
        push(&open.daemon, 9161..9162);
        until(&open.log, cx, |l| l.lines.len() == 47).await;
        cx.run_until_parked();
        let after = open.log.read_with(cx, |l, _| l.scroll.offset().y);
        assert_eq!(after, -max + px(200.), "scrolled up, it stays");

        send(
            &open.daemon,
            json!({"topic": "lagged", "data": {"topic": "bridge_log:slack", "missed": 9}}),
        );
        until(&open.log, cx, |l| l.lines.len() == 6 && !l.loading).await;
        assert_eq!(seqs(&open, cx), (9115..=9120).collect::<Vec<_>>());
        assert_eq!(
            sent(&open.daemon, "subscribe")
                .iter()
                .filter(|p| p["topic"] == "bridge_log:slack")
                .count(),
            2
        );
    }

    /// Search marks what it finds and says "n of m"; Enter and ⇧Enter move, wrapping. Copy
    /// copies every line shown.
    #[gpui::test]
    async fn search_moves_between_matches_and_copy_copies_what_is_shown(cx: &mut TestAppContext) {
        let (open, cx) = slack_log(cx).await;
        until(&open.log, cx, |l| {
            l.lines.len() == 6 && !l.loading && !l.more
        })
        .await;
        let search = open.log.read_with(cx, |l, _| l.search.clone());
        cx.update(|window, cx| search.update(cx, |s, cx| s.focus(window, cx)));
        cx.simulate_input("COMPLETE");
        cx.run_until_parked();
        let count = |cx: &mut VisualTestContext| open.log.read_with(cx, |l, _| l.count());
        assert_eq!(count(cx).as_deref(), Some("1 of 4"));
        cx.simulate_keystrokes("enter");
        assert_eq!(count(cx).as_deref(), Some("2 of 4"));
        cx.simulate_keystrokes("shift-enter");
        assert_eq!(count(cx).as_deref(), Some("1 of 4"));
        cx.simulate_keystrokes("shift-enter");
        assert_eq!(count(cx).as_deref(), Some("4 of 4"), "it wraps");
        assert!(has_dialog(cx), "Enter is the search's, not the dialog's");

        click(cx, "log-copy");
        let copied = cx
            .read_from_clipboard()
            .and_then(|c| c.text())
            .unwrap_or_default();
        assert_eq!(copied.lines().count(), 6);
        // Its time is the system's: the rest is as shown.
        assert!(
            copied.contains("  warn   conversations.history 429 too many requests, retry in 2 s\n"),
            "{copied}"
        );
    }
}
