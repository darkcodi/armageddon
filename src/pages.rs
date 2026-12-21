use super::*;
use Screen::*;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Workstreams,
    Guidelines,
    Actions,
    Reviewed,
}

impl model::Proposal {
    fn section(&self) -> Section {
        if self.decision != Decision::Pending {
            return Section::Reviewed;
        }
        match self.kind {
            ProposalKind::CreateWorkstream | ProposalKind::ArchiveWorkstream => {
                Section::Workstreams
            }
            ProposalKind::AddGuideline | ProposalKind::UpdateGuideline => Section::Guidelines,
            ProposalKind::Action(_) => Section::Actions,
        }
    }
}

fn heading(p: &Painter, t: &Theme, x: f32, y: f32, a: &str, b: &str) -> f32 {
    label(p, x, y + 17., a, 24., "B", t.text);
    if !b.is_empty() {
        label(p, x, y + 53., b, 15., "R", t.muted);
        y + 87.
    } else {
        y + 57.
    }
}
fn back(ui: &Ui, t: &Theme, x: f32, y: f32, name: &str) -> bool {
    t.button(
        ui,
        rect(x - 8., y, measure(ui.painter(), name, 14., "M") + 40., 34.),
        name,
        "back",
        "",
    )
}
impl Model {
    pub fn page(
        &mut self,
        ui: &mut Ui,
        t: &Theme,
        x: f32,
        mut y: f32,
        w: f32,
        screen: Screen,
    ) -> f32 {
        let p = &ui.painter().clone();
        let end = x + w;
        let top = y;
        y += 40.;
        match screen {
            Agents | Attach | HatAttach => {
                let hat = screen == HatAttach;
                let chat = if hat { SortingHat } else { Thread };
                if back(ui, t, x, y, "Conversation") {
                    self.go(chat);
                }
                y += 53.;
                let current = self.active;
                if screen == Agents {
                    let s = &self.streams[current];
                    y = heading(
                        p,
                        t,
                        x,
                        y,
                        "Subagents",
                        "Lead delegates each task and keeps the results in this workstream.",
                    );
                    if s.tasks.is_empty() {
                        label(p, x, y + 20., "No tasks delegated yet.", 16., "R", t.muted);
                    }
                    for (j, task) in s.tasks.iter().enumerate() {
                        let running = current == 2;
                        t.rule(p, x, y, w);
                        icon(
                            p,
                            if j == 0 { "search" } else { "code" },
                            pos2(x + 13., y + 36.),
                            21.,
                            t.ink,
                        );
                        label(p, x + 40., y + 36., task.0, 17., "M", t.text);
                        right(
                            p,
                            end,
                            y + 36.,
                            if running { "Working" } else { "Completed" },
                            14.,
                            if running { t.orange } else { t.green },
                        );
                        label(p, x + 40., y + 70., task.1, 16., "M", t.ink);
                        y = para(p, x + 40., y + 90., w - 68., task.2, 15., t.muted) + 29.;
                    }
                } else {
                    let events = if hat {
                        self.events.iter().map(|e| e.raw.clone()).collect()
                    } else {
                        self.linked_events(current)
                    };
                    y = heading(
                        p,
                        t,
                        x,
                        y,
                        "Reference an event",
                        "Choose an event to include in your message.",
                    );
                    if events.is_empty() {
                        label(p, x, y + 25., "No events linked yet.", 16., "R", t.muted);
                    }
                    for (j, e) in events.iter().enumerate() {
                        t.rule(p, x, y, w);
                        icon(p, e.0, pos2(x + 14., y + 32.), 23., t.text);
                        label(p, x + 41., y + 32., e.0, 16., "B", t.text);
                        right(p, end, y + 32., e.1, 14., t.subtle);
                        label(p, x + 41., y + 63., e.2, 15., "M", t.ink);
                        if t.hit(
                            ui,
                            rect(end - 107., y + 49., 110., 33.),
                            &format!("insert{j}"),
                        ) {
                            let reference = if hat {
                                format!("[{} · {} · {}] ", e.0, e.1, e.2)
                            } else {
                                format!("[{} · {}] ", e.0, e.2)
                            };
                            self.draft().push_str(&reference);
                            self.go(chat);
                        }
                        label(p, end - 96., y + 65., "Reference", 14., "M", t.orange);
                        icon(p, "plus", pos2(end - 12., y + 65.), 16., t.orange);
                        y = para(p, x + 41., y + 83., w - 60., e.3, 15., t.muted) + 25.;
                    }
                }
            }
            Queue => {
                let mut selected = None;
                if !self
                    .proposals
                    .iter()
                    .any(|q| q.decision == Decision::Pending)
                {
                    y = heading(p, t, x, y, "All caught up", "");
                }
                let mut gap = 0.;
                for (section, title) in [
                    (Section::Workstreams, "Workstreams"),
                    (Section::Guidelines, "Guidelines"),
                    (Section::Actions, "Actions"),
                    (Section::Reviewed, "Reviewed"),
                ] {
                    let mut rows = self
                        .proposals
                        .iter()
                        .enumerate()
                        .filter(|(_, q)| q.section() == section)
                        .peekable();
                    if rows.peek().is_none() {
                        continue;
                    }
                    y += gap;
                    gap = 20.;
                    label(p, x, y + 14., title, 20., "B", t.text);
                    y += 46.;
                    for (i, q) in rows {
                        t.rule(p, x, y, w);
                        if t.hit(
                            ui,
                            rect(x - 10., y + 3., w + 20., 82.),
                            &format!("review{i}"),
                        ) {
                            selected = Some(i);
                        }
                        icon(p, q.service, pos2(x + 15., y + 31.), 24., t.text);
                        let a = label(p, x + 44., y + 30., q.kind.label(), 17., "M", t.text);
                        fit(
                            p,
                            x + 57. + a,
                            y + 30.,
                            q.target,
                            w - a - 202.,
                            14.,
                            "R",
                            t.muted,
                        );
                        if let Some(s) = self.streams.get(q.stream) {
                            sprite(p, q.stream, pos2(x + 53., y + 59.), 1.4, t.dark);
                            fit(p, x + 72., y + 59., &s.name, w - 225., 14., "R", t.muted);
                        } else {
                            fit(p, x + 44., y + 59., &q.draft, w - 197., 14., "R", t.muted);
                        }
                        if section == Section::Reviewed {
                            let ok = q.decision == Decision::Approved;
                            right(
                                p,
                                end - 37.,
                                y + 44.,
                                if ok {
                                    "Approved"
                                } else if q.decision == Decision::Superseded {
                                    "Outdated"
                                } else {
                                    "Rejected"
                                },
                                14.,
                                if ok { t.green } else { t.muted },
                            );
                        }
                        icon(p, "arrow", pos2(end - 11., y + 44.), 18., t.subtle);
                        y += 88.;
                    }
                }
                if let Some(i) = selected {
                    self.go(Review(i));
                }
            }
            Review(i) => {
                if back(ui, t, x, y, "All proposals") {
                    self.go(Queue);
                }
                y += 64.;
                let q = self.proposals[i].clone();
                if let Some(s) = self.streams.get(q.stream) {
                    sprite(p, q.stream, pos2(x + 13., y + 15.), 2., t.dark);
                    fit(p, x + 38., y + 15., &s.name, w - 246., 19., "B", t.text);
                    let answer = s.answer;
                    if t.button(
                        ui,
                        rect(end - 169., y - 2., 169., 34.),
                        "Open workstream",
                        "arrow",
                        "",
                    ) {
                        self.open(q.stream);
                    }
                    y = para(p, x, y + 52., w, answer, 16., t.ink) + 25.;
                } else {
                    y = heading(
                        p,
                        t,
                        x,
                        y,
                        "Suggested workstream",
                        "These Sentry errors don’t match an existing workstream.",
                    );
                }
                y = self.proposal(ui, t, i, x, y, w);
            }
            Events | Wake(_) | AllEvents => {
                return self.event_list(
                    ui,
                    t,
                    x,
                    top,
                    w,
                    (screen != AllEvents).then_some(self.active),
                );
            }
            Bridges => {
                if t.button(
                    ui,
                    rect(end - 151., y, 151., 37.),
                    "Custom bridge",
                    "plus",
                    "outline",
                ) {
                    self.go(Bridge(self.bridges.len()));
                }
                y = heading(
                    p,
                    t,
                    x,
                    y,
                    "Bridges",
                    "Manage the tools that supply events and receive approved actions.",
                );
                for i in 0..self.bridges.len() {
                    t.rule(p, x, y, w);
                    if t.hit(
                        ui,
                        rect(x - 8., y + 2., w + 16., 82.),
                        &format!("bridge{i}"),
                    ) {
                        self.go(Bridge(i));
                    }
                    let b = &self.bridges[i];
                    icon(p, b.icon(), pos2(x + 16., y + 43.), 26., t.text);
                    fit(
                        p,
                        x + 49.,
                        y + 30.,
                        &b.settings.name,
                        w - 240.,
                        16.,
                        "M",
                        t.text,
                    );
                    fit(
                        p,
                        x + 49.,
                        y + 56.,
                        &b.settings.config,
                        w - 240.,
                        14.,
                        "R",
                        t.muted,
                    );
                    let (status, color) = b.status(t);
                    right(p, end - 35., y + 43., status, 14., color);
                    icon(p, "arrow", pos2(end - 10., y + 43.), 16., t.subtle);
                    y += 86.;
                }
            }
            Tools => {
                y = heading(
                    p,
                    t,
                    x,
                    y,
                    "MCP & Tools",
                    "Set defaults for Leads and subagents. Ask requires approval for each use.",
                );
                y = self.tools.show(ui, t, x, y, w);
            }
            Rules => {
                if t.button(
                    ui,
                    rect(end - 155., y, 155., 37.),
                    "New guideline",
                    "plus",
                    "outline",
                ) {
                    self.go(Rule(self.rules.len()));
                }
                y = heading(
                    p,
                    t,
                    x,
                    y,
                    "Guidelines",
                    "Guide event sorting and how Leads work. Guidelines are optional.",
                );
                for i in 0..self.rules.len() {
                    let g = paragraph(p, &self.rules[i], w - 110., 16., t.ink);
                    let h = g.size().y + 54.;
                    t.rule(p, x, y, w);
                    if t.hit(
                        ui,
                        rect(x - 9., y + 2., w + 18., h - 4.),
                        &format!("rule{i}"),
                    ) {
                        self.go(Rule(i));
                    }
                    icon(p, "Guideline", pos2(x + 12., y + 39.), 20., t.muted);
                    p.galley(pos2(x + 41., y + 27.), g, t.ink);
                    icon(p, "edit", pos2(end - 13., y + 39.), 17., t.muted);
                    y += h;
                }
            }
            Rule(i) => {
                if back(ui, t, x, y, "Guidelines") {
                    self.go(Rules);
                    return y;
                }
                y = heading(
                    p,
                    t,
                    x,
                    y + 56.,
                    if i < self.rules.len() {
                        "Edit guideline"
                    } else {
                        "New guideline"
                    },
                    "Describe when the instruction applies and what the agent should do.",
                );
                let h = (paragraph(p, &self.value, w - 28., 16., t.ink).size().y + 45.).max(170.);
                t.input(
                    ui,
                    rect(x, y, w, h),
                    "rule-text",
                    &mut self.value,
                    "When…",
                    true,
                );
                y += h + 23.;
                if t.button(
                    ui,
                    rect(end - 151., y, 151., 38.),
                    "Save guideline",
                    "",
                    if self.value.trim().is_empty() {
                        "off"
                    } else {
                        "main"
                    },
                ) {
                    self.change_rule(i, Some(self.value.clone()));
                    self.go(Rules);
                }
                if i < self.rules.len() && t.button(ui, rect(x, y, 92., 38.), "Remove", "", "") {
                    self.change_rule(i, None);
                    self.go(Rules);
                }
                y += 52.;
            }
            New => {
                if back(ui, t, x, y, "Cancel") {
                    self.go(Thread);
                    return y;
                }
                y = heading(
                    p,
                    t,
                    x,
                    y + 47.,
                    "Start a workstream",
                    "A dedicated Lead will follow this work and wake when matching events arrive.",
                );
                label(p, x, y + 9., "Name", 15., "M", t.text);
                t.input(
                    ui,
                    rect(x, y + 32., w, 46.),
                    "name",
                    &mut self.field,
                    "e.g. Investigate slow builds",
                    false,
                );
                label(
                    p,
                    x,
                    y + 119.,
                    "First message  ·  Optional",
                    15.,
                    "M",
                    t.text,
                );
                let h = (paragraph(p, &self.value, w - 28., 16., t.ink).size().y + 45.).max(118.);
                t.input(
                    ui,
                    rect(x, y + 142., w, h),
                    "first",
                    &mut self.value,
                    "What should Lead work on?",
                    true,
                );
                y += h + 165.;
                if t.button(
                    ui,
                    rect(end - 186., y, 186., 38.),
                    "Create workstream",
                    "plus",
                    if self.field.trim().is_empty() {
                        "off"
                    } else {
                        "main"
                    },
                ) {
                    let text = self.value.clone();
                    self.create(self.field.trim().into());
                    self.streams[self.active].draft = text;
                    self.send();
                }
                y += 50.;
            }
            Bridge(i) => {
                if back(ui, t, x, y, "Bridges") {
                    self.go(Bridges);
                    return y;
                }
                y += 55.;
                if let Some(bridge) = self.bridges.get_mut(i) {
                    return self.bridge_page.show(ui, t, bridge, x, y, w);
                }
                label(p, x, y + 18., "Custom bridge", 24., "B", t.text);
                y += 76.;
                label(p, x, y, "Name", 15., "M", t.text);
                t.input(
                    ui,
                    rect(x, y + 21., w, 46.),
                    "bridge-name",
                    &mut self.field,
                    "e.g. Buildkite",
                    false,
                );
                y += 102.;
                label(p, x, y, "Local executable", 15., "M", t.text);
                t.input(
                    ui,
                    rect(x, y + 21., w, 46.),
                    "bridge-config",
                    &mut self.value,
                    "/path/to/bridge",
                    false,
                );
                y += 92.;
                y = para(
                    p,
                    x,
                    y,
                    w,
                    "Preview only. No executable will run. A bridge can report live events, run scheduled scans and carry out approved actions.",
                    15.,
                    t.muted,
                ) + 33.;
                if t.button(
                    ui,
                    rect(end - 145., y, 145., 38.),
                    "Add bridge",
                    "",
                    if self.value.trim().is_empty() || self.field.trim().is_empty() {
                        "off"
                    } else {
                        "main"
                    },
                ) {
                    self.bridges.push(bridges::Bridge::custom(
                        self.field.trim().into(),
                        self.value.trim().into(),
                    ));
                    self.go(Bridge(i));
                }
                y += 50.;
            }
            Thread | SortingHat => unreachable!(),
        }
        y
    }
}
