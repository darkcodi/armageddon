use super::*;
use std::time::Duration;

pub(super) const SECTIONS: [(Section, &str); 5] = [
    (Section::Workstreams, "Workstreams"),
    (Section::Decisions, "Decisions"),
    (Section::Events, "Events"),
    (Section::People, "People"),
    (Section::Refs, "Refs"),
];

#[derive(PartialEq)]
pub(super) struct Source {
    connection: Option<u64>,
    bridges: Vec<(
        BridgeId,
        armageddon_proto::Timestamp,
        Option<armageddon_proto::OpaqueId>,
        String,
        bool,
    )>,
    pub focus: Option<(focus::State, &'static str)>,
    pub decide: bool,
    ask: bool,
    pub operate: bool,
    pub create: bool,
}

impl Source {
    pub fn current(s: &Shell, cx: &App) -> Self {
        let store = Store::global(cx);
        let live = store.as_ref().map(|s| s.read(cx));
        let connection = live
            .filter(|s| s.can(Capability::Read))
            .and_then(|s| s.client().connection());
        let bridges = live
            .filter(|s| s.has_bridges_snapshot())
            .map(|s| {
                s.bridges()
                    .iter()
                    .map(|b| {
                        (
                            b.id.clone(),
                            b.registered_at,
                            b.hello
                                .as_ref()
                                .and_then(|h| h.account.as_ref())
                                .map(|a| a.id.clone()),
                            b.name.clone(),
                            rows::supports_watch(b),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        Self {
            connection,
            bridges,
            focus: s.two_hours(cx),
            decide: live.is_some_and(|s| s.can(Capability::Decide)),
            ask: connection.is_some()
                && live.is_some_and(|s| s.can(Capability::Decide))
                && s.can_offer_workstream(cx),
            operate: live.is_some_and(|s| s.can(Capability::Operate)),
            create: crate::workstreams::create::can_create(cx) && s.can_offer_workstream(cx),
        }
    }
    pub fn same_bridges(&self, s: &Shell, cx: &App) -> bool {
        let now = Self::current(s, cx);
        self.connection == now.connection && self.bridges == now.bridges
    }
    pub fn bridges(&self) -> impl Iterator<Item = &BridgeId> {
        self.bridges.iter().map(|b| &b.0)
    }
}

#[derive(Default)]
pub(super) struct Filters {
    pub section: Option<Section>,
    pub bridge: Option<BridgeId>,
    pub days: Option<i64>,
    span: Option<(armageddon_proto::Timestamp, armageddon_proto::Timestamp)>,
}

impl Palette {
    pub(super) fn controls(&self) -> &'static [Control] {
        if let Some(index) = self.detail {
            if self.items[index].link.is_some() {
                &[Control::Source]
            } else {
                &[]
            }
        } else if self.filters.section.is_some() {
            &[Control::Section, Control::Bridge, Control::Date]
        } else if self.text.trim().is_empty() {
            &[]
        } else if self.source.ask && self.text.chars().nth(200).is_none() {
            &[Control::Results, Control::Ask]
        } else {
            &[Control::Results]
        }
    }
    pub fn current(&self, cx: &App) -> bool {
        self.input.read(cx).value().as_ref() == self.text
    }

    fn request(&self, more: bool) -> SearchQuery {
        let f = &self.filters;
        SearchQuery {
            text: self.text.clone(),
            section: f.section,
            bridge: f.bridge.clone(),
            from: f.span.map(|v| v.0),
            to: f.span.map(|v| v.1),
            before: if more { self.next.clone() } else { None },
            limit: None,
        }
    }
}

impl Shell {
    pub(super) fn filter_press(
        &mut self,
        c: Control,
        generation: Stamp,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.valid_press(generation, w, cx) {
            return;
        }
        let Some(p) = &mut self.palette else { return };
        if !p.controls().contains(&c) {
            return;
        }
        let f = &mut p.filters;
        match c {
            Control::Ask => {
                let text = p.text.clone();
                if let Err(reason) = self.prefill_ask(text, w, cx)
                    && let Some(p) = &mut self.palette
                {
                    p.control = Some(Control::Ask);
                    p.ask_problem = Some(reason);
                    cx.notify();
                }
                return;
            }
            Control::Source => {
                if let Some(url) = p.detail.and_then(|i| p.items[i].link.clone()) {
                    self.close_palette(w, cx);
                    cx.open_url(&url);
                }
                return;
            }
            Control::Results => {
                f.section = Some(
                    p.selected
                        .and_then(|i| p.items.get(i))
                        .and_then(|r| r.section)
                        .or_else(|| p.items.iter().find_map(|r| r.section))
                        .unwrap_or(Section::Workstreams),
                )
            }
            Control::Section => {
                let index = SECTIONS
                    .iter()
                    .position(|(s, _)| Some(*s) == f.section)
                    .unwrap_or_default();
                f.section = Some(SECTIONS[(index + 1) % SECTIONS.len()].0);
            }
            Control::Bridge => {
                f.bridge = match &f.bridge {
                    None => p.source.bridges().next().cloned(),
                    Some(id) => p.source.bridges().skip_while(|b| *b != id).nth(1).cloned(),
                };
            }
            Control::Date => {
                f.days = match f.days {
                    None => Some(1),
                    Some(1) => Some(7),
                    Some(7) => Some(30),
                    _ => None,
                };
                let now = Clock::current(cx);
                f.span = f.days.and_then(|n| {
                    now.checked_sub(Duration::from_secs(n as u64 * 86400))
                        .ok()
                        .map(|t| (t.into(), now.into()))
                });
            }
        }
        self.refresh_search(false, cx);
        if c != Control::Results
            && let Some(p) = &mut self.palette
        {
            p.control = Some(c);
        }
    }

    pub(super) fn refresh_search(&mut self, more: bool, cx: &mut Context<Self>) {
        let source = Source::current(self, cx);
        let Some(p) = &mut self.palette else { return };
        if more && (source != p.source || p.next.is_none() || p.task.is_some()) {
            return;
        }
        p.source = source;
        p.generation += 1;
        let generation = p.generation;
        let input = p.input.entity_id();
        p.task = None;
        p.detail = None;
        p.triage_inspector = None;
        p._triage_sub = None;
        p.control = None;
        p.message = None;
        p.ask_problem = None;
        if !more {
            p.text = p.input.read(cx).value().to_string();
            p.next = None;
            p.items.clear();
            p.selected = None;
            p.scroll = ScrollHandle::new();
        } else {
            p.items.retain(|i| !matches!(i.target, Target::More));
            p.selected = None;
        }
        cx.notify();
        let query = p.request(more);
        if query.text.trim().is_empty() {
            if query.section.is_none() {
                p.commands()
            } else {
                p.message = Some("Enter a search term.")
            }
            return;
        }
        if query.check().is_err() || query.text.chars().count() > 200 {
            p.message = Some("Search for up to 200 characters.");
            return;
        }
        let Some(store) = Store::global(cx).filter(|_| p.source.connection.is_some()) else {
            p.message = Some("Search is unavailable offline.");
            p.commands();
            return;
        };
        p.message = Some("Searching…");
        p.task = Some(cx.spawn(async move |this, cx| {
            if !more {
                cx.background_executor()
                    .timer(Duration::from_millis(120))
                    .await;
            }
            let call = this.update(cx, |s, cx| {
                let p = s.palette.as_ref()?;
                if p.input.entity_id() != input
                    || p.generation != generation
                    || !p.current(cx)
                    || p.source != Source::current(s, cx)
                {
                    return None;
                }
                Some(store.update(cx, |s, _| s.call(&query)))
            });
            let Ok(Some(call)) = call else { return };
            let result = call.await;
            this.update(cx, |s, cx| {
                let source = Source::current(s, cx);
                let Some(p) = &mut s.palette else { return };
                if p.input.entity_id() != input
                    || p.generation != generation
                    || !p.current(cx)
                    || p.source != source
                {
                    return;
                }
                p.task = None;
                p.message = None;
                p.generation += 1;
                match result {
                    Ok(hits) => p.populate(hits, store.read(cx).bridges(), cx),
                    Err(e) => {
                        p.message = Some(crate::api::words::call_error(&e));
                        p.commands();
                        if more {
                            p.items.push(Item::more());
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        }));
    }
}
