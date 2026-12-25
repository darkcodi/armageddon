use super::*;
use crate::{
    discovery::{Discovery, Purpose},
    event,
};
use domain::{Batch, Call, Message, Task};

/// Answers to lookups, and what a Lead noted or pinned. Agents read these, so a chat leaves them out.
const INTERNAL: [&str; 3] = ["Bridge", domain::NOTE, "Pin"];

fn draft<'a>(v: &'a mut Live, s: &State, id: Id) -> &'a mut Composer {
    v.composers.entry(id).or_insert_with(|| Composer {
        text: s.drafts.get(&id).cloned().unwrap_or_default(),
        events: s.draft_events.get(&id).cloned().unwrap_or_default(),
        sent: None,
    })
}

/// What a turn's row shows only in the list of agents.
struct Listed {
    number: usize,
    /// The room for the numbers, left of the row's own content.
    room: f32,
    /// Empty if it isn't known.
    cost: String,
}

/// The number of a turn, beside a name whose middle is at the same height. Returns whether it was
/// clicked.
fn number_link(a: &Page, at: Pos2, number: usize, turn: Id) -> bool {
    let (t, p, text) = (a.t, a.ui.painter(), number.to_string());
    let width = measure(p, &text, 13., "R");
    let r = rect(at.x - 6., at.y - 12., width + 12., 24.);
    let hit =
        a.ui.interact(r, a.ui.scope_id().with(("turn", turn)), Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand)
            .on_hover_text("Open in Agents");
    let over = hit.hovered() || hit.has_focus();
    if over {
        p.rect_filled(r, RADIUS_SM, t.hover);
    }
    if hit.has_focus() {
        p.rect_stroke(r, RADIUS_SM, (1.5, t.orange), StrokeKind::Inside);
    }
    // Smaller than the name, it stands on the same line a little lower.
    let color = if over { t.text } else { t.subtle };
    label(p, at.x, at.y + 1., &text, 13., "R", color);
    hit.clicked()
}

impl Desktop<'_> {
    /// What waits for the person in this chat, pinned above the composer.
    pub(super) fn tray(
        &mut self,
        ui: &mut Ui,
        t: &Theme,
        stream: Id,
        questions: &[&Message],
        r: Rect,
        max_h: f32,
    ) {
        let waiting: Vec<&Proposal> = self
            .s
            .proposals
            .iter()
            .filter(|q| q.stream == stream && q.waiting())
            .collect();
        let count = questions.len() + waiting.len();
        if count == 0 {
            self.v.tray_heights.remove(&stream);
            return;
        }
        let collapsed = self.v.tray_collapsed.contains(&stream);
        let p = ui.painter().clone();
        p.rect(r, 14, t.side, (1., t.line), StrokeKind::Inside);

        let header_h = if collapsed { r.height() } else { 38. };
        let header = rect(r.left() + 3., r.top() + 3., r.width() - 6., header_h - 6.);
        let cy = r.top() + header_h / 2.;
        if t.hit(ui, header, &format!("tray-toggle-{stream}")) {
            if collapsed {
                self.v.tray_collapsed.remove(&stream);
            } else {
                self.v.tray_collapsed.insert(stream);
            }
            ui.ctx().request_repaint();
        }
        p.circle_filled(pos2(r.left() + 18., cy), 3.5, t.orange);
        let mut heading = question::heading(questions.len(), waiting.len());
        if collapsed && count == 1 {
            let about = match questions.first() {
                Some(m) => question::headline(m.question()),
                None => review::title(waiting[0]).to_owned(),
            };
            heading = format!("{heading}  ·  {about}");
        }
        fit(
            &p,
            r.left() + 30.,
            cy,
            &heading,
            r.width() - 108.,
            14.,
            "M",
            t.text,
        );
        right(
            &p,
            r.right() - 34.,
            cy,
            if collapsed { "Show" } else { "Hide" },
            13.,
            t.muted,
        );
        icon(
            &p,
            if collapsed { Icon::Up } else { Icon::Down },
            pos2(r.right() - 18., cy),
            15.,
            t.subtle,
        );

        if collapsed {
            self.v.tray_heights.insert(stream, 40.);
            return;
        }

        t.rule(&p, r.left() + 1., r.top() + header_h, r.width() - 2.);
        let body = rect(
            r.left() + 1.,
            r.top() + header_h + 1.,
            r.width() - 2.,
            (r.height() - header_h - 2.).max(1.),
        );
        let mut child = ui.new_child(
            UiBuilder::new()
                .max_rect(body)
                .id_salt(("approval-tray", stream)),
        );
        child.set_clip_rect(body);
        let content_h = ScrollArea::vertical()
            .id_salt(("approval-tray-scroll", stream))
            .auto_shrink([false, false])
            .show(&mut child, |ui| {
                let origin = ui.max_rect().top();
                let mut page = Page {
                    ui,
                    t,
                    x: r.left() + 10.,
                    w: r.width() - 20.,
                    y: origin + 10.,
                };
                for m in questions {
                    self.question(&mut page, m);
                }
                for q in waiting {
                    let open = self.v.edits.contains_key(&q.id)
                        || self
                            .v
                            .pinned_cards
                            .get(&q.id)
                            .copied()
                            .unwrap_or(count == 1);
                    if open {
                        self.pinned_card(&mut page, q);
                    } else {
                        self.collapsed_card(&mut page, q);
                    }
                }
                let height = (page.y - origin).max(1.);
                page.ui.set_min_height(height);
                height
            })
            .inner;

        let desired = (header_h + 2. + content_h).min(max_h);
        self.v.tray_heights.insert(stream, desired);
        if (desired - r.height()).abs() > 0.5 {
            ui.ctx().request_repaint();
        }
    }

    /// How tall the composer is. It grows with the message, up to a part of `room`.
    pub(super) fn composer_height(&mut self, p: &Painter, id: Id, w: f32, room: f32) -> f32 {
        let text = &draft(self.v, self.s, id).text;
        99. - message_line(p) + message_height(p, text, w - 45., room * 0.35)
    }

    pub(super) fn composer(&mut self, a: &mut Page, id: Id, h: f32) {
        let (x, y, w, t) = (a.x, a.y, a.w, a.t);
        let p = a.ui.painter().clone();
        let box_rect = rect(x, y, w, h);
        let inside = rect(x + 20., y + 16., w - 45., h - 99. + message_line(&p));
        // The row of buttons below the message.
        let buttons = y + h - 48.;
        t.box_at(&p, box_rect, RADIUS_XL);
        let asked = !self.s.questions(id).is_empty();
        let d = draft(self.v, self.s, id);
        if d.sent.is_some() {
            let text = typed(&p, &d.text, inside.width(), t.muted);
            let at = pos2(inside.left(), inside.bottom() - text.size().y);
            p.with_clip_rect(inside).galley(at, text, t.muted);
            right(
                &p,
                x + w - 18.,
                buttons + 18.,
                "Saving message…",
                14.,
                t.subtle,
            );
            return;
        }
        let (field, enter) = t.message(
            a.ui,
            inside,
            &format!("draft-{id}"),
            &mut d.text,
            if id == 0 {
                "Message The Sorting Hat…"
            } else if asked {
                "Answer Lead…"
            } else {
                "Message Lead…"
            },
        );
        if field.has_focus() {
            p.rect_stroke(box_rect, RADIUS_XL, (1.5, t.orange), StrokeKind::Inside);
        }
        let ready = !d.text.trim().is_empty()
            && d.events.iter().all(|event| {
                self.s
                    .event(*event)
                    .is_some_and(|e| id == 0 || e.links.contains(&id))
            });
        let send = t.button(
            a.ui,
            rect(x + w - 49., buttons, 34., 34.),
            "",
            Some(Icon::Send),
            primary(ready),
        );
        if field.changed() {
            (self.send)(Command::Draft(id, d.text.clone(), d.events.clone()));
        }
        if ready && (send || enter) {
            d.sent = Some(self.s.next);
            let (stream, text, events) = (id, d.text.clone(), d.events.clone());
            (self.send)(Command::Send {
                stream,
                text,
                events,
            });
            field.request_focus();
        }
        let mut references = t.button(
            a.ui,
            rect(x + 9., buttons, 34., 34.),
            "",
            Some(Icon::Attach),
            ButtonStyle::Ghost,
        );
        if !d.events.is_empty() {
            let name = if d.events.len() == 1 {
                format!("1 event  ·  #{}", d.events[0])
            } else {
                format!("{} events", d.events.len())
            };
            references |= t.button(
                a.ui,
                rect(x + 47., buttons, 158., 34.),
                &name,
                Some(Icon::Events),
                ButtonStyle::Active,
            );
            if !ready && !d.text.trim().is_empty() {
                label(
                    &p,
                    x + 220.,
                    buttons + 17.,
                    "Remove unlinked references",
                    14.,
                    "M",
                    t.orange,
                );
            }
        }
        if references {
            self.v.go(Attach(id));
        }
    }

    pub(super) fn attach(&mut self, a: &mut Page, id: Id) {
        if a.action("Done", Some(Icon::Check), ButtonStyle::Secondary) {
            self.v.go(Chat(id));
        }
        a.heading(
            "Reference an event",
            "Choose up to 25 events to include with your message.",
        );
        let limit = self.v.limit;
        let d = draft(self.v, self.s, id);
        let mut choices: Vec<_> = d.events.clone();
        let more = events::newest(self.s, |e| {
            (id == 0 || e.links.contains(&id)) && !d.events.contains(&e.id)
        });
        choices.extend(more.iter().map(|e| e.id));
        if choices.is_empty() {
            a.note("No events available yet.");
        }
        for key in choices.iter().take(limit) {
            let selected = d.events.contains(key);
            let e = self.s.event(*key);
            let valid = e.is_some_and(|e| id == 0 || e.links.contains(&id));
            let title = e.map_or("Unavailable".into(), event::headline);
            let detail = if !valid {
                "No longer linked".into()
            } else {
                e.map_or(String::new(), |e| event::byline(e, &e.data.body))
            };
            let glyph = e.map_or(Icon::Events, |e| events::source_icon(e.source));
            let click = a.row(
                &format!("ref-{key}"),
                glyph,
                &format!("#{key}   {title}"),
                &detail,
                if selected { "Remove" } else { "Reference" },
                if valid { a.t.muted } else { a.t.orange },
            );
            if click && (selected || d.events.len() < 25) {
                if selected {
                    d.events.retain(|k| k != key);
                } else {
                    d.events.push(*key);
                }
                (self.send)(Command::Draft(id, d.text.clone(), d.events.clone()));
            }
        }
        if choices.len() > self.v.limit
            && a.action("More events", Some(Icon::Down), ButtonStyle::Secondary)
        {
            self.v.limit += 100;
        }
        a.y += 42.;
    }

    /// Returns where it begins.
    pub(super) fn sorting_status(&mut self, ui: &Ui, t: &Theme, w: f32) -> f32 {
        let count = self.s.events.iter().filter(|e| e.pending).count();
        let label = if self.s.sorting {
            "Sorting…".to_owned()
        } else if count == 0 {
            "No events waiting".to_owned()
        } else if let Some(at) = self.s.sort_at {
            let sec = (at - domain::now()).max(0);
            ui.ctx().request_repaint_after(Duration::from_secs(1));
            format!(
                "{count} waiting   ·   Next batch {}:{:02}",
                sec / 60,
                sec % 60
            )
        } else {
            format!("{count} waiting")
        };
        right(ui.painter(), w - 158., 34., &label, 14., t.muted);
        if t.button(
            ui,
            rect(w - 140., 16., 116., BTN_MD),
            "Sort now",
            Some(Icon::Scan),
            if count > 0 && !self.s.sorting {
                ButtonStyle::Secondary
            } else {
                ButtonStyle::Disabled
            },
        ) {
            (self.send)(Command::Sort);
        }
        // The digits of a countdown differ in width. What stands beside it shouldn't move for that.
        let label = label.replace(|c: char| c.is_ascii_digit(), "0");
        w - 158. - measure(ui.painter(), &label, 14., "R")
    }

    pub(super) fn thread(&mut self, a: &mut Page, id: Id) {
        if id != 0 && self.s.stream(id).is_none() {
            a.note("Workstream unavailable.");
            return;
        }
        if self.s.stream(id).is_some_and(|s| s.archived) {
            a.subhead("Workstream archived");
        }
        enum Entry<'a> {
            Msg(&'a Message),
            Sort(&'a Batch),
            Task(&'a Task),
            Find(&'a Discovery),
            Calls(Vec<&'a Call>),
        }
        let mut log = Vec::new();
        let mut delegated = BTreeSet::new();
        let mut failed = BTreeSet::new();

        for b in self.s.batches.iter().filter(|_| id == 0) {
            log.push((b.id, Entry::Sort(b)));
        }
        // A search for related events belongs to one chat. Its turns show in its card.
        let its = Purpose::Related((id != 0).then_some(id));
        for d in self.s.reviews.iter().filter(|d| d.purpose == its) {
            log.push((d.id, Entry::Find(d)));
        }
        for task in self.s.tasks.iter().filter(|t| {
            t.stream == id
                && t.review.is_none()
                && !answering(t, id)
                && (t.status != "Completed" || !matches!(t.role.as_str(), "Hat" | "Lead" | "Sort"))
        }) {
            if task.status == "Completed" {
                delegated.insert((task.role.as_str(), task.result.as_str()));
            } else if task.status == "Failed" {
                failed.insert(task.failure());
            }
            log.push((self.s.stands_at(task), Entry::Task(task)));
        }
        // A call that waits for the person is a card above the composer. Once decided, it is here
        // in place of that card.
        let mut decided = BTreeSet::new();
        for call in self.s.calls.iter().filter(|c| c.stream == id) {
            if !self.s.held(call) {
                decided.extend(call.permission);
                log.push((call.id, Entry::Calls(vec![call])));
            }
        }
        // Completed subagents are already expandable in the task row, and a
        // failed turn says why in its own. Their message stays in history as
        // context for subsequent agent turns, like what agents keep for themselves.
        for m in self.s.messages.iter().filter(|m| m.stream == id) {
            if !INTERNAL.contains(&m.author.as_str())
                && !m.proposal.is_some_and(|id| decided.contains(&id))
                && !delegated.contains(&(m.author.as_str(), m.text.as_str()))
                && !(m.author == "System" && failed.contains(&m.text))
            {
                log.push((m.id, Entry::Msg(m)));
            }
        }
        // Those that wait are pinned above the composer.
        let asking: Vec<_> = self.s.questions(id).iter().map(|m| m.id).collect();
        let waiting = id == 0 && self.s.events.iter().any(|e| e.pending);
        if log.is_empty() && !waiting {
            let mid = a.x + a.w / 2.;
            a.y += a.ui.clip_rect().height() * 0.24;
            if id == 0 {
                sorting_hat(a.ui.painter(), pos2(mid, a.y), 4.7, a.t.dark);
                a.y += 66.;
                a.hero(
                    "The Sorting Hat",
                    "I group incoming events and suggest where they belong.",
                );
                if !self.s.connections.is_empty() {
                    let name = "Discover my work";
                    let width = a.action_width(name, None);
                    let r = rect(mid - width / 2., a.y - 10., width, BTN_LG);
                    if a.t.button(a.ui, r, name, None, ButtonStyle::Secondary) {
                        self.discover_work();
                    }
                }
            } else {
                sprite(a.ui.painter(), id as usize, pos2(mid, a.y), 5., a.t.dark);
                a.y += 66.;
                a.hero(
                    "What should I look into?",
                    "Send a message or link an event to this workstream.",
                );
            }
            return;
        }
        log.sort_unstable_by_key(|(key, _)| *key);
        log.dedup_by(|(_, next), (_, last)| match (last, next) {
            (Entry::Calls(calls), Entry::Calls(more)) if calls[0].server == more[0].server => {
                calls.append(more);
                true
            }
            _ => false,
        });
        let skip = log.len().saturating_sub(self.v.limit);
        if skip > 0 {
            if a.action(
                "Show earlier activity",
                Some(Icon::Up),
                ButtonStyle::Secondary,
            ) {
                self.v.limit += 100;
            }
            a.y += 60.;
        }
        // The turn that each answer of the Lead comes from, with its number among the agents.
        let mut turns = BTreeMap::new();
        for (i, turn) in self.s.turns(id).into_iter().enumerate() {
            if turn.role == "Lead"
                && let Some(last) = self.s.last_message(turn)
            {
                turns.entry(last).or_insert((i + 1, turn.id));
            }
        }
        for (_, entry) in log.into_iter().skip(skip) {
            match entry {
                Entry::Msg(m) if asking.contains(&m.id) => {}
                Entry::Msg(m) => self.message(a, m, turns.get(&m.id).copied()),
                Entry::Sort(b) => self.batch(a, b),
                Entry::Task(t) => self.task(a, t, None),
                Entry::Find(d) => self.find_card(a, d),
                Entry::Calls(calls) => {
                    a.x += 45.;
                    a.w -= 45.;
                    self.calls(a, &calls);
                    a.x -= 45.;
                    a.w += 45.;
                }
            }
        }
        if waiting {
            self.waiting(a);
        }
    }

    /// The agent of the chat is working: the same dots as in the sidebar, just above the composer.
    pub(super) fn working(&mut self, ui: &Ui, t: &Theme, turn: Id, r: Rect) {
        let p = ui.painter();
        let cy = r.center().y - 2.;
        thinking_dots(ui, p, pos2(r.left() + 20., cy), 5., 1.6, 2.4, t.muted);
        let stop = rect(r.right() - 66., cy - BTN_SM / 2., 66., BTN_SM);
        if t.button(ui, stop, "Stop", None, ButtonStyle::Ghost) {
            (self.send)(Command::Stop(turn));
        }
    }

    fn waiting(&mut self, a: &mut Page) {
        let (p, t) = (a.ui.painter().clone(), a.t);
        let count = self.s.events.iter().filter(|e| e.pending).count();
        a.rule();
        a.y += 18.;
        icon(&p, Icon::Clock, pos2(a.x + 15., a.y + 19.), 18., t.orange);
        label(
            &p,
            a.x + 45.,
            a.y + 19.,
            &format!("{count} waiting to sort"),
            16.,
            "M",
            t.text,
        );
        if a.action("Open Events", Some(Icon::Arrow), ButtonStyle::Ghost) {
            self.v.go(Events(None));
        }
        a.y += 48.;
        a.x += 45.;
        a.w -= 45.;
        let ids = self
            .s
            .events
            .iter()
            .filter(|e| e.pending)
            .take(5)
            .map(|e| e.id)
            .collect::<Vec<_>>();
        self.evidence(a, &ids);
        if count > ids.len() {
            a.y += 10.;
            a.note(&format!("{} more in Events", count - ids.len()));
        }
        a.x -= 45.;
        a.w += 45.;
    }

    /// `turn` is the one that this answers for, with its number among the agents.
    fn message(&mut self, a: &mut Page, m: &Message, turn: Option<(usize, Id)>) {
        let (x, w, y, t, p) = (a.x, a.w, a.y, a.t, a.ui.painter().clone());
        if let Some(id) = m.proposal {
            if let Some(q) = self.s.proposal(id) {
                let active_chat =
                    m.stream == 0 || self.s.stream(m.stream).is_some_and(|s| !s.archived);
                if active_chat && q.waiting() {
                    return;
                }
                a.x += 45.;
                a.w -= 45.;
                let collapsed = self.inline_card(a, q);
                a.x = x;
                a.w = w;
                if collapsed {
                    return;
                }
            } else {
                a.note("Proposal unavailable.");
            }
        } else if m.author == "Wake" {
            let mut sources = BTreeMap::new();
            for event in m.events.iter().filter_map(|id| self.s.event(*id)) {
                let name = if event.source == Source::Archived {
                    "events"
                } else {
                    event.source.name()
                };
                *sources
                    .entry((name, events::source_icon(event.source)))
                    .or_insert(0) += 1;
            }
            let details = sources
                .iter()
                .map(|((source, _), n)| {
                    format!("{n} event{} from {source}", if *n == 1 { "" } else { "s" })
                })
                .collect::<Vec<_>>()
                .join(", ");
            let r = rect(x - 7., y, w + 14., BTN_MD);
            if t.hit(a.ui, r, &format!("wake-{}", m.id)) {
                self.v.go(Wake(m.stream, m.id));
            }
            for (i, &(_, glyph)) in sources.keys().take(3).enumerate() {
                let at = pos2(x + 14. + 22. * i as f32, y + 18.);
                p.circle(at, 14., t.pop, (1., t.line));
                icon(&p, glyph, at, 16., t.text);
            }
            let left = x + 18. + 22. * sources.len().min(3) as f32;
            fit(
                &p,
                left,
                y + 18.,
                &format!("{details} woke Lead"),
                a.end() - left - 183.,
                14.,
                "M",
                t.muted,
            );
            right(&p, a.end() - 24., y + 18., &timestamp(m.at), 13., t.subtle);
            icon(&p, Icon::Arrow, pos2(a.end() - 8., y + 18.), 16., t.subtle);
            a.y += 36.;
        } else if m.author == "You" {
            let g = linked(&p, t, &m.text, w * 0.84, 16., t.text);
            let r = rect(
                a.end() - g.size().x - 34.,
                y,
                g.size().x + 34.,
                g.size().y + 20.,
            );
            p.rect_filled(r, RADIUS_XL, t.side);
            g.paint(&*a.ui, r.min + vec2(17., 10.), t.text);
            a.y = r.bottom() + 5.;
            self.evidence(a, &m.events);
        } else {
            let at = pos2(x + 15., y + 14.);
            if m.stream == 0 {
                sorting_hat(&p, at, 2.25, t.dark);
            } else {
                sprite(&p, m.stream as usize, at, 2.6, t.dark);
            }
            let name = if m.author == "Hat" {
                "The Sorting Hat"
            } else {
                &m.author
            };
            fit(&p, x + 45., y + 14., name, w - 218., 16., "B", t.text);
            if let Some((number, turn)) = turn.filter(|_| m.author == "Lead") {
                let left = x + 45. + measure(&p, name, 16., "B") + 8.;
                if number_link(a, pos2(left, y + 14.), number, turn) {
                    self.v.tasks.insert(turn);
                    self.v.go(Agents(m.stream));
                    self.v.expanded = Some(turn);
                }
            }
            right(&p, a.end(), y + 14., &timestamp(m.at), 13., t.subtle);
            a.y = if matches!(m.author.as_str(), "Hat" | "Lead" | "Question" | "Subagent") {
                markdown(&*a.ui, t, x + 45., y + 37., w - 45., &m.text, 16., t.text)
            } else {
                linked(&p, t, &m.text, w - 45., 16., t.text).paint(
                    &*a.ui,
                    pos2(x + 45., y + 37.),
                    t.text,
                )
            };
            // Why it has left the tray, unless the person answered it.
            let gone = match m.ask.as_ref().map(|a| &a.state) {
                Some(domain::Asked::Withdrawn(why)) => Some(format!("Withdrawn  ·  {why}")),
                Some(domain::Asked::Replaced) => Some("Replaced".into()),
                Some(domain::Asked::Dismissed(_)) => Some("Dismissed".into()),
                _ => None,
            };
            if let Some(gone) = gone {
                a.y = para(&p, x + 45., a.y + 6., w - 45., &gone, 14., t.muted);
            }
            self.evidence(a, &m.events);
        }
        a.y += 25.;
    }

    fn batch(&mut self, a: &mut Page, b: &Batch) {
        let (x, w, y, t, p) = (a.x, a.w, a.y, a.t, a.ui.painter().clone());
        let open = self.v.batches.contains(&b.id);
        if t.hit(
            a.ui,
            rect(x - 8., y, w + 16., 44.),
            &format!("batch-{}", b.id),
        ) {
            if open {
                self.v.batches.remove(&b.id);
            } else {
                self.v.batches.insert(b.id);
            }
        }
        sorting_hat(&p, pos2(x + 15., y + 22.), 2.1, t.dark);
        let linked = b.decisions.iter().filter(|r| !r.links.is_empty()).count();
        let proposed = b
            .decisions
            .iter()
            .filter_map(|r| r.proposal)
            .collect::<Vec<_>>();
        let groups = proposed.iter().collect::<BTreeSet<_>>().len();
        let summary = if groups == proposed.len() {
            format!("{groups} proposed")
        } else {
            format!(
                "{} events in {groups} proposal{}",
                proposed.len(),
                if groups == 1 { "" } else { "s" }
            )
        };
        label(
            &p,
            x + 45.,
            y + 22.,
            &format!(
                "{linked} linked   ·   {summary}   ·   {} skipped",
                b.decisions.len() - linked - proposed.len()
            ),
            15.,
            "M",
            t.ink,
        );
        right(&p, a.end() - 30., y + 22., &timestamp(b.at), 13., t.subtle);
        icon(
            &p,
            if open { Icon::Down } else { Icon::Arrow },
            pos2(a.end() - 12., y + 22.),
            16.,
            t.subtle,
        );
        a.y += 52.;
        if open {
            a.x += 45.;
            a.w -= 45.;
            // A burst still has one durable decision per delivery. Render the
            // representative once, with the exact number of matching rows.
            let mut groups = BTreeMap::<Id, usize>::new();
            for id in b.decisions.iter().filter_map(|r| r.log_group) {
                *groups.entry(id).or_default() += 1;
            }
            for r in &b.decisions {
                let mut count = 1;
                if let Some(id) = r.log_group {
                    let Some(n) = groups.remove(&id) else {
                        continue;
                    };
                    count = n;
                }
                self.decision(a, b.id, r, count);
            }
            a.x = x;
            a.w = w;
            a.y += 8.;
        }
        a.y += 10.;
    }

    /// One slim row per sorted event, like those waiting to sort: the event, and where it went.
    /// It opens to why, and to the event itself.
    fn decision(&mut self, a: &mut Page, batch: Id, r: &domain::Routing, count: usize) {
        let (t, p, x, y) = (a.t, a.ui.painter().clone(), a.x, a.y);
        let cy = y + 17.;
        let open = self.v.expanded == Some(r.event);
        let went: Vec<(Screen, &str)> = r
            .links
            .iter()
            .map(|id| {
                let stream = self.s.stream(*id);
                (Chat(*id), stream.map_or("Unavailable", |s| s.name.as_str()))
            })
            .chain(r.proposal.map(|id| (Review(id), r.propose.as_str())))
            .collect();
        if t.hit(
            a.ui,
            rect(x, y, a.w, 34.),
            &format!("decision-{batch}-{}", r.event),
        ) {
            self.v.expanded = (!open).then_some(r.event);
        }
        // Where it went, before the chevron. Drawn after the row, so it takes the click.
        let to_w = (a.w * 0.34).clamp(120., 240.);
        let to_left = a.end() - 28. - to_w;
        if let Some(&(screen, name)) = went.first() {
            let to = rect(to_left, y + 2., to_w, 30.);
            let key = format!("batch-{batch}-{}-{screen:?}", r.event);
            if t.hit(a.ui, to, &key) {
                self.v.go(screen);
            }
            let name = match went.len() {
                1 => name.to_owned(),
                n => format!("{name}  +{}", n - 1),
            };
            icon(&p, Icon::To, pos2(to_left + 13., cy), 15., t.orange);
            fit(&p, to_left + 28., cy, &name, to_w - 34., 14., "M", t.orange);
        } else {
            label(&p, to_left + 8., cy, "Skipped", 14., "R", t.subtle);
        }
        icon(
            &p,
            if open { Icon::Down } else { Icon::Arrow },
            pos2(a.end() - 13., cy),
            16.,
            t.subtle,
        );
        let mut text_end = to_left - 12.;
        if count > 1 {
            right(&p, text_end, cy, &format!("×{count}"), 13., t.subtle);
            text_end -= 34.;
        }
        match self.s.event(r.event) {
            Some(e) => {
                icon(
                    &p,
                    events::source_icon(e.source),
                    pos2(x + 14., cy),
                    17.,
                    t.text,
                );
                let text = format!("#{}   {}", e.id, event::byline(e, &event::headline(e)));
                fit(
                    &p,
                    x + 33.,
                    cy,
                    &text,
                    text_end - x - 33.,
                    14.,
                    "M",
                    t.muted,
                );
            }
            None => {
                let text = format!("Event #{} unavailable", r.event);
                fit(
                    &p,
                    x + 33.,
                    cy,
                    &text,
                    text_end - x - 33.,
                    14.,
                    "R",
                    t.subtle,
                );
            }
        }
        a.y += 34.;
        if !open {
            return;
        }
        if count > 1 {
            a.y = para(
                &p,
                x + 33.,
                a.y + 5.,
                a.w - 43.,
                &format!("{count} matching Splunk logs"),
                14.,
                t.subtle,
            );
        }
        if !r.reason.is_empty() {
            a.y = markdown(
                &*a.ui,
                t,
                x + 33.,
                a.y + 5.,
                a.w - 43.,
                &r.reason,
                15.,
                t.ink,
            );
        }
        // Each place it went, when there is more than the row has room for.
        for &(screen, name) in went.iter().filter(|_| went.len() > 1) {
            let key = format!("batch-{batch}-{}-{screen:?}-all", r.event);
            let row = rect(x + 25., a.y + 4., a.w - 25., 30.);
            if t.hit(a.ui, row, &key) {
                self.v.go(screen);
            }
            icon(&p, Icon::To, pos2(x + 40., row.center().y), 15., t.orange);
            fit(
                &p,
                x + 60.,
                row.center().y,
                name,
                a.w - 68.,
                14.,
                "M",
                t.orange,
            );
            a.y += 32.;
        }
        if let Some(e) = self.s.event(r.event) {
            events::details(a, e);
        } else {
            a.y += 10.;
        }
    }

    pub(super) fn agents(&mut self, a: &mut Page, id: Id) {
        a.heading(
            "Agents",
            "Review Lead’s turns and delegated tasks in this workstream.",
        );
        let costs = self.s.costs().filter(|(t, _)| t.stream == id);
        let costs: BTreeMap<Id, f64> = costs.map(|(t, cost)| (t.id, cost)).collect();
        let tasks = self.s.turns(id);
        if tasks.is_empty() {
            a.note("No tasks yet.");
        }
        let widest = "0".repeat(tasks.len().to_string().len());
        let room = measure(a.ui.painter(), &widest, 13., "R") + 11.;
        a.x += room;
        a.w -= room;
        for (i, t) in tasks.into_iter().enumerate().rev() {
            let cost = costs.get(&t.id).map(|cost| dollars(*cost));
            let listed = Listed {
                number: i + 1,
                room,
                cost: cost.unwrap_or_default(),
            };
            self.task(a, t, Some(&listed));
        }
        a.x -= room;
        a.w += room;
    }

    /// Scrolls to a turn that was opened from another page. It can be anywhere in the list.
    fn reveal(&mut self, a: &Page, task: Id, r: Rect) {
        if self.v.expanded == Some(task) {
            self.v.expanded = None;
            let still = style::ScrollAnimation::none();
            a.ui.scroll_to_rect_animation(r, Some(Align::Center), still);
        }
    }

    /// In the list of agents a row also has its number, when it was triggered and what it cost.
    fn task(&mut self, a: &mut Page, task: &Task, listed: Option<&Listed>) {
        let (t, x, y, w, p) = (a.t, a.x, a.y, a.w, a.ui.painter().clone());
        let open = self.v.tasks.contains(&task.id);
        let done = task.status == "Completed";
        let retry = matches!(task.status.as_str(), "Interrupted" | "Stopped" | "Failed");
        let control = !done
            && (!retry || task.role != "Sort")
            && !self.s.stream(task.stream).is_some_and(|s| s.archived);
        let width = if control { w - 109. } else { w };
        let room = listed.map_or(0., |l| l.room);
        let row = rect(x - room, y, width + room, 39.);
        if t.hit(a.ui, row, &format!("task-{}", task.id)) {
            if open {
                self.v.tasks.remove(&task.id);
            } else {
                self.v.tasks.insert(task.id);
            }
        }
        if let Some(l) = listed {
            right(&p, x - 3., y + 20., &l.number.to_string(), 13., t.subtle);
            if !self.s.can_follow_up(task) {
                self.reveal(a, task.id, row);
            }
        }
        let at = pos2(x + 15., y + 20.);
        if task.working() {
            thinking_dots(a.ui, &p, at, 5., 1.6, 2.4, t.muted);
        } else {
            icon(
                &p,
                if done { Icon::Check } else { Icon::Agents },
                at,
                16.,
                if done { t.green } else { t.muted },
            );
        }
        let role_w = measure(&p, &task.role, 15., "M").min(130.);
        fit(&p, x + 41., y + 20., &task.role, 130., 15., "M", t.text);
        let status = domain::format_activity_line(&task.status);
        let summary = if task.label.is_empty() {
            status.into_owned()
        } else {
            format!("{status}  ·  {}", task.label)
        };
        let summary_x = x + 41. + role_w + 12.;
        let mut end = x + width - 37.;
        if let Some(l) = listed {
            right(&p, end, y + 20., &l.cost, 13., t.subtle);
            // Most amounts fit in this, which keeps the times in line.
            end -= measure(&p, &l.cost, 13., "R").max(44.) + 14.;
            let at = date::moment(task.at);
            right(&p, end, y + 20., &at, 13., t.subtle);
            end -= measure(&p, &at, 13., "R") + 14.;
        }
        // With less room than this, even the dots of a shortened one run into what comes next.
        if end - summary_x > 12. {
            fit(
                &p,
                summary_x,
                y + 20.,
                &summary,
                end - summary_x,
                14.,
                "R",
                if retry { t.danger } else { t.muted },
            );
        }
        icon(
            &p,
            if open { Icon::Down } else { Icon::Arrow },
            pos2(x + width - 14., y + 20.),
            16.,
            t.subtle,
        );
        if control {
            let r = rect(a.end() - 97., y + 3., 97., BTN_SM);
            let scoped = a.ui.new_child(
                UiBuilder::new()
                    .max_rect(r)
                    .id_salt(("task-control", task.id)),
            );
            if t.button(
                &scoped,
                r,
                if retry { "Retry" } else { "Stop" },
                None,
                ButtonStyle::Secondary,
            ) {
                (self.send)(if retry {
                    Command::Retry(task.id)
                } else {
                    Command::Stop(task.id)
                });
            }
        }
        a.y += 46.;
        if open {
            a.x += 41.;
            a.w -= 41.;
            if listed.is_none() {
                a.note(&timestamp(task.at));
            }
            if !task.model.is_empty() {
                let mut details = task.model.clone();
                if !task.version.is_empty() {
                    details.push_str(&format!(" · {}", task.version));
                }
                if let Some((_, cost)) = self.s.costs().find(|(t, _)| t.id == task.id) {
                    details.push_str(&format!(" · ${cost:.4}"));
                }
                if let Some(u) = &task.usage {
                    details.push_str(&format!(
                        " · {} input · {} output tokens",
                        u.input_tokens, u.output_tokens
                    ));
                }
                a.y += 6.;
                a.note(&details);
            }
            if task.role == "Subagent" {
                a.y += 6.;
                a.note(match task.capability {
                    domain::SubagentCapability::ReadOnly => "Read-only task",
                    domain::SubagentCapability::WriteFolders => "File changes requested",
                });
                if !task.label.is_empty() && task.label != task.prompt {
                    a.y += 6.;
                    a.note(&task.label);
                }
            }
            a.y += 6.;
            a.note(&task.prompt);
            if !task.activity.is_empty() {
                a.y += 10.;
                let activity: Vec<_> = task
                    .activity
                    .iter()
                    .map(|s| domain::format_activity_line(s))
                    .collect();
                a.note(&activity.join(" · "));
            }
            if self.s.can_follow_up(task) {
                let top = a.y;
                if let Some(q) = &task.question {
                    a.y += 10.;
                    if question::dismiss(a, task.id) {
                        (self.send)(Command::DismissQuestion {
                            stream: task.stream,
                            question: task.id,
                        });
                    }
                    let room = a.w - BTN_SM;
                    a.y = markdown(&*a.ui, t, a.x, a.y, room, q, 15., t.muted);
                }
                a.y += 12.;
                let body = self.v.followups.entry(task.id).or_default();
                a.field(
                    "Follow up with this subagent",
                    body,
                    "Your answer or next task",
                    68.,
                );
                if a.action("Send follow-up", None, primary(!body.trim().is_empty())) {
                    (self.send)(Command::Continue(task.id, std::mem::take(body)));
                }
                a.y += 52.;
                self.reveal(a, task.id, rect(a.x, top, a.w, a.y - top));
            }
            self.evidence(a, &task.events);
            a.x = x;
            a.w = w;
        }
        if !task.result.is_empty() && (open || !done) {
            self.reasons.insert(task.id, a.y + 18.);
            a.y = if task.status == "Failed" {
                linked(&p, t, &task.result, w - 51., 15., t.ink).paint(
                    &*a.ui,
                    pos2(x + 41., a.y + 7.),
                    t.ink,
                )
            } else {
                markdown(
                    &*a.ui,
                    t,
                    x + 41.,
                    a.y + 7.,
                    w - 51.,
                    &task.result,
                    15.,
                    t.ink,
                )
            } + 8.;
        }
        a.y += 13.;
    }
}
