//! A search supplies candidates only. A saved person stays until explicitly removed.
use super::*;
use armageddon_proto::local_api::{
    Cursor,
    search::{SearchQuery, Section},
};

#[derive(Default)]
pub(super) struct Search {
    pub(super) hits: Vec<Person>,
    pub(super) next: Option<Cursor>,
    generation: u64,
    message: Option<&'static str>,
    task: Option<Task<()>>,
}

impl Search {
    pub(super) fn clear(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.task = None;
        self.message = None;
        self.next = None;
        self.hits.clear();
    }
}

pub(super) fn same(a: &Person, b: &Person) -> bool {
    a.bridge == b.bridge && a.actor.id == b.actor.id
}

pub(super) fn visible(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if armageddon_proto::text::is_escaped(c) {
            out.extend(c.escape_unicode());
        } else {
            if c == '\\' {
                out.push(c);
            }
            out.push(c);
        }
    }
    out
}

fn name(person: &Person) -> String {
    let actor = &person.actor;
    let shown = actor
        .display_name
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&actor.name);
    if shown.trim().is_empty() {
        visible(actor.id.as_str())
    } else {
        visible(shown)
    }
}

pub(super) fn names(people: &[Person]) -> String {
    match people {
        [] => "Choose people".into(),
        [a] => format!("From {}", name(a)),
        [a, b] => format!("From {} and {}", name(a), name(b)),
        [a, b, ..] => format!(
            "From {}, {} and {} more",
            name(a),
            name(b),
            people.len() - 2
        ),
    }
}

impl Page {
    pub(super) fn find(&mut self, before: Option<Cursor>, cx: &mut Context<Self>) {
        if self.locked(cx) || self.panel != Some(Panel::People) {
            return;
        }
        let Some(store) = Store::global(cx) else {
            return;
        };
        let query = SearchQuery {
            text: self.value(Query, cx),
            section: Some(Section::People),
            limit: Some(5),
            before,
            ..Default::default()
        };
        self.search.clear();
        if query.check().is_err() {
            self.search.message = Some("Enter a name of up to 200 characters.");
            cx.notify();
            return;
        }
        let generation = self.search.generation;
        let answer = store.update(cx, |s, _| s.call(&query));
        self.search.message = Some("Searching…");
        self.search.task = Some(cx.spawn(async move |this, cx| {
            let reply = answer.await;
            this.update(cx, |this, cx| {
                if this.search.generation != generation
                    || this.panel != Some(Panel::People)
                    || this.value(Query, cx) != query.text
                    || !can(Capability::Read, cx)
                {
                    return;
                }
                match reply {
                    Ok(results) => {
                        this.search.hits = results
                            .people
                            .into_iter()
                            .map(|p| Person {
                                bridge: p.bridge,
                                actor: p.actor,
                            })
                            .collect();
                        this.search.message =
                            this.search.hits.is_empty().then_some("No people found.");
                        this.search.next = results.next;
                    }
                    Err(_) => this.search.message = Some("Couldn’t search. Try again."),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn person(&self, index: usize, p: &Person, remove: bool, cx: &mut Context<Self>) -> gpui::Div {
        let id = if remove {
            "person-remove"
        } else {
            "person-add"
        };
        let chosen = &self.draft.focus.people.people;
        let selected = chosen.iter().any(|other| same(p, other));
        let disabled = !remove && (selected || chosen.len() >= MAX_PEOPLE);
        let label = if remove {
            "Remove"
        } else if selected {
            "Added"
        } else {
            "Add"
        };
        let state = if disabled {
            ButtonState::Disabled
        } else {
            self.state(cx)
        };
        let generation = self.search.generation;
        let person = p.clone();
        let identity = format!("{} · {}", p.bridge, visible(p.actor.id.as_str()));
        h_flex()
            .w_full()
            .gap(px(12.))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(text(13., 400, cx.theme().foreground, name(p)).truncate())
                    .child(caption(identity, cx)),
            )
            .child(
                div().debug_selector(move || format!("{id}-{index}")).child(
                    ui::button(
                        (id, index),
                        label,
                        ButtonKind::Secondary,
                        ButtonHeight::Small,
                        state,
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.locked(cx)
                            || this.panel != Some(Panel::People)
                            || this.search.generation != generation
                        {
                            return;
                        }
                        let selected = &mut this.draft.focus.people.people;
                        if remove {
                            selected.retain(|other| !same(other, &person));
                        } else if selected.len() < MAX_PEOPLE
                            && !selected.iter().any(|other| same(other, &person))
                            && this.search.hits.contains(&person)
                        {
                            selected.push(person.clone());
                        }
                        this.search.clear();
                        cx.notify();
                    })),
                ),
            )
    }

    pub(super) fn picker(&self, window: &Window, cx: &mut Context<Self>) -> gpui::Div {
        let generation = self.search.generation;
        let mut body = v_flex().gap(px(8.)).px(px(16.)).pb(px(12.)).child(
            self.reveal(
                ("query", 0),
                h_flex()
                    .gap(px(8.))
                    .child(self.input(Query, window, cx))
                    .child(
                        div().debug_selector(|| "people-search".into()).child(
                            ui::button(
                                "people-search",
                                "Search",
                                ButtonKind::Secondary,
                                ButtonHeight::Regular,
                                self.state(cx),
                                cx,
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.find(None, cx))),
                        ),
                    ),
                cx,
            ),
        );
        if let Some(message) = self.search.message {
            body = body.child(caption(message, cx));
        }
        for (i, hit) in self.search.hits.iter().enumerate() {
            body = body.child(self.reveal(("found", i), self.person(i, hit, false, cx), cx));
        }
        if let Some(next) = self.search.next.clone() {
            body = body.child(
                div().debug_selector(|| "people-next".into()).child(
                    ui::button(
                        "people-next",
                        "More results",
                        ButtonKind::Plain,
                        ButtonHeight::Small,
                        self.state(cx),
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.search.generation == generation {
                            this.find(Some(next.clone()), cx);
                        }
                    })),
                ),
            );
        }
        let selected = &self.draft.focus.people.people;
        if selected.len() >= MAX_PEOPLE {
            body = body.child(caption("Remove someone before adding another person.", cx));
        }
        for (i, p) in selected.iter().enumerate() {
            body = body.child(self.reveal(("selected", i), self.person(i, p, true, cx), cx));
        }
        body
    }
}
