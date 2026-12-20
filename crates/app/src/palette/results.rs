use super::*;
use gpui::{FontWeight, HighlightStyle, StyledText};
use rows::Glyph;
use std::ops::Range;

// A lowercase mapping can expand a character. Keep original UTF-8 offsets
// for GPUI, and merge overlapping hits before supplying text runs.
fn bold(line: &str, matched: &[String]) -> Vec<Range<usize>> {
    let mut lower = String::new();
    let mut offsets = vec![];
    for (i, c) in line.char_indices() {
        offsets.push((lower.len(), i));
        lower.extend(c.to_lowercase());
    }
    offsets.push((lower.len(), line.len()));
    let mut spans = vec![];
    for word in matched.iter().filter(|s| !s.is_empty()) {
        let word = word.to_lowercase();
        for (start, _) in lower.match_indices(&word) {
            let a = offsets.binary_search_by_key(&start, |x| x.0);
            let b = offsets.binary_search_by_key(&(start + word.len()), |x| x.0);
            if let (Ok(a), Ok(b)) = (a, b) {
                spans.push(offsets[a].1..offsets[b].1);
            }
        }
    }
    spans.sort_by_key(|r| r.start);
    let mut out: Vec<Range<usize>> = vec![];
    for span in spans {
        if let Some(end) = out.last_mut()
            && span.start <= end.end
        {
            end.end = end.end.max(span.end)
        } else {
            out.push(span)
        }
    }
    out
}

fn section_name(section: Option<Section>) -> &'static str {
    query::SECTIONS
        .iter()
        .find(|(s, _)| Some(*s) == section)
        .map_or("Commands", |x| x.1)
}

fn key(label: &'static str, cx: &App) -> gpui::Div {
    text(12., 500, cx.theme().muted_foreground, label)
        .px(px(5.))
        .py(px(2.))
        .bg(cx.theme().secondary)
        .rounded(px(5.))
}

impl Palette {
    fn row(&self, index: usize, item: &Item, cx: &Context<Shell>) -> gpui::Div {
        let t = cx.theme();
        let selected = self.selected == Some(index) && self.control.is_none();
        let glyph = match &item.glyph {
            Glyph::Icon(name) => icon(name, 16, t.muted_foreground).into_any_element(),
            Glyph::Source(name) => ui::source_badge(name, 16., cx).into_any_element(),
            Glyph::Stream(state) => state_glyph(*state, cx).into_any_element(),
        };
        let mut block = v_flex().flex_none();
        if (index == 0 || self.items[index - 1].section != item.section)
            && !matches!(item.target, Target::More)
        {
            block = block.child(
                text(12., 500, t.muted_foreground, section_name(item.section))
                    .mt(px(12.))
                    .mb(px(4.))
                    .mx(px(12.)),
            );
        }
        let line = item.title.replace('\n', " ");
        // Keep the event excerpt quiet, including the words in bold.
        // GPUI's text runs must be disjoint and on UTF-8 boundaries.
        let mut marks = vec![];
        let mut start = item.excerpt.unwrap_or(line.len());
        for span in bold(&line, &item.matched) {
            let strong = HighlightStyle {
                font_weight: Some(FontWeight::SEMIBOLD),
                ..Default::default()
            };
            let quiet = HighlightStyle {
                color: Some(t.muted_foreground),
                ..Default::default()
            };
            if span.start < start {
                marks.push((span.start..span.end.min(start), strong));
            }
            if span.start > start {
                marks.push((start..span.start, quiet));
            }
            if span.end > start {
                marks.push((
                    span.start.max(start)..span.end,
                    HighlightStyle {
                        color: quiet.color,
                        ..strong
                    },
                ));
                start = span.end;
            }
        }
        if start < line.len() {
            marks.push((
                start..line.len(),
                HighlightStyle {
                    color: Some(t.muted_foreground),
                    ..Default::default()
                },
            ));
        }
        let title = StyledText::new(line).with_highlights(marks);
        let tag = match item.target {
            Target::Focus(_) => "palette-focus",
            Target::More => "palette-more",
            Target::Add => "palette-add",
            Target::NewWorkstream => "palette-new",
            Target::Watch(_) => "palette-watch",
            Target::Web(_) => "palette-web",
            _ => "palette-hit",
        };
        let generation = self.stamp();
        block.debug_selector(move || tag.into()).child(
            h_flex()
                .id(("result", index))
                .debug_selector(move || format!("palette-row-{index}"))
                .h(px(36.))
                .px(px(12.))
                .rounded(px(8.))
                .gap(px(12.))
                .cursor_pointer()
                .when(selected, |s| s.bg(t.secondary_hover))
                .hover(|s| s.bg(t.secondary_hover))
                .child(glyph)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(13.))
                        .line_height(px(20.))
                        .truncate()
                        .child(title),
                )
                .when(!item.end.is_empty(), |s| {
                    s.child(
                        text(12., 400, t.muted_foreground, item.end.clone())
                            .tabular()
                            .max_w(px(180.))
                            .truncate(),
                    )
                })
                .when(selected, |s| s.child(key("↩", cx)))
                .on_click(cx.listener(move |s, _, w, cx| s.activate(index, generation, w, cx))),
        )
    }

    fn control(&self, c: Control, cx: &Context<Shell>) -> AnyElement {
        let (tag, label) = match c {
            Control::Section => (
                "palette-section",
                section_name(self.filters.section).to_owned(),
            ),
            Control::Bridge => (
                "palette-bridge",
                self.filters
                    .bridge
                    .as_ref()
                    .map_or_else(|| "All bridges".into(), ToString::to_string),
            ),
            Control::Date => (
                "palette-date",
                match self.filters.days {
                    None => "Any time".into(),
                    Some(1) => "Last 24 hours".into(),
                    Some(days) => format!("Last {days} days"),
                },
            ),
            Control::Source => ("palette-source", "Open in source".into()),
            Control::Results => ("palette-results", "Show all results".into()),
            Control::Ask => (
                "palette-ask",
                format!("Ask about “{}”", visible(&self.text)),
            ),
        };
        let t = cx.theme();
        let generation = self.stamp();
        h_flex()
            .id((tag, self.generation as usize))
            .debug_selector(move || tag.into())
            .cursor_pointer()
            .h(px(36.))
            .px(px(12.))
            .gap(px(8.))
            .rounded(px(8.))
            .hover(|s| s.bg(t.secondary_hover))
            .when(self.control == Some(c), |s| s.bg(t.secondary_hover))
            .when(c == Control::Results, |s| {
                s.flex_none().child(icon("search", 16, t.muted_foreground))
            })
            .when(c == Control::Ask, |s| {
                s.min_w_0()
                    .flex_1()
                    .child(icon("message-circle", 16, t.muted_foreground))
            })
            .child(
                text(13., 400, t.foreground, label)
                    .min_w_0()
                    .truncate()
                    .max_w(px(260.)),
            )
            .when(
                matches!(c, Control::Bridge | Control::Date | Control::Section),
                |s| s.child(icon("chevron-right", 12, t.muted_foreground)),
            )
            .when(c == Control::Ask, |s| {
                let modifier = if cfg!(target_os = "macos") {
                    "⌘"
                } else {
                    "Ctrl"
                };
                s.child(
                    h_flex()
                        .flex_none()
                        .ml_auto()
                        .gap(px(4.))
                        .child(key(modifier, cx))
                        .child(key("↩", cx)),
                )
            })
            .when(c != Control::Ask && self.control == Some(c), |s| {
                s.child(key("↩", cx))
            })
            .on_click(cx.listener(move |s, _, w, cx| s.filter_press(c, generation, w, cx)))
            .into_any_element()
    }

    pub(in crate::shell) fn render(&self, w: &Window, cx: &Context<Shell>) -> AnyElement {
        let t = cx.theme();
        let stamp = self.input.entity_id();
        let generation = self.stamp();
        let selection = (self.selected, self.control);
        let head = h_flex()
            .h(px(52.))
            .flex_none()
            .px(px(20.))
            .gap(px(12.))
            .border_b_1()
            .border_color(t.border)
            .child(icon("search", 16, t.muted_foreground))
            .child(
                div().flex_1().min_w_0().typed().child(
                    Input::new(&self.input)
                        .appearance(false)
                        .h(px(30.))
                        .px_0()
                        .py_0()
                        .text_size(px(15.)),
                ),
            )
            .child(
                key("esc", cx)
                    .id("palette-esc")
                    .cursor_pointer()
                    .on_click(cx.listener(|s, _, w, cx| s.escape_search(w, cx))),
            );
        let full = self.filters.section.is_some();
        let top = if w.viewport_size().height < px(760.) {
            px(44.)
        } else {
            px(104.)
        };
        let mut panel = v_flex()
            .id(("palette", stamp))
            .key_context("Palette")
            .debug_selector(|| "palette".into())
            .mt(top)
            .w(px(if full { 800. } else { 640. }))
            .max_w_full()
            .max_h(w.viewport_size().height - top - px(24.))
            .rounded(px(14.))
            .overflow_hidden()
            .occlude()
            .shadow_lg()
            .bg(t.popover)
            .text_color(t.foreground)
            .border_1()
            .border_color(t.border)
            .child(head)
            .capture_key_down(cx.listener(move |s, e: &gpui::KeyDownEvent, w, cx| {
                if let Some(p) = &mut s.palette {
                    let blocked = generation != p.stamp()
                        || selection != (p.selected, p.control)
                        || e.is_held
                        || e.prefer_character_input;
                    p.held = blocked || e.keystroke.modifiers.modified();
                    if e.keystroke.key == "enter"
                        && e.keystroke.modifiers == gpui::Modifiers::secondary_key(cx)
                    {
                        w.prevent_default();
                        cx.stop_propagation();
                        if !blocked {
                            s.filter_press(Control::Ask, generation, w, cx);
                        }
                    }
                }
            }))
            .on_action(cx.listener(|s, _: &PreviousRow, _, cx| s.move_search(false, cx)))
            .on_action(cx.listener(|s, _: &NextRow, _, cx| s.move_search(true, cx)))
            .on_action(cx.listener(|s, _: &FocusNext, _, cx| s.tab_search(true, cx)))
            .on_action(cx.listener(|s, _: &FocusPrevious, _, cx| s.tab_search(false, cx)))
            .on_action(cx.listener(|s, _: &Dismiss, w, cx| s.escape_search(w, cx)));
        if let Some(i) = self.detail
            && let Some(item) = self.items.get(i)
        {
            use crate::inbox::{look::rich, markdown::plain};
            let detail = v_flex()
                .id("palette-detail")
                .debug_selector(|| "palette-detail".into())
                .p(px(20.))
                .gap(px(12.))
                .min_h_0()
                .overflow_y_scroll()
                .child(rich(&plain(&item.title), 14., t.foreground, cx))
                .child(rich(&plain(&item.detail), 13., t.muted_foreground, cx))
                .children(self.triage_inspector.clone());
            panel = panel.child(detail);
            if item.link.is_some() {
                panel = panel.child(
                    h_flex()
                        .flex_none()
                        .p(px(8.))
                        .child(self.control(Control::Source, cx)),
                );
            }
        } else {
            let controls = || {
                h_flex()
                    .p(px(8.))
                    .flex_none()
                    .children(self.controls().iter().map(|c| self.control(*c, cx)))
            };
            if full {
                panel = panel.child(controls());
            }
            let list = v_flex()
                .id(SharedString::from(format!("hits-{}", self.generation)))
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&self.scroll)
                .px(px(8.))
                .pt(px(4.))
                .pb(px(8.))
                .children(
                    self.items
                        .iter()
                        .enumerate()
                        .map(|(i, r)| self.row(i, r, cx)),
                );
            panel = panel.child(list);
            if let Some(message) = self.ask_problem.or(self.message) {
                panel = panel.child(
                    text(13., 400, t.muted_foreground, message)
                        .debug_selector(|| "palette-message".into())
                        .px(px(20.))
                        .py(px(10.)),
                );
            }
            if !full && !self.controls().is_empty() {
                panel = panel.child(controls().border_t_1().border_color(t.border));
            }
        }
        div()
            .id("palette-layer")
            .absolute()
            .inset_0()
            .flex()
            .justify_center()
            .items_start()
            .occlude()
            .bg(gpui::rgba(if t.mode.is_dark() {
                0x00000073
            } else {
                0x0000004d
            }))
            .on_mouse_down(MouseButton::Left, |_, w, _| w.prevent_default())
            .child(
                div()
                    .id("palette-outside")
                    .absolute()
                    .inset_0()
                    .on_click(cx.listener(|s, _, w, cx| s.close_palette(w, cx))),
            )
            .child(panel)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn palette_bolds_original_utf8_spans_including_overlaps() {
        let line = "İ 😀 PAY-42 pay-42";
        let marks = bold(line, &["pay".into(), "Pay-42".into(), "İ".into()]);
        assert_eq!(
            marks.into_iter().map(|r| line.get(r)).collect::<Vec<_>>(),
            ["İ", "PAY-42", "pay-42"].map(Some)
        );
    }
}
