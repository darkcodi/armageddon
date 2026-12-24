//! The controls of the review.
use super::*;

/// A painter that only measures.
pub(super) fn unseen(p: &Painter) -> Painter {
    let mut p = p.clone();
    p.set_invisible();
    p
}

/// A paragraph in the middle of a page. Returns where it ends.
pub(in crate::live) fn centered(
    p: &Painter,
    x: f32,
    y: f32,
    w: f32,
    text: &str,
    size: f32,
    c: Color32,
) -> f32 {
    let mut job = text::LayoutJob::simple(text.into(), font(size, "R"), c, w);
    job.halign = Align::Center;
    for section in &mut job.sections {
        section.format.line_height = Some(size * 1.52);
    }
    let g = p.layout_job(job);
    let end = y + g.size().y;
    p.galley(pos2(x, y), g, c);
    end
}

/// The box of a checkbox that can be clicked anywhere in `r`.
pub(super) fn tick(
    ui: &Ui,
    t: &Theme,
    r: Rect,
    key: impl AsIdSalt,
    on: bool,
    enabled: bool,
) -> bool {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let mut a = ui.interact(r, ui.scope_id().with(key), sense);
    if enabled {
        a = a.on_hover_cursor(CursorIcon::PointingHand);
    }
    let over = enabled && (a.hovered() || a.has_focus());
    t.tick(ui.painter(), r.center(), Some(on), over);
    if a.has_focus() {
        let ring = Rect::from_center_size(r.center(), vec2(24., 24.));
        let stroke = (1.5, t.orange);
        ui.painter()
            .rect_stroke(ring, RADIUS_MD, stroke, StrokeKind::Inside);
    }
    reveal(ui, &a, r);
    a.clicked()
}

/// Rows just outside of a list are there for the keyboard. One that gets the focus comes into
/// view, so that every row can be reached with Tab.
pub(super) fn reveal(ui: &Ui, a: &Response, r: Rect) {
    if a.gained_focus() && !ui.clip_rect().contains_rect(r) {
        ui.scroll_to_rect_animation(r.expand(8.), None, style::ScrollAnimation::none());
        ui.ctx().request_repaint();
    }
}

/// A short text that can be clicked. Returns where it starts.
pub(in crate::live) fn link(
    ui: &Ui,
    t: &Theme,
    right: f32,
    cy: f32,
    name: &str,
    key: impl AsIdSalt,
    color: Color32,
) -> (bool, f32) {
    let w = measure(ui.painter(), name, 13., "M") + 12.;
    let r = rect(right - w, cy - 13., w, 26.);
    let a = ui
        .interact(r, ui.scope_id().with(key), Sense::click())
        .on_hover_cursor(CursorIcon::PointingHand);
    if a.hovered() || a.has_focus() {
        ui.painter().rect_filled(r, RADIUS_SM, t.hover);
    }
    reveal(ui, &a, r);
    label(ui.painter(), r.left() + 6., cy, name, 13., "M", color);
    (a.clicked(), r.left())
}

/// A row of a menu: what it stands for, a workstream's sprite, and its name.
pub(in crate::live) struct Item {
    pub stream: Option<Id>,
    pub name: String,
    pub current: bool,
}

/// A quiet button with the current choice, which opens a list of the others. The one chosen.
pub(in crate::live) fn choose(
    ui: &Ui,
    t: &Theme,
    at: Pos2,
    most: f32,
    height: f32,
    key: &str,
    name: &str,
    items: impl FnOnce() -> Vec<Item>,
) -> (Option<usize>, Rect) {
    let p = ui.painter();
    let text = measure(p, name, 14., "M").min(most - 44.);
    let r = rect(at.x, at.y, text + 44., height);
    let a = ui
        .interact(r, ui.scope_id().with(key), Sense::click())
        .on_hover_cursor(CursorIcon::PointingHand);
    reveal(ui, &a, r);
    let popup = Popup::from_toggle_button_response(&a).align(RectAlign::BOTTOM_START);
    let over = a.hovered() || a.has_focus() || popup.is_open();
    p.rect_filled(r, RADIUS_MD, if over { t.hover } else { t.pop });
    let edge = if a.has_focus() {
        (1.5, t.orange)
    } else {
        (1., t.line)
    };
    p.rect_stroke(r, RADIUS_MD, edge, StrokeKind::Inside);
    fit(
        p,
        r.left() + 12.,
        r.center().y,
        name,
        text + 1.,
        14.,
        "M",
        t.ink,
    );
    let arrow = pos2(r.right() - 16., r.center().y);
    icon(p, Icon::Down, arrow, 14., t.subtle);
    if !popup.is_open() && !a.clicked() {
        return (None, r);
    }
    let items = items();
    let mut chosen = None;
    popup.width(276.).frame(sheet(ui, t)).show(|ui| {
        ui.set_width(264.);
        ui.spacing_mut().item_spacing.y = 0.;
        ScrollArea::vertical().max_height(272.).show(ui, |ui| {
            for (i, item) in items.iter().enumerate() {
                let (_, r) = ui.allocate_space(vec2(264., 34.));
                if t.hit(ui, r, &format!("{key}-{i}")) {
                    chosen = Some(i);
                }
                let (p, cy) = (ui.painter(), r.center().y);
                let mut left = r.left() + 10.;
                if let Some(id) = item.stream {
                    sprite(p, id as usize, pos2(left + 8., cy), 1.5, t.dark);
                    left += 25.;
                }
                let weight = if item.current { "M" } else { "R" };
                let width = r.right() - left - 32.;
                fit(p, left, cy, &item.name, width, 14., weight, t.text);
                if item.current {
                    icon(p, Icon::Check, pos2(r.right() - 16., cy), 15., t.orange);
                }
            }
        });
    });
    (chosen, r)
}

/// What opens over a page.
fn sheet(ui: &Ui, t: &Theme) -> Frame {
    Frame::popup(ui.style())
        .inner_margin(6)
        .fill(t.pop)
        .stroke((1., t.line))
        .corner_radius(RADIUS_LG)
}

/// What the search couldn't look at: the first thing in a line, which opens to all of them.
pub(super) fn left_out(a: &mut Page, d: &Discovery, middle: bool) {
    let notes = missing(d);
    let [first, more @ ..] = notes.as_slice() else {
        return;
    };
    let (t, p) = (a.t, a.ui.painter().clone());
    let first = visible(&p, first, false);
    let more = match more.len() {
        0 => String::new(),
        n => format!("  ·  {n} more"),
    };
    let (whole, tail) = (measure(&p, &first, 14., "R"), measure(&p, &more, 14., "R"));
    let opens = !more.is_empty() || whole > a.w;
    let arrow = if opens { 22. } else { 0. };
    let text = whole.min(a.w - tail - arrow);
    let width = text + tail + arrow;
    let x = a.x + if middle { (a.w - width) / 2. } else { 0. };
    let (r, cy) = (rect(x - 6., a.y - 5., width + 12., 26.), a.y + 8.);
    a.y += 26.;
    let hit = opens.then(|| {
        let id = a.ui.scope_id().with("left-out");
        let hit = a.ui.interact(r, id, Sense::click());
        hit.on_hover_cursor(CursorIcon::PointingHand)
    });
    if hit.as_ref().is_some_and(|a| a.hovered() || a.has_focus()) {
        p.rect_filled(r, RADIUS_SM, t.hover);
    }
    fit(&p, x, cy, &first, text + 1., 14., "R", t.muted);
    let Some(hit) = hit else {
        return;
    };
    reveal(a.ui, &hit, r);
    label(&p, x + text, cy, &more, 14., "R", t.muted);
    icon(&p, Icon::Down, pos2(x + width - 7., cy), 14., t.subtle);
    let below = match middle {
        true => RectAlign::BOTTOM,
        false => RectAlign::BOTTOM_START,
    };
    let popup = Popup::from_toggle_button_response(&hit).align(below);
    let width = a.w.min(480.);
    popup.width(width).frame(sheet(a.ui, t)).show(|ui| {
        ui.set_width(width - 12.);
        ui.spacing_mut().item_spacing.y = 0.;
        ScrollArea::vertical().max_height(272.).show(ui, |ui| {
            for note in notes {
                let note = visible(ui.painter(), note, false);
                let g = paragraph(ui.painter(), &note, width - 32., 14., t.ink);
                let (_, r) = ui.allocate_space(vec2(width - 12., g.size().y + 10.));
                ui.painter().galley(r.min + vec2(10., 5.), g, t.ink);
            }
        });
    });
}

/// What stands before a step that isn't done: dots that move while the Sorting Hat works, and a
/// still one while it waits for the person.
pub(super) fn mark(ui: &Ui, t: &Theme, waits: bool, at: Pos2) {
    if waits {
        ui.painter().circle_filled(at, 3.5, t.orange);
    } else {
        thinking_dots(ui, ui.painter(), at, 5.5, 1.7, 2.4, t.muted);
    }
}

/// The Sorting Hat with a title and a few words below it, in the upper half of `r`.
pub(super) fn blank(a: &mut Page, r: Rect, title: &str, detail: &str) {
    let (t, p, x) = (a.t, a.ui.painter().clone(), r.center().x);
    a.y = r.top() + (r.height() * 0.24).max(48.);
    sorting_hat(&p, pos2(x, a.y), 4.7, t.dark);
    a.y += 66.;
    p.text(
        pos2(x, a.y),
        Align2::CENTER_CENTER,
        title,
        font(23., "B"),
        t.text,
    );
    a.y += 30.;
    if !detail.is_empty() {
        a.y = centered(&p, x, a.y, a.w.min(480.), detail, 15., t.muted) + 8.;
    }
    a.y += 18.;
}

/// A button in the middle of a page.
pub(super) fn middle(a: &mut Page, r: Rect, name: &str, style: ButtonStyle) -> bool {
    let width = a.action_width(name, None).max(120.);
    let button = rect(r.center().x - width / 2., a.y, width, BTN_LG);
    a.y += BTN_LG;
    a.t.button(a.ui, button, name, None, style)
}

/// Covers what is below it more and more between two heights.
pub(super) fn fade(p: &Painter, x: f32, w: f32, from: f32, to: f32, color: Color32) {
    let mut mesh = epaint::Mesh::default();
    for (y, color) in [(from, Color32::TRANSPARENT), (to, color)] {
        mesh.colored_vertex(pos2(x, y), color);
        mesh.colored_vertex(pos2(x + w, y), color);
    }
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(2, 1, 3);
    p.add(mesh);
}

pub(super) fn is_web(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://")
}
