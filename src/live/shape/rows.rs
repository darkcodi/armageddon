//! The list of a review: drafts, the events in them, and suggested guidelines.
use super::*;

impl Desktop<'_> {
    pub(super) fn list(&mut self, a: &mut Page, r: Rect, d: &Discovery) {
        let t = a.t;
        let mut child =
            a.ui.new_child(UiBuilder::new().max_rect(r).id_salt("drafts"));
        child.set_clip_rect(r.intersect(child.clip_rect()));
        let (x, w) = (a.x, a.w);
        let out = ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(&mut child, |ui| {
                let origin = ui.max_rect().top();
                let y = origin + 2.;
                let b = &mut Page { ui, t, x, w, y };
                let mut lit = vec![];
                // Ongoing work first, and otherwise in the order that the drafts have.
                let mut drafts: Vec<_> = d.drafts.iter().collect();
                drafts.sort_by_key(|d| d.activity);
                if !drafts.is_empty() {
                    let bg = b.ui.painter().add(Shape::Noop);
                    let top = b.y;
                    let last = drafts.len() - 1;
                    for (i, draft) in drafts.into_iter().enumerate() {
                        lit.extend(self.draft(b, d, draft, i == 0, i == last));
                    }
                    let r = rect(x, top, w, b.y - top);
                    let back = Shape::rect_filled(r, RADIUS_LG, t.pop);
                    let p = b.ui.painter();
                    p.set(bg, back);
                    p.rect_stroke(r, RADIUS_LG, (1., t.line), StrokeKind::Inside);
                    b.y += 22.;
                }
                if !d.rules.is_empty() {
                    let p = b.ui.painter();
                    let title = "Suggested guidelines";
                    label(p, x, b.y + 8., title, 16., "B", t.text);
                    b.y += 30.;
                    for rule in &d.rules {
                        lit.extend(self.rule(b, d, rule));
                    }
                }
                self.reveal_changes(b, &lit);
                b.ui.set_min_height((b.y - origin).max(1.));
            });
        // It fades out where it goes on, instead of ending in the middle of a row.
        let below = out.content_size.y - out.inner_rect.height() - out.state.clamped_offset().y;
        for (more, from, to) in [
            (below > 1., r.bottom() - 18., r.bottom()),
            (out.state.clamped_offset().y > 1., r.top() + 18., r.top()),
        ] {
            if more {
                fade(a.ui.painter(), a.x - 2., a.w + 4., from, to, t.bg);
            }
        }
    }

    /// Brings what the Sorting Hat has changed into view: all of it, or else where it begins.
    fn reveal_changes(&mut self, a: &Page, lit: &[Rect]) {
        if !std::mem::take(&mut self.v.shape.reveal) {
            return;
        }
        let Some(first) = lit.first() else {
            return;
        };
        let room = a.ui.clip_rect().height();
        let all = lit.iter().fold(*first, |all, r| all.union(*r));
        let mut r = if all.height() < room { all } else { *first };
        r.max.y = r.max.y.min(r.min.y + room);
        a.ui.scroll_to_rect_animation(r, None, style::ScrollAnimation::none());
        a.ui.ctx().request_repaint();
    }

    /// Returns where it is, if it is lit.
    pub(super) fn draft(
        &mut self,
        a: &mut Page,
        d: &Discovery,
        draft: &Draft,
        first: bool,
        last: bool,
    ) -> Option<Rect> {
        let (t, p, s) = (a.t, a.ui.painter().clone(), self.s);
        let clip = a.ui.clip_rect();
        let id = draft.id;
        let top = a.y;
        let r = rect(a.x, top, a.w, DRAFT);
        let open = self.v.shape.open.contains(&id);
        let near = r.bottom() > clip.top() - DRAFT && r.top() < clip.bottom() + DRAFT;
        let look = self.v.shape.looks.get(&id);
        if (near || open) && look.is_none_or(|look| look.revision != draft.revision) {
            let look = Look::new(s, draft);
            self.v.shape.looks.insert(id, look);
        }
        // Behind everything else, once its height is known.
        let lit = self.v.shape.is_lit(draft.fresh, draft.revision);
        let light = p.add(Shape::Noop);
        if near {
            self.draft_row(a, d, draft, r, open);
        }
        a.y = r.bottom();
        if open {
            self.contents(a, d, draft);
        }
        if lit {
            // Flush with its neighbours, and round only where the box is.
            let r = rect(a.x + 1., top, a.w - 2., a.y - top);
            let round = |ends| if ends { RADIUS_LG - 1 } else { 0 };
            let corners = CornerRadius {
                nw: round(first),
                ne: round(first),
                sw: round(last),
                se: round(last),
            };
            let color = t.warm.gamma_multiply(0.45);
            p.set(light, Shape::rect_filled(r, corners, color));
        }
        if !first {
            t.rule(&p, a.x + TEXT, top, a.w - TEXT);
        }
        lit.then_some(rect(a.x, top, a.w, a.y - top))
    }

    pub(super) fn draft_row(
        &mut self,
        a: &mut Page,
        d: &Discovery,
        draft: &Draft,
        r: Rect,
        open: bool,
    ) {
        let (t, p, s) = (a.t, a.ui.painter().clone(), self.s);
        let id = draft.id;
        let Some(look) = self.v.shape.looks.get(&id) else {
            return;
        };
        let state = match draft.activity {
            Activity::Ongoing => None,
            Activity::Uncertain => Some("Uncertain"),
            Activity::Inactive => Some("Inactive"),
            Activity::Completed => Some("Completed"),
        };
        let mut parts: Vec<String> = state.into_iter().map(Into::into).collect();
        if let Goal::Stream(id) = draft.goal {
            parts.push(format!("Adds to {}", name(s, id)));
        }
        parts.push(look.counts.clone());
        if look.last > 0 {
            parts.push(ago(look.last, domain::now()));
        }
        let detail = parts.join("  ·  ");
        let (left, end) = (r.left() + TEXT, r.right() - 40.);
        let box_r = rect(r.left() + 4., r.top() + 12., TEXT - 8., DRAFT - 24.);
        if tick(a.ui, t, box_r, ("select", id), draft.selected, true) {
            let on = !draft.selected;
            self.edit(a.ui, d, Edit::Select { draft: id, on });
        }
        let row = rect(left - 6., r.top() + 4., r.right() - left + 2., DRAFT - 8.);
        let a_row =
            a.ui.interact(row, a.ui.scope_id().with(("open", id)), Sense::click())
                .on_hover_cursor(CursorIcon::PointingHand);
        reveal(a.ui, &a_row, row);
        if a_row.has_focus() {
            p.rect_stroke(row, RADIUS_MD, (1.5, t.orange), StrokeKind::Inside);
        }
        if a_row.clicked() && !self.v.shape.open.remove(&id) {
            self.v.shape.open.insert(id);
        }
        let over = a.ui.rect_contains_pointer(r);
        let renaming = self.v.shape.rename.as_ref();
        if renaming.is_some_and(|rename| rename.draft == id) {
            self.rename(a, d, rect(left - 8., r.top() + 6., end - left + 8., 34.));
        } else {
            let title = visible(&p, &draft.title, false);
            let width = measure(&p, &title, 16., "M").min(end - left - 30.);
            let edit = rect(left - 6., r.top() + 9., width + 34., 27.);
            let hit =
                a.ui.interact(edit, a.ui.scope_id().with(("rename", id)), Sense::click())
                    .on_hover_cursor(CursorIcon::Text)
                    .on_hover_text("Rename");
            reveal(a.ui, &hit, edit);
            if hit.has_focus() {
                p.rect_stroke(edit, RADIUS_SM, (1.5, t.orange), StrokeKind::Inside);
            }
            fit(
                &p,
                left,
                r.top() + 23.,
                &title,
                width + 1.,
                16.,
                "M",
                t.text,
            );
            if over || hit.has_focus() {
                let at = pos2(edit.right() - 14., r.top() + 23.);
                icon(&p, Icon::Edit, at, 15., t.subtle);
            }
            if hit.clicked() {
                // A field that was scrolled away hasn't noticed that it lost the focus.
                if let Some(edit) = self.v.shape.unsaved(d) {
                    self.edit(a.ui, d, edit);
                }
                self.v.shape.rename = Some(Rename {
                    draft: id,
                    text: draft.title.clone(),
                    begun: false,
                    saving: false,
                });
                a.ui.ctx().request_repaint();
            }
            let detail = visible(&p, &detail, false);
            fit(
                &p,
                left,
                r.top() + 46.,
                &detail,
                end - left,
                14.,
                "R",
                t.muted,
            );
        }
        let glyph = if open { Icon::Up } else { Icon::Down };
        let color = if over { t.ink } else { t.subtle };
        icon(&p, glyph, pos2(r.right() - 22., r.center().y), 16., color);
    }

    /// The title of a draft as a field. Enter and a click elsewhere save it, Escape doesn't.
    pub(super) fn rename(&mut self, a: &mut Page, d: &Discovery, r: Rect) {
        let t = a.t;
        let Some(rename) = &mut self.v.shape.rename else {
            return;
        };
        let p = a.ui.painter().clone();
        p.rect_filled(r, RADIUS_MD, t.bg);
        let inside = rect(r.left() + 8., r.top() + 8., r.width() - 16., 20.);
        let key = format!("rename-{}", rename.draft);
        let field = t.editor(a.ui, inside, &key, &mut rename.text, "Title", false);
        if !rename.begun {
            rename.begun = true;
            field.request_focus();
        }
        p.rect_stroke(r, RADIUS_MD, (1.5, t.orange), StrokeKind::Inside);
        if field.changed() {
            rename.saving = false;
        }
        if a.ui.input(|i| i.key_pressed(Key::Escape)) {
            self.v.shape.rename = None;
        } else if field.lost_focus()
            && let Some(edit) = self.v.shape.unsaved(d)
        {
            self.edit(a.ui, d, edit);
        }
    }

    /// What a draft opens to: what it is about, where its events go, and which those are.
    pub(super) fn contents(&mut self, a: &mut Page, d: &Discovery, draft: &Draft) {
        let (t, p) = (a.t, a.ui.painter().clone());
        let (x, w) = (a.x + TEXT, a.w - TEXT - PAD);
        let clip = a.ui.clip_rect();
        for (text, color) in [(&draft.summary, t.ink), (&draft.why, t.muted)] {
            if !text.is_empty() {
                let text = visible(&p, text, false);
                a.y = para(&p, x, a.y, w - 20., &text, 14., color) + 6.;
            }
        }
        a.y += 6.;
        if a.y > clip.top() - 60. && a.y < clip.bottom() + 60. {
            self.goal(a, d, draft, x);
        }
        a.y += BTN_SM + 12.;
        // Taken out, so that a row can change everything else.
        let Some(look) = self.v.shape.looks.remove(&draft.id) else {
            return;
        };
        self.evidence_rows(a, d, draft, &look.sure);
        if !look.possible.is_empty() {
            a.y += 14.;
            label(&p, x, a.y + 8., "Possible matches", 14., "M", t.text);
            a.y += 24.;
            self.evidence_rows(a, d, draft, &look.possible);
        }
        self.v.shape.looks.insert(draft.id, look);
        a.y += 10.;
    }

    /// Where the events of a draft go, and the way out of the review for it.
    pub(super) fn goal(&mut self, a: &mut Page, d: &Discovery, draft: &Draft, x: f32) {
        let (t, s) = (a.t, self.s);
        let suggested = match draft.goal {
            Goal::Proposal(id, _) => s.proposal(id).map(|p| event::line(&p.body, 200)),
            _ => None,
        };
        let now = match draft.goal {
            Goal::New => "New workstream".into(),
            Goal::Stream(id) => format!("Adds to {}", name(s, id)),
            Goal::Proposal(..) => match &suggested {
                Some(title) => format!("Goes on from the suggestion “{title}”"),
                None => "Goes on from a suggestion".into(),
            },
        };
        let now = visible(a.ui.painter(), &now, false).into_owned();
        let streams: Vec<Id> = s
            .streams
            .iter()
            .filter(|w| !w.archived)
            .map(|w| w.id)
            .collect();
        let mut goals = vec![Goal::New];
        goals.extend(suggested.is_some().then_some(draft.goal));
        goals.extend(streams.into_iter().map(Goal::Stream));
        let items = || {
            let item = |goal: &Goal| Item {
                stream: match goal {
                    Goal::Stream(id) => Some(*id),
                    _ => None,
                },
                name: match goal {
                    Goal::New => "New workstream".into(),
                    Goal::Stream(id) => name(s, *id).into(),
                    Goal::Proposal(..) => format!("“{}”", suggested.clone().unwrap_or_default()),
                },
                current: *goal == draft.goal,
            };
            goals.iter().map(item).collect()
        };
        let key = format!("goal-{}", draft.id);
        let most = a.end() - PAD - x - 110.;
        let (chosen, _) = choose(a.ui, t, pos2(x, a.y), most, BTN_SM, &key, &now, items);
        if let Some(goal) = chosen
            .and_then(|i| goals.get(i))
            .filter(|g| **g != draft.goal)
        {
            let (draft, goal) = (draft.id, *goal);
            self.edit(a.ui, d, Edit::Aim { draft, goal });
        }
        let right = a.end() - PAD + 6.;
        let key = ("remove", draft.id);
        if link(a.ui, t, right, a.y + BTN_SM / 2., "Remove", key, t.muted).0 {
            self.edit(a.ui, d, Edit::Remove { draft: draft.id });
        }
    }

    pub(super) fn evidence_rows(
        &mut self,
        a: &mut Page,
        d: &Discovery,
        draft: &Draft,
        rows: &[usize],
    ) {
        let clip = a.ui.clip_rect();
        let rows: Vec<&Evidence> = rows.iter().filter_map(|i| draft.evidence.get(*i)).collect();
        let shown = self.v.shape.event;
        let open = rows
            .iter()
            .position(|row| shown == Some((draft.id, row.event)));
        for (i, row) in rows.iter().enumerate() {
            let r = rect(a.x, a.y, a.w, EVENT);
            a.y += EVENT;
            // Only what shows is drawn, and one more on both sides for the keyboard.
            if r.bottom() > clip.top() - EVENT && r.top() < clip.bottom() + EVENT {
                self.evidence_row(a, d, draft, row, r, open == Some(i));
            }
            if open == Some(i) {
                self.words(a, row);
            }
        }
    }

    pub(super) fn evidence_row(
        &mut self,
        a: &mut Page,
        d: &Discovery,
        draft: &Draft,
        row: &Evidence,
        r: Rect,
        open: bool,
    ) {
        let (t, p, s) = (a.t, a.ui.painter().clone(), self.s);
        let (id, event) = (draft.id, row.event);
        let e = splunk::event(&s.events, event);
        let deleted = e.is_none_or(event::gone);
        let x = r.left() + TEXT;
        let cy = r.center().y;
        let box_r = rect(x - 6., r.top() + 8., 30., EVENT - 16.);
        if tick(a.ui, t, box_r, ("take", id, event), row.included, !deleted) {
            let on = !row.included;
            let draft = id;
            self.edit(a.ui, d, Edit::Include { draft, event, on });
        }
        let body = rect(x + 26., r.top() + 2., r.right() - x - 30., EVENT - 4.);
        if t.hit(a.ui, body, &format!("event-{id}-{event}")) {
            self.v.shape.event = (!open).then_some((id, event));
        }
        let mut right = r.right() - PAD;
        if let Some(url) = e.map(|e| e.data.url.as_str()).filter(|url| is_web(url)) {
            let at = rect(right - 24., cy - 14., 28., 28.);
            let open =
                a.ui.interact(
                    at,
                    a.ui.scope_id().with(("source", id, event)),
                    Sense::click(),
                )
                .on_hover_cursor(CursorIcon::PointingHand)
                .on_hover_text(visible(&p, url, true));
            let over = open.hovered() || open.has_focus();
            if over {
                p.rect_filled(at, RADIUS_SM, t.line);
            }
            icon(
                &p,
                Icon::Link,
                at.center(),
                15.,
                if over { t.text } else { t.subtle },
            );
            if open.clicked() {
                a.ui.ctx().open_url(OpenUrl::new_tab(url));
            }
        }
        right -= 34.;
        if let Some(e) = e {
            let when = date(e.data.at, domain::now());
            crate::ui::right(&p, right, cy, &when, 13., t.subtle);
            right -= measure(&p, &when, 13., "R") + 10.;
            let glyph = events::source_icon(e.source);
            icon(&p, glyph, pos2(x + 42., cy), 18., t.text);
        }
        // Other workstreams keep it, until the person says that it moves.
        let target = match draft.goal {
            Goal::Stream(id) => Some(id),
            _ => None,
        };
        let others: Vec<_> = row.links.iter().filter(|id| Some(**id) != target).collect();
        let others: Vec<_> = others.iter().map(|id| name(s, **id).to_owned()).collect();
        if !others.is_empty() && row.included && !deleted {
            let on = !row.moves;
            let text = if on { "Move here" } else { "Keep there" };
            let (clicked, left) = link(a.ui, t, right, cy, text, ("move", id, event), t.orange);
            if clicked {
                let draft = id;
                self.edit(a.ui, d, Edit::AllowMove { draft, event, on });
            }
            right = left - 8.;
        }
        let place = if deleted {
            "Deleted at its source".into()
        } else if row.gone {
            "Its bridge was removed".into()
        } else if !others.is_empty() && row.moves {
            format!("Moves here from {}", listed(&others))
        } else if !others.is_empty() {
            format!("In {}", listed(&others))
        } else if target.is_some_and(|id| row.links.contains(&id)) {
            "Already there".into()
        } else {
            String::new()
        };
        let detail = [place, row.reason.clone()];
        let detail: Vec<_> = detail.into_iter().filter(|text| !text.is_empty()).collect();
        let headline = e.map_or_else(|| format!("Event #{event}"), headline);
        let color = if row.included { t.text } else { t.muted };
        let (left, width) = (x + 62., right - x - 62.);
        let headline = visible(&p, &headline, false);
        fit(&p, left, cy - 10., &headline, width, 14., "R", color);
        let detail = event::line(&detail.join("  ·  "), 600);
        let detail = visible(&p, &detail, false);
        fit(&p, left, cy + 11., &detail, width, 13., "R", t.muted);
    }

    /// The text of an event under its row.
    pub(super) fn words(&mut self, a: &mut Page, row: &Evidence) {
        let (t, p) = (a.t, a.ui.painter().clone());
        let Some(e) = splunk::event(&self.s.events, row.event) else {
            return;
        };
        let body = event::cut(&e.data.body, BODY).unwrap_or_else(|| e.data.body.clone());
        let place = event::place(e);
        let text = [timestamp(e.data.at), place].join("  ·  ");
        let text = if body.trim().is_empty() {
            text
        } else {
            format!("{text}\n{}", body.trim())
        };
        let x = a.x + TEXT + 62.;
        let text = visible(&p, &text, false);
        a.y = para(&p, x, a.y + 2., a.end() - PAD - x, &text, 14., t.ink) + 14.;
    }

    /// Returns where it is, if it is lit.
    pub(super) fn rule(&mut self, a: &mut Page, d: &Discovery, rule: &Rule) -> Option<Rect> {
        let (t, p, top) = (a.t, a.ui.painter().clone(), a.y);
        let bg = p.add(Shape::Noop);
        let (x, w) = (a.x + TEXT, a.w - TEXT - PAD);
        let show = |y, text: &str, color| {
            let text = visible(&p, text, false);
            para(&p, x, y, w, &text, 14., color)
        };
        a.y += 14.;
        if self.v.shape.rules.iter().any(|e| e.rule == rule.id) {
            self.rewrite(a, d, rule, x, w);
        } else {
            let box_r = rect(a.x + 4., a.y - 4., TEXT - 8., 34.);
            if tick(a.ui, t, box_r, ("save", rule.id), rule.selected, true) {
                let (rule, on) = (rule.id, !rule.selected);
                self.edit(a.ui, d, Edit::SelectRule { rule, on });
            }
            let title = visible(&p, &rule.name, false);
            fit(&p, x, a.y + 13., &title, w, 16., "M", t.text);
            a.y += 28.;
            let mut saved = self.s.guidelines.iter();
            let saved = rule
                .guideline
                .and_then(|(id, _)| saved.find(|g| g.id == id));
            let old = saved
                .map(|g| g.display_name())
                .filter(|old| *old != rule.name);
            let scope = match (old, rule.guideline) {
                (Some(old), _) => format!("Renames “{old}”  ·  Applies to The Sorting Hat"),
                (None, Some(_)) => {
                    "Changes a saved guideline  ·  Applies to The Sorting Hat".into()
                }
                (None, None) => "Applies to The Sorting Hat".into(),
            };
            a.y = show(a.y, &scope, t.muted) + 10.;
            if !rule.before.is_empty() && rule.before != rule.text {
                let before = visible(&p, &rule.before, false);
                let mut job = text::LayoutJob::simple(before.into(), font(14., "R"), t.muted, w);
                for section in &mut job.sections {
                    section.format.line_height = Some(14. * 1.52);
                    section.format.strikethrough = Stroke::new(1., t.muted);
                }
                let g = p.layout_job(job);
                let h = g.size().y;
                p.galley(pos2(x, a.y), g, t.muted);
                a.y += h + 6.;
            }
            a.y = show(a.y, &rule.text, t.text) + 8.;
            if !rule.example.is_empty() {
                a.y = show(a.y, &format!("Example:  {}", rule.example), t.muted) + 8.;
            }
            if !rule.conflict.is_empty() {
                a.y = show(a.y, &rule.conflict, t.warning_text) + 8.;
            }
            let cy = a.y + 11.;
            let right = a.end() - PAD + 6.;
            let (dismiss, left) = link(a.ui, t, right, cy, "Dismiss", ("drop", rule.id), t.muted);
            if dismiss {
                self.edit(a.ui, d, Edit::DropRule { rule: rule.id });
            }
            if link(
                a.ui,
                t,
                left - 6.,
                cy,
                "Edit",
                ("rewrite", rule.id),
                t.muted,
            )
            .0
            {
                self.v.shape.rules.push(Rewrite {
                    rule: rule.id,
                    name: rule.name.clone(),
                    text: rule.text.clone(),
                    saving: false,
                });
            }
            a.y += 24.;
        }
        a.y += 10.;
        let r = rect(a.x, top, a.w, a.y - top);
        let lit = self.v.shape.is_lit(rule.fresh, rule.revision);
        let mut back = vec![Shape::rect_filled(r, RADIUS_LG, t.pop)];
        if lit {
            let color = t.warm.gamma_multiply(0.45);
            back.push(Shape::rect_filled(r, RADIUS_LG, color));
        }
        p.set(bg, Shape::Vec(back));
        p.rect_stroke(r, RADIUS_LG, (1., t.line), StrokeKind::Inside);
        a.y += 12.;
        lit.then_some(r)
    }

    /// A suggested guideline as two fields, for the person's own words.
    pub(super) fn rewrite(&mut self, a: &mut Page, d: &Discovery, rule: &Rule, x: f32, w: f32) {
        let t = a.t;
        let mut edits = self.v.shape.rules.iter_mut();
        let Some(edit) = edits.find(|e| e.rule == rule.id) else {
            return;
        };
        let key = format!("rule-name-{}", rule.id);
        let name = rect(x, a.y, w, 42.);
        let mut changed = t
            .input(a.ui, name, &key, &mut edit.name, "Name", false)
            .changed();
        a.y += 52.;
        let p = a.ui.painter();
        let g = paragraph(p, &edit.text, w - 28., 16., t.text);
        let field = rect(x, a.y, w, (g.size().y + 41.).max(92.));
        let key = format!("rule-text-{}", rule.id);
        let text = t.input(a.ui, field, &key, &mut edit.text, "Guideline", true);
        changed |= text.changed();
        a.y += field.height() + 12.;
        if changed {
            edit.saving = false;
        }
        let same = edit.text.trim() == rule.text && edit.name.trim() == rule.name;
        let ready = !edit.text.trim().is_empty() && !edit.name.trim().is_empty();
        let style = if ready && !edit.saving {
            ButtonStyle::Secondary
        } else {
            ButtonStyle::Disabled
        };
        let scoped = a.ui.new_child(UiBuilder::new().id_salt(("rule", rule.id)));
        let save = rect(x + w - 70., a.y, 70., BTN_SM);
        let cancel = rect(save.left() - 84., a.y, 76., BTN_SM);
        a.y += BTN_SM;
        if t.button(&scoped, save, "Save", None, style) {
            if same {
                self.v.shape.rules.retain(|e| e.rule != rule.id);
                return;
            }
            edit.saving = true;
            let new = Rule {
                id: rule.id,
                name: edit.name.trim().into(),
                text: edit.text.trim().into(),
                example: rule.example.clone(),
                guideline: rule.guideline,
                ..Default::default()
            };
            let rule = Box::new(new);
            self.edit(a.ui, d, Edit::Suggest { rule });
        }
        if t.button(&scoped, cancel, "Cancel", None, ButtonStyle::Ghost) {
            self.v.shape.rules.retain(|e| e.rule != rule.id);
        }
    }
}
