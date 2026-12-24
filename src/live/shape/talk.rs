//! The talk with the Sorting Hat below the list.
use super::*;

impl Desktop<'_> {
    /// How much room the talk and the composer take.
    pub(super) fn foot_height(&self, a: &Page, d: &Discovery) -> f32 {
        let talk = self.talk((&unseen(a.ui.painter())).into(), a, d, 0.);
        let say = self.say_height(a, d);
        // A long message takes some of its room from the talk, not all from the list.
        let most = (self.talk_room(a) - (say - COMPOSER)).max(50.);
        say + 14. + if talk > 0. { talk.min(most) + 12. } else { 0. }
    }

    /// The composer grows with the message.
    fn say_height(&self, a: &Page, d: &Discovery) -> f32 {
        let p = a.ui.painter();
        let text = self.v.shape.messages.get(&d.id);
        let text = text.map_or("", |note| note.text.as_str());
        let most = a.ui.max_rect().height() * 0.2;
        COMPOSER - message_line(p) + message_height(p, text, a.w - 72., most)
    }

    pub(super) fn talk_room(&self, a: &Page) -> f32 {
        let h = a.ui.max_rect().height();
        if self.v.shape.talk {
            (h * 0.4).max(120.)
        } else {
            (h * 0.13).max(50.)
        }
    }

    /// The talk about the drafts and where the person adds to it, ending at `bottom`.
    pub(super) fn foot(&mut self, a: &mut Page, r: Rect, bottom: f32, d: &Discovery, hint: &str) {
        let t = a.t;
        let top = bottom - self.foot_height(a, d);
        let say = self.say_height(a, d);
        let composer = bottom - say;
        let area = Rect::from_min_max(
            pos2(r.left(), top + 14.),
            pos2(r.right(), (composer - 12.).max(top + 14.)),
        );
        if area.height() > 1. {
            let mut child =
                a.ui.new_child(UiBuilder::new().max_rect(area).id_salt("talk"));
            child.set_clip_rect(area.intersect(child.clip_rect()));
            let (x, w) = (a.x, a.w);
            let out = ScrollArea::vertical()
                .auto_shrink([false, false])
                .stick_to_bottom(self.v.shape.talk)
                .show(&mut child, |ui| {
                    let top = ui.max_rect().top();
                    let b = Page {
                        ui,
                        t,
                        x,
                        w,
                        y: top,
                    };
                    let end = self.talk((&*b.ui).into(), &b, d, top);
                    b.ui.set_min_height((end - top).max(1.));
                });
            let more = out.content_size.y - out.inner_rect.height();
            if more - out.state.clamped_offset().y > 1. {
                let (from, to) = (area.bottom() - 14., area.bottom());
                fade(a.ui.painter(), a.x + 28., a.w - 60., from, to, t.bg);
            }
            // The way to the earlier turns, or to the end of a long one, stays where it is.
            let more = more > 1. || self.v.shape.talk;
            if d.talk.len() > 1 || more {
                let at = rect(a.end() - 28., area.top() - 2., 28., 28.);
                let open = self.v.shape.talk;
                let hit =
                    a.ui.interact(at, a.ui.scope_id().with("earlier"), Sense::click())
                        .on_hover_cursor(CursorIcon::PointingHand)
                        .on_hover_text(if open {
                            "Latest answer"
                        } else {
                            "Earlier messages"
                        });
                let p = a.ui.painter();
                if hit.hovered() || hit.has_focus() {
                    p.rect_filled(at, RADIUS_MD, t.hover);
                }
                let glyph = if open { Icon::Down } else { Icon::Up };
                icon(p, glyph, at.center(), 16., t.subtle);
                if hit.clicked() {
                    self.v.shape.talk = !open;
                    a.ui.ctx().request_repaint();
                }
            }
        }
        self.work(a, d, area);
        self.say(a, d, rect(a.x, composer, a.w, say), hint);
    }

    /// What the Sorting Hat does now, if anything: the step that it names, or that it goes on.
    pub(super) fn step(&self, d: &Discovery) -> Option<String> {
        if let Some(turn) = self.s.review_turn(d.id) {
            return Some(doing(turn));
        }
        if waits(self.s, d) {
            return Some(ASKS.into());
        }
        (d.stage == Stage::Searching || self.s.review_busy(d.id)).then(|| {
            if d.found.connecting {
                "Connecting related events…".into()
            } else {
                "Looking through your events…".into()
            }
        })
    }

    /// The last answer, or all of the talk. It leaves a line at the end for a turn that runs, or
    /// for one that failed. Returns where it ends.
    pub(super) fn talk(&self, ink: Ink, a: &Page, d: &Discovery, top: f32) -> f32 {
        let (t, p) = (a.t, ink.painter());
        let (x, w) = (a.x + 32., a.w - 32. - 36.);
        let waits = self.step(d).is_some() || matches!(d.stage, Stage::Failed(_));
        // What they have just sent shows at once.
        let note = self.v.shape.messages.get(&d.id);
        let sent = note.and_then(|n| n.sent.as_ref()).map(|said| Remark {
            at: 0,
            mine: true,
            text: said.text.clone(),
        });
        let last = sent.as_ref().or(d.talk.last());
        let shown: Vec<&Remark> = if self.v.shape.talk {
            d.talk.iter().chain(&sent).collect()
        } else if waits || last.is_some_and(|r| r.mine) {
            last.into_iter().filter(|r| r.mine).collect()
        } else {
            last.into_iter().collect()
        };
        let mut y = top;
        for remark in shown {
            let text = visible(p, &remark.text, false);
            if remark.mine {
                // While the drafts are what counts, one line of it is enough.
                let line = event::line(&text, 300);
                let mut job = text::LayoutJob::simple_singleline(line, font(15., "R"), t.text);
                job.wrap = text::TextWrapping::truncate_at_width(w * 0.84);
                let g = if self.v.shape.talk {
                    linked(p, t, &text, w * 0.84, 15., t.text)
                } else {
                    p.layout_job(job).into()
                };
                let size = g.size() + vec2(28., 14.);
                let r = rect(a.end() - 36. - size.x, y, size.x, size.y);
                p.rect_filled(r, RADIUS_LG, t.side);
                g.paint(ink, r.min + vec2(14., 7.), t.text);
                y = r.bottom() + 10.;
            } else {
                sorting_hat(p, pos2(a.x + 12., y + 11.), 1.6, t.dark);
                y = markdown(ink, t, x, y, w, &text, 15., t.ink) + 10.;
            }
        }
        if waits {
            y += 34.;
        }
        (y - 10.).max(top)
    }

    /// The line for a turn that runs or has failed, at the end of the talk.
    pub(super) fn work(&mut self, a: &mut Page, d: &Discovery, area: Rect) {
        let (t, p) = (a.t, a.ui.painter().clone());
        let step = self.step(d);
        let failed = match &d.stage {
            Stage::Failed(why) if step.is_none() => Some(why),
            _ => None,
        };
        let cy = area.bottom() - 12.;
        if step.is_none() && failed.is_none() {
            return;
        }
        let line = Rect::from_min_max(pos2(area.left(), cy - 14.), area.max);
        p.rect_filled(line, 0, t.bg);
        sorting_hat(&p, pos2(a.x + 12., cy), 1.6, t.dark);
        let name = if step.is_some() { "Stop" } else { "Try again" };
        let right = a.end() - if d.talk.len() > 1 { 28. } else { 0. };
        let (clicked, left) = link(a.ui, t, right, cy, name, "turn", t.orange);
        if clicked {
            (self.send)(match failed {
                Some(_) => Command::RetryReview(d.id),
                None => Command::StopReview(d.id),
            });
        }
        let text = step.as_ref().or(failed).map_or("", |text| text.as_str());
        let text = event::line(text, 300);
        let text = visible(&p, &text, false);
        let mut x = a.x + 32.;
        if step.is_some() {
            mark(a.ui, t, waits(self.s, d), pos2(x + 9., cy + 1.));
            x += 28.;
        }
        fit(&p, x, cy, &text, left - x - 10., 15., "R", t.muted);
    }

    pub(super) fn say(&mut self, a: &mut Page, d: &Discovery, r: Rect, hint: &str) {
        let (t, p) = (a.t, a.ui.painter().clone());
        t.box_at(&p, r, RADIUS_XL);
        let time = a.ui.input(|i| i.time);
        let note = self.v.shape.messages.entry(d.id).or_default();
        let same = |text: &str| {
            let mine = d.talk.iter().filter(|r| r.mine && r.text == text);
            mine.count()
        };
        let mut back = false;
        if let Some(said) = &mut note.sent {
            let notice = &self.s.notice;
            if same(&said.text) > said.before {
                note.sent = None;
            } else if !notice.is_empty() && (*notice != said.notice || time > said.at + ANSWER) {
                // Before what they have typed since.
                let more = std::mem::replace(&mut note.text, std::mem::take(&mut said.text));
                if !more.trim().is_empty() {
                    note.text.extend([" ", more.trim()]);
                }
                note.sent = None;
                back = true;
            }
        }
        let lines = r.height() - COMPOSER + message_line(&p);
        let inside = rect(r.left() + 18., r.top() + 15., r.width() - 72., lines);
        let key = format!("say-{}", d.id);
        let (field, enter) = t.message(a.ui, inside, &key, &mut note.text, hint);
        if back && let Some(mut state) = TextEdit::load_state(a.ui.ctx(), field.id) {
            let end = text::CCursor::new(note.text.chars().count());
            let end = Some(text::CCursorRange::one(end));
            state.cursor.set_char_range(end);
            state.store(a.ui.ctx(), field.id);
        }
        if field.has_focus() {
            p.rect_stroke(r, RADIUS_XL, (1.5, t.orange), StrokeKind::Inside);
        }
        let ready = !note.text.trim().is_empty() && note.sent.is_none();
        let send = rect(r.right() - 42., r.bottom() - 42., 34., 34.);
        let send = t.button(a.ui, send, "", Some(Icon::Send), primary(ready));
        if ready && (send || enter) {
            let text = note.text.trim().to_owned();
            note.text.clear();
            note.sent = Some(Said {
                text: text.clone(),
                before: same(&text),
                at: time,
                notice: self.s.notice.clone(),
            });
            field.request_focus();
            (self.send)(Command::AskReview { id: d.id, text });
        }
    }
}
