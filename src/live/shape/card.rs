//! A search for related events, as its chat shows it.
use super::*;

impl Desktop<'_> {
    /// A search for related events in the chat that it belongs to. A finished one is only a line.
    pub(in crate::live) fn find_card(&mut self, a: &mut Page, d: &Discovery) {
        let (t, p) = (a.t, a.ui.painter().clone());
        let (x, y, w) = (a.x + 45., a.y, a.w - 45.);
        if !d.open() {
            self.found_line(a, d, x, w);
            return;
        }
        let bg = p.add(Shape::Noop);
        let mut ui = a.ui.new_child(
            UiBuilder::new()
                .max_rect(rect(x, y, w, 1.))
                .id_salt(("search", d.id, d.revision)),
        );
        let b = &mut Page {
            ui: &mut ui,
            t,
            x: x + 20.,
            y: y + 16.,
            w: w - 40.,
        };
        let step = self.step(d);
        let title = match &d.stage {
            Stage::Searching if d.drafts.is_empty() => "Looking for related events".into(),
            Stage::Failed(_) if d.drafts.is_empty() => "The search ended early".into(),
            Stage::Ready if d.drafts.is_empty() => "I didn’t find related events".into(),
            _ => topic(d),
        };
        let title = visible(&p, &title, false);
        sorting_hat(&p, pos2(b.x + 12., b.y + 13.), 1.8, t.dark);
        fit(
            &p,
            b.x + 36.,
            b.y + 13.,
            &title,
            b.w - 100.,
            16.,
            "B",
            t.text,
        );
        b.y += 36.;
        let say = |b: &mut Page, text: &str, color| {
            let text = visible(&p, text, false);
            b.y = para(&p, b.x, b.y, b.w, &text, 15., color) + 8.;
        };
        let plan = Plan::of(d);
        let mut wide = None;
        let mut close = "Close";
        if let Some(step) = &step {
            let cy = b.y + 10.;
            mark(b.ui, t, waits(self.s, d), pos2(b.x + 12., cy + 1.));
            let line = visible(&p, step, false);
            fit(&p, b.x + 36., cy, &line, b.w - 36., 15., "R", t.muted);
            b.y += 30.;
            // A turn that changes drafts is stopped. A search without any is given up.
            let (name, command) = match d.drafts.is_empty() {
                true => ("Cancel", Command::CloseReview(d.id)),
                false => ("Stop", Command::StopReview(d.id)),
            };
            if link(b.ui, t, b.end() + 6., y + 29., name, "stop", t.muted).0 {
                (self.send)(command);
            }
        } else if let Stage::Failed(why) = &d.stage {
            say(b, why, t.muted);
            wide = Some("Try again".to_owned());
        } else if d.drafts.is_empty() {
            if let Some(said) = d.talk.last().filter(|r| !r.mine) {
                let text = visible(&p, &said.text, false);
                b.y = markdown(&*b.ui, t, b.x, b.y, b.w, &text, 15., t.ink) + 8.;
            }
            say(b, &looked(self.s, d), t.muted);
            left_out(b, d, false);
        } else {
            if let [one] = d.drafts.as_slice()
                && !one.summary.is_empty()
            {
                say(b, &one.summary, t.ink);
            }
            say(b, &related_line(d), t.muted);
            if plan.is_mixed() {
                say(b, &plan.steps(self.s).join("  ·  "), t.muted);
            }
            close = "Dismiss";
            wide = match (d.drafts.as_slice(), plan.is_empty()) {
                (_, true) => None,
                ([one], _) if one.goal == Goal::New && !plan.is_mixed() => {
                    Some("Create workstream".into())
                }
                ([one], _) if matches!(one.goal, Goal::Stream(_)) && !plan.is_mixed() => {
                    Some("Add events".into())
                }
                _ => Some(plan.button()),
            };
        }
        b.y += 8.;
        let mut right = b.end();
        if let Some(name) = &wide {
            let (clicked, left) = b.action_at(right, name, None, ButtonStyle::Primary);
            if clicked {
                (self.send)(if matches!(d.stage, Stage::Failed(_)) {
                    Command::RetryReview(d.id)
                } else {
                    Command::ConfirmReview {
                        id: d.id,
                        revision: d.revision,
                    }
                });
            }
            right = left - 10.;
        }
        let review = match (d.drafts.is_empty(), &d.stage) {
            (false, _) => Some("Review events"),
            (true, Stage::Ready) if step.is_none() => Some("Give a clue"),
            _ => None,
        };
        if let Some(name) = review {
            let style = if wide.is_none() && !d.drafts.is_empty() {
                ButtonStyle::Primary
            } else {
                ButtonStyle::Secondary
            };
            if b.action_at(right, name, None, style).0 {
                self.v.go(Drafts(d.id));
            }
        }
        if wide.is_some() || review.is_some() {
            // Not where “Stop” was: a second click there would throw the drafts away.
            if step.is_none() && t.ghost_button(b.ui, b.x, b.y, BTN_MD, close, None) {
                (self.send)(Command::CloseReview(d.id));
            }
            b.y += BTN_MD;
        } else {
            b.y -= 10.;
        }
        let r = rect(x, y, w, b.y - y + 18.);
        p.set(bg, Shape::rect_filled(r, RADIUS_XL, t.pop));
        p.rect_stroke(r, RADIUS_XL, (1., t.line), StrokeKind::Inside);
        let y = r.bottom() + 12.;
        let b = &mut Page {
            ui: a.ui,
            t,
            x,
            y,
            w,
        };
        // The Sorting Hat's own chat has them in its tray.
        if d.purpose != Purpose::Related(None) {
            self.asks(b, d.id);
        }
        a.y = b.y + 13.;
    }

    pub(super) fn found_line(&mut self, a: &mut Page, d: &Discovery, x: f32, w: f32) {
        let (t, p, y) = (a.t, a.ui.painter().clone(), a.y);
        let to = d.drafts.iter().find_map(|draft| match draft.goal {
            Goal::Stream(id) if Purpose::Related(Some(id)) != d.purpose => Some(id),
            _ => None,
        });
        let text = match (&d.done, to) {
            (Some(done), Some(to)) => {
                format!("{}  ·  {}", saved(done).join("  ·  "), name(self.s, to))
            }
            (Some(done), None) => saved(done).join("  ·  "),
            _ => "Looked for related events  ·  Nothing added".into(),
        };
        let r = rect(x - 8., y, w + 16., BTN_SM);
        if let Some(to) = to
            && t.hit(a.ui, r, &format!("found-{}", d.id))
        {
            self.v.go(Chat(to));
        }
        let text = visible(&p, &text, false);
        icon(
            &p,
            Icon::Search,
            pos2(a.x + 15., r.center().y),
            16.,
            t.subtle,
        );
        fit(&p, x, r.center().y, &text, w - 24., 14., "M", t.muted);
        if to.is_some() {
            icon(
                &p,
                Icon::Arrow,
                pos2(a.end() - 8., r.center().y),
                16.,
                t.subtle,
            );
        }
        a.y = r.bottom() + 25.;
    }
}
