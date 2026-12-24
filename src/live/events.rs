use super::*;
use crate::event;
use domain::Event;

/// The newest first. What only an agent has looked up is no news, and goes by its own time. So does
/// what an import has brought.
pub(super) fn newest(s: &State, matches: impl Fn(&&Event) -> bool) -> Vec<&Event> {
    let mut events: Vec<_> = s.events.iter().rev().filter(matches).collect();
    // With a long history there are too many to look at each of them more than once.
    events.sort_by_cached_key(|e| {
        let looked_up = e.data.target["requested"] == true && e.links.is_empty();
        let own = Some(e.data.at).filter(|at| (looked_up || e.imported) && *at > 0);
        std::cmp::Reverse(own.map_or(e.received, |at| at.min(e.received)))
    });
    events
}

/// The bridges that the events of a list came through, in the order they were connected, each
/// with its kind and name. A bridge removed since is still named, by its kind.
pub(super) fn bridges(s: &State, stream: Option<Id>) -> Vec<(Id, Source, String)> {
    let mut seen = BTreeMap::new();
    for e in s
        .events
        .iter()
        .filter(|e| stream.is_none_or(|id| e.links.contains(&id)))
    {
        seen.entry(e.connection).or_insert(e.source);
    }
    seen.into_iter()
        .map(|(id, source)| match s.connection(id) {
            Some(c) if !c.name.trim().is_empty() => (id, c.source, c.name.clone()),
            Some(c) => (id, c.source, c.source.name().to_owned()),
            None => (id, source, format!("{} (removed)", source.name())),
        })
        .collect()
}

impl Live {
    /// Once the coordinator has applied a bulk command, the selection has served. If it refused,
    /// the notice says why and the same events stay chosen.
    pub(super) fn sync_bulk(&mut self, s: &State) {
        let Some((sent, before)) = &self.bulk else {
            return;
        };
        let sent: BTreeMap<Id, u64> = sent.iter().copied().collect();
        let applied = s.events.iter().any(|e| {
            sent.get(&e.id)
                .is_some_and(|&revision| revision != e.revision)
        });
        if applied {
            self.selected.clear();
            self.anchor = None;
            self.bulk = None;
        } else if !s.notice.is_empty() && s.notice != *before {
            self.bulk = None;
        }
    }
}

impl Desktop<'_> {
    pub(super) fn events(&mut self, a: &mut Page, stream: Option<Id>, wake: Option<Id>) {
        let (t, p, x, w) = (a.t, a.ui.painter().clone(), a.x, a.w);
        let evidence = wake.and_then(|id| self.s.messages.iter().find(|m| m.id == id));
        if wake.is_some() {
            a.y += 26.;
            a.subhead("Events that woke Lead");
        }
        if let (Some(id), None) = (stream, wake) {
            self.find_related(a, id);
        }
        // What woke a Lead is shown whole; a list can be narrowed to one bridge.
        let from = self.v.from.filter(|_| wake.is_none());
        let matches = |e: &&Event| {
            from.is_none_or(|id| e.connection == id)
                && match (stream, wake) {
                    (_, Some(_)) => evidence.is_some_and(|m| m.events.contains(&e.id)),
                    (Some(id), _) => e.links.contains(&id),
                    _ => true,
                }
        };
        let mut events = newest(self.s, matches).into_iter().peekable();
        if events.peek().is_none() {
            a.y += 50.;
            if from.is_some() {
                a.heading(
                    "No events from this bridge",
                    "Choose another bridge, or show the events of every bridge.",
                );
                if t.button(
                    a.ui,
                    rect(x, a.y, 136., BTN_MD),
                    "All bridges",
                    Some(Icon::Events),
                    ButtonStyle::Secondary,
                ) {
                    self.choose_bridge(None);
                }
            } else if stream.is_none() {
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
        // Events lists pick some events to act on together; what woke a Lead is only evidence.
        let select = wake.is_none();
        let shown: Vec<&Event> = events.by_ref().take(self.v.limit).collect();
        let x = if select {
            self.select_all(a, &shown, x);
            x + 44.
        } else {
            x
        };
        for (left, name) in [(x, "Time"), (x + 64., "Event"), (target + 9., "Workstream")] {
            if left < target || stream.is_none() {
                label(&p, left, a.y + 24., name, 13., "M", t.subtle);
            }
        }
        a.y += 46.;
        for (i, e) in shown.iter().copied().enumerate() {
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
            if select && self.v.selected.contains(&e.id) {
                // Flush with the rules, so a run of chosen rows reads as one block.
                p.rect_filled(rect(a.x, top, w, height), 0, t.warm.gamma_multiply(0.45));
            }
            t.rule(&p, a.x, top, w);
            if select {
                self.pick(a, &shown, i, rect(a.x + 2., top + 2., 36., height - 4.));
            }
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

    /// Show the events of one bridge, or of all. What was picked or opened among the others
    /// would act out of sight, so it is let go.
    fn choose_bridge(&mut self, from: Option<Id>) {
        if self.v.from == from {
            return;
        }
        self.v.from = from;
        self.v.selected.clear();
        self.v.anchor = None;
        self.v.expanded = None;
        self.v.limit = 100;
    }

    /// The header button that narrows an Events list to one bridge. Where the room to its left
    /// ends.
    pub(super) fn bridge_filter(
        &mut self,
        ui: &Ui,
        t: &Theme,
        right: f32,
        stream: Option<Id>,
    ) -> f32 {
        let bridges = bridges(self.s, stream);
        let chosen = self
            .v
            .from
            .map(|id| match bridges.iter().find(|(b, _, _)| *b == id) {
                Some((_, source, name)) => (Some(*source), name.clone()),
                None => (
                    self.s.connection(id).map(|c| c.source),
                    self.s
                        .connection(id)
                        .map_or_else(|| "Removed bridge".to_owned(), |c| c.name.clone()),
                ),
            });
        if bridges.is_empty() && chosen.is_none() {
            return right;
        }
        let p = ui.painter();
        let (glyph, name) = match &chosen {
            Some((source, name)) => (
                Some(source.map_or(Icon::Custom, source_icon)),
                name.as_str(),
            ),
            None => (None, "All bridges"),
        };
        let text = measure(p, name, 14., "M").min(180.);
        let width = text + if glyph.is_some() { 74. } else { 50. };
        let r = rect(right - width, 16., width, BTN_MD);
        let response = ui
            .interact(r, ui.scope_id().with("bridge-filter"), Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand)
            .on_hover_text("Show the events of one bridge");
        let popup = Popup::from_toggle_button_response(&response).align(RectAlign::BOTTOM_END);
        let over = response.hovered() || response.has_focus() || popup.is_open();
        p.rect_filled(r, RADIUS_MD, if over { t.hover } else { t.pop });
        let edge = if chosen.is_some() { t.orange } else { t.line };
        p.rect_stroke(r, RADIUS_MD, (1., edge), StrokeKind::Inside);
        if response.has_focus() {
            p.rect_stroke(r, RADIUS_MD, (1.5, t.orange), StrokeKind::Inside);
        }
        let mut left = r.left() + 14.;
        if let Some(glyph) = glyph {
            icon(p, glyph, pos2(left + 9., r.center().y), 17., t.text);
            left += 24.;
        }
        fit(p, left, r.center().y, name, text + 1., 14., "M", t.text);
        icon(
            p,
            Icon::Down,
            pos2(r.right() - 17., r.center().y),
            14.,
            t.subtle,
        );
        let frame = Frame::popup(ui.style())
            .inner_margin(6)
            .fill(t.pop)
            .stroke((1., t.line))
            .corner_radius(RADIUS_LG);
        let mut picked = None;
        popup.width(248.).frame(frame).show(|ui| {
            ui.set_width(236.);
            ui.spacing_mut().item_spacing.y = 0.;
            let all = [(None, None, "All bridges")];
            let rows = bridges
                .iter()
                .map(|(id, source, name)| (Some(*id), Some(*source), name.as_str()));
            ScrollArea::vertical().max_height(306.).show(ui, |ui| {
                for (id, source, name) in all.into_iter().chain(rows) {
                    let (_, r) = ui.allocate_space(vec2(236., 34.));
                    let key = format!("bridge-filter-{}", id.map_or(-1, |id| id as i64));
                    if t.hit(ui, r, &key) {
                        picked = Some(id);
                    }
                    let (p, cy) = (ui.painter(), r.center().y);
                    let mut left = r.left() + 10.;
                    if let Some(source) = source {
                        icon(p, source_icon(source), pos2(left + 9., cy), 17., t.text);
                        left += 25.;
                    }
                    let weight = if id == self.v.from { "M" } else { "R" };
                    fit(
                        p,
                        left,
                        cy,
                        name,
                        r.right() - left - 32.,
                        14.,
                        weight,
                        t.text,
                    );
                    if id == self.v.from {
                        icon(p, Icon::Check, pos2(r.right() - 16., cy), 15., t.orange);
                    }
                }
            });
        });
        if let Some(from) = picked {
            self.choose_bridge(from);
        }
        r.left() - 8.
    }

    fn link(&mut self, e: &Event, remove: Option<Id>, add: Option<Id>) {
        (self.send)(Command::Link {
            revision: e.revision,
            event: e.id,
            remove,
            add,
        });
    }

    /// The box above the list that picks every event shown, or none of them.
    fn select_all(&mut self, a: &Page, shown: &[&Event], x: f32) {
        let picked = shown
            .iter()
            .filter(|e| self.v.selected.contains(&e.id))
            .count();
        let r = rect(x + 6., a.y + 9., 30., 30.);
        let response =
            a.ui.interact(r, a.ui.scope_id().with("select-all"), Sense::click())
                .on_hover_cursor(CursorIcon::PointingHand)
                .on_hover_text(if picked == shown.len() {
                    "Clear the selection"
                } else {
                    "Select all shown events"
                });
        let over = response.hovered() || response.has_focus();
        let checked = match picked {
            0 => Some(false),
            n if n == shown.len() => Some(true),
            _ => None,
        };
        a.t.tick(a.ui.painter(), r.center(), checked, over);
        if response.clicked() {
            if checked == Some(false) {
                self.v.selected.extend(shown.iter().map(|e| e.id));
            } else {
                self.v.selected.clear();
            }
            self.v.anchor = None;
        }
        if !self.v.selected.is_empty()
            && a.ui.input(|i| i.key_pressed(Key::Escape))
            && !Popup::is_any_open(a.ui.ctx())
        {
            self.v.selected.clear();
            self.v.anchor = None;
        }
    }

    /// The box at the start of a row. Shift-click picks every row from the one ticked before.
    fn pick(&mut self, a: &Page, shown: &[&Event], i: usize, r: Rect) {
        let (t, p) = (a.t, a.ui.painter());
        let id = shown[i].id;
        let picked = self.v.selected.contains(&id);
        let response =
            a.ui.interact(r, a.ui.scope_id().with(("pick", id)), Sense::click())
                .on_hover_cursor(CursorIcon::PointingHand);
        let over = response.hovered() || response.has_focus();
        let center = pos2(r.left() + 19., r.top() + 29.);
        t.tick(p, center, Some(picked), over);
        if !response.clicked() {
            return;
        }
        let from = self
            .v
            .anchor
            .and_then(|anchor| shown.iter().position(|e| e.id == anchor));
        match from {
            Some(from) if a.ui.input(|i| i.modifiers.shift) => {
                let range = from.min(i)..=from.max(i);
                self.v.selected.extend(shown[range].iter().map(|e| e.id));
            }
            _ if picked => _ = self.v.selected.remove(&id),
            _ => _ = self.v.selected.insert(id),
        }
        self.v.anchor = Some(id);
    }

    /// What can be done with the chosen events, below the list while it scrolls.
    pub(super) fn bulk_bar(&mut self, ui: &mut Ui, t: &Theme, r: Rect) {
        let chosen: Vec<&Event> = self
            .s
            .events
            .iter()
            .filter(|e| self.v.selected.contains(&e.id))
            .collect();
        if chosen.is_empty() {
            return;
        }
        let p = ui.painter().clone();
        // The list fades out where it scrolls under the bar, instead of ending mid-row.
        let fade = Rect::from_min_max(
            pos2(r.left() - 8., r.top() - 42.),
            pos2(r.right() + 8., r.top() - 14.),
        );
        let mut mesh = epaint::Mesh::default();
        for (at, color) in [
            (fade.left_top(), Color32::TRANSPARENT),
            (fade.right_top(), Color32::TRANSPARENT),
            (fade.left_bottom(), t.bg),
            (fade.right_bottom(), t.bg),
        ] {
            mesh.colored_vertex(at, color);
        }
        mesh.add_triangle(0, 1, 2);
        mesh.add_triangle(2, 1, 3);
        p.add(mesh);
        t.box_at(&p, r, RADIUS_LG);
        let cy = r.center().y;
        let n = chosen.len();
        let fits = n <= domain::BULK_EVENTS;
        let count = format!("{n} {} selected", if n == 1 { "event" } else { "events" });
        label(&p, r.left() + 18., cy, &count, 14., "M", t.text);
        // Undoing the selection sits with what it undoes, away from the actions.
        let left = r.left() + 30. + measure(&p, &count, 14., "M");
        if t.ghost_button(ui, left, cy - BTN_MD / 2., BTN_MD, "Clear", None) {
            self.v.selected.clear();
            self.v.anchor = None;
        }
        if !fits {
            let limit = format!("Up to {} at a time", domain::BULK_EVENTS);
            let left = left + 24. + measure(&p, "Clear", 14., "M");
            label(&p, left, cy, &limit, 14., "R", t.orange);
        }
        let mut right = r.right() - 8.;
        if let Events(Some(stream)) = self.v.screen {
            // A workstream's own list only takes events out of it.
            let events = bulk_events(&chosen, |e| e.links.contains(&stream));
            let name = "Unlink from this workstream";
            let width = measure(&p, name, 14., "M") + 56.;
            let style = if fits && !events.is_empty() {
                ButtonStyle::Primary
            } else {
                ButtonStyle::Disabled
            };
            let unlink = rect(right - width, cy - BTN_MD / 2., width, BTN_MD);
            if t.button(ui, unlink, name, Some(Icon::Unlink), style) {
                let command = Command::UnlinkAll {
                    events: events.clone(),
                    stream,
                };
                self.bulk_send(events, command);
            }
            return;
        }
        let targets: Vec<_> = self
            .s
            .streams
            .iter()
            .filter(|s| !s.archived && chosen.iter().any(|e| !e.links.contains(&s.id)))
            .collect();
        let link = rect(right - 196., cy - BTN_MD / 2., 196., BTN_MD);
        let menu = Menu {
            key: "bulk-link",
            name: "Link to workstream",
            primary: true,
            enabled: fits,
            empty: "No other workstreams",
        };
        if let Some(stream) = self.menu(ui, t, link, menu, &targets) {
            let events = bulk_events(&chosen, |e| !e.links.contains(&stream));
            let command = Command::LinkAll {
                events: events.clone(),
                stream,
            };
            self.bulk_send(events, command);
        }
        right = link.left() - 8.;
        // Only what nobody has sorted or is sorting goes back to the Sorting Hat.
        let suggested: BTreeSet<Id> = self
            .s
            .proposals
            .iter()
            .filter(|q| q.change == Change::Create && q.status == Status::Pending)
            .flat_map(|q| q.events.iter().copied())
            .collect();
        let sortable = bulk_events(&chosen, |e| {
            e.links.is_empty() && !e.pending && !suggested.contains(&e.id)
        });
        let name = if sortable.is_empty() || sortable.len() == n {
            "Send to Sorting Hat".to_owned()
        } else {
            format!("Send {} unlinked to Sorting Hat", sortable.len())
        };
        let width = measure(&p, &name, 14., "M") + 32.;
        let style = if sortable.is_empty() || !fits {
            ButtonStyle::Disabled
        } else {
            ButtonStyle::Secondary
        };
        let sort = rect(right - width, cy - BTN_MD / 2., width, BTN_MD);
        if t.button(ui, sort, &name, None, style) {
            let command = Command::ResortAll {
                events: sortable.clone(),
            };
            self.bulk_send(sortable, command);
        }
        right = sort.left() - 8.;
        let linked: Vec<_> = self
            .s
            .streams
            .iter()
            .filter(|s| chosen.iter().any(|e| e.links.contains(&s.id)))
            .collect();
        let width = measure(&p, "Unlink", 14., "M") + 54.;
        let unlink = rect(right - width, cy - BTN_MD / 2., width, BTN_MD);
        let menu = Menu {
            key: "bulk-unlink",
            name: "Unlink",
            primary: false,
            enabled: fits && !linked.is_empty(),
            empty: "",
        };
        if let Some(stream) = self.menu(ui, t, unlink, menu, &linked) {
            let events = bulk_events(&chosen, |e| e.links.contains(&stream));
            let command = Command::UnlinkAll {
                events: events.clone(),
                stream,
            };
            self.bulk_send(events, command);
        }
    }

    /// Send a bulk command, remembering what for, so the selection clears once it is done.
    fn bulk_send(&mut self, events: Vec<(Id, u64)>, command: Command) {
        self.v.bulk = Some((events, self.s.notice.clone()));
        (self.send)(command);
    }

    /// A button that opens a list of workstreams above it. The one chosen, if any.
    fn menu(
        &self,
        ui: &Ui,
        t: &Theme,
        r: Rect,
        menu: Menu,
        streams: &[&domain::Workspace],
    ) -> Option<Id> {
        let p = ui.painter();
        let sense = if menu.enabled {
            Sense::click()
        } else {
            Sense::hover()
        };
        let response = ui.interact(r, ui.scope_id().with(menu.key), sense);
        let popup = Popup::from_toggle_button_response(&response).align(RectAlign::TOP_END);
        let over = menu.enabled && (response.hovered() || response.has_focus() || popup.is_open());
        let (fill, fg) = match (menu.enabled, menu.primary) {
            (false, _) => (t.hover, t.subtle),
            (true, true) if over => (rgb(0xb8370d), Color32::WHITE),
            (true, true) => (rgb(0xd14111), Color32::WHITE),
            (true, false) => (if over { t.hover } else { t.pop }, t.text),
        };
        p.rect_filled(r, RADIUS_MD, fill);
        if menu.enabled && !menu.primary {
            p.rect_stroke(r, RADIUS_MD, (1., t.line), StrokeKind::Inside);
        }
        if response.has_focus() {
            p.rect_stroke(r, RADIUS_MD, (1.5, t.orange), StrokeKind::Inside);
        }
        if menu.enabled {
            response.on_hover_cursor(CursorIcon::PointingHand);
        }
        label(p, r.left() + 16., r.center().y, menu.name, 14., "M", fg);
        icon(p, Icon::Up, pos2(r.right() - 17., r.center().y), 14., fg);
        let frame = Frame::popup(ui.style())
            .inner_margin(6)
            .fill(t.pop)
            .stroke((1., t.line))
            .corner_radius(RADIUS_LG);
        let mut chosen = None;
        popup.width(248.).frame(frame).show(|ui| {
            ui.set_width(236.);
            ui.spacing_mut().item_spacing.y = 0.;
            if streams.is_empty() {
                let (_, r) = ui.allocate_space(vec2(236., 34.));
                let (x, y) = (r.left() + 10., r.center().y);
                label(ui.painter(), x, y, menu.empty, 14., "R", t.muted);
                return;
            }
            ScrollArea::vertical().max_height(272.).show(ui, |ui| {
                for s in streams {
                    let (_, r) = ui.allocate_space(vec2(236., 34.));
                    if t.hit(ui, r, &format!("{}-{}", menu.key, s.id)) {
                        chosen = Some(s.id);
                    }
                    let (p, cy) = (ui.painter(), r.center().y);
                    sprite(p, s.id as usize, pos2(r.left() + 18., cy), 1.5, t.dark);
                    fit(p, r.left() + 35., cy, &s.name, 189., 14., "R", t.text);
                }
            });
        });
        chosen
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
                details(a, e);
            }
        }
    }
}

/// What an event row opens to: when and where, what it said, and its source.
pub(super) fn details(a: &mut Page, e: &Event) {
    let text = format!(
        "{}  ·  {}\n{}",
        timestamp(e.received),
        event::place(e),
        e.data.body
    );
    let p = a.ui.painter().clone();
    a.y = para(&p, a.x + 33., a.y + 5., a.w - 43., &text, 14., a.t.muted) + 12.;
    if !e.data.url.is_empty() {
        source_link(a, a.x + 33., a.y, a.w - 43., &e.data.url);
        a.y += 43.;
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

/// What a bulk button shows and does.
struct Menu {
    key: &'static str,
    name: &'static str,
    primary: bool,
    enabled: bool,
    /// What the list says when it has no workstreams.
    empty: &'static str,
}

/// The chosen events that a bulk command applies to, at the revisions shown.
fn bulk_events(chosen: &[&Event], applies: impl Fn(&Event) -> bool) -> Vec<(Id, u64)> {
    chosen
        .iter()
        .filter(|e| applies(e))
        .map(|e| (e.id, e.revision))
        .collect()
}

pub(super) fn source_icon(source: Source) -> Icon {
    if source == Source::Archived {
        Icon::Events
    } else {
        Icon::from_source(source)
    }
}
