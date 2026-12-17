//! A form belongs to one page. Only the final press sends, and the daemon
//! never receives a replay on reconnect.
use super::*;
use armageddon_proto::{Actor, Ref, local_api::proposals::WatchFor};
use futures::{FutureExt as _, future::LocalBoxFuture};
use gpui_component::input::InputState;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Kind {
    Note,
    Watch,
    Promise,
}

pub(super) struct Form {
    kind: Kind,
    pub(super) input: Entity<InputState>,
    due: Option<Entity<InputState>>,
    subject: Option<Ref>,
    actor: Option<Actor>,
}

enum Change {
    State(SetWorkstreamState),
    Note(AddNote),
    Watch(AddWatch),
    Promise(AddCommitment),
    Seen(MarkLooked),
}

impl Change {
    fn send(self, s: &mut Store) -> LocalBoxFuture<'static, Result<(), CallError>> {
        match self {
            Self::State(req) => s.call(&req).map(|r| r.map(drop)).boxed_local(),
            Self::Note(req) => s.call(&req).map(|r| r.map(drop)).boxed_local(),
            Self::Watch(req) => s.call(&req).map(|r| r.map(drop)).boxed_local(),
            Self::Promise(req) => s.call(&req).map(|r| r.map(drop)).boxed_local(),
            Self::Seen(req) => s.call(&req).map(|r| r.map(drop)).boxed_local(),
        }
    }
}

fn actors(p: &Workstream, subject: Option<&Ref>) -> Vec<Actor> {
    let mut result = vec![];
    let events = p
        .since_looked
        .iter()
        .chain(p.timeline.iter().filter_map(|i| match i {
            TimelineItem::Event { event } => Some(event),
            _ => None,
        }));
    for e in events {
        if subject.is_none_or(|r| r == &e.event.subject)
            && let Some(a) = &e.event.actor
            && !result.contains(a)
        {
            result.push(a.clone());
        }
    }
    for w in &p.waiting_on {
        if subject.is_none_or(|r| r == &w.watch.subject)
            && let Some(a) = &w.watch.by
            && !result.contains(a)
        {
            result.push(a.clone());
        }
    }
    result
}

impl Form {
    fn change(&self, p: &Workstream, cx: &App) -> Result<Change, &'static str> {
        let id = p.head.id.clone();
        let text = self.input.read(cx).value().to_string();
        if self
            .actor
            .as_ref()
            .is_some_and(|a| !actors(p, self.subject.as_ref()).contains(a))
        {
            return Err("The people on this workstream changed. Choose again.");
        }
        Ok(match self.kind {
            Kind::Note => {
                let req = AddNote { id, text };
                req.check()
                    .map_err(|_| "Enter a note of up to 4,000 characters.")?;
                Change::Note(req)
            }
            Kind::Promise => {
                let due = self
                    .due
                    .as_ref()
                    .map(|d| d.read(cx).value())
                    .filter(|d| !d.trim().is_empty())
                    .map(|d| d.trim().parse())
                    .transpose()
                    .map_err(|_| "Enter the due date as YYYY-MM-DD.")?;
                let req = AddCommitment {
                    workstream: id,
                    text,
                    to: self.actor.clone(),
                    due,
                };
                req.check()
                    .map_err(|_| "Enter a commitment of up to 500 characters.")?;
                Change::Promise(req)
            }
            Kind::Watch => {
                let subject = self
                    .subject
                    .clone()
                    .filter(|r| p.links.iter().any(|l| l.r#ref == *r))
                    .ok_or("Choose a linked item to watch.")?;
                let kinds = text
                    .split_whitespace()
                    .map(str::parse)
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|_| "Use event kinds such as change.approved.")?;
                let req = AddWatch {
                    id,
                    watch: WatchFor {
                        subject,
                        kinds,
                        by: self.actor.clone(),
                    },
                };
                req.check()
                    .map_err(|_| "Check the event kinds and person.")?;
                Change::Watch(req)
            }
        })
    }
}

fn write_issue(error: &CallError) -> &'static str {
    use armageddon_proto::local_api::ApiErrorCode;
    const UNKNOWN: &str = "Couldn't confirm this change. Check the workstream before trying again.";
    match error {
        CallError::Disconnected | CallError::Timeout => UNKNOWN,
        CallError::Api(e) if matches!(e.code, ApiErrorCode::Internal | ApiErrorCode::Other(_)) => {
            UNKNOWN
        }
        _ => call_error(error),
    }
}

impl Workstreams {
    fn write(&mut self, change: Change, cx: &mut Context<Self>) {
        let Some(store) = Store::global(cx) else {
            return;
        };
        self.busy = true;
        self.menu = false;
        self.issue = None;
        cx.notify();
        let call = store.update(cx, |s, _| change.send(s));
        cx.spawn(async move |this, cx| {
            let got = call.await;
            this.update(cx, |v, cx| {
                v.busy = false;
                match got {
                    Ok(()) => {
                        v.form = None;
                        v.issue = None;
                    }
                    Err(e) => v.issue = Some(write_issue(&e).into()),
                }
                v.reload(cx);
            })
            .ok();
        })
        .detach();
    }

    // MarkLooked has no upper bound parameter. Recheck the complete displayed
    // section immediately before the write; the server advances through now.
    pub(super) fn mark_seen(&mut self, cx: &mut Context<Self>) {
        let Some(store) = Store::global(cx) else {
            return;
        };
        let Some(p) = self.page.as_ref() else { return };
        if !complete(p) {
            return;
        }
        let id = p.head.id.clone();
        let generation = self.generation;
        self.busy = true;
        self.issue = None;
        cx.notify();
        let call = store.update(cx, |s, _| s.call(&GetWorkstream { id: id.clone() }));
        cx.spawn(async move |this, cx| {
            let got = call.await;
            this.update(cx, |v, cx| {
                v.busy = false;
                match got {
                    Ok(check)
                        if v.can_change(cx)
                            && v.generation == generation
                            && v.page.as_ref().is_some_and(|shown| {
                                check.head == shown.head
                                    && check.looked_at == shown.looked_at
                                    && complete(&check)
                                    && check.since_looked == shown.since_looked
                            }) =>
                    {
                        v.write(Change::Seen(MarkLooked { id }), cx);
                        return;
                    }
                    Err(e) => v.issue = Some(call_error(&e).into()),
                    _ => v.issue = Some("Changes arrived. Review them before marking seen.".into()),
                }
                v.reload(cx);
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn cancel(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.menu = false;
        self.form = None;
        self.issue = None;
        self.focus.focus(w, cx);
        cx.notify();
    }

    fn start(&mut self, kind: Kind, w: &mut Window, cx: &mut Context<Self>) {
        let hint = match kind {
            Kind::Note => "Add a note",
            Kind::Promise => "What did you promise?",
            Kind::Watch => "Event kinds, separated by spaces. Leave blank for all.",
        };
        let input = cx.new(|cx| InputState::new(w, cx).placeholder(hint));
        let due = (kind == Kind::Promise).then(|| {
            cx.new(|cx| InputState::new(w, cx).placeholder("Due date (optional) · YYYY-MM-DD"))
        });
        input.update(cx, |i, cx| i.focus(w, cx));
        self.form = Some(Form {
            kind,
            input,
            due,
            subject: None,
            actor: None,
        });
        self.issue = None;
        self.menu = false;
        cx.notify();
    }

    // Hold the version the person saw, not just the ID. A stale button
    // cannot write through a newer page, another form or a lost connection.
    pub(super) fn action(
        &self,
        id: &'static str,
        name: &'static str,
        kind: ButtonKind,
        cx: &Context<Self>,
        f: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> gpui::AnyElement {
        let generation = self.generation;
        let form = self.form.as_ref().map(|f| f.input.entity_id());
        let menu = self.menu;
        let state = if self.can_change(cx) {
            ButtonState::Ready
        } else {
            ButtonState::Disabled
        };
        div()
            .id((id, generation as usize))
            .debug_selector(move || id.into())
            .child(
                button(id, name, kind, ButtonHeight::Regular, state, cx).on_click(cx.listener(
                    move |v, _, w, cx| {
                        if v.generation == generation
                            && v.can_change(cx)
                            && !v.held
                            && menu == v.menu
                            && form == v.form.as_ref().map(|f| f.input.entity_id())
                        {
                            f(v, w, cx);
                        }
                    },
                )),
            )
            .into_any_element()
    }
    pub(super) fn add_note(&self, cx: &Context<Self>) -> gpui::AnyElement {
        self.action(
            "ws-note",
            "Add a note",
            ButtonKind::Plain,
            cx,
            |v, w, cx| v.start(Kind::Note, w, cx),
        )
    }
    pub(super) fn actions(&self, p: &Workstream, cx: &Context<Self>) -> gpui::Div {
        let mut row = h_flex()
            .gap(px(4.))
            .flex_wrap()
            .child(self.add_note(cx))
            .when(!p.links.is_empty(), |r| {
                r.child(self.action(
                    "ws-watch",
                    "Add watch",
                    ButtonKind::PlainForeground,
                    cx,
                    |v, w, cx| v.start(Kind::Watch, w, cx),
                ))
            })
            .child(self.action(
                "ws-promise",
                "Add commitment",
                ButtonKind::PlainForeground,
                cx,
                |v, w, cx| v.start(Kind::Promise, w, cx),
            ));
        for (id, name, state) in [
            ("ws-done", "Mark done", WorkstreamState::Done),
            ("ws-archive", "Archive", WorkstreamState::Archived),
        ] {
            if p.head.state == state {
                continue;
            }
            row = row.child(self.action(
                id,
                name,
                ButtonKind::PlainForeground,
                cx,
                move |v, _, cx| {
                    if let Some(id) = v.id.clone() {
                        v.write(Change::State(SetWorkstreamState { id, state }), cx);
                    }
                },
            ));
        }
        row
    }

    pub(super) fn form_panel(
        &self,
        form: &Form,
        p: &Workstream,
        w: &Window,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let generation = self.generation;
        let source = form.input.entity_id();
        let current = move |v: &Self| {
            v.generation == generation
                && !v.busy
                && v.form
                    .as_ref()
                    .is_some_and(|f| f.input.entity_id() == source)
        };
        let (title, label) = match form.kind {
            Kind::Watch => ("Watch a linked item", "Add watch"),
            Kind::Note => ("Note", "Save note"),
            Kind::Promise => ("Commitment", "Add commitment"),
        };
        let field = |i| {
            ui::text_field(
                i,
                false,
                ui::FieldLook {
                    disabled: self.busy,
                    ..Default::default()
                },
                None,
                None,
                w,
                cx,
            )
        };
        let mut panel = v_flex()
            .gap(px(12.))
            .w_full()
            .child(text(16., 600, cx.theme().foreground, title))
            .child(field(&form.input));
        if let Some(due) = &form.due {
            panel = panel.child(field(due));
        }
        if form.kind == Kind::Watch {
            for (i, link) in p.links.iter().enumerate() {
                let subject = link.r#ref.clone();
                let checked = form.subject.as_ref() == Some(&subject);
                panel = panel.child(
                    h_flex()
                        .gap(px(10.))
                        .child(
                            div()
                                .debug_selector(move || format!("ws-subject-{i}"))
                                .child(
                                    button(
                                        SharedString::from(format!("subject-{subject}")),
                                        if checked { "Selected" } else { "Choose" },
                                        ButtonKind::Secondary,
                                        ButtonHeight::Small,
                                        ButtonState::Ready,
                                        cx,
                                    )
                                    .on_click(cx.listener(
                                        move |v, _, _, cx| {
                                            if current(v)
                                                && let Some(f) = &mut v.form
                                                && f.subject.as_ref() != Some(&subject)
                                            {
                                                f.subject = Some(subject.clone());
                                                f.actor = None;
                                                cx.notify();
                                            }
                                        },
                                    )),
                                ),
                        )
                        .child(div().flex_1().min_w_0().child(words::plain(
                            &format!("{} · {}", link.label, link.r#ref),
                            cx,
                        ))),
                );
            }
        }
        if form.kind == Kind::Promise || form.subject.is_some() {
            let mut people = h_flex().flex_wrap().gap(px(4.));
            for (i, person) in std::iter::once(None)
                .chain(actors(p, form.subject.as_ref()).into_iter().map(Some))
                .enumerate()
            {
                let label = person.as_ref().map_or_else(
                    || {
                        if form.kind == Kind::Watch {
                            "Anyone"
                        } else {
                            "No recipient"
                        }
                        .to_owned()
                    },
                    |a| visible(&format!("{} · {}", a.name, a.id)),
                );
                let style = if person == form.actor {
                    ButtonKind::Secondary
                } else {
                    ButtonKind::Plain
                };
                let subject = form.subject.clone();
                people = people.child(
                    div()
                        .debug_selector(move || format!("ws-person-{i}"))
                        .child(
                            button(
                                SharedString::from(format!("ws-person-{generation}-{i}")),
                                label,
                                style,
                                ButtonHeight::Small,
                                ButtonState::Ready,
                                cx,
                            )
                            .on_click(cx.listener(
                                move |v, _, _, cx| {
                                    if current(v)
                                        && let Some(f) = &mut v.form
                                        && f.subject == subject
                                    {
                                        f.actor = person.clone();
                                        cx.notify();
                                    }
                                },
                            )),
                        ),
                );
            }
            panel = panel.child(people);
        }
        panel.child(
            h_flex()
                .gap(px(8.))
                .child(
                    button(
                        "ws-cancel",
                        "Cancel",
                        ButtonKind::Plain,
                        ButtonHeight::Regular,
                        ButtonState::Ready,
                        cx,
                    )
                    .on_click(cx.listener(move |v, _, w, cx| {
                        if v.form
                            .as_ref()
                            .is_some_and(|f| f.input.entity_id() == source)
                        {
                            v.cancel(w, cx);
                        }
                    })),
                )
                .child(
                    self.action("ws-save", label, ButtonKind::Primary, cx, |v, _, cx| {
                        if let (Some(f), Some(p)) = (&v.form, &v.page) {
                            match f.change(p, cx) {
                                Ok(req) => v.write(req, cx),
                                Err(message) => {
                                    v.issue = Some(message.into());
                                    cx.notify();
                                }
                            }
                        }
                    }),
                ),
        )
    }
}
