//! A pin's blocks as frame `pins` draws them: stat, progress, chart, list, choice, table,
//! checklist and buttons. Every word is the source's, drawn as written; none is a link.

use std::cmp::Ordering;

use armageddon_proto::local_api::pins::{
    Align, Bar, BarState, Block, ButtonIcon, Buttons, Cell, Chart, ChartStyle, Checklist, Choice,
    Glyph, List, Marker, Pin, Press, Stat, Table,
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
        Block::Chart(c) => c.style == ChartStyle::Line,
        _ => false,
    }
}

/// The space above `block`, after `previous`: more between two questions and before a chart
/// under a bar, as the frame has them.
pub(super) fn gap(previous: Option<&Block>, block: &Block) -> f32 {
    match (previous, block) {
        (Some(Block::Choice(_)), Block::Choice(_)) => 20.,
        (Some(Block::Progress { .. }), Block::Chart(_)) => 20.,
        (Some(Block::Stat { .. }), Block::Progress { .. }) => 16.,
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
        Block::Stat { stats } => stat(stats, cx),
        Block::Progress { bars } => progress(bars, cx),
        Block::Chart(c) => chart(c, cx),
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
fn stat(stats: &[Stat], cx: &App) -> AnyElement {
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
        .gap(px(40.))
        .children(stats.iter().map(|s| {
            v_flex()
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
    let look = match c.caption {
        None => Look {
            height: 156.,
            top: 12.,
            bottom: 132.,
            axes: true,
            fill: true,
            across: 4.,
            label: 12.,
            quiet: true,
        },
        Some(_) => Look {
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
    let states = States::current(cx);
    let muted = cx.theme().muted_foreground;
    let inner = match g {
        Glyph::Ok => ui::icon("circle-check", 16, states.good.foreground.0).into_any_element(),
        Glyph::Failed => ui::icon("circle-x", 16, states.failed.foreground.0).into_any_element(),
        Glyph::Working => ui::spinner_sized(SharedString::from(id), states.working.solid.0, 14.)
            .into_any_element(),
        Glyph::Waiting => ui::icon("clock", 16, muted).into_any_element(),
        Glyph::NeedsYou => ui::dot(states.needs_you.solid.0).into_any_element(),
        Glyph::Degraded => {
            ui::icon("circle-dashed", 16, states.degraded.foreground.0).into_any_element()
        }
        Glyph::Alert => ui::icon("bell-ring", 16, states.failed.foreground.0).into_any_element(),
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
                .children(item.note.as_ref().map(|note| {
                    t(12., 400, muted, visible(note))
                        .pl(px(8.))
                        .flex_none()
                        .whitespace_nowrap()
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
            let arrow = sort
                .filter(|(s, _)| *s == c)
                .map(|(_, d)| ui::icon(if d { "arrow-up" } else { "arrow-down" }, 12, head));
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
                .debug_selector(selector(id))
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
                .children(item.note.as_ref().map(|n| {
                    t(12., 400, subtle, visible(n))
                        .pl(px(8.))
                        .flex_none()
                        .whitespace_nowrap()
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
            ui::button(
                SharedString::from(id.clone()),
                label(&button.label),
                kind,
                ButtonHeight::Regular,
                st,
                cx,
            )
            .debug_selector(selector(id))
            .when(button.icon == Some(ButtonIcon::Refresh), |b| {
                b.child(ui::icon("refresh-cw", 16, fg))
            })
            .when(st == ButtonState::Ready, |b| {
                b.on_click(cx.listener(move |this, _, _, cx| {
                    this.press(&target, i, Press::Button { id: press.clone() }, cx)
                }))
            })
        }))
        .into_any_element()
}
