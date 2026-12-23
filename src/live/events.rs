use super::*;
use crate::event;
use domain::Event;

/// The newest first. What only an agent has looked up is no news, and goes by its own time.
pub(super) fn newest(s: &State, matches: impl Fn(&&Event) -> bool) -> Vec<&Event> {
    let mut events: Vec<_> = s.events.iter().rev().filter(matches).collect();
    events.sort_by_key(|e| {
        let looked_up = e.data.target["requested"] == true && e.links.is_empty();
        let own = Some(e.data.at).filter(|at| looked_up && *at > 0);
        std::cmp::Reverse(own.map_or(e.received, |at| at.min(e.received)))
    });
    events
}

impl Desktop<'_> {
    pub(super) fn events(&mut self, a: &mut Page, stream: Option<Id>, wake: Option<Id>) {
        let (t, p, x, w) = (a.t, a.ui.painter().clone(), a.x, a.w);
        let evidence = wake.and_then(|id| self.s.messages.iter().find(|m| m.id == id));
        if wake.is_some() {
            a.y += 26.;
            a.subhead("Events that woke Lead");
        }
        let matches = |e: &&Event| match (stream, wake) {
            (_, Some(_)) => evidence.is_some_and(|m| m.events.contains(&e.id)),
            (Some(id), _) => e.links.contains(&id),
            _ => true,
        };
        let mut events = newest(self.s, matches).into_iter().peekable();
        if events.peek().is_none() {
            a.y += 50.;
            if stream.is_none() {
                a.heading(
                    "No events yet",
                    "Connect a bridge and run a scan to see incoming activity here.",
                );
                if t.button(
                    a.ui,
                    rect(x, a.y, 173., BTN_MD),
                    "Manage bridges",
                    Some(Icon::Plug),
                    ButtonStyle::Secondary,
                ) {
                    self.v.go(Bridges);
                }
            } else if wake.is_none() {
                a.heading(
                    "No linked events",
                    "Choose this workstream in the Events list to link a delivery.",
                );
                if t.button(
                    a.ui,
                    rect(x, a.y, 136., BTN_MD),
                    "All events",
                    Some(Icon::Events),
                    ButtonStyle::Secondary,
                ) {
                    self.v.go(Events(None));
                }
            } else {
                a.note("The original events are unavailable.");
            }
            a.y += 44.;
            return;
        }
        let target = a.end() - if stream.is_some() { 42. } else { 218. };
        for (left, name) in [(x, "Time"), (x + 64., "Event"), (target + 9., "Workstream")] {
            if left < target || stream.is_none() {
                label(&p, left, a.y + 24., name, 13., "M", t.subtle);
            }
        }
        a.y += 46.;
        for e in events.by_ref().take(self.v.limit) {
            let data = &e.data;
            let open = self.v.expanded == Some(e.id);
            let add = open && !e.links.is_empty();
            let slots = if stream.is_none() {
                (e.links.len() + usize::from(add)).max(1)
            } else {
                0
            };
            let left = x + 96.;
            let width = target - left - 18.;
            let top = a.y;
            let mut height = 62_f32.max(slots as f32 * 34. + 14.);
            let details = if open {
                let mut text = format!(
                    "{}  ·  {}\n{}",
                    e.source.name(),
                    event::place(e),
                    event::headline(e)
                );
                if let Some(who) = event::who(e) {
                    text = format!("{text}\n{who}");
                }
                let text = format!(
                    "{text}\n\n{}\n\nReceived {}  ·  #{}",
                    data.body,
                    timestamp(e.received),
                    e.id
                );
                let g = paragraph(&p, &text, width, 14., t.ink);
                height = height.max(g.size().y + if data.url.is_empty() { 30. } else { 73. });
                Some(g)
            } else {
                None
            };
            a.y += height;
            if a.y < a.ui.clip_rect().top() || top > a.ui.clip_rect().bottom() {
                continue;
            }
            t.rule(&p, x, top, w);
            let body = rect(
                x - 6.,
                top + 2.,
                target - x,
                height
                    - 4.
                    - if open && !data.url.is_empty() {
                        43.
                    } else {
                        0.
                    },
            );
            if t.hit(a.ui, body, &format!("event-{}", e.id)) {
                self.v.expanded = (!open).then_some(e.id);
            }
            let date =
                chrono::DateTime::from_timestamp(if data.at > 0 { data.at } else { e.received }, 0)
                    .map(|v| v.with_timezone(&chrono::Local));
            if let Some(d) = date {
                label(
                    &p,
                    x,
                    top + 21.,
                    &d.format("%H:%M").to_string(),
                    13.,
                    "M",
                    t.muted,
                );
                label(
                    &p,
                    x,
                    top + 41.,
                    &d.format("%b %-d").to_string(),
                    12.,
                    "R",
                    t.subtle,
                );
            }
            icon(
                &p,
                source_icon(e.source),
                pos2(x + 73., top + 30.),
                21.,
                t.text,
            );
            if let Some(g) = details {
                p.galley(pos2(left, top + 14.), g, t.ink);
                if !data.url.is_empty() {
                    source_link(a, left, a.y - 42., width, &data.url);
                }
            } else {
                let (title, text) = (event::headline(e), event::byline(e, &data.body));
                fit(&p, left, top + 21., &title, width, 14., "M", t.text);
                fit(&p, left, top + 42., &text, width, 13., "R", t.muted);
            }
            if let Some(id) = stream {
                let r = rect(target, top + 13., 34., 34.);
                if e.links.contains(&id) {
                    let response =
                        a.ui.interact(r, a.ui.scope_id().with(("unlink", e.id)), Sense::click())
                            .on_hover_cursor(CursorIcon::PointingHand)
                            .on_hover_text("Unlink from this workstream");
                    if response.hovered() || response.has_focus() {
                        p.rect_filled(r, RADIUS_MD, t.hover);
                    }
                    if response.has_focus() {
                        p.rect_stroke(r, RADIUS_MD, (1.5, t.orange), StrokeKind::Inside);
                    }
                    icon(&p, Icon::Unlink, r.center(), 17., t.subtle);
                    if response.clicked() {
                        self.link(e, Some(id), None);
                    }
                } else {
                    icon(&p, Icon::Check, r.center(), 16., t.subtle);
                }
            }
            for slot in 0..slots {
                let r = rect(
                    target,
                    top + if slots == 1 {
                        14.
                    } else {
                        7. + slot as f32 * 34.
                    },
                    218.,
                    34.,
                );
                self.picker(a, e, r, e.links.get(slot).copied());
            }
        }
        if events.next().is_some() {
            a.y += 20.;
            if a.action(
                "Show older events",
                Some(Icon::Down),
                ButtonStyle::Secondary,
            ) {
                self.v.limit += 100;
            }
            a.y += 45.;
        }
    }

    fn link(&mut self, e: &Event, remove: Option<Id>, add: Option<Id>) {
        (self.send)(Command::Link {
            revision: e.revision,
            event: e.id,
            remove,
            add,
        });
    }

    fn picker(&mut self, a: &Page, e: &Event, r: Rect, current: Option<Id>) {
        let (ui, t) = (&*a.ui, a.t);
        let p = ui.painter();
        let response = ui
            .interact(
                r,
                ui.scope_id().with(("route", e.id, current)),
                Sense::click(),
            )
            .on_hover_cursor(CursorIcon::PointingHand);
        let popup = Popup::from_toggle_button_response(&response).align(RectAlign::BOTTOM_END);
        if response.hovered() || response.has_focus() || popup.is_open() {
            p.rect_filled(r, RADIUS_MD, t.hover);
        }
        let suggestion = self
            .s
            .proposals
            .iter()
            .find(|q| pending(q) && q.change == Change::Create && q.events.contains(&e.id));
        let cy = r.center().y;
        if let Some(id) = current {
            sprite(p, id as usize, pos2(r.left() + 18., cy), 1.5, t.dark);
            let name = self.s.stream(id).map_or("Unavailable", |s| s.name.as_str());
            fit(
                p,
                r.left() + 36.,
                cy,
                name,
                r.width() - 64.,
                14.,
                "R",
                t.ink,
            );
        } else {
            let name = if !e.links.is_empty() {
                "+  Add workstream"
            } else if e.pending {
                "Waiting to sort"
            } else if suggestion.is_some() {
                "New stream proposed"
            } else {
                "Unlinked"
            };
            label(
                p,
                r.left() + 9.,
                cy,
                name,
                14.,
                "R",
                if suggestion.is_some() {
                    t.orange
                } else {
                    t.muted
                },
            );
        }
        icon(p, Icon::Down, pos2(r.right() - 11., cy), 14., t.subtle);
        let frame = Frame::popup(ui.style())
            .inner_margin(6)
            .fill(t.pop)
            .stroke((1., t.line))
            .corner_radius(RADIUS_LG);
        popup.width(248.).frame(frame).show(|ui| {
            ui.set_width(236.);
            ui.spacing_mut().item_spacing.y = 0.;
            let item = |ui: &mut Ui, key: &str| {
                let (_, r) = ui.allocate_space(vec2(236., 34.));
                (r, t.hit(ui, r, key))
            };
            let has_items = suggestion.is_some()
                || current.is_some()
                || self
                    .s
                    .streams
                    .iter()
                    .any(|s| !s.archived && !e.links.contains(&s.id));
            if has_items {
                ScrollArea::vertical().max_height(272.).show(ui, |ui| {
                    if let Some(q) = suggestion {
                        let (r, clicked) = item(ui, "suggested");
                        fit(
                            ui.painter(),
                            r.left() + 10.,
                            r.center().y,
                            &format!("Review “{}”", q.body),
                            216.,
                            14.,
                            "M",
                            t.orange,
                        );
                        if clicked {
                            self.v.go(Review(q.id));
                        }
                    }
                    for s in self
                        .s
                        .streams
                        .iter()
                        .filter(|s| !s.archived && !e.links.contains(&s.id))
                    {
                        let (r, clicked) = item(ui, &format!("target-{}", s.id));
                        sprite(
                            ui.painter(),
                            s.id as usize,
                            pos2(r.left() + 18., r.center().y),
                            1.5,
                            t.dark,
                        );
                        fit(
                            ui.painter(),
                            r.left() + 35.,
                            r.center().y,
                            &s.name,
                            189.,
                            14.,
                            "R",
                            t.text,
                        );
                        if clicked {
                            self.link(e, current, Some(s.id));
                        }
                    }
                    if let Some(id) = current {
                        let (r, clicked) = item(ui, "open");
                        label(
                            ui.painter(),
                            r.left() + 10.,
                            r.center().y,
                            "Open workstream",
                            14.,
                            "M",
                            t.muted,
                        );
                        if clicked {
                            self.v.go(Chat(id));
                        }
                        let (r, clicked) = item(ui, "unlink");
                        label(
                            ui.painter(),
                            r.left() + 10.,
                            r.center().y,
                            "Unlink",
                            14.,
                            "M",
                            t.muted,
                        );
                        if clicked {
                            self.link(e, current, None);
                        }
                    }
                });
                let (_, div) = ui.allocate_space(vec2(236., 9.));
                t.rule(
                    ui.painter(),
                    div.left() + 6.,
                    div.center().y,
                    div.width() - 12.,
                );
            }
            if e.links.is_empty() && !e.pending && suggestion.is_none() {
                let (r, clicked) = item(ui, "resort");
                label(
                    ui.painter(),
                    r.left() + 10.,
                    r.center().y,
                    "Send to Sorting Hat",
                    14.,
                    "M",
                    t.ink,
                );
                if clicked {
                    (self.send)(Command::Resort {
                        event: e.id,
                        revision: e.revision,
                    });
                }
            }
            let (r, clicked) = item(ui, "new");
            label(
                ui.painter(),
                r.left() + 10.,
                r.center().y,
                "New workstream",
                14.,
                "M",
                t.orange,
            );
            if clicked {
                self.v.go(New);
            }
        });
    }

    pub(super) fn evidence(&mut self, a: &mut Page, ids: &[Id]) {
        let p = a.ui.painter().clone();
        for id in ids {
            let Some(e) = self.s.event(*id) else {
                a.note(&format!("Event #{id} unavailable"));
                continue;
            };
            let r = rect(a.x, a.y, a.w, 34.);
            let selected = self.v.expanded == Some(*id);
            if a.t.hit(a.ui, r, &format!("evidence-{}-{id}", a.y)) {
                self.v.expanded = (!selected).then_some(*id);
            }
            icon(
                &p,
                source_icon(e.source),
                pos2(a.x + 14., r.center().y),
                17.,
                a.t.text,
            );
            fit(
                &p,
                a.x + 33.,
                r.center().y,
                &format!("#{id}   {}", event::byline(e, &event::headline(e))),
                a.w - 65.,
                14.,
                "M",
                a.t.muted,
            );
            icon(
                &p,
                if selected { Icon::Down } else { Icon::Arrow },
                pos2(a.end() - 13., r.center().y),
                16.,
                a.t.subtle,
            );
            a.y += 34.;
            if selected {
                let text = format!(
                    "{}  ·  {}\n{}",
                    timestamp(e.received),
                    event::place(e),
                    e.data.body
                );
                a.y = para(&p, a.x + 33., a.y + 5., a.w - 43., &text, 14., a.t.muted) + 12.;
                if !e.data.url.is_empty() {
                    source_link(a, a.x + 33., a.y, a.w - 43., &e.data.url);
                    a.y += 43.;
                }
            }
        }
    }
}

fn source_link(a: &Page, x: f32, y: f32, width: f32, url: &str) {
    let r = rect(x, y, width, 33.);
    let row =
        a.ui.interact(
            r,
            a.ui.scope_id().with(("copy-url", url, y.to_bits())),
            Sense::click(),
        )
        .on_hover_cursor(CursorIcon::PointingHand)
        .on_hover_text(url);
    if row.hovered() {
        a.ui.painter().rect_filled(r, RADIUS_MD, a.t.hover);
    }
    label(
        a.ui.painter(),
        x + 6.,
        r.center().y,
        "Copy link",
        14.,
        "M",
        a.t.orange,
    );
    fit(
        a.ui.painter(),
        x + 82.,
        r.center().y,
        url,
        width - 90.,
        13.,
        "R",
        a.t.subtle,
    );
    if row.clicked() {
        a.ui.ctx().copy_text(url.to_owned());
    }
}

pub(super) fn source_icon(source: Source) -> Icon {
    if source == Source::Archived {
        Icon::Events
    } else {
        Icon::from_source(source)
    }
}
