use super::*;
impl Model {
    fn bubble(&self, p: &Painter, t: &Theme, x: f32, y: f32, w: f32, msg: &str) -> f32 {
        let g = paragraph(p, msg, w * 0.84, 16., t.text);
        let r = rect(
            x + w - g.size().x - 34.,
            y,
            g.size().x + 34.,
            g.size().y + 20.,
        );
        p.rect_filled(r, 16, t.side);
        p.galley(r.min + vec2(17., 10.), g, t.text);
        r.bottom()
    }
    fn wake_row(&mut self, ui: &Ui, t: &Theme, turn: usize, x: f32, y: f32, w: f32) -> f32 {
        let history_len = self.streams[self.active].history.len();
        // Count each source once, in the order it first appeared in this wake.
        let mut sources: Vec<(&str, usize)> = Vec::new();
        let mut time = None;
        for event in self
            .events
            .iter()
            .rev()
            .filter(|e| e.in_wake(self.active, turn, history_len))
        {
            let source = event.raw.0;
            if let Some((_, count)) = sources.iter_mut().find(|(name, _)| *name == source) {
                *count += 1;
            } else {
                sources.push((source, 1));
            }
            time = Some(event.raw.1);
        }
        let Some(time) = time else { return y };
        let mut msg = String::new();
        for (source, count) in &sources {
            if !msg.is_empty() {
                msg.push_str(", ");
            }
            let noun = if *count == 1 { "event" } else { "events" };
            msg.push_str(&format!("{count} {noun} from {source}"));
        }
        msg.push_str(" woke Lead");

        let p = ui.painter();
        let left = x + 18. + 22. * sources.len().min(3) as f32;
        let width = x + w - left - measure(p, time, 13., "R") - 44.;
        let text = p.layout(msg, font(14., "M"), t.muted, width);
        let top = y - text.rows[0].rect().center().y;
        let last = text.rows.last().unwrap().rect();
        let last_y = top + last.center().y;
        let clicked = t.hit(
            ui,
            rect(
                x - 7.,
                y - 18.,
                left - x + text.size().x + 34.,
                last_y - y + 36.,
            ),
            &format!("batch-{turn}"),
        );
        for (j, (source, _)) in sources.iter().take(3).enumerate() {
            let at = pos2(x + 14. + j as f32 * 22., y);
            p.circle(at, 14., t.pop, (1., t.line));
            icon(p, source, at, 16., t.text);
        }
        p.galley(pos2(left, top), text, t.muted);
        icon(
            p,
            "arrow",
            pos2(left + last.right() + 13., last_y),
            14.,
            t.subtle,
        );
        right(p, x + w, y, time, 13., t.subtle);
        if clicked {
            self.go(if history_len == 0 {
                Screen::Events
            } else {
                Screen::Wake(turn)
            });
        }
        last_y + 39.
    }

    fn lead_header(&self, p: &Painter, t: &Theme, x: f32, y: f32, time: &str) {
        sprite(p, self.active, pos2(x + 15., y + 14.), 2.6, t.dark);
        label(p, x + 45., y + 14., "Lead", 16., "B", t.text);
        label(p, x + 94., y + 14., time, 13., "R", t.subtle);
    }

    pub fn thread(&mut self, ui: &mut Ui, t: &Theme, x: f32, mut y: f32, w: f32) -> f32 {
        let p = &ui.painter().clone();
        let id = self.active;
        let s = self.streams[id].clone();
        y += 42.;
        for (turn, entry) in s.history.iter().enumerate() {
            match entry {
                model::Turn::Wake(_) => y = self.wake_row(ui, t, turn, x, y, w),
                model::Turn::User(text) => y = self.bubble(p, t, x, y, w, text) + 26.,
                model::Turn::Lead(time, text) => {
                    self.lead_header(p, t, x, y, time);
                    y = para(p, x + 45., y + 37., w - 45., text, 16., t.text) + 34.;
                }
            }
        }
        y = self.wake_row(ui, t, s.history.len(), x, y, w);
        if !s.request.is_empty() {
            y = self.bubble(p, t, x, y, w, s.request) + 26.;
        }
        if !s.answer.is_empty() {
            self.lead_header(p, t, x, y, if id == 0 { "09:42" } else { "09:44" });
            y += 37.;
            if !s.tasks.is_empty() {
                for (i, task) in s.tasks.iter().enumerate() {
                    let cy = y + 16.;
                    let r = rect(x + 36., y, w - 36., 32.);
                    let running = id == 2;
                    if t.hit(ui, r, &format!("task{i}")) {
                        self.expanded = if self.expanded == Some(i) {
                            None
                        } else {
                            Some(i)
                        };
                    }
                    p.vline(x + 15., cy - 16.0..=cy, (1., t.line));
                    if i + 1 < s.tasks.len() {
                        p.vline(x + 15., cy..=cy + 16., (1., t.line));
                    }
                    p.hline(x + 15.0..=x + 30., cy, (1., t.line));
                    icon(
                        p,
                        if i == 0 { "search" } else { "code" },
                        pos2(x + 53., cy),
                        17.,
                        t.muted,
                    );
                    let a = label(p, x + 72., cy, task.0, 14., "M", t.ink);
                    p.circle_filled(pos2(x + 83. + a, cy), 1.5, t.subtle);
                    let b = label(p, x + 95. + a, cy, task.1, 14., "R", t.muted);
                    if !running {
                        icon(p, "check", pos2(x + 110. + a + b, cy), 14., t.green);
                    }
                    let open = self.expanded == Some(i);
                    icon(
                        p,
                        if open { "down" } else { "arrow" },
                        pos2(x + 133. + a + b, cy),
                        14.,
                        t.subtle,
                    );
                    y += 32.;
                    if open {
                        y = para(p, x + 72., y + 5., w - 95., task.2, 14., t.muted) + 9.;
                    }
                }
                y += 14.;
            }
            y = para(p, x + 45., y, w - 45., s.answer, 16., t.text) + 21.;
        }
        if let Some(i) = self
            .proposals
            .iter()
            .position(|q| q.stream == id && q.kind != ProposalKind::CreateWorkstream)
        {
            y = self.proposal(ui, t, i, x + 45., y, w - 45.);
        }
        if s.history.is_empty()
            && s.messages.is_empty()
            && s.answer.is_empty()
            && !self.events.iter().any(|e| e.links.contains(&id))
        {
            sprite(p, id, pos2(x + w / 2., y + 112.), 5., t.dark);
            p.text(
                pos2(x + w / 2., y + 177.),
                Align2::CENTER_CENTER,
                "What should I look into?",
                font(21., "M"),
                t.text,
            );
            p.text(
                pos2(x + w / 2., y + 213.),
                Align2::CENTER_CENTER,
                "Send a message or wait for a matching event.",
                font(15., "R"),
                t.muted,
            );
            y += 235.;
        }
        self.user_messages(p, t, x, y, w, &s.messages)
    }
    pub fn user_messages(
        &self,
        p: &Painter,
        t: &Theme,
        x: f32,
        mut y: f32,
        w: f32,
        messages: &[String],
    ) -> f32 {
        for msg in messages {
            y = self.bubble(p, t, x, y + 21., w, msg);
        }
        if !messages.is_empty() {
            right(
                p,
                x + w,
                y + 18.,
                "Local preview  ·  No agent connected",
                13.,
                t.subtle,
            );
            y += 27.;
        }
        y
    }
    pub fn proposal(&mut self, ui: &mut Ui, t: &Theme, i: usize, x: f32, y: f32, w: f32) -> f32 {
        let p = &ui.painter().clone();
        let q = self.proposals[i].clone();
        use ProposalKind::*;
        let edit = self.editing;
        let multiline = matches!(q.kind, AddGuideline | UpdateGuideline) || q.service == "Slack";
        let body = paragraph(p, &q.draft, w - 46., 16., t.ink);
        let mut body_h = body.size().y;
        if edit {
            body_h = if multiline {
                (paragraph(p, &self.value, w - 76., 16., t.ink).size().y + 44.).max(120.)
            } else {
                46.
            }
        }
        let extra = if q.kind == UpdateGuideline {
            97.
        } else if q.kind == CreateWorkstream {
            40.
        } else {
            0.
        };
        let r = rect(x, y, w, body_h + 137. + extra);
        t.box_at(p, r, 15);
        let at = pos2(x + 33., y + 33.);
        icon(p, q.service, at, 23., t.text);
        let a = label(p, x + 56., at.y, q.kind.label(), 16., "B", t.text);
        fit(
            p,
            x + 68. + a,
            at.y,
            q.target,
            w - a - 95.,
            14.,
            "R",
            t.subtle,
        );
        let by = y + 62.;
        if q.kind == UpdateGuideline {
            label(p, x + 23., by + 8., "Original", 13., "M", t.muted);
            label(p, x + 23., by + 36., model::EXPORT_RULE, 16., "R", t.ink);
            label(p, x + 23., by + 78., "Proposed", 13., "M", t.muted);
        }
        let by = if q.kind == UpdateGuideline {
            by + 97.
        } else {
            by
        };
        if edit {
            t.input(
                ui,
                rect(x + 20., by, w - 40., body_h),
                "edit-draft",
                &mut self.value,
                "Draft",
                multiline,
            );
        } else {
            p.galley(pos2(x + 23., by), body, t.ink);
        }
        if q.kind == CreateWorkstream {
            label(
                p,
                x + 23.,
                by + body_h + 18.,
                "16 invoice exports failed with a missing font error.",
                14.,
                "R",
                t.muted,
            );
        }
        let bottom = r.bottom();
        let cy = bottom - 36.;
        let end = r.right() - 20.;
        if q.decision != Decision::Pending {
            let agreed = q.decision == Decision::Approved;
            let c = if agreed { t.green } else { t.muted };
            let status = if q.decision == Decision::Superseded {
                if q.kind == CreateWorkstream {
                    "Outdated · Event reassigned"
                } else {
                    "Outdated · You changed this guideline"
                }
            } else {
                match (agreed, q.kind) {
                    (false, _) => "Rejected",
                    (true, UpdateGuideline) => "Guideline updated",
                    (true, AddGuideline) => "Guideline added",
                    (true, CreateWorkstream) => "Workstream created",
                    (true, ArchiveWorkstream) => "Workstream archived",
                    (true, Action(_)) => "Approved in preview · Nothing sent",
                }
            };
            label(p, x + 23., cy, status, 14., "M", c);
        } else if edit {
            if t.button(ui, rect(end - 212., cy - 18., 84., 36.), "Cancel", "", "") {
                self.editing = false;
            }
            if t.button(
                ui,
                rect(end - 120., cy - 18., 120., 36.),
                "Save draft",
                "",
                if self.value.trim().is_empty() {
                    "off"
                } else {
                    "main"
                },
            ) {
                self.proposals[i].draft = self.value.trim().into();
                self.editing = false;
            }
        } else {
            if t.button(ui, rect(x + 12., cy - 18., 68., 36.), "Reject", "", "") {
                self.decide(i, Decision::Rejected);
            }
            if q.kind != ArchiveWorkstream
                && t.button(
                    ui,
                    rect(end - 202., cy - 18., 78., 36.),
                    "Edit",
                    "edit",
                    "outline",
                )
            {
                self.editing = true;
                self.value = q.draft;
            }
            if t.button(
                ui,
                rect(end - 114., cy - 18., 114., 36.),
                "Approve",
                "check",
                "main",
            ) {
                self.decide(i, Decision::Approved);
            }
        }
        bottom
    }
    pub fn composer(&mut self, ui: &mut Ui, t: &Theme, x: f32, y: f32, w: f32) {
        let p = &ui.painter().clone();
        t.box_at(p, rect(x, y, w, 99.), 16);
        let hat = self.screen == Screen::SortingHat;
        let draft = self.draft();
        let resp = t.editor(
            ui,
            rect(x + 20., y + 16., w - 45., 26.),
            if hat { "hat-message" } else { "message" },
            draft,
            if hat {
                "Message The Sorting Hat…"
            } else {
                "Message Lead…"
            },
            false,
        );
        let ready = !draft.trim().is_empty();
        let action = resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        let send = t.button(
            ui,
            rect(x + w - 49., y + 51., 34., 34.),
            "",
            "send",
            if ready { "main" } else { "off" },
        );
        if action || send {
            self.send();
            resp.request_focus();
        }
        if t.button(ui, rect(x + 9., y + 51., 34., 34.), "", "attach", "") {
            self.go(if hat {
                Screen::HatAttach
            } else {
                Screen::Attach
            });
        }
    }
}
