use crate::art::*;
use eframe::egui::*;
use std::sync::Arc;

mod characters;
mod markdown;
pub use characters::{system_fonts, visible};
pub use markdown::{markdown, plain_text};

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
            subtle: tone(0x707275, 0xa6a6aa),
            line: tone(0xe3e3df, 0x37383a),
            pop: tone(0xffffff, 0x252628),
            hover: tone(0xeeeeeb, 0x303134),
            warm: tone(0xffe5d8, 0x573325),
            orange: tone(0xe94f1a, 0xff8253),
            green: tone(0x21855f, 0x58d6a4),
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
            ui.painter().rect_filled(r, 8, self.hover);
        }
        a.clicked()
    }
    pub fn button(&self, ui: &Ui, r: Rect, name: &str, glyph: &str, style: &str) -> bool {
        let p = ui.painter();
        let key = if name.is_empty() { glyph } else { name };
        let tip = match glyph {
            "back" => "Back to conversation",
            "attach" => "Reference an event",
            "plus" => "New workstream",
            "sidebar" => "Toggle sidebar",
            "moon" => "Dark appearance",
            "sun" => "Light appearance",
            "send" => "Send message",
            _ => "",
        };
        let a = ui
            .interact(r, ui.scope_id().with(key), Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand);
        let a = if name.is_empty() && !tip.is_empty() {
            a.on_hover_text(tip)
        } else {
            a
        };
        let over = a.hovered() || a.has_focus();
        let (fill, fg) = match style {
            "main" => (
                if over { rgb(0xcd4011) } else { rgb(0xe84b14) },
                Color32::WHITE,
            ),
            "active" => (self.hover, self.text),
            "outline" => (if over { self.hover } else { self.pop }, self.text),
            "off" => (self.hover, self.subtle),
            _ => (
                if over {
                    self.hover
                } else {
                    Color32::TRANSPARENT
                },
                self.muted,
            ),
        };
        p.rect_filled(r, 8, fill);
        if style == "outline" {
            p.rect_stroke(r, 8, (1., self.line), StrokeKind::Inside);
        }
        let w = measure(p, name, 14., "M");
        let gap = if glyph.is_empty() {
            0.
        } else if name.is_empty() {
            18.
        } else {
            24.
        };
        let l = r.center().x - (w + gap) / 2.;
        let trailing = !name.is_empty() && glyph == "arrow";
        if gap > 0. {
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
        a.clicked() && style != "off"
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
        p.rect_filled(rect(left, y, width, 38.), 9, self.side);
        left += 3.;
        let mut clicked = None;
        for (choice, name, width) in choices {
            let r = rect(left, y + 3., width, 32.);
            if self.hit(ui, r, &format!("{key}-{name}")) {
                clicked = Some(choice);
            }
            let selected = current == choice;
            if selected {
                p.rect_filled(r, 7, self.warm);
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
        ui.painter()
            .rect(r, 9, self.bg, (1., self.line), StrokeKind::Inside);
        self.editor(ui, r.shrink(12.), key, value, hint, multi)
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
pub fn para(p: &Painter, x: f32, y: f32, w: f32, s: &str, size: f32, c: Color32) -> f32 {
    block(p, x, y, paragraph(p, s, w, size, c), c)
}
/// A command, query or path. Its words stay in the order they were written in.
pub fn verbatim(p: &Painter, x: f32, y: f32, w: f32, s: &str, size: f32, c: Color32) -> f32 {
    let mut job = lines(s, w, size, c);
    characters::separate(&mut job);
    block(p, x, y, p.layout_job(job), c)
}
fn block(p: &Painter, x: f32, y: f32, g: Arc<Galley>, c: Color32) -> f32 {
    let h = g.size().y;
    p.galley(pos2(x, y), g, c);
    y + h
}
