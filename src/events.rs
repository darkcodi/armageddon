use super::*;
use model::Event as RawEvent;

// Routing is separate from the original bridge payload. Each delivery has one
// row, even when it is unlinked or referenced by several workstreams.
pub struct Incoming {
    pub raw: RawEvent,
    pub links: Vec<usize>,
    pub suggestion: Option<usize>,
    // A historical wake belongs only to the stream that originally received it.
    origin: Option<(usize, usize)>,
}

impl Incoming {
    pub fn in_wake(&self, stream: usize, turn: usize, history_len: usize) -> bool {
        let index = match self.origin {
            Some((source, index)) if source == stream => index,
            _ => history_len,
        };
        self.links.contains(&stream) && index == turn
    }
}

pub fn samples(streams: &[model::Stream]) -> (Vec<Incoming>, sorting::SortingHat) {
    let mut rows = vec![
        (
            RawEvent(
                "Sentry",
                "09:44",
                "API-829  ·  Invoice PDF failures",
                "16 invoice exports failed with a missing font error.",
            ),
            None,
        ),
        (
            RawEvent(
                "Splunk",
                "09:38",
                "Checkout latency  ·  Scheduled scan",
                "p95 rose from 820 ms to 5.2 s. Slow requests all hit the payment retry path.",
            ),
            Some(0),
        ),
        (
            RawEvent(
                "Slack",
                "09:37",
                "Maya Chen in #payments",
                "Seeing timeouts on checkout since the deploy. Does anyone know what changed?",
            ),
            Some(0),
        ),
        (
            RawEvent(
                "Sentry",
                "09:36",
                "PAY-421  ·  TimeoutError",
                "Checkout requests are timing out after 5 seconds. First seen in release 3.18.",
            ),
            Some(0),
        ),
        (
            RawEvent(
                "GitLab",
                "09:42",
                "Jon Lee on !284",
                "Can we avoid replaying a delivery that already succeeded?",
            ),
            Some(1),
        ),
        (
            RawEvent(
                "Jira",
                "09:40",
                "SDK-91  ·  Release checklist",
                "The staging build is ready for review.",
            ),
            Some(2),
        ),
        (
            RawEvent(
                "GitLab",
                "08:31",
                "Pipeline #7321  ·  Cache miss",
                "The Linux runner downloaded the full dependency tree again.",
            ),
            Some(3),
        ),
        (
            RawEvent(
                "Jira",
                "08:18",
                "SEARCH-138  ·  Ranking weights",
                "Compare exact matches against last week’s results before rolling out.",
            ),
            Some(4),
        ),
        (
            RawEvent(
                "Slack",
                "09:39",
                "Priya Rao in #billing",
                "Can someone verify the timestamps and totals on the April exports?",
            ),
            Some(5),
        ),
        (
            RawEvent(
                "GitLab",
                "09:41",
                "Merge request !217  ·  Auth migration",
                "Sam approved the migration after the staging run passed.",
            ),
            Some(6),
        ),
    ]
    .into_iter()
    .map(|(raw, link)| Incoming {
        raw,
        links: link.into_iter().collect(),
        suggestion: None,
        origin: None,
    })
    .collect::<Vec<_>>();
    rows[0].suggestion = Some(3);
    for (time, request) in [
        ("09:43", "POST /checkout exceeded 5 s  ·  req_89d2"),
        ("09:41", "POST /checkout exceeded 5 s  ·  req_88a4"),
        ("09:39", "POST /checkout exceeded 5 s  ·  req_87e2"),
        ("09:38", "POST /checkout exceeded 5 s  ·  req_86b3"),
        ("09:37", "POST /checkout exceeded 5 s  ·  req_85a1"),
        ("09:37", "POST /checkout exceeded 5 s  ·  req_83c6"),
        ("09:36", "POST /checkout exceeded 5 s  ·  req_826f"),
        ("09:36", "POST /checkout exceeded 5 s  ·  req_805c"),
    ] {
        rows.push(Incoming {
            raw: RawEvent("Sentry", time, "PAY-421  ·  TimeoutError", request),
            links: vec![],
            suggestion: None,
            origin: None,
        });
    }
    for (time, job) in [
        ("09:43", "Pipeline #7349  ·  acme/docs"),
        ("09:33", "Pipeline #7348  ·  acme/mobile"),
        ("09:29", "Pipeline #7347  ·  acme/sdk"),
        ("09:21", "Pipeline #7346  ·  acme/web"),
        ("09:07", "Pipeline #7345  ·  acme/hooks"),
    ] {
        rows.push(Incoming {
            raw: RawEvent("GitLab", time, job, "Pipeline passed on main."),
            links: vec![],
            suggestion: None,
            origin: None,
        });
    }
    for (stream, s) in streams.iter().enumerate() {
        for (turn, entry) in s.history.iter().enumerate() {
            if let model::Turn::Wake(batch) = entry {
                rows.extend(batch.iter().cloned().map(|raw| Incoming {
                    raw,
                    links: vec![stream],
                    suggestion: None,
                    origin: Some((stream, turn)),
                }));
            }
        }
    }
    let waiting = [
        (
            RawEvent(
                "Slack",
                "09:46",
                "Maya Chen in #payments",
                "Another checkout timed out on release 3.18. Is the fix ready?",
            ),
            0,
        ),
        (
            RawEvent(
                "GitLab",
                "09:45",
                "Sam Patel on !284",
                "I reproduced the webhook retry after restarting the worker.",
            ),
            1,
        ),
    ];
    let mut deliveries = Vec::new();
    let mut hat = sorting::SortingHat::default();
    for (id, (raw, target)) in waiting.iter().enumerate().rev() {
        hat.queue(id, *target, raw.1, false);
    }
    for (raw, _) in waiting {
        deliveries.push(Incoming {
            raw,
            links: vec![],
            suggestion: None,
            origin: None,
        });
    }
    rows.sort_by_key(|e| std::cmp::Reverse(e.raw.1));
    hat.seed_batches(&rows, deliveries.len());
    deliveries.extend(rows);
    (deliveries, hat)
}

impl Model {
    pub fn linked_events(&self, stream: usize) -> Vec<RawEvent> {
        self.events
            .iter()
            .rev()
            .filter(|e| e.links.contains(&stream))
            .map(|e| e.raw.clone())
            .collect()
    }
    fn can_link(&self, id: usize, stream: usize) -> bool {
        self.streams.get(stream).is_some_and(|s| !s.archived)
            && !self.events[id].links.contains(&stream)
    }

    // Replace just the chosen link, leaving any other associations intact.
    pub fn relink(&mut self, id: usize, old: Option<usize>, new: Option<usize>) {
        if new.is_some_and(|target| !self.can_link(id, target)) {
            return;
        }
        let event = &mut self.events[id];
        if let Some(from) = old {
            let Some(slot) = event.links.iter().position(|s| *s == from) else {
                return;
            };
            if let Some(to) = new {
                event.links[slot] = to;
            } else {
                event.links.remove(slot);
            }
        } else if let Some(to) = new {
            event.links.push(to);
        } else {
            return;
        }
        self.hat.mark_manual(id);
        if !event.links.is_empty()
            && let Some(i) = event.suggestion
            && self.proposals[i].decision == Decision::Pending
        {
            self.proposals[i].decision = Decision::Superseded;
        }
    }

    pub fn event_list(
        &mut self,
        ui: &mut Ui,
        t: &Theme,
        x: f32,
        mut y: f32,
        w: f32,
        stream: Option<usize>,
    ) -> f32 {
        let p = &ui.painter().clone();
        let wake = match self.screen {
            Screen::Wake(turn) => Some(turn),
            _ => None,
        };
        if wake.is_some() {
            label(p, x, y + 34., "Events that woke Lead", 19., "B", t.text);
            y += 54.;
        }
        let target = x + w - if stream.is_some() { 36. } else { 218. };
        let title = x + 96.;
        let text_width = target - title - 23.;
        label(p, x, y + 24., "Time", 13., "M", t.subtle);
        label(p, x + 62., y + 24., "Event", 13., "M", t.subtle);
        if stream.is_none() {
            label(p, target + 9., y + 24., "Workstream", 13., "M", t.subtle);
        }
        y += 46.;
        let start = y;
        for id in 0..self.events.len() {
            let row = &self.events[id];
            let visible = match (stream, wake) {
                (Some(s), Some(turn)) => row.in_wake(s, turn, self.streams[s].history.len()),
                (Some(s), None) => row.links.contains(&s),
                (None, _) => true,
            };
            if !visible {
                continue;
            }
            let raw = &row.raw;
            let links = row.links.clone();
            let suggestion = row
                .suggestion
                .filter(|i| self.proposals[*i].decision == Decision::Pending);
            let expanded = self.expanded == Some(id);
            let slots = if stream.is_some() {
                0
            } else {
                links.len().max(1)
                    + usize::from(
                        expanded
                            && !links.is_empty()
                            && (0..self.streams.len()).any(|i| self.can_link(id, i)),
                    )
            };
            let mut height = 58_f32.max(slots as f32 * 34. + 14.);
            if expanded {
                height = height.max(45. + paragraph(p, raw.3, text_width, 14., t.ink).size().y);
            }
            if y + height >= ui.clip_rect().top() && y <= ui.clip_rect().bottom() {
                t.rule(p, x, y, w);
                let r = rect(x - 6., y + 2., target - x - 3., height - 4.);
                let body = ui
                    .interact(r, ui.scope_id().with(("raw", id)), Sense::click())
                    .on_hover_cursor(CursorIcon::PointingHand);
                let highlight = if stream.is_some() {
                    r.with_max_x(x + w + 6.)
                } else {
                    r
                };
                let hovered = ui.rect_contains_pointer(highlight);
                if hovered || body.has_focus() {
                    p.rect_filled(highlight, 8, t.hover);
                }
                if body.clicked() {
                    self.expanded = if expanded { None } else { Some(id) };
                }
                label(p, x, y + 28., raw.1, 13., "R", t.muted);
                icon(p, raw.0, pos2(x + 72., y + 28.), 20., t.text);
                if expanded {
                    let heading = format!("{}   ·   {}", raw.0, raw.2);
                    fit(p, title, y + 19., &heading, text_width, 14., "M", t.text);
                    para(p, title, y + 33., text_width, raw.3, 14., t.ink);
                } else {
                    fit(p, title, y + 19., raw.2, text_width, 14., "M", t.text);
                    fit(p, title, y + 39., raw.3, text_width, 13., "R", t.muted);
                }
                if let Some(s) = stream {
                    let button = rect(target, y + 12., 34., 34.);
                    let unlink = ui
                        .interact(button, ui.scope_id().with(("unlink", id)), Sense::click())
                        .on_hover_cursor(CursorIcon::PointingHand)
                        .on_hover_text(format!("Unlink from {}", self.streams[s].name));
                    let hot = unlink.hovered() || unlink.has_focus();
                    if hot {
                        p.rect_filled(button, 7, t.pop);
                    }
                    if hovered || hot || body.has_focus() {
                        icon(
                            p,
                            "unlink",
                            button.center(),
                            18.,
                            if hot { t.text } else { t.muted },
                        );
                    }
                    if unlink.clicked() {
                        self.relink(id, Some(s), None);
                        if expanded {
                            self.expanded = None;
                        }
                    }
                }
                for slot in 0..slots {
                    let current = links.get(slot).copied();
                    let add = current.is_none() && !links.is_empty();
                    let r = rect(
                        target,
                        y + if slots == 1 {
                            12.
                        } else {
                            7. + slot as f32 * 34.
                        },
                        218.,
                        34.,
                    );
                    self.link_picker(ui, t, id, r, current, add, suggestion);
                }
            }
            y += height;
        }
        if y == start {
            label(p, x, y + 25., "No events linked yet.", 15., "R", t.muted);
            y += 50.;
        }
        y
    }

    fn link_picker(
        &mut self,
        ui: &Ui,
        t: &Theme,
        id: usize,
        r: Rect,
        current: Option<usize>,
        add: bool,
        suggestion: Option<usize>,
    ) {
        let p = ui.painter();
        let response = ui
            .interact(
                r,
                ui.scope_id().with(("route", id, current)),
                Sense::click(),
            )
            .on_hover_cursor(CursorIcon::PointingHand);
        let popup = Popup::from_toggle_button_response(&response).align(RectAlign::BOTTOM_END);
        if response.hovered() || response.has_focus() || popup.is_open() {
            p.rect_filled(r, 8, t.hover);
        }
        let cy = r.center().y;
        if let Some(stream) = current {
            sprite(p, stream, pos2(r.left() + 18., cy), 1.5, t.dark);
            fit(
                p,
                r.left() + 36.,
                cy,
                &self.streams[stream].name,
                r.width() - 64.,
                14.,
                "R",
                t.ink,
            );
        } else {
            let name = if add {
                "+  Add workstream"
            } else if self.hat.waiting(id) {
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
        icon(p, "down", pos2(r.right() - 11., cy), 14., t.subtle);
        let frame = Frame::popup(ui.style())
            .inner_margin(6)
            .fill(t.pop)
            .stroke((1., t.line))
            .corner_radius(11);
        popup.width(248.).frame(frame).show(|ui| {
            ui.set_width(236.);
            ui.spacing_mut().item_spacing.y = 0.;
            ScrollArea::vertical().max_height(290.).show(ui, |ui| {
                let item = |ui: &mut Ui, key: &str| {
                    let (_, r) = ui.allocate_space(vec2(236., 34.));
                    (r, t.hit(ui, r, key))
                };
                if let Some(i) = suggestion {
                    let (r, clicked) = item(ui, "suggested");
                    fit(
                        ui.painter(),
                        r.left() + 10.,
                        r.center().y,
                        &format!("Review “{}”", self.proposals[i].draft),
                        216.,
                        14.,
                        "M",
                        t.orange,
                    );
                    if clicked {
                        self.go(Screen::Review(i));
                    }
                }
                for stream in 0..self.streams.len() {
                    let selected = current == Some(stream);
                    if !selected && !self.can_link(id, stream) {
                        continue;
                    }
                    let (r, clicked) = item(ui, &format!("target-{stream}"));
                    let cy = r.center().y;
                    sprite(ui.painter(), stream, pos2(r.left() + 18., cy), 1.5, t.dark);
                    fit(
                        ui.painter(),
                        r.left() + 35.,
                        cy,
                        &self.streams[stream].name,
                        169.,
                        14.,
                        "R",
                        t.text,
                    );
                    if selected {
                        icon(
                            ui.painter(),
                            "check",
                            pos2(r.right() - 16., cy),
                            16.,
                            t.orange,
                        );
                    }
                    if clicked && !selected {
                        self.relink(id, current, Some(stream));
                    }
                }
                if current.is_some() {
                    let (r, clicked) = item(ui, "unlink");
                    label(
                        ui.painter(),
                        r.left() + 10.,
                        r.center().y,
                        "Unlink",
                        14.,
                        "R",
                        t.muted,
                    );
                    if clicked {
                        self.relink(id, current, None);
                    }
                }
            });
        });
    }
}
