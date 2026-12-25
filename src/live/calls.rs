//! Calls to the person's own MCP servers. Those that follow each other are one card, because an
//! agent can make dozens in a turn.
use super::*;
use domain::{Call, Outcome};

fn state(outcome: Outcome, t: &Theme) -> (&'static str, Color32) {
    match outcome {
        Outcome::Running => ("In progress", t.orange),
        Outcome::Completed => ("Completed", t.green),
        Outcome::Failed => ("Failed", t.muted),
        Outcome::Rejected => ("Rejected", t.muted),
        Outcome::Stopped => ("Stopped", t.muted),
    }
}

/// How calls stand together: what still runs, or else what didn't work.
fn summary(all: &[Outcome], t: &Theme) -> (String, Color32) {
    use Outcome::*;
    let mut order = [Running, Failed, Rejected, Stopped].into_iter();
    let outcome = order.find(|o| all.contains(o)).unwrap_or(Completed);
    let (name, color) = state(outcome, t);
    let count = all.iter().filter(|o| **o == outcome).count();
    if outcome == Running || count == all.len() {
        return (name.into(), color);
    }
    (format!("{count} {}", name.to_lowercase()), color)
}

fn toggle(set: &mut BTreeSet<Id>, id: Id) {
    if !set.remove(&id) {
        set.insert(id);
    }
}

impl Desktop<'_> {
    /// A card for calls to the same server.
    pub(super) fn calls(&mut self, a: &mut Page, calls: &[&Call]) {
        let Some(first) = calls.first() else {
            return;
        };
        let (x, y, w, t, p) = (a.x, a.y, a.w, a.t, a.ui.painter().clone());
        let back = p.add(Shape::Noop);
        let open = self.v.expanded_cards.contains(&first.id);
        let server = visible(&p, &first.server, true);
        let (heading, detail) = match calls {
            [call] => {
                let tool = visible(&p, &call.tool, true);
                (format!("{server}: {tool}"), String::new())
            }
            _ => (server.into_owned(), format!("{} calls", calls.len())),
        };
        let all: Vec<_> = calls.iter().map(|c| self.s.outcome(c)).collect();
        let (name, color) = summary(&all, t);
        let key = ("calls", first.id);
        if a.card_line(key, Icon::Plug, &heading, &detail, (&name, color), open) {
            toggle(&mut self.v.expanded_cards, first.id);
            a.ui.ctx().request_repaint();
        }
        if open {
            if let [call] = calls {
                input(a, call);
            } else {
                for (call, outcome) in calls.iter().zip(all) {
                    self.call(a, call, outcome);
                }
            }
            a.y += 6.;
        }
        let r = rect(x, y, w, a.y - y);
        let line = Stroke::new(1., t.line);
        let shape = epaint::RectShape::new(r, RADIUS_LG, t.pop, line, StrokeKind::Inside);
        p.set(back, shape);
        a.y += 8.;
    }

    /// One of several. Only what didn't go as it should says how it went.
    fn call(&mut self, a: &mut Page, call: &Call, outcome: Outcome) {
        let (x, w, t, p) = (a.x, a.w, a.t, a.ui.painter().clone());
        let r = rect(x + 6., a.y, w - 12., 34.);
        if t.hit(a.ui, r, &format!("call-{}", call.id)) {
            toggle(&mut self.v.call_inputs, call.id);
            a.ui.ctx().request_repaint();
        }
        let cy = r.center().y;
        let mut room = w - 76.;
        if outcome != Outcome::Completed {
            let (name, color) = state(outcome, t);
            right(&p, x + w - 34., cy, name, 13., color);
            room -= measure(&p, name, 13., "R") + 16.;
        }
        let tool = visible(&p, &call.tool, true);
        fit(&p, x + 42., cy, &tool, room, 14., "R", t.text);
        let open = self.v.call_inputs.contains(&call.id);
        let glyph = if open { Icon::Down } else { Icon::Arrow };
        icon(&p, glyph, pos2(x + w - 18., cy), 15., t.subtle);
        a.y = r.bottom();
        if open {
            input(a, call);
        }
    }
}

fn input(a: &mut Page, call: &Call) {
    let p = a.ui.painter();
    let text = visible(p, &call.input, true);
    let bottom = a.t.code_box(p, a.x + 14., a.y + 2., a.w - 28., &text, 13.);
    a.y = bottom + 8.;
}
