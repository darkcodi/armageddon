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
    /// The choices picked so far for the questions that wait here.
    pub(super) fn picks(&self, open: &[&Message]) -> BTreeMap<Id, usize> {
        let picked = open
            .iter()
            .filter_map(|m| self.v.picks.get_key_value(&m.id));
        picked.map(|(id, pick)| (*id, *pick)).collect()
    }

    /// One of the questions that wait in this chat. A message answers all of them, so the choices
    /// go once each question has one.
    pub(super) fn question(&mut self, a: &mut Page, m: &Message, open: &[&Message]) {
        let (x, w) = (a.x, a.w);
        a.x += 9.;
        a.w -= 18.;
        a.y = markdown(&*a.ui, a.t, a.x, a.y + 4., a.w, m.question(), 16., a.t.text) + 12.;
        let several = open.len() > 1;
        let picked = self.v.picks.get(&m.id).copied();
        let picked = several.then(|| picked.unwrap_or(usize::MAX));
        if let Some(pick) = choices(a, m, picked) {
            let mut picks = self.picks(open);
            picks.insert(m.id, pick);
            if picks.len() == open.len() {
                (self.send)(Command::Answer {
                    stream: m.stream,
                    picks,
                    text: String::new(),
                    events: vec![],
                });
            } else {
                self.v.picks.insert(m.id, pick);
            }
        }
        (a.x, a.w) = (x, w);
        a.y += 6.;
    }
}

/// The buttons, side by side if none has a detail. `picked` is for a choice that doesn't go at
/// once, which shows as a radio button. Returns the one that was clicked.
fn choices(a: &mut Page, m: &Message, picked: Option<usize>) -> Option<usize> {
    let detail = |c: &Choice| c.detail.clone().filter(|d| !d.trim().is_empty());
    let brief = m.choices().iter().all(|c| detail(c).is_none());
    let (t, p) = (a.t, a.ui.painter().clone());
    let lead = if picked.is_some() { 24. } else { 0. };
    let room = a.w - 2. * PAD.x - lead;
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
                title.size().x + lead + 2. * PAD.x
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
        let mut at = pos2(r.left() + PAD.x, r.center().y - text_h / 2.);
        if let Some(pick) = picked {
            let center = pos2(at.x + 7., at.y + title.size().y / 2.);
            let on = pick == i;
            let ring = if on { t.orange } else { t.subtle };
            p.circle_stroke(center, 7., (1.5, ring));
            if on {
                p.circle_filled(center, 3.5, t.orange);
            }
            at.x += lead;
        }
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
