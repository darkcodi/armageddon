//! A pin's blocks as frame `pins` draws them: stat, progress, chart, list, choice, table,
//! checklist and buttons. Every word is the source's, drawn as written; none is a link.

use std::cmp::Ordering;

use armageddon_proto::local_api::pins::{
    Align, Bar, BarState, Block, ButtonIcon, Buttons, Cell, Chart, ChartStyle, Checklist, Choice,
    Fact, Flow, Glyph, List, Marker, Pill, Pin, Press, Stat, Table,
};
use gpui::{
    AnyElement, App, Context, FontWeight, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, StyledText,
    TextRun, Window, canvas, div, prelude::FluentBuilder as _, px, relative,
};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};
use jiff::tz::TimeZone;

use super::{Pins, t, visible};
use crate::assets::SANS;
use crate::chart::{Look, Plot, Series};
use crate::theme::States;
use crate::ui::{self, ButtonHeight, ButtonKind, ButtonState, StyledExt as _};

/// Whether this build draws `block`. An unknown block, and the charts the next item draws
/// (bar and area), are left out.
pub(super) fn drawn(block: &Block) -> bool {
    match block {
        Block::Stat { .. }
        | Block::Progress { .. }
        | Block::List(_)
        | Block::Choice(_)
        | Block::Table(_)
        | Block::Checklist(_)
        | Block::Buttons(_) => true,
        Block::Pills { .. }
        | Block::Chart(_)
        | Block::Facts { .. }
        | Block::Text { .. }
        | Block::Section { .. }
        | Block::Input { .. }
        | Block::Flow(_) => true,
        Block::Unknown => false,
    }
}

/// The space above `block`, after `previous`: more between two questions and before a chart
/// under a bar, as the frame has them.
pub(super) fn gap(previous: Option<&Block>, block: &Block) -> f32 {
    match (previous, block) {
        (Some(Block::Choice(_)), Block::Choice(_)) => 20.,
        (Some(Block::Progress { .. }), Block::Chart(_)) => 20.,
        (Some(Block::Stat { .. }), Block::Progress { .. }) => 16.,
        (Some(Block::Section { .. }), Block::Section { .. }) => 8.,
        _ => 12.,
    }
}

pub(super) fn draw(
    view: &mut Pins,
    pin: &Pin,
    i: usize,
    ready: bool,
    window: &mut Window,
    cx: &mut Context<Pins>,
) -> AnyElement {
    let at = format!("pin-{}-{i}", pin.id.as_str());
    match &pin.blocks[i] {
        Block::Stat { stats } => stat(stats, &at, cx),
        Block::Progress { bars } => progress(bars, cx),
        Block::Chart(c) if c.style == ChartStyle::Bar => bars(c, cx),
        Block::Chart(c) => chart(c, cx),
        Block::Pills { pills } => self::pills(pills, &at, cx),
        Block::Facts { facts } => self::facts(facts, window, cx),
        Block::Text { markdown } => text(markdown, &at, cx),
        Block::Section { title, open, lines } => {
            section(view, pin, i, (title, *open, lines), &at, window, cx)
        }
        Block::Input {
            placeholder,
            button,
            ..
        } => input(view, pin, i, (placeholder, button), ready, &at, window, cx),
        Block::Flow(f) => flow(f, cx),
        Block::List(l) => list(l, &at, cx),
        Block::Choice(c) => choice(view, pin, i, c, ready, &at, cx),
        Block::Table(table) => self::table(view, pin, i, table, &at, window, cx),
        Block::Checklist(c) => checklist(view, pin, i, c, ready, &at, window, cx),
        Block::Buttons(b) => buttons(view, pin, i, b, ready, &at, cx),
        _ => div().into_any_element(),
    }
}

/// A button's words, kept for the tests as drawn.
fn label(s: &str) -> String {
    let s = visible(s);
    #[cfg(test)]
    super::tests::probe::put(&s);
    s
}

fn selector(s: String) -> impl Fn() -> String {
    move || s.clone()
}

/// Big figures: one beside its note ("910 ms up from 420 ms"), or several side by side, each
/// with its label above and its note under.
fn stat(stats: &[Stat], at: &str, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let (fg, muted) = (theme.foreground, theme.muted_foreground);
    let figure = |s: &Stat| {
        // A unit of words ("of 22") is quieter than the figure; a measure ("ms") is part of it.
        let (inline, of) = match s.unit.as_deref() {
            Some(u) if u.contains(char::is_whitespace) => (None, Some(u)),
            Some(u) => (Some(u), None),
            None => (None, None),
        };
        let value = match inline {
            Some(u) => format!("{} {u}", s.value),
            None => s.value.clone(),
        };
        h_flex()
            .items_baseline()
            .child(
                t(28., 600, fg, visible(&value))
                    .line_height(px(32.))
                    .tabular(),
            )
            .children(of.map(|of| t(15., 400, muted, visible(&format!(" {of}")))))
    };
    if let [one] = stats
        && one.label.is_none()
    {
        return h_flex()
            .items_baseline()
            .flex_wrap()
            .gap(px(12.))
            .child(figure(one))
            .children(
                one.note
                    .as_ref()
                    .map(|n| t(12., 400, muted, visible(n)).line_height(px(16.))),
            )
            .into_any_element();
    }
    h_flex()
        .items_start()
        .flex_wrap()
        .gap_x(px(40.))
        .gap_y(px(16.))
        .children(stats.iter().enumerate().map(|(n, s)| {
            v_flex()
                .debug_selector(selector(format!("{at}-stat-{n}")))
                .children(s.label.as_ref().map(|l| {
                    t(12., 400, muted, visible(l))
                        .line_height(px(16.))
                        .mb(px(4.))
                }))
                .child(figure(s))
                .children(
                    s.note
                        .as_ref()
                        .map(|n| t(12., 400, muted, visible(n)).line_height(px(16.))),
                )
        }))
        .into_any_element()
}

/// Bars of done out of total: green for done, blue for running, with words under their ends.
fn progress(bars: &[Bar], cx: &App) -> AnyElement {
    let theme = cx.theme();
    let states = States::current(cx);
    let (fg, muted, track) = (theme.foreground, theme.muted_foreground, theme.border);
    v_flex()
        .gap(px(20.))
        .children(bars.iter().map(|b| {
            let fill = match b.state {
                BarState::Done => states.good.solid.0,
                BarState::Working => states.working.solid.0,
            };
            let part = if b.total == 0 {
                0.
            } else {
                (b.done.min(b.total) as f32 / b.total as f32).clamp(0., 1.)
            };
            let count = match &b.unit {
                Some(u) => format!("{} of {} {u}", b.done, b.total),
                None => format!("{} of {}", b.done, b.total),
            };
            v_flex()
                .children(b.label.as_ref().map(|l| {
                    h_flex()
                        .justify_between()
                        .gap(px(8.))
                        .mb(px(8.))
                        .child(t(13., 500, fg, visible(l)).min_w_0())
                        .child(t(13., 400, muted, visible(&count)).tabular())
                }))
                .child(
                    div()
                        .w_full()
                        .h(px(4.))
                        .rounded(px(2.))
                        .bg(track)
                        .child(div().h_full().w(relative(part)).rounded(px(2.)).bg(fill)),
                )
                .when(b.start.is_some() || b.end.is_some(), |s| {
                    s.child(
                        h_flex()
                            .justify_between()
                            .gap(px(8.))
                            .mt(px(8.))
                            .child(t(
                                12.,
                                400,
                                muted,
                                visible(b.start.as_deref().unwrap_or("")),
                            ))
                            .child(t(12., 400, muted, visible(b.end.as_deref().unwrap_or("")))),
                    )
                })
        }))
        .into_any_element()
}

/// A series over time. Without a caption, its axes' words, a filled line and a 156 px plot
/// (On-call); with one, a baseline, the bare line and its guide, the caption under it
/// (Sprint).
fn chart(c: &Chart, cx: &App) -> AnyElement {
    let points: Vec<(jiff::Timestamp, f64)> = c
        .points
        .iter()
        .filter_map(|p| Some((p.at.as_jiff(), p.value.as_f64()?)))
        .collect();
    let guide: Vec<(jiff::Timestamp, f64)> = c
        .guide
        .iter()
        .filter_map(|p| Some((p.at.as_jiff(), p.value.as_f64()?)))
        .collect();
    // The span is the series' own, and the guide's.
    let times = points.iter().chain(&guide).map(|p| p.0);
    let (Some(start), Some(end)) = (times.clone().min(), times.max()) else {
        return div().into_any_element();
    };
    let series = Series {
        start,
        end,
        points,
        guide,
        threshold: c.threshold.as_ref().and_then(|t| t.as_f64()),
        marks: c
            .marks
            .iter()
            .map(|m| (m.at.as_jiff(), visible(&m.label)))
            .collect(),
        unit: c.unit.clone(),
    };
    let look = match (c.style, &c.caption) {
        // An area: its fill to a baseline, the caption under it.
        (ChartStyle::Area, _) => Look {
            height: 88.,
            top: 4.,
            bottom: 84.,
            axes: false,
            fill: true,
            across: 4.,
            label: 12.,
            quiet: true,
        },
        (_, None) => Look {
            height: 156.,
            top: 12.,
            bottom: 132.,
            axes: true,
            fill: true,
            across: 4.,
            label: 12.,
            quiet: true,
        },
        (_, Some(_)) => Look {
            height: 78.,
            top: 4.,
            bottom: 72.,
            axes: false,
            fill: false,
            across: 4.,
            label: 12.,
            quiet: true,
        },
    };
    let mut plot = Plot::of(&series, look, &TimeZone::system(), cx);
    // The latest point's ring is the pin's surface.
    plot.colors.background = States::current(cx).surface.0;
    let subtle = States::current(cx).foreground_subtle.0;
    v_flex()
        .w_full()
        .child(
            div().w_full().h(px(look.height)).child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, cx| plot.paint(bounds, window, cx),
                )
                .size_full(),
            ),
        )
        .children(c.caption.as_ref().map(|cap| {
            h_flex()
                .justify_between()
                .gap(px(8.))
                .mt(px(4.))
                .child(t(
                    12.,
                    400,
                    subtle,
                    visible(cap.start.as_deref().unwrap_or("")),
                ))
                .child(t(
                    12.,
                    400,
                    subtle,
                    visible(cap.end.as_deref().unwrap_or("")),
                ))
        }))
        .into_any_element()
}

/// A state's glyph, as DESIGN draws it.
pub(super) fn glyph(g: Glyph, id: String, cx: &App) -> AnyElement {
    glyph_sized(g, id, 16, cx)
}

/// [`glyph`] at `side`; a pill's are 14, and its ok is a bare check (frame pins-blocks).
fn glyph_sized(g: Glyph, id: String, side: u32, cx: &App) -> AnyElement {
    let states = States::current(cx);
    let muted = cx.theme().muted_foreground;
    let inner = match g {
        Glyph::Ok => ui::icon(
            if side < 16 { "check" } else { "circle-check" },
            side,
            states.good.foreground.0,
        )
        .into_any_element(),
        Glyph::Failed => ui::icon("circle-x", side, states.failed.foreground.0).into_any_element(),
        Glyph::Working => ui::spinner_sized(
            SharedString::from(id),
            states.working.solid.0,
            side as f32 - 2.,
        )
        .into_any_element(),
        Glyph::Waiting => ui::icon("clock", side, muted).into_any_element(),
        Glyph::NeedsYou => ui::dot(states.needs_you.solid.0).into_any_element(),
        Glyph::Degraded => {
            ui::icon("circle-dashed", side, states.degraded.foreground.0).into_any_element()
        }
        Glyph::Alert => ui::icon("bell-ring", side, states.failed.foreground.0).into_any_element(),
        Glyph::Unknown => div().into_any_element(),
    };
    ui::glyph_box().child(inner).into_any_element()
}

/// `text` with its `code` spans in mono, wrapping as one paragraph.
fn spans(text: &str, size: f32, color: Hsla, cx: &App) -> AnyElement {
    let text = visible(text);
    #[cfg(test)]
    super::tests::probe::put(&text);
    let mut words = String::new();
    let mut runs = Vec::new();
    let parts: Vec<&str> = text.split('`').collect();
    let unpaired = parts.len().is_multiple_of(2);
    for (n, part) in parts.iter().enumerate() {
        // A backtick with no partner stays as written.
        let open = unpaired && n + 1 == parts.len();
        let code = n % 2 == 1 && !open;
        let part = if open {
            format!("`{part}")
        } else {
            (*part).to_owned()
        };
        if part.is_empty() {
            continue;
        }
        let mut font = if code {
            ui::mono_font()
        } else {
            gpui::font(SANS)
        };
        font.weight = FontWeight::NORMAL;
        font.fallbacks = Some(crate::assets::fallbacks());
        words.push_str(&part);
        runs.push(TextRun {
            len: part.len(),
            font,
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        });
    }
    let _ = cx;
    div()
        .min_w_0()
        .text_size(px(size))
        .line_height(px(20.))
        .child(StyledText::new(SharedString::from(words)).with_runs(runs))
        .into_any_element()
}

/// Lines with a glyph, a number or a bullet, and a side note. One line with a glyph is the
/// pin's alert line ("🔔 Alert firing since 11:02 · /payments/authorize leads").
fn list(l: &List, at: &str, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let states = States::current(cx);
    let (fg, muted, subtle) = (
        theme.foreground,
        theme.muted_foreground,
        states.foreground_subtle.0,
    );
    if let (Marker::Glyph, [one]) = (l.marker, l.items.as_slice()) {
        return h_flex()
            .gap(px(8.))
            .min_w_0()
            .flex_wrap()
            .children(one.glyph.map(|g| glyph(g, format!("{at}-g0"), cx)))
            .child(spans(&one.text, 13., fg, cx))
            .children(
                one.note
                    .as_ref()
                    .map(|n| t(13., 400, muted, visible(&format!("· {n}")))),
            )
            .into_any_element();
    }
    v_flex()
        .children(l.items.iter().enumerate().map(|(n, item)| {
            let marker = match l.marker {
                Marker::Glyph => item
                    .glyph
                    .map(|g| glyph(g, format!("{at}-g{n}"), cx))
                    .unwrap_or_else(|| ui::glyph_box().into_any_element()),
                Marker::Number => t(13., 400, subtle, (n + 1).to_string())
                    .tabular()
                    .w(px(20.))
                    .flex_none()
                    .into_any_element(),
                Marker::Bullet => t(13., 400, subtle, "•")
                    .w(px(20.))
                    .flex_none()
                    .into_any_element(),
            };
            let glyphs = l.marker == Marker::Glyph;
            h_flex()
                .debug_selector(selector(format!("{at}-item-{n}")))
                .items_start()
                .gap(px(if glyphs { 10. } else { 4. }))
                .py(px(if glyphs { 6. } else { 4. }))
                .when(glyphs && n > 0, |s| {
                    s.border_t_1().border_color(theme.border)
                })
                .child(marker)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(spans(&item.text, 13., fg, cx)),
                )
                // A note takes at most half the row, so the item's words keep theirs.
                .children(item.note.as_ref().map(|note| {
                    t(12., 400, muted, visible(note))
                        .debug_selector(selector(format!("{at}-item-{n}-note")))
                        .pl(px(8.))
                        .max_w(relative(0.5))
                        .min_w_0()
                        .truncate()
                }))
        }))
        .into_any_element()
}

/// "✓ You chose Half-even", in place of choices made.
fn chosen(words: &str, cx: &App) -> gpui::Div {
    let theme = cx.theme();
    h_flex()
        .gap(px(8.))
        .min_w_0()
        .child(ui::icon("check", 16, States::current(cx).good.foreground.0))
        .child(t(13., 400, theme.muted_foreground, "You chose"))
        .child(t(13., 400, theme.foreground, visible(words)).min_w_0())
}

/// A question and its choices; once chosen, what you chose and Change.
fn choice(
    view: &mut Pins,
    pin: &Pin,
    i: usize,
    c: &Choice,
    ready: bool,
    at: &str,
    cx: &mut Context<Pins>,
) -> AnyElement {
    let fg = cx.theme().foreground;
    let changing = view
        .local
        .get(&pin.id)
        .is_some_and(|l| l.changing.contains(&i));
    let made = c
        .chosen
        .and_then(|n| c.choices.get(n as usize))
        .filter(|_| !changing);
    let question = t(13., 400, fg, visible(&c.question)).mb(px(8.));
    let answer = match made {
        Some(words) => {
            let change = format!("{at}-change");
            let pin_id = pin.id.clone();
            chosen(words, cx)
                .child(
                    ui::button(
                        SharedString::from(change.clone()),
                        "Change",
                        ButtonKind::Link,
                        ButtonHeight::Regular,
                        state(ready),
                        cx,
                    )
                    .debug_selector(selector(change))
                    .when(ready, |b| {
                        b.on_click(cx.listener(move |this, _, _, cx| {
                            this.local
                                .entry(pin_id.clone())
                                .or_default()
                                .changing
                                .insert(i);
                            cx.notify();
                        }))
                    }),
                )
                .into_any_element()
        }
        None => {
            let pressing = view.local.get(&pin.id).and_then(|l| l.pressing) == Some(i);
            h_flex()
                .gap(px(8.))
                .flex_wrap()
                .children(c.choices.iter().enumerate().map(|(n, words)| {
                    let id = format!("{at}-choice-{n}");
                    let target = pin.clone();
                    let st = if pressing {
                        ButtonState::Disabled
                    } else {
                        state(ready)
                    };
                    ui::button(
                        SharedString::from(id.clone()),
                        label(words),
                        ButtonKind::Secondary,
                        ButtonHeight::Regular,
                        st,
                        cx,
                    )
                    .debug_selector(selector(id))
                    .when(st == ButtonState::Ready, |b| {
                        b.on_click(cx.listener(move |this, _, _, cx| {
                            this.press(&target, i, Press::Choose { index: n as u32 }, cx)
                        }))
                    })
                }))
                .into_any_element()
        }
    };
    v_flex().child(question).child(answer).into_any_element()
}

fn state(ready: bool) -> ButtonState {
    if ready {
        ButtonState::Ready
    } else {
        ButtonState::Disabled
    }
}

/// The rows in the order shown: as they came, or by the column you sorted.
pub(super) fn rows(table: &Table, sort: Option<(usize, bool)>) -> Vec<&Vec<Cell>> {
    let mut rows: Vec<&Vec<Cell>> = table.rows.iter().collect();
    if let Some((column, descending)) = sort {
        let key = |r: &Vec<Cell>| {
            r.get(column)
                .map(|c| c.text.to_lowercase())
                .unwrap_or_default()
        };
        rows.sort_by(|a, b| {
            let o = natural(&key(a), &key(b));
            if descending { o.reverse() } else { o }
        });
    }
    rows
}

/// Text order with runs of digits as numbers: "2 of 2" after "10 of 2"? No: "2" before "10".
fn natural(a: &str, b: &str) -> Ordering {
    let split = |s: &str| -> Vec<(bool, String)> {
        let mut parts: Vec<(bool, String)> = Vec::new();
        for c in s.chars() {
            let digit = c.is_ascii_digit();
            match parts.last_mut() {
                Some((d, p)) if *d == digit => p.push(c),
                _ => parts.push((digit, c.to_string())),
            }
        }
        parts
    };
    let (a, b) = (split(a), split(b));
    for (x, y) in a.iter().zip(&b) {
        let o = match (x, y) {
            ((true, x), (true, y)) => {
                let (x, y) = (x.trim_start_matches('0'), y.trim_start_matches('0'));
                x.len().cmp(&y.len()).then_with(|| x.cmp(y))
            }
            ((_, x), (_, y)) => x.cmp(y),
        };
        if o != Ordering::Equal {
            return o;
        }
    }
    a.len().cmp(&b.len())
}

/// Table `i` of the pin sorted by column `c`: ascending, then the other way.
fn sort_by(view: &mut Pins, pin: &armageddon_proto::local_api::PinId, i: usize, c: usize) {
    let sorts = &mut view.local.entry(pin.clone()).or_default().sorts;
    let next = match sorts.get(&i) {
        Some((s, d)) if *s == c => (c, !d),
        _ => (c, false),
    };
    sorts.insert(i, next);
}

/// A compact table: a sortable column sorts on a click, Enter or Space, here only.
fn table(
    view: &mut Pins,
    pin: &Pin,
    i: usize,
    table: &Table,
    at: &str,
    window: &mut Window,
    cx: &mut Context<Pins>,
) -> AnyElement {
    let theme = cx.theme();
    let (fg, muted, head, rule) = (
        theme.foreground,
        theme.muted_foreground,
        theme.table_head_foreground,
        theme.border,
    );
    let chosen = view
        .local
        .get(&pin.id)
        .and_then(|l| l.sorts.get(&i).copied());
    let sort = chosen.or_else(|| table.sort.map(|s| (s.column as usize, s.descending)));
    // Each column takes room as its widest words do.
    let weights: Vec<f32> = (0..table.columns.len())
        .map(|c| {
            let widest = table
                .rows
                .iter()
                .filter_map(|r| r.get(c))
                .map(|cell| {
                    cell.text.chars().count()
                        + cell.lead.as_ref().map_or(0, |l| l.chars().count() + 1)
                        + usize::from(cell.glyph.is_some()) * 3
                })
                .chain(std::iter::once(table.columns[c].label.chars().count()))
                .max()
                .unwrap_or(1);
            widest.max(6) as f32
        })
        .collect();
    let cell_box = |c: usize, align: Align| {
        let mut b = h_flex()
            .flex_basis(px(0.))
            .min_w_0()
            .gap(px(6.))
            .when(c > 0, |s| s.pl(px(12.)))
            .when(align == Align::End, |s| s.justify_end());
        b.style().flex_grow = Some(weights[c]);
        b
    };
    let pin_id = pin.id.clone();
    // A sortable column's head is a tab stop: a click, Enter or Space sorts by it.
    let focus: Vec<Option<gpui::FocusHandle>> = table
        .columns
        .iter()
        .enumerate()
        .map(|(c, col)| {
            col.sortable
                .then(|| view.handle(format!("{at}-col-{c}"), cx))
        })
        .collect();
    let surface = States::current(cx).surface.0;
    let header = h_flex()
        .pb(px(8.))
        .children(table.columns.iter().enumerate().map(|(c, col)| {
            let id = format!("{at}-col-{c}");
            let arrow = sort.filter(|(s, _)| *s == c).map(|(_, d)| {
                // Descending points down, as the frame's "Waiting on ↓".
                let way = if d { "down" } else { "up" };
                div()
                    .debug_selector({
                        let s = format!("{id}-{way}");
                        move || s.clone()
                    })
                    .child(ui::icon(&format!("arrow-{way}"), 12, head))
            });
            let label = h_flex()
                .relative()
                .min_w_0()
                .gap(px(4.))
                .rounded(px(4.))
                .id(SharedString::from(id.clone()))
                .debug_selector(selector(id))
                .child(t(12., 500, head, visible(&col.label)).whitespace_nowrap())
                .children(arrow);
            let label = if let Some(focus) = &focus[c] {
                let pin_id = pin_id.clone();
                label
                    .track_focus(focus)
                    .when(ui::ring_shown(focus, window), |s| {
                        s.child(ui::focus_ring_over(4., surface, cx))
                    })
                    .cursor_pointer()
                    .on_key_down(cx.listener({
                        let pin_id = pin_id.clone();
                        move |this, e: &gpui::KeyDownEvent, _, cx| {
                            if e.keystroke.modifiers.modified() || e.is_held {
                                return;
                            }
                            if matches!(e.keystroke.key.as_str(), "enter" | "space") {
                                sort_by(this, &pin_id, i, c);
                                cx.stop_propagation();
                                cx.notify();
                            }
                        }
                    }))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        sort_by(this, &pin_id, i, c);
                        cx.notify();
                    }))
                    .into_any_element()
            } else {
                label.into_any_element()
            };
            cell_box(c, col.align).child(label)
        }));
    let body = rows(table, sort).into_iter().enumerate().map(|(r, row)| {
        h_flex()
            .py(px(8.))
            .border_t_1()
            .border_color(rule)
            .children(
                row.iter()
                    .enumerate()
                    .take(table.columns.len())
                    .map(|(c, cell)| {
                        let align = table.columns[c].align;
                        cell_box(c, align)
                            .children(cell.glyph.map(|g| glyph(g, format!("{at}-r{r}c{c}"), cx)))
                            .children(
                                cell.lead
                                    .as_ref()
                                    .map(|l| t(13., 400, muted, visible(l)).tabular().flex_none()),
                            )
                            .child(
                                t(13., 400, fg, visible(&cell.text))
                                    .min_w_0()
                                    .truncate()
                                    .when(align == Align::End, |s| s.tabular()),
                            )
                    }),
            )
    });
    v_flex()
        .w_full()
        .child(header)
        .children(body)
        .into_any_element()
}

/// Items to tick; each tick answers the owner and waits on no one.
#[allow(clippy::too_many_arguments)]
fn checklist(
    view: &mut Pins,
    pin: &Pin,
    i: usize,
    c: &Checklist,
    ready: bool,
    at: &str,
    window: &mut Window,
    cx: &mut Context<Pins>,
) -> AnyElement {
    let theme = cx.theme();
    let states = States::current(cx);
    let (fg, muted, subtle) = (
        theme.foreground,
        theme.muted_foreground,
        states.foreground_subtle.0,
    );
    let surface = states.surface.0;
    let mut items = Vec::new();
    for item in &c.items {
        let id = format!("{at}-tick-{}", item.id.as_str());
        let focus = view.handle(id.clone(), cx);
        let target = pin.clone();
        let (tick, done) = (item.id.clone(), item.done);
        let on: ui::OnChoice = {
            let view = cx.entity().downgrade();
            Box::new(move |_, cx| {
                let (target, tick) = (target.clone(), tick.clone());
                let _ = view.update(cx, |this, cx| {
                    this.press(
                        &target,
                        i,
                        Press::Tick {
                            item: tick,
                            done: !done,
                        },
                        cx,
                    )
                });
            })
        };
        let choice = if ready {
            ui::Choice::Ready
        } else {
            ui::Choice::Disabled
        };
        let box_ = ui::checkbox(
            SharedString::from(id.clone()),
            ui::ChoiceAt {
                on: item.done,
                choice,
                focus: &focus,
                surface,
            },
            on,
            window,
            cx,
        );
        items.push(
            h_flex()
                .items_start()
                .gap(px(10.))
                .py(px(4.))
                .debug_selector(selector(id.clone()))
                .child(div().mt(px(2.)).child(box_))
                .child(
                    t(
                        13.,
                        400,
                        if item.done { muted } else { fg },
                        visible(&item.text),
                    )
                    .flex_1()
                    .min_w_0(),
                )
                // As a list's: at most half the row, so the item's words keep theirs.
                .children(item.note.as_ref().map(|n| {
                    t(12., 400, subtle, visible(n))
                        .debug_selector(selector(format!("{id}-note")))
                        .pl(px(8.))
                        .max_w(relative(0.5))
                        .min_w_0()
                        .truncate()
                })),
        );
    }
    v_flex().children(items).into_any_element()
}

/// A row of buttons; awaiting ones, once pressed, say what you chose.
fn buttons(
    view: &mut Pins,
    pin: &Pin,
    i: usize,
    b: &Buttons,
    ready: bool,
    at: &str,
    cx: &mut Context<Pins>,
) -> AnyElement {
    if b.awaits
        && let Some(button) = b
            .pressed
            .as_ref()
            .and_then(|p| b.buttons.iter().find(|x| &x.id == p))
    {
        return chosen(&button.label, cx).into_any_element();
    }
    let pressing = view.local.get(&pin.id).and_then(|l| l.pressing) == Some(i);
    let fg = cx.theme().foreground;
    h_flex()
        .gap(px(8.))
        .flex_wrap()
        .children(b.buttons.iter().map(|button| {
            let id = format!("{at}-button-{}", button.id.as_str());
            let st = if pressing {
                ButtonState::Busy
            } else {
                state(ready)
            };
            let kind = if button.primary {
                ButtonKind::Primary
            } else {
                ButtonKind::Secondary
            };
            let target = pin.clone();
            let press = button.id.clone();
            let words = label(&button.label);
            // An icon goes before the words (frame pins-blocks): the words then follow it as a
            // child, the library drawing its own label first. Busy shows its spinner instead.
            let icon = button.icon == Some(ButtonIcon::Refresh) && st != ButtonState::Busy;
            let faded = if st == ButtonState::Disabled {
                fg.opacity(ui::DISABLED_OPACITY)
            } else {
                fg
            };
            ui::button(
                SharedString::from(id.clone()),
                if icon { String::new() } else { words.clone() },
                kind,
                ButtonHeight::Regular,
                st,
                cx,
            )
            .debug_selector(selector(id.clone()))
            .when(icon, |b| {
                b.accessibility_label(SharedString::from(words.clone()))
                    .child(
                        h_flex()
                            .gap(px(6.))
                            .child(
                                div()
                                    .debug_selector(selector(format!("{id}-icon")))
                                    .child(ui::icon("refresh-cw", 16, faded)),
                            )
                            .child(words.clone()),
                    )
            })
            .when(st == ButtonState::Ready, |b| {
                b.on_click(cx.listener(move |this, _, _, cx| {
                    this.press(&target, i, Press::Button { id: press.clone() }, cx)
                }))
            })
        }))
        .into_any_element()
}

/// Bars from 0, grey but the accent's, the caption under them (frame pins-blocks).
fn bars(c: &Chart, cx: &App) -> AnyElement {
    let values: Vec<f64> = c
        .points
        .iter()
        .map(|p| p.value.as_f64().filter(|v| v.is_finite()).unwrap_or(0.))
        .collect();
    let accent = c.accent.map(usize::from);
    let theme = cx.theme();
    let (grey, hot, grid) = (theme.chart_4.opacity(0.55), theme.chart_1, theme.chart_grid);
    let subtle = States::current(cx).foreground_subtle.0;
    let (top, bottom) = (4., 84.);
    let paint = move |bounds: gpui::Bounds<gpui::Pixels>, window: &mut Window| {
        let o = bounds.origin;
        let width = f32::from(bounds.size.width);
        let n = values.len().max(1) as f32;
        let gap = (width / n / 3.).min(8.);
        let each = ((width - gap * (n - 1.)) / n).max(1.);
        let most = values.iter().copied().fold(0., f64::max);
        window.paint_quad(gpui::fill(
            gpui::Bounds::new(
                gpui::point(o.x, o.y + px(bottom)),
                gpui::size(bounds.size.width, px(1.)),
            ),
            grid,
        ));
        for (n, v) in values.iter().enumerate() {
            let part = if most > 0. { (v / most) as f32 } else { 0. };
            // A bar of no height, or below 0, isn't drawn.
            let height = (bottom - top) * part.min(1.);
            if height <= 0. {
                continue;
            }
            let x = o.x + px(n as f32 * (each + gap));
            let at = gpui::Bounds::new(
                gpui::point(x, o.y + px(bottom - height)),
                gpui::size(px(each), px(height)),
            );
            let color = if accent == Some(n) { hot } else { grey };
            #[cfg(test)]
            super::tests::probe::bar(at, color);
            window.paint_quad(gpui::fill(at, color).corner_radii(px(3.0_f32.min(height / 2.))));
        }
    };
    v_flex()
        .w_full()
        .child(
            div().w_full().h(px(88.)).child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, _| paint(bounds, window),
                )
                .size_full(),
            ),
        )
        .children(c.caption.as_ref().map(|cap| {
            h_flex()
                .justify_between()
                .gap(px(8.))
                .mt(px(4.))
                .child(t(
                    12.,
                    400,
                    subtle,
                    visible(cap.start.as_deref().unwrap_or("")),
                ))
                .child(t(
                    12.,
                    400,
                    subtle,
                    visible(cap.end.as_deref().unwrap_or("")),
                ))
        }))
        .into_any_element()
}

/// Sources and states, each in a pill: "✓ Slack", "◌ GitLab rate-limited".
fn pills(pills: &[Pill], at: &str, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let (fg, muted, fill) = (theme.foreground, theme.muted_foreground, theme.secondary);
    h_flex()
        .flex_wrap()
        .gap(px(8.))
        .children(pills.iter().enumerate().map(|(n, p)| {
            h_flex()
                .flex_none()
                .h(px(24.))
                .pl(px(8.))
                .pr(px(10.))
                .gap(px(6.))
                .rounded(px(12.))
                .bg(fill)
                .child(glyph_sized(p.glyph, format!("{at}-p{n}"), 14, cx))
                .child(t(12., 400, fg, visible(&p.label)).whitespace_nowrap())
                .children(
                    p.note
                        .as_ref()
                        .map(|note| t(12., 400, muted, visible(note)).whitespace_nowrap()),
                )
        }))
        .into_any_element()
}

/// Labels and values, the labels in a column as wide as the widest, 24 before the values.
fn facts(facts: &[Fact], window: &mut Window, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let (fg, muted) = (theme.foreground, theme.muted_foreground);
    let widest = facts
        .iter()
        .map(|f| {
            let words = visible(&f.label);
            let run = TextRun {
                len: words.len(),
                font: gpui::font(SANS),
                color: muted,
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            f32::from(
                window
                    .text_system()
                    .shape_line(SharedString::from(words), px(13.), &[run], None)
                    .width,
            )
        })
        .fold(0., f32::max);
    v_flex()
        .gap(px(6.))
        .children(facts.iter().map(|f| {
            h_flex()
                .items_start()
                .child(
                    t(13., 400, muted, visible(&f.label))
                        .w(px(widest.ceil() + 24.))
                        .flex_none(),
                )
                .child(
                    t(13., 400, fg, visible(&f.value))
                        .flex_1()
                        .min_w_0()
                        .when(f.mono, |s| s.mono()),
                )
        }))
        .into_any_element()
}

/// A text block's parts: paragraphs and lists, as [`text`] draws them.
#[derive(Debug, PartialEq)]
pub(super) enum Part {
    Paragraph(String),
    Bullets(Vec<String>),
    Numbered(Vec<String>),
}

/// `markdown` in its parts. A blank line ends a paragraph or a list; a line "- ", "* " or "1. "
/// is a list's item; any other line break joins with a space. Inline marks are read later.
pub(super) fn parts(markdown: &str) -> Vec<Part> {
    let mut parts: Vec<Part> = Vec::new();
    let mut open = false;
    for line in markdown.split('\n') {
        let line = line.trim();
        if line.is_empty() {
            open = false;
            continue;
        }
        let bullet = line.strip_prefix("- ").or_else(|| line.strip_prefix("* "));
        let number = line
            .split_once(". ")
            .filter(|(n, _)| !n.is_empty() && n.len() <= 3 && n.chars().all(|c| c.is_ascii_digit()))
            .map(|(_, rest)| rest);
        match (bullet, number, parts.last_mut()) {
            (Some(item), _, Some(Part::Bullets(items))) if open => items.push(item.to_owned()),
            (Some(item), _, _) => parts.push(Part::Bullets(vec![item.to_owned()])),
            (None, Some(item), Some(Part::Numbered(items))) if open => items.push(item.to_owned()),
            (None, Some(item), _) => parts.push(Part::Numbered(vec![item.to_owned()])),
            (None, None, Some(Part::Paragraph(p))) if open => {
                p.push(' ');
                p.push_str(line);
            }
            // A list item's next line is more of it.
            (None, None, Some(Part::Bullets(items) | Part::Numbered(items))) if open => {
                if let Some(last) = items.last_mut() {
                    last.push(' ');
                    last.push_str(line);
                }
            }
            (None, None, _) => parts.push(Part::Paragraph(line.to_owned())),
        }
        open = true;
    }
    parts
}

/// One paragraph's words, its **bold**, *italic* and `code` read: nothing else is.
fn rich(src: &str, color: Hsla, cx: &App) -> AnyElement {
    let mut words = String::new();
    let mut runs = Vec::new();
    let pieces = crate::inbox::markdown::inline(src);
    for piece in &pieces {
        let shown = visible(&piece.text);
        if shown.is_empty() {
            continue;
        }
        let mut font = if piece.look.code {
            ui::mono_font()
        } else {
            gpui::font(SANS)
        };
        font.weight = if piece.look.bold {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::NORMAL
        };
        if piece.look.italic {
            font.style = gpui::FontStyle::Italic;
        }
        font.fallbacks = Some(crate::assets::fallbacks());
        words.push_str(&shown);
        runs.push(TextRun {
            len: shown.len(),
            font,
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        });
    }
    #[cfg(test)]
    {
        super::tests::probe::put(&words);
        super::tests::probe::runs(&pieces);
    }
    let _ = cx;
    div()
        .min_w_0()
        .text_size(px(13.))
        .line_height(px(20.))
        .child(StyledText::new(SharedString::from(words)).with_runs(runs))
        .into_any_element()
}

/// Markdown's subset: paragraphs, bullet and numbered lists, bold, italic and code.
fn text(markdown: &str, at: &str, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let (fg, muted) = (theme.foreground, theme.muted_foreground);
    // The frame's list: its words 16 in, after a 4 px dot (or the item's number), muted.
    let item = |marker: AnyElement, words: &str| {
        h_flex()
            .items_start()
            .child(h_flex().flex_none().min_w(px(16.)).pr(px(4.)).child(marker))
            .child(div().flex_1().min_w_0().child(rich(words, fg, cx)))
    };
    let dot = || {
        div()
            .ml(px(4.))
            .mt(px(8.))
            .size(px(4.))
            .rounded_full()
            .bg(muted)
            .into_any_element()
    };
    let number = |n: usize| {
        t(13., 400, muted, format!("{n}."))
            .line_height(px(20.))
            .tabular()
            .into_any_element()
    };
    v_flex()
        .gap(px(8.))
        .children(parts(markdown).into_iter().enumerate().map(|(n, part)| {
            let part = match part {
                Part::Paragraph(p) => rich(&p, fg, cx),
                Part::Bullets(items) => v_flex()
                    .children(items.iter().map(|w| item(dot(), w)))
                    .into_any_element(),
                Part::Numbered(items) => v_flex()
                    .children(
                        items
                            .iter()
                            .enumerate()
                            .map(|(n, w)| item(number(n + 1), w)),
                    )
                    .into_any_element(),
            };
            div()
                .debug_selector(selector(format!("{at}-part-{n}")))
                .child(part)
        }))
        .into_any_element()
}

/// A titled group of lines, open or folded here: "› Ruled out 2".
#[allow(clippy::too_many_arguments)]
fn section(
    view: &mut Pins,
    pin: &Pin,
    i: usize,
    (title, open, lines): (&str, bool, &[String]),
    at: &str,
    window: &mut Window,
    cx: &mut Context<Pins>,
) -> AnyElement {
    let theme = cx.theme();
    let states = States::current(cx);
    let (fg, muted, subtle) = (
        theme.foreground,
        theme.muted_foreground,
        states.foreground_subtle.0,
    );
    let surface = states.surface.0;
    let open = view
        .local
        .get(&pin.id)
        .and_then(|l| l.sections.get(&i).copied())
        .unwrap_or(open);
    let id = format!("{at}-section");
    let focus = view.handle(id.clone(), cx);
    let toggle = {
        let pin_id = pin.id.clone();
        move |view: &mut Pins| {
            let local = view.local.entry(pin_id.clone()).or_default();
            local.sections.insert(i, !open);
        }
    };
    let head = h_flex()
        .id(SharedString::from(id.clone()))
        .debug_selector(selector(id))
        .relative()
        .h(px(28.))
        .gap(px(6.))
        .rounded(px(4.))
        .cursor_pointer()
        .track_focus(&focus)
        .when(ui::ring_shown(&focus, window), |s| {
            s.child(ui::focus_ring_over(4., surface, cx))
        })
        .on_key_down(cx.listener({
            let toggle = toggle.clone();
            move |this, e: &gpui::KeyDownEvent, _, cx| {
                if e.keystroke.modifiers.modified() || e.is_held {
                    return;
                }
                if matches!(e.keystroke.key.as_str(), "enter" | "space") {
                    toggle(this);
                    cx.stop_propagation();
                    cx.notify();
                }
            }
        }))
        .on_click(cx.listener(move |this, _, _, cx| {
            toggle(this);
            cx.notify();
        }))
        .child(ui::icon(
            if open {
                "chevron-down"
            } else {
                "chevron-right"
            },
            14,
            muted,
        ))
        .child(
            t(13., 600, fg, visible(title))
                .flex_1()
                .min_w_0()
                .truncate(),
        )
        .child(t(12., 400, subtle, lines.len().to_string()).tabular());
    v_flex()
        .child(head)
        .when(open, |s| {
            s.child(
                v_flex()
                    .py(px(4.))
                    .pl(px(20.))
                    .gap(px(4.))
                    .children(lines.iter().map(|l| t(13., 400, muted, visible(l)))),
            )
        })
        .into_any_element()
}

/// A field and its button. The words, as typed, go to the owner on the button or Enter.
#[allow(clippy::too_many_arguments)]
fn input(
    view: &mut Pins,
    pin: &Pin,
    i: usize,
    (placeholder, button): (&str, &str),
    ready: bool,
    at: &str,
    window: &mut Window,
    cx: &mut Context<Pins>,
) -> AnyElement {
    use gpui_component::input::{InputEvent, InputState};
    let key = format!("{at}-input");
    let placeholder = visible(placeholder);
    let state = match view.inputs.get(&key) {
        Some((state, _)) => state.clone(),
        None => {
            // It takes what the wire can carry, one line, and no more: an edit past that is refused
            // whole, so nothing longer is ever sent.
            let state = gpui::AppContext::new(cx, |cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder.clone())
                    .validate(|s, _| fits(s))
            });
            let pin_id = pin.id.clone();
            let listen = cx.subscribe(&state, move |this, state, e: &InputEvent, cx| {
                if let InputEvent::PressEnter { .. } = e
                    && let Some(pin) = this.pin_now(&pin_id, cx)
                {
                    let text = state.read(cx).value().to_string();
                    send(this, &pin, i, text, cx);
                }
            });
            view.inputs.insert(key.clone(), (state.clone(), listen));
            state
        }
    };
    if let Some(local) = view.local.get_mut(&pin.id)
        && local.clear == Some(i)
    {
        local.clear = None;
        state.update(cx, |s, cx| s.set_value("", window, cx));
    }
    let pressing = view.local.get(&pin.id).and_then(|l| l.pressing) == Some(i);
    let st = if pressing {
        ButtonState::Busy
    } else {
        state_of(ready)
    };
    let id = format!("{at}-send");
    let target = pin.clone();
    let words = state.clone();
    h_flex()
        .gap(px(8.))
        .debug_selector(selector(key))
        .child(div().flex_1().min_w_0().child(ui::text_field(
            &state,
            false,
            ui::FieldLook {
                focused: false,
                problem: false,
                disabled: !ready,
            },
            None,
            None,
            window,
            cx,
        )))
        .child(
            ui::button(
                SharedString::from(id.clone()),
                label(button),
                ButtonKind::Secondary,
                ButtonHeight::Regular,
                st,
                cx,
            )
            .debug_selector(selector(id))
            .when(st == ButtonState::Ready, |b| {
                b.on_click(cx.listener(move |this, _, _, cx| {
                    let text = words.read(cx).value().to_string();
                    send(this, &target, i, text, cx)
                }))
            }),
        )
        .into_any_element()
}

/// Whether a field's words fit the wire's `Press::Input`: one line, at most its characters.
pub(super) fn fits(s: &str) -> bool {
    use armageddon_proto::local_api::pins::MAX_INPUT_CHARS;
    !s.contains(['\n', '\r']) && s.chars().count() <= MAX_INPUT_CHARS
}

/// Sends a field's words, when there are some and they fit.
fn send(view: &mut Pins, pin: &Pin, i: usize, text: String, cx: &mut Context<Pins>) {
    use armageddon_proto::local_api::pins::MAX_INPUT_CHARS;
    if text.trim().is_empty() {
        return;
    }
    if !fits(&text) {
        view.local.entry(pin.id.clone()).or_default().said = Some(super::data::Said {
            block: Some(i),
            words: format!("At most {MAX_INPUT_CHARS} characters"),
            at: None,
        });
        cx.notify();
        return;
    }
    view.press(pin, i, Press::Input { text }, cx);
}

fn state_of(ready: bool) -> ButtonState {
    state(ready)
}

/// Boxes in a row, arrows between them, one outlined with its note under it, and the caption
/// under the figure.
fn flow(f: &Flow, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let states = States::current(cx);
    let (fg, muted, line, hot) = (
        theme.foreground,
        theme.muted_foreground,
        states.border_strong.0,
        theme.chart_1,
    );
    let (surface, panel) = (states.surface.0, states.code_background.0);
    let highlight = f.highlight.map(usize::from);
    let arrow = move || {
        canvas(
            |_, _, _| {},
            move |b, _, window, _| {
                let y = b.origin.y + px(18.);
                let (a, z) = (b.origin.x + px(2.), b.origin.x + b.size.width - px(2.));
                let mut path = gpui::PathBuilder::stroke(px(1.25));
                path.move_to(gpui::point(a, y));
                path.line_to(gpui::point(z, y));
                path.move_to(gpui::point(z - px(4.), y - px(4.)));
                path.line_to(gpui::point(z, y));
                path.line_to(gpui::point(z - px(4.), y + px(4.)));
                if let Ok(path) = path.build() {
                    window.paint_path(path, muted);
                }
            },
        )
        .flex_basis(px(32.))
        .flex_shrink(1.)
        .min_w(px(12.))
        .h(px(36.))
    };
    // 96 px boxes and 32 px arrows where they fit; in a narrow pin, both give way.
    let mut row = h_flex().items_start().justify_center().w_full().px(px(8.));
    let at = format!("flow-{}", f.boxes.join("-"));
    for (n, words) in f.boxes.iter().enumerate() {
        if n > 0 {
            row = row.child(arrow());
        }
        let lit = highlight == Some(n);
        row = row.child(
            // A box keeps its words whole: in a narrow pin the arrows give way first.
            v_flex()
                .relative()
                .flex_basis(px(96.))
                .flex_shrink(1.)
                .items_center()
                .child(
                    h_flex()
                        .debug_selector(selector(format!("{at}-box-{n}")))
                        .w_full()
                        .h(px(36.))
                        .px(px(4.))
                        .justify_center()
                        .rounded(px(8.))
                        .bg(surface)
                        .map(|s| {
                            if lit {
                                s.border_2().border_color(hot)
                            } else {
                                s.border_1().border_color(line)
                            }
                        })
                        .child(t(12., 500, fg, visible(words)).whitespace_nowrap()),
                )
                // The note sits under its box, centred, and sizes nothing.
                .when(lit, |s| {
                    s.children(f.note.as_ref().map(|note| {
                        h_flex()
                            .absolute()
                            .top(px(44.))
                            .left(px(-200.))
                            .right(px(-200.))
                            .justify_center()
                            .child(t(12., 400, muted, visible(note)).whitespace_nowrap())
                    }))
                }),
        );
    }
    v_flex()
        .w_full()
        .child(
            div()
                .debug_selector(selector(format!("{at}-figure")))
                .w_full()
                .h(px(112.))
                .pt(px(40.))
                .rounded(px(8.))
                .bg(panel)
                .overflow_hidden()
                .child(row),
        )
        .children(f.caption.as_ref().map(|c| {
            t(12., 400, muted, visible(c))
                .mt(px(8.))
                .line_height(px(16.))
        }))
        .into_any_element()
}
