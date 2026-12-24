//! What a Lead asks, pinned above the composer with its choices as buttons.
use super::*;
use armageddon_agents::mcp::catalogue::Choice;
use domain::Message;

const PAD: Vec2 = vec2(14., 8.);
const GAP: f32 = 8.;

/// The first line of a question, for a place with room for one.
pub(super) fn headline(question: &str) -> String {
    let line = question.lines().find(|l| !l.trim().is_empty());
    let line = plain_text(line.unwrap_or_default());
    if line.is_empty() {
        "Question".into()
    } else {
        line
    }
}

/// The title of the tray above the composer, by what waits in it.
pub(super) fn heading(questions: usize, approvals: usize) -> String {
    let count = |n, name| match n {
        0 => None,
        1 => Some(format!("1 {name}")),
        _ => Some(format!("{n} {name}s")),
    };
    let parts = [count(questions, "question"), count(approvals, "approval")];
    let parts: Vec<_> = parts.into_iter().flatten().collect();
    format!("{} waiting", parts.join(" and "))
}

impl Desktop<'_> {
    /// One of the questions that wait in this chat. A choice answers this one alone.
    pub(super) fn question(&mut self, a: &mut Page, m: &Message) {
        let (x, w) = (a.x, a.w);
        a.x += 9.;
        a.w -= 18.;
        a.y += 4.;
        if dismiss(a, m.id) {
            (self.send)(Command::DismissQuestion {
                stream: m.stream,
                question: m.id,
            });
        }
        let room = a.w - BTN_SM;
        a.y = markdown(&*a.ui, a.t, a.x, a.y, room, m.question(), 16., a.t.text) + 12.;
        if let Some(choice) = choices(a, m) {
            (self.send)(Command::Answer {
                stream: m.stream,
                question: m.id,
                choice,
            });
        }
        (a.x, a.w) = (x, w);
        a.y += 6.;
    }
}

/// The cross at the top right of a question, next to its first line.
pub(super) fn dismiss(a: &mut Page, id: Id) -> bool {
    let r = rect(a.end() - BTN_SM + 7., a.y - 4., BTN_SM, BTN_SM);
    let scoped =
        a.ui.new_child(UiBuilder::new().max_rect(r).id_salt(("dismiss", id)));
    let cross = Some(Icon::Close);
    a.t.button(&scoped, r, "", cross, ButtonStyle::Ghost)
}

/// The buttons, side by side if none has a detail. Returns the one that was clicked.
fn choices(a: &mut Page, m: &Message) -> Option<usize> {
    let detail = |c: &Choice| c.detail.clone().filter(|d| !d.trim().is_empty());
    let brief = m.choices().iter().all(|c| detail(c).is_none());
    let (t, p) = (a.t, a.ui.painter().clone());
    let room = a.w - 2. * PAD.x;
    let (mut x, mut row, mut clicked) = (a.x, 0_f32, None);
    for (i, c) in m.choices().iter().enumerate() {
        // The person says this by clicking it, so nothing in it may stay unseen.
        let title = visible(&p, c.title.trim(), false).into_owned();
        let title = text::LayoutJob::simple(title, font(14., "M"), t.text, room);
        let title = p.layout_job(title);
        let detail = detail(c).map(|d| paragraph(&p, &visible(&p, &d, false), room, 14., t.muted));
        let text_h = title.size().y + detail.as_ref().map_or(0., |d| d.size().y + 2.);
        let size = vec2(
            if brief {
                title.size().x + 2. * PAD.x
            } else {
                a.w
            },
            (text_h + 2. * PAD.y).max(BTN_MD),
        );
        if x > a.x && x + size.x > a.end() {
            x = a.x;
            a.y += row + GAP;
            row = 0.;
        }
        let r = Rect::from_min_size(pos2(x, a.y), size);
        let id = a.ui.scope_id().with(("choice", m.id, i));
        let hit = a.ui.interact(r, id, Sense::click());
        let hit = hit.on_hover_cursor(CursorIcon::PointingHand);
        let over = hit.hovered() || hit.has_focus();
        p.rect_filled(r, RADIUS_MD, if over { t.hover } else { t.pop });
        let edge = if hit.has_focus() {
            (1.5, t.orange)
        } else {
            (1., t.line)
        };
        p.rect_stroke(r, RADIUS_MD, edge, StrokeKind::Inside);
        let at = pos2(r.left() + PAD.x, r.center().y - text_h / 2.);
        let below = at + vec2(0., title.size().y + 2.);
        p.galley(at, title, t.text);
        if let Some(detail) = detail {
            p.galley(below, detail, t.muted);
        }
        if hit.clicked() {
            clicked = Some(i);
        }
        x += size.x + GAP;
        row = row.max(size.y);
    }
    if row > 0. {
        a.y += row + GAP;
    }
    clicked
}
