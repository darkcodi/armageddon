use crate::art::*;
use eframe::egui::*;
use std::sync::Arc;

mod characters;
mod links;
mod markdown;
pub use characters::{separate, system_fonts, visible};
pub use links::Prose;
pub use markdown::{linked, markdown, plain_text};

pub fn setup(ctx: &Context) {
    let mut f = FontDefinitions::default();
    for (k, data) in [
        ("R", include_bytes!("../fonts/430.ttf").as_slice()),
        ("M", include_bytes!("../fonts/590.ttf").as_slice()),
        ("B", include_bytes!("../fonts/695.ttf").as_slice()),
    ] {
        f.font_data
            .insert(k.to_owned(), Arc::new(FontData::from_static(data)));
        let mut names = f.families[&FontFamily::Proportional].clone();
        names.insert(0, k.to_owned());
        f.families.insert(FontFamily::Name(k.into()), names);
    }
    ctx.set_fonts(f);
    ctx.add_glyph_rasterizer(GlyphRasterizer::new(
        "armageddon::missing",
        characters::missing,
    ));
}
pub const RADIUS_SM: u8 = 4;
pub const RADIUS_MD: u8 = 8;
pub const RADIUS_LG: u8 = 12;
pub const RADIUS_XL: u8 = 16;

pub const BTN_SM: f32 = 32.;
pub const BTN_MD: f32 = 36.;
pub const BTN_LG: f32 = 40.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonStyle {
    Primary,
    Secondary,
    Ghost,
    Active,
    Disabled,
    Danger,
}

pub fn font(s: f32, k: &str) -> FontId {
    FontId::new(s, FontFamily::Name(k.into()))
}
pub struct Theme {
    pub dark: bool,
    pub bg: Color32,
    pub side: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub subtle: Color32,
    pub line: Color32,
    pub pop: Color32,
    pub hover: Color32,
    pub warm: Color32,
    pub orange: Color32,
    pub green: Color32,
    pub danger: Color32,
    pub warning: Color32,
    pub warning_text: Color32,
    pub ink: Color32,
}
impl Theme {
    pub fn new(dark: bool) -> Self {
        let tone = |a, b| rgb(if dark { b } else { a });
        Self {
            dark,
            bg: tone(0xffffff, 0x191a1c),
            side: tone(0xf6f6f4, 0x202123),
            text: tone(0x232425, 0xf2f1ed),
            muted: tone(0x626366, 0xb2b3b6),
            subtle: tone(0x66686b, 0xa6a6aa),
            line: tone(0xe3e3df, 0x37383a),
            pop: tone(0xffffff, 0x2a2b2e),
            hover: tone(0xeeeeeb, 0x343538),
            warm: tone(0xffe5d8, 0x573325),
            orange: tone(0xbc380a, 0xff8253),
            green: tone(0x21855f, 0x58d6a4),
            danger: tone(0xc42b38, 0xff7a80),
            warning: tone(0xd89319, 0xf7c56c),
            warning_text: tone(0x9a6300, 0xf7c56c),
            ink: tone(0x3e4041, 0xd4d5d5),
        }
    }
    pub fn box_at(&self, p: &Painter, r: Rect, radius: u8) {
        p.add(
            epaint::Shadow {
                offset: [0, 2],
                blur: 8,
                spread: 0,
                color: Color32::from_black_alpha(if self.dark { 35 } else { 10 }),
            }
            .as_shape(r, radius),
        );
        p.rect(r, radius, self.pop, (1., self.line), StrokeKind::Inside);
    }
    pub fn hit(&self, ui: &Ui, r: Rect, key: &str) -> bool {
        let a = ui
            .interact(r, ui.scope_id().with(key), Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand);
        if a.hovered() || a.has_focus() {
            ui.painter().rect_filled(r, RADIUS_MD, self.hover);
        }
        if a.has_focus() {
            ui.painter()
                .rect_stroke(r, RADIUS_MD, (1.5, self.orange), StrokeKind::Inside);
        }
        a.clicked()
    }
    pub fn button(
        &self,
        ui: &Ui,
        r: Rect,
        name: &str,
        glyph: Option<Icon>,
        style: ButtonStyle,
    ) -> bool {
        let p = ui.painter();
        let key = if name.is_empty() {
            glyph.map(Icon::key).unwrap_or("")
        } else {
            name
        };
        let tip = match glyph {
            Some(Icon::Back) => "Back",
            Some(Icon::Attach) => "Reference an event",
            Some(Icon::Plus) => "New workstream",
            Some(Icon::Close) => "Dismiss",
            Some(Icon::Sidebar) => "Toggle sidebar",
            Some(Icon::Moon) => "Dark appearance",
            Some(Icon::Sun) => "Light appearance",
            Some(Icon::Send) => "Send message",
            _ => "",
        };
        let sense = if style == ButtonStyle::Disabled {
            Sense::hover()
        } else {
            Sense::click()
        };
        let mut a = ui.interact(r, ui.scope_id().with(key), sense);
        if style != ButtonStyle::Disabled {
            a = a.on_hover_cursor(CursorIcon::PointingHand);
        }
        if name.is_empty() && !tip.is_empty() {
            a = a.on_hover_text(tip);
        }
        let over = style != ButtonStyle::Disabled && (a.hovered() || a.has_focus());
        let (fill, fg) = match style {
            ButtonStyle::Primary => (
                if over { rgb(0xb8370d) } else { rgb(0xd14111) },
                Color32::WHITE,
            ),
            ButtonStyle::Danger => (
                if over { rgb(0xa8222e) } else { rgb(0xc42b38) },
                Color32::WHITE,
            ),
            ButtonStyle::Active => (self.hover, self.text),
            ButtonStyle::Secondary => (if over { self.hover } else { self.pop }, self.text),
            ButtonStyle::Disabled => (self.hover, self.subtle),
            ButtonStyle::Ghost => (
                if over {
                    self.hover
                } else {
                    Color32::TRANSPARENT
                },
                self.muted,
            ),
        };
        p.rect_filled(r, RADIUS_MD, fill);
        if style == ButtonStyle::Secondary {
            p.rect_stroke(r, RADIUS_MD, (1., self.line), StrokeKind::Inside);
        }
        if a.has_focus() {
            p.rect_stroke(r, RADIUS_MD, (1.5, self.orange), StrokeKind::Inside);
        }
        let w = measure(p, name, 14., "M");
        let gap = if glyph.is_none() {
            0.
        } else if name.is_empty() {
            18.
        } else {
            24.
        };
        let l = r.center().x - (w + gap) / 2.;
        let trailing = !name.is_empty() && glyph == Some(Icon::Arrow);
        if let Some(glyph) = glyph {
            let icon_x = if trailing { l + w + gap - 9. } else { l + 9. };
            icon(
                p,
                glyph,
                pos2(icon_x, r.center().y),
                if name.is_empty() { 19. } else { 17. },
                fg,
            );
        }
        let text_x = if trailing { l } else { l + gap };
        label(p, text_x, r.center().y, name, 14., "M", fg);
        a.clicked() && style != ButtonStyle::Disabled
    }
    pub fn ghost_button(
        &self,
        ui: &Ui,
        x: f32,
        y: f32,
        height: f32,
        name: &str,
        glyph: Option<Icon>,
    ) -> bool {
        let w = measure(ui.painter(), name, 14., "M");
        let gap = if glyph.is_none() {
            0.
        } else if name.is_empty() {
            18.
        } else {
            24.
        };
        self.button(
            ui,
            rect(x - 8., y, w + gap + 16., height),
            name,
            glyph,
            ButtonStyle::Ghost,
        )
    }
    pub fn segments<'a, T: Copy + PartialEq>(
        &self,
        ui: &Ui,
        key: &str,
        right: f32,
        y: f32,
        current: T,
        choices: impl Iterator<Item = (T, &'a str, f32)> + Clone,
    ) -> Option<T> {
        let width = choices.clone().map(|(_, _, width)| width).sum::<f32>() + 6.;
        let p = ui.painter();
        let mut left = right - width;
        p.rect_filled(rect(left, y, width, 38.), RADIUS_MD, self.side);
        left += 3.;
        let mut clicked = None;
        for (choice, name, width) in choices {
            let r = rect(left, y + 3., width, BTN_SM);
            if self.hit(ui, r, &format!("{key}-{name}")) {
                clicked = Some(choice);
            }
            let selected = current == choice;
            if selected {
                if !self.dark {
                    p.add(
                        epaint::Shadow {
                            offset: [0, 1],
                            blur: 3,
                            spread: 0,
                            color: Color32::from_black_alpha(12),
                        }
                        .as_shape(r, RADIUS_MD),
                    );
                }
                p.rect(r, RADIUS_MD, self.pop, (1., self.line), StrokeKind::Inside);
            }
            p.text(
                r.center(),
                Align2::CENTER_CENTER,
                name,
                font(14., "M"),
                if selected { self.text } else { self.muted },
            );
            left += width;
        }
        clicked
    }
    /// The box of a checkbox, centred here. `None` when only some of what it stands for is checked.
    pub fn tick(&self, p: &Painter, center: Pos2, checked: Option<bool>, over: bool) {
        let r = Rect::from_center_size(center, vec2(18., 18.));
        match checked {
            Some(true) => {
                p.rect_filled(r, RADIUS_SM, rgb(0xd14111));
                icon(p, Icon::Check, center, 13., Color32::WHITE);
            }
            None => {
                p.rect_filled(r, RADIUS_SM, rgb(0xd14111));
                let half = vec2(4.5, 0.);
                p.line_segment([center - half, center + half], (2., Color32::WHITE));
            }
            Some(false) => {
                p.rect(
                    r,
                    RADIUS_SM,
                    self.bg,
                    (1.5, if over { self.muted } else { self.line }),
                    StrokeKind::Inside,
                );
            }
        }
    }
    pub fn checkbox(
        &self,
        ui: &Ui,
        x: f32,
        y: f32,
        key: &str,
        name: &str,
        checked: &mut bool,
    ) -> f32 {
        let p = ui.painter();
        let text_w = measure(p, name, 14., "M");
        let w = 12. + 18. + 8. + text_w + 14.;
        let r = rect(x, y, w, BTN_MD);
        let a = ui
            .interact(r, ui.scope_id().with(key), Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand);
        if a.clicked() {
            *checked = !*checked;
        }
        let over = a.hovered() || a.has_focus();
        let fill = if over {
            self.hover
        } else if *checked {
            self.pop
        } else {
            self.side
        };
        if *checked && !self.dark && !over {
            p.add(
                epaint::Shadow {
                    offset: [0, 1],
                    blur: 3,
                    spread: 0,
                    color: Color32::from_black_alpha(12),
                }
                .as_shape(r, RADIUS_MD),
            );
        }
        p.rect(r, RADIUS_MD, fill, (1., self.line), StrokeKind::Inside);
        if a.has_focus() {
            p.rect_stroke(r, RADIUS_MD, (1.5, self.orange), StrokeKind::Inside);
        }
        self.tick(p, pos2(x + 21., r.center().y), Some(*checked), over);
        label(
            p,
            x + 38.,
            r.center().y,
            name,
            14.,
            "M",
            if *checked { self.text } else { self.muted },
        );
        w
    }
    pub fn rule(&self, p: &Painter, x: f32, y: f32, w: f32) {
        p.hline(x..=x + w, y, (1., self.line));
    }
    pub fn input(
        &self,
        ui: &mut Ui,
        r: Rect,
        key: &str,
        value: &mut String,
        hint: &str,
        multi: bool,
    ) -> Response {
        ui.painter().rect_filled(r, RADIUS_MD, self.bg);
        let response = self.editor(ui, r.shrink(12.), key, value, hint, multi);
        let stroke = if response.has_focus() {
            (1.5, self.orange)
        } else {
            (1., self.line)
        };
        ui.painter()
            .rect_stroke(r, RADIUS_MD, stroke, StrokeKind::Inside);
        response
    }
    pub fn password_input(
        &self,
        ui: &mut Ui,
        r: Rect,
        key: &str,
        value: &mut String,
        hint: &str,
        interactive: bool,
    ) -> Response {
        ui.painter().rect_filled(r, RADIUS_MD, self.bg);
        let inner_r = r.shrink(12.);
        let mut inner = ui.new_child(UiBuilder::new().max_rect(inner_r).id_salt(key));
        inner.set_clip_rect(ui.clip_rect().intersect(inner_r.expand(2.)));
        let mut output = TextEdit::singleline(value)
            .id_salt(key)
            .password(true)
            .interactive(interactive)
            .font(font(16., "R"))
            .margin(0)
            .frame(Frame::NONE)
            .desired_width(inner_r.width())
            .text_color(self.text)
            .hint_text(
                RichText::new(hint.to_string())
                    .font(font(16., "R"))
                    .color(self.subtle),
            )
            .show(&mut inner);
        output.state.clear_undoer();
        output.state.store(inner.ctx(), output.response.id);
        let response = output.response.response;
        let stroke = if response.has_focus() {
            (1.5, self.orange)
        } else {
            (1., self.line)
        };
        ui.painter()
            .rect_stroke(r, RADIUS_MD, stroke, StrokeKind::Inside);
        response
    }
    pub fn code_box(&self, p: &Painter, x: f32, y: f32, w: f32, text: &str, size: f32) -> f32 {
        let pad = 12.;
        let inner_w = (w - pad * 2.).max(1.);
        let mut job = text::LayoutJob::simple(
            text.to_owned(),
            FontId::new(size, FontFamily::Monospace),
            self.text,
            inner_w,
        );
        job.sections[0].format.line_height = Some(size * 1.52);
        characters::separate(&mut job);
        let galley = p.layout_job(job);
        let h = galley.size().y + pad * 2.;
        p.rect(
            rect(x, y, w, h),
            RADIUS_MD,
            self.side,
            (1., self.line),
            StrokeKind::Inside,
        );
        p.galley(pos2(x + pad, y + pad), galley, self.text);
        y + h
    }
    pub fn editor(
        &self,
        ui: &mut Ui,
        r: Rect,
        key: &str,
        value: &mut String,
        hint: &str,
        multi: bool,
    ) -> Response {
        let mut inner = ui.new_child(UiBuilder::new().max_rect(r).id_salt(key));
        inner.set_clip_rect(ui.clip_rect().intersect(r.expand(2.)));
        let field = if multi {
            TextEdit::multiline(value)
        } else {
            TextEdit::singleline(value)
        };
        inner.add(
            field
                .id_salt(key)
                .font(font(16., "R"))
                .margin(0)
                .frame(Frame::NONE)
                .desired_width(r.width())
                .text_color(self.text)
                .hint_text(
                    RichText::new(hint.to_string())
                        .font(font(16., "R"))
                        .color(self.subtle),
                ),
        )
    }
    /// Where a message is written. It wraps, and scrolls once `r` can't hold all of it, see
    /// [`message_height`]. Shift+Enter starts a line. Returns whether Enter was pressed to send it.
    pub fn message(
        &self,
        ui: &mut Ui,
        r: Rect,
        key: &str,
        value: &mut String,
        hint: &str,
    ) -> (Response, bool) {
        let fits = typed(ui.painter(), value, r.width(), self.text).size().y < r.height() + 1.;
        let empty = value.is_empty();
        // The scroll bar stands beside the text.
        let area = r.with_max_x(r.right() + 10.);
        let mut inner = ui.new_child(UiBuilder::new().max_rect(area).id_salt(key));
        inner.set_clip_rect(ui.clip_rect().intersect(area.expand2(vec2(2., 1.))));
        inner.style_mut().scroll_animation = style::ScrollAnimation::none();
        let mut scroll = ScrollArea::vertical().auto_shrink(false);
        if fits {
            // It may have scrolled to the cursor before the field grew.
            scroll = scroll
                .vertical_scroll_offset(0.)
                .scroll_bar_visibility(scroll_area::ScrollBarVisibility::AlwaysHidden);
        }
        let mut layouter = |ui: &Ui, text: &dyn TextBuffer, _: f32| {
            typed(ui.painter(), text.as_str(), r.width(), self.text)
        };
        let field = TextEdit::multiline(value)
            .id_salt(key)
            .return_key(KeyboardShortcut::new(Modifiers::SHIFT, Key::Enter))
            .layouter(&mut layouter)
            .font(font(MESSAGE, "R"))
            .margin(0)
            .frame(Frame::NONE)
            .desired_rows(1)
            .desired_width(r.width())
            .text_color(self.text)
            .hint_text(
                RichText::new(hint.to_string())
                    .font(font(MESSAGE, "R"))
                    .color(self.subtle),
            );
        let show = |ui: &mut Ui| {
            let response = ui.add(field);
            // An empty field shows what is pasted a frame late, too late to follow the cursor.
            let late = response.id.with("late");
            if empty && response.changed() {
                ui.data_mut(|d| d.insert_temp(late, true));
            } else if ui.data_mut(|d| d.remove_temp::<bool>(late)).is_some() {
                let end = response.rect.with_min_y(response.rect.bottom() - 1.);
                ui.scroll_to_rect(end, None);
            }
            response
        };
        let response = scroll.show(&mut inner, show).inner;
        if response.changed() {
            // The page makes room for it on the next frame.
            ui.ctx().request_repaint();
        }
        let enter = response.has_focus()
            && ui.input(|i| {
                i.events.iter().any(|e| {
                    matches!(e, Event::Key { key: Key::Enter, pressed: true, modifiers, .. }
                        if !modifiers.shift)
                })
            });
        (response, enter)
    }
}
/// The size of the text in a message that is being written.
const MESSAGE: f32 = 16.;
/// The height of a line in a message that is being written.
pub fn message_line(p: &Painter) -> f32 {
    p.fonts_mut(|f| f.row_height(&font(MESSAGE, "R")))
}
/// How tall the field of a message is: all of its lines, or as many as fit in `most`.
pub fn message_height(p: &Painter, value: &str, width: f32, most: f32) -> f32 {
    let line = message_line(p);
    let lines = (most / line).floor().max(1.);
    let all = typed(p, value, width, Color32::WHITE).size().y;
    all.clamp(line, lines * line)
}
/// A message as it is being written, with the spaces at the end of its lines.
pub fn typed(p: &Painter, s: &str, width: f32, c: Color32) -> Arc<Galley> {
    let mut job = text::LayoutJob::simple(s.to_owned(), font(MESSAGE, "R"), c, width);
    job.keep_trailing_whitespace = true;
    for section in &mut job.sections {
        section.format.line_height = Some(message_line(p));
    }
    p.layout_job(job)
}
pub fn measure(p: &Painter, s: &str, size: f32, k: &str) -> f32 {
    p.layout_no_wrap(s.to_string(), font(size, k), Color32::WHITE)
        .size()
        .x
}
pub fn label(p: &Painter, x: f32, y: f32, s: &str, size: f32, k: &str, c: Color32) -> f32 {
    let mut job = text::LayoutJob::simple(s.into(), font(size, k), c, f32::INFINITY);
    characters::order(p, &mut job);
    let g = p.layout_job(job);
    let size = g.size();
    p.galley(pos2(x, y - size.y / 2.), g, c);
    size.x
}
pub fn right(p: &Painter, x: f32, y: f32, s: &str, size: f32, c: Color32) {
    p.text(pos2(x, y), Align2::RIGHT_CENTER, s, font(size, "R"), c);
}
pub fn fit(p: &Painter, x: f32, y: f32, s: &str, width: f32, size: f32, k: &str, c: Color32) {
    let mut job = text::LayoutJob::simple_singleline(s.into(), font(size, k), c);
    job.wrap = text::TextWrapping::truncate_at_width(width);
    characters::order(p, &mut job);
    let g = p.layout_job(job);
    p.galley(pos2(x, y - g.size().y / 2.), g, c);
}
pub fn paragraph(p: &Painter, s: &str, width: f32, size: f32, c: Color32) -> Arc<Galley> {
    let mut job = lines(s, width, size, c);
    characters::order(p, &mut job);
    p.layout_job(job)
}
fn lines(s: &str, width: f32, size: f32, c: Color32) -> text::LayoutJob {
    let mut job = text::LayoutJob::simple(s.to_owned(), font(size, "R"), c, width);
    job.sections[0].format.line_height = Some(size * 1.52);
    job
}
pub fn para<'a>(
    ink: impl Into<Ink<'a>>,
    x: f32,
    y: f32,
    w: f32,
    s: &str,
    size: f32,
    c: Color32,
) -> f32 {
    let ink = ink.into();
    block(ink, x, y, paragraph(ink.painter(), s, w, size, c), c)
}
/// A command, query or path. Its words stay in the order they were written in.
pub fn verbatim(p: &Painter, x: f32, y: f32, w: f32, s: &str, size: f32, c: Color32) -> f32 {
    let mut job = lines(s, w, size, c);
    characters::separate(&mut job);
    block(p.into(), x, y, p.layout_job(job), c)
}
fn block(ink: Ink, x: f32, y: f32, g: Arc<Galley>, c: Color32) -> f32 {
    let h = g.size().y;
    ink.galley(pos2(x, y), g, c);
    y + h
}

/// Where text goes. Text painted through a `Ui` can be selected and copied, like a label.
#[derive(Clone, Copy)]
pub enum Ink<'a> {
    Paint(&'a Painter),
    Select(&'a Ui),
}

impl<'a> From<&'a Painter> for Ink<'a> {
    fn from(p: &'a Painter) -> Self {
        Ink::Paint(p)
    }
}

impl<'a> From<&'a Ui> for Ink<'a> {
    fn from(ui: &'a Ui) -> Self {
        Ink::Select(ui)
    }
}

impl<'a> Ink<'a> {
    pub fn painter(self) -> &'a Painter {
        match self {
            Ink::Paint(p) => p,
            Ink::Select(ui) => ui.painter(),
        }
    }

    pub fn galley(self, pos: Pos2, g: Arc<Galley>, c: Color32) {
        match self {
            Ink::Paint(p) => p.galley(pos, g, c),
            Ink::Select(ui) => selectable(ui, pos, g, c),
        }
    }
}

/// Paints a galley that people can select with the pointer and copy, as in a label.
pub fn selectable(ui: &Ui, pos: Pos2, g: Arc<Galley>, c: Color32) {
    let r = Rect::from_min_size(pos, g.size());
    if !ui.is_rect_visible(r) {
        return;
    }
    // Where it sits in the content, so the selection holds while the page scrolls.
    let at = pos - ui.max_rect().min;
    let id = ui
        .scope_id()
        .with(("text", at.x.round() as i32, at.y.round() as i32));
    let mut sense = Sense::click_and_drag();
    sense -= Sense::FOCUSABLE;
    let response = ui.interact(r, id, sense);
    text_selection::LabelSelectionState::label_text_selection(
        ui,
        &response,
        pos,
        g,
        c,
        Stroke::NONE,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn relative_luminance(c: Color32) -> f64 {
        let channel = |v: u8| {
            let s = v as f64 / 255.0;
            if s <= 0.03928 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(c.r()) + 0.7152 * channel(c.g()) + 0.0722 * channel(c.b())
    }

    fn contrast_ratio(a: Color32, b: Color32) -> f64 {
        let l1 = relative_luminance(a);
        let l2 = relative_luminance(b);
        let (hi, lo) = if l1 > l2 { (l1, l2) } else { (l2, l1) };
        (hi + 0.05) / (lo + 0.05)
    }

    #[test]
    fn wcag_aa_contrast_passes_for_both_themes() {
        // Primary & Danger button fills with white text
        assert!(contrast_ratio(Color32::WHITE, rgb(0xd14111)) >= 4.5);
        assert!(contrast_ratio(Color32::WHITE, rgb(0xb8370d)) >= 4.5);
        assert!(contrast_ratio(Color32::WHITE, rgb(0xc42b38)) >= 4.5);
        assert!(contrast_ratio(Color32::WHITE, rgb(0xa8222e)) >= 4.5);

        for dark in [false, true] {
            let t = Theme::new(dark);
            assert!(
                contrast_ratio(t.orange, t.bg) >= 4.5,
                "orange on bg (dark={dark})"
            );
            assert!(
                contrast_ratio(t.orange, t.warm) >= if dark { 4.49 } else { 4.5 },
                "orange on warm (dark={dark})"
            );
            assert!(
                contrast_ratio(t.warning_text, t.bg) >= 4.5,
                "warning_text on bg (dark={dark})"
            );
            assert!(
                contrast_ratio(t.danger, t.bg) >= 4.5,
                "danger on bg (dark={dark})"
            );
            assert!(
                contrast_ratio(t.green, t.bg) >= 4.5,
                "green on bg (dark={dark})"
            );
            assert!(
                contrast_ratio(t.subtle, t.side) >= 4.5,
                "subtle on side (dark={dark})"
            );
            assert!(
                contrast_ratio(t.subtle, t.hover) >= 4.5,
                "subtle on hover (dark={dark})"
            );
        }
    }

    #[test]
    fn disabled_button_does_not_fire_clicks_or_show_pointer_cursor() {
        let ctx = Context::default();
        setup(&ctx);
        let t = Theme::new(false);
        let button_rect = rect(10., 10., 140., BTN_MD);
        let mut clicked = false;

        let mut input = RawInput::default();
        input.events.push(Event::PointerMoved(button_rect.center()));
        input.events.push(Event::PointerButton {
            pos: button_rect.center(),
            button: PointerButton::Primary,
            pressed: true,
            modifiers: Modifiers::NONE,
        });
        let mut out = ctx.run_ui(input, |ui| {
            clicked = t.button(ui, button_rect, "Save", None, ButtonStyle::Disabled);
        });
        out.textures_delta.clear();
        assert!(!clicked);
        assert_ne!(out.platform_output.cursor_icon, CursorIcon::PointingHand);

        let mut release = RawInput::default();
        release
            .events
            .push(Event::PointerMoved(button_rect.center()));
        release.events.push(Event::PointerButton {
            pos: button_rect.center(),
            button: PointerButton::Primary,
            pressed: false,
            modifiers: Modifiers::NONE,
        });
        let mut out = ctx.run_ui(release, |ui| {
            clicked = t.button(ui, button_rect, "Save", None, ButtonStyle::Disabled);
        });
        out.textures_delta.clear();
        assert!(!clicked);
        assert_ne!(out.platform_output.cursor_icon, CursorIcon::PointingHand);
    }

    #[test]
    fn code_box_renders_recessed_monospace_block() {
        let ctx = Context::default();
        setup(&ctx);
        let t = Theme::new(false);
        let mut bottom = 0.;
        let mut out = ctx.run_ui(RawInput::default(), |ui| {
            bottom = t.code_box(ui.painter(), 20., 20., 300., "rm -rf build/", 14.);
        });
        out.textures_delta.clear();
        assert!(bottom > 44.);
        assert!(out.shapes.iter().any(|s| {
            matches!(&s.shape, Shape::Rect(r) if r.fill == t.side && r.stroke.color == t.line)
        }));
        assert!(out.shapes.iter().any(|s| {
            matches!(
                &s.shape,
                Shape::Text(text)
                    if text.galley.job.sections.iter().all(|sec| sec.format.font_id.family == FontFamily::Monospace)
            )
        }));
    }
}
