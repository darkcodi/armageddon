use super::{
    ask::AskBar,
    error,
    links::{Destination, Route, link},
    live, ready, state, transcript,
    words::{self, Tone},
};
use crate::{
    api::store::Store,
    theme::States,
    ui::{self, ButtonHeight, ButtonKind, ButtonState, FieldLook, StyledExt as _, text},
};
use armageddon_proto::local_api::{
    AskId, Call, Capability, Method, SessionId, Topic,
    agents::{
        AgentSession, GetAgent, RetryAgent, SessionState, StopAgent,
        asks::{AskRow, GetWaitingAsk},
        transcript::{EntryWhat, GetTranscript, SendMessage},
    },
};
use futures::future::Either;
use gpui::{
    AnyElement, App, Context, Entity, EventEmitter, FollowMode, IntoElement, ListAlignment,
    ListState, Render, Window, div, list, prelude::*, px,
};
use gpui_component::{
    ActiveTheme as _, h_flex,
    input::{InputEvent, InputState},
    v_flex,
};

pub struct Later;
impl EventEmitter<Later> for Session {}

struct Waiting {
    id: AskId,
    epoch: u64,
    bar: Option<Entity<AskBar>>,
    problem: Option<String>,
}

pub struct Session {
    pub(super) focus: gpui::FocusHandle,
    open_live: gpui::FocusHandle,
    pub(super) controls: gpui::FocusHandle,
    pub(super) in_terminal: bool,
    pub(super) terminal_style: Option<armageddon_term::Style>,
    pub(super) id: SessionId,
    list: ListState,
    numbers: Vec<u64>,
    waiting: Option<Waiting>,
    menu: bool,
    error: Option<String>,
    paging: bool,
    busy: bool,
    message: Entity<InputState>,
}

fn stoppable(head: &super::SessionBrief, cx: &App) -> bool {
    let active =
        |h: &super::SessionBrief| !h.state.ended() && !matches!(h.state, SessionState::Live { .. });
    active(head)
        && (!super::automatic(head)
            || Store::global(cx)
                .is_some_and(|store| store.read(cx).client().sessions.heads(&head.id).all(active)))
}

fn ask_id(s: &AgentSession) -> Option<&AskId> {
    if s.head.automatic_review {
        return None;
    }
    match &s.head.state {
        SessionState::NeedsYou { ask } => Some(&ask.id),
        _ => None,
    }
}

pub fn matches_wait(row: &AskRow, id: &SessionId, ask: &AskId) -> bool {
    &row.id == ask && &row.session == id && row.needs_you && row.state.needs_you()
}

pub(super) fn get<'a>(id: &SessionId, cx: &'a App) -> Option<&'a AgentSession> {
    Store::global(cx)?
        .read(cx)
        .client()
        .sessions
        .open
        .as_ref()
        .filter(|s| s.head.id == *id)
}

pub fn current(row: &AskRow, cx: &App) -> bool {
    Store::global(cx).is_some_and(|s| s.read(cx).client().sessions.waiting(&row.session, &row.id))
        && ready(&row.session, Capability::Decide, cx)
}

impl Session {
    pub fn new(
        id: SessionId,
        page: Option<AgentSession>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let message = cx.new(|cx| InputState::new(window, cx).placeholder("Message"));
        cx.subscribe_in(&message, window, |this, _, event: &InputEvent, w, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.send(w, cx);
            }
        })
        .detach();
        let list = ListState::new(0, ListAlignment::Top, px(300.));
        list.set_follow_mode(FollowMode::Tail);
        let weak = cx.weak_entity();
        // The event's visible range precedes the wheel movement. Read the
        // resulting offset after GPUI has released its borrow of the list.
        list.set_scroll_handler(move |_, _, cx| {
            let weak = weak.clone();
            cx.defer(move |cx| {
                let _ = weak.update(cx, |s, cx| {
                    if s.list.logical_scroll_top().item_ix == 0 {
                        s.older(cx);
                    }
                });
            });
        });
        if let Some(store) = Store::global(cx) {
            cx.observe(&store, |s, _, cx| s.sync(cx)).detach();
            cx.on_release(|s, cx| {
                if let Some(store) = Store::global(cx) {
                    store.update(cx, |store, cx| {
                        store.unwatch(&Topic::Agent(s.id.clone()), cx)
                    });
                }
            })
            .detach();
            let answer = match page {
                Some(page) => Either::Left(std::future::ready(Ok(page))),
                None => Either::Right(store.update(cx, |s, _| {
                    s.call(&GetAgent {
                        session: id.clone(),
                    })
                })),
            };
            cx.spawn(async move |this, cx| {
                let got = answer.await;
                let _ = this.update(cx, |this, cx| {
                    store.update(cx, |s, cx| {
                        match got {
                            Ok(page) if page.head.id == this.id => {
                                s.sessions_mut().session_snapshot(Some(page))
                            }
                            Ok(_) => this.error = Some("Couldn't read this session".into()),
                            Err(e) => this.error = Some(error(&e)),
                        }
                        s.watch(Topic::Agent(this.id.clone()), cx);
                    });
                    this.sync(cx);
                });
            })
            .detach();
        }
        if let Some(owner) = live::owner(cx) {
            cx.observe(&owner, |s, _, cx| {
                s.list.remeasure();
                cx.notify();
            })
            .detach();
        }
        let open_live = cx.focus_handle().tab_stop(true);
        cx.on_focus(&open_live, window, |_, _, cx| cx.notify())
            .detach();
        cx.on_blur(&open_live, window, |_, _, cx| cx.notify())
            .detach();
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        // A push can retire the focused composer, Retry or Stop. Keep Escape
        // available without taking focus back from a dialog or another view.
        cx.on_focus_lost(window, |s, w, cx| {
            if w.focus_lost_restore_target(cx).as_ref() == Some(&s.focus)
                && super::restricted(&s.id, cx)
            {
                w.focus(&s.focus, cx);
                w.defer(cx, |w, _| w.refresh());
            }
        })
        .detach();
        Self {
            focus,
            open_live,
            controls: cx.focus_handle().tab_stop(true),
            in_terminal: false,
            terminal_style: None,
            id,
            list,
            numbers: vec![],
            waiting: None,
            menu: false,
            error: None,
            paging: false,
            busy: false,
            message,
        }
    }

    pub fn workstream<'a>(&self, cx: &'a App) -> Option<&'a str> {
        Some(get(&self.id, cx)?.head.workstream.as_ref()?.id.as_str())
    }

    pub(super) fn can_follow(&self, cx: &App) -> bool {
        !self.menu
            && !self.busy
            && !self.in_terminal
            && self.message.read(cx).value().is_empty()
            && !self
                .waiting
                .as_ref()
                .and_then(|w| w.bar.as_ref())
                .is_some_and(|b| b.read(cx).writing() || b.read(cx).menu_open())
    }

    pub fn dismiss(&mut self, cx: &mut Context<Self>) -> bool {
        if self.menu {
            self.menu = false;
            cx.notify();
            return true;
        }
        self.waiting
            .as_ref()
            .and_then(|w| w.bar.as_ref())
            .is_some_and(|bar| bar.update(cx, |b, cx| b.dismiss(cx)))
    }

    fn sync(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        let Some(session) = get(&self.id, cx) else {
            self.waiting = None;
            return;
        };
        if super::automatic(&session.head) && !stoppable(&session.head, cx) {
            self.menu = false;
        }
        if self.list.item_count() == 0 {
            self.error = None;
        }
        let numbers: Vec<_> = session.entries.iter().map(|e| e.n).collect();
        let before = self.list.logical_scroll_top();
        let anchor = self.numbers.get(before.item_ix);
        let tail = self.list.is_following_tail() || self.list.item_count() == 0;
        if self.numbers != numbers || self.list.item_count() == 0 {
            self.list.reset(numbers.len() + 1);
            if tail {
                self.list.scroll_to_end();
            } else if let Some(n) = anchor
                && let Ok(i) = numbers.binary_search(n)
            {
                self.list.scroll_to(gpui::ListOffset {
                    item_ix: i,
                    ..before
                });
            }
            self.numbers = numbers;
        } else {
            self.list.remeasure();
        }
        self.sync_ask(cx);
    }

    pub(super) fn owns_bar(&self, id: gpui::EntityId) -> bool {
        self.waiting
            .as_ref()
            .and_then(|w| w.bar.as_ref())
            .is_some_and(|bar| bar.entity_id() == id)
    }

    fn bar(row: AskRow, cx: &mut Context<Self>) -> Entity<AskBar> {
        let owner = cx.weak_entity();
        let bar = cx.new(|_| AskBar::in_session(row, owner));
        cx.subscribe(&bar, |_, _, _: &Later, cx| cx.emit(Later))
            .detach();
        bar
    }

    /// The host records only *ended* asks in history. The head is a cut summary.
    /// Use a whole Inbox row or read the waiting ask even past the Inbox bound.
    fn sync_ask(&mut self, cx: &mut Context<Self>) {
        let Some(store) = Store::global(cx) else {
            return;
        };
        let s = store.read(cx);
        let client = s.client();
        let Some(session) = get(&self.id, cx) else {
            return;
        };
        let Some(id) = ask_id(session).cloned() else {
            self.waiting = None;
            return;
        };
        let epoch = client.sessions.session_epoch;
        if self
            .waiting
            .as_ref()
            .is_some_and(|w| w.id != id || w.epoch != epoch)
        {
            self.waiting = None;
        }
        if !client.sessions.waiting(&self.id, &id) {
            self.waiting = None;
            return;
        }
        if !client.has_snapshot(&Topic::Agent(self.id.clone())) {
            return;
        }
        let row = s
            .inbox()
            .filter(|_| client.has_snapshot(&Topic::Inbox))
            .and_then(|i| i.asks.iter().find(|a| matches_wait(a, &self.id, &id)));
        if let Some(wait) = &self.waiting
            && (row.is_none()
                || wait
                    .bar
                    .as_ref()
                    .is_some_and(|bar| Some(bar.read(cx).row()) == row))
        {
            return;
        }
        let row = row.cloned();
        self.waiting = Some(Waiting {
            id: id.clone(),
            epoch,
            bar: row.map(|a| Self::bar(a, cx)),
            problem: None,
        });
        if self.waiting.as_ref().is_some_and(|w| w.bar.is_some()) {
            return;
        }
        let answer = store.update(cx, |s, _| {
            s.call(&GetWaitingAsk {
                session: self.id.clone(),
                ask: id.clone(),
            })
        });
        cx.spawn(async move |this, cx| {
            let got = answer.await;
            let _ = this.update(cx, |this, cx| {
                let Some(wait) = &mut this.waiting else {
                    return;
                };
                if wait.id != id
                    || wait.epoch != epoch
                    || wait.bar.is_some()
                    || !store.read(cx).client().sessions.waiting(&this.id, &id)
                    || store.read(cx).client().sessions.session_epoch != epoch
                {
                    return;
                }
                match got {
                    Ok(row) if matches_wait(&row, &this.id, &id) => {
                        wait.bar = Some(Self::bar(row, cx))
                    }
                    Ok(_) => wait.problem = Some("Couldn't verify the request".into()),
                    Err(e) => wait.problem = Some(error(&e)),
                }
                this.list.remeasure();
                cx.notify();
            });
        })
        .detach();
    }

    fn older(&mut self, cx: &mut Context<Self>) {
        if self.paging || !ready(&self.id, Capability::Read, cx) {
            return;
        }
        let Some(before) = get(&self.id, cx).and_then(|s| s.next.clone()) else {
            return;
        };
        let Some(store) = Store::global(cx) else {
            return;
        };
        let epoch = store.read(cx).client().sessions.session_epoch;
        self.paging = true;
        self.error = None;
        let result = store.update(cx, |s, _| {
            s.call(&GetTranscript {
                session: self.id.clone(),
                before: Some(before),
                limit: Some(50),
            })
        });
        cx.spawn(async move |this, cx| {
            let result = result.await;
            let _ = this.update(cx, |this, cx| {
                this.paging = false;
                if store.read(cx).client().sessions.session_epoch == epoch {
                    match result {
                        Ok(page) => store.update(cx, |s, _| s.sessions_mut().older(page)),
                        Err(e) => this.error = Some(error(&e)),
                    }
                }
                this.sync(cx);
            });
        })
        .detach();
    }

    fn action<C: Call + 'static>(&mut self, call: C, cx: &mut Context<Self>) {
        if self.busy
            || live::blocked(&self.id, cx)
            || !ready(&self.id, C::METHOD.capability(), cx)
            || !get(&self.id, cx).is_some_and(|p| match C::METHOD {
                Method::AgentsRetry => super::retryable(&p.head),
                Method::AgentsStop => stoppable(&p.head, cx),
                _ => false,
            })
        {
            return;
        }
        let Some(store) = Store::global(cx) else {
            return;
        };
        self.menu = false;
        self.busy = true;
        self.error = None;
        cx.notify();
        let result = store.update(cx, |s, _| s.call(&call));
        cx.spawn(async move |this, cx| {
            let result = result.await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                this.error = result.err().map(|e| error(&e));
                cx.notify();
            });
        })
        .detach();
    }

    fn can_message(&self, cx: &App) -> bool {
        !live::blocked(&self.id, cx)
            && ready(&self.id, Capability::Decide, cx)
            && get(&self.id, cx).is_some_and(|s| {
                !super::automatic(&s.head)
                    && !matches!(
                        s.head.state,
                        SessionState::NeedsYou { .. }
                            | SessionState::Live { .. }
                            | SessionState::Queued { .. }
                    )
            })
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || !self.can_message(cx) {
            return;
        }
        let text = self.message.read(cx).value().to_string();
        let call = SendMessage {
            session: self.id.clone(),
            text,
        };
        if call.check().is_err() {
            self.error = Some("Enter a message of 1 to 20,000 characters".into());
            cx.notify();
            return;
        }
        let Some(store) = Store::global(cx) else {
            return;
        };
        self.busy = true;
        self.error = None;
        cx.notify();
        let result = store.update(cx, |s, _| s.call(&call));
        cx.spawn_in(window, async move |this, cx| {
            let result = result.await;
            let _ = this.update_in(cx, |this, w, cx| {
                this.busy = false;
                match result {
                    Ok(_) => this.message.update(cx, |m, cx| m.set_value("", w, cx)),
                    Err(e) => this.error = Some(error(&e)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn footer(&self, w: &Window, cx: &Context<Self>) -> AnyElement {
        let mut footer = v_flex().w_full().pt(px(32.)).pb(px(48.));
        if let Some(page) = get(&self.id, cx)
            && super::automatic(&page.head)
            && ask_id(page).is_none()
        {
            return footer
                .when(
                    matches!(
                        page.head.state,
                        SessionState::Done { .. }
                            | SessionState::Failed { .. }
                            | SessionState::Queued { .. }
                    ),
                    |f| {
                        let detail = words::status(&page.head.state).detail;
                        f.when(!detail.is_empty(), |f| {
                            f.child(text(13., 400, cx.theme().muted_foreground, detail))
                        })
                    },
                )
                .into_any_element();
        }
        if get(&self.id, cx).and_then(ask_id).is_some() {
            if let Some(bar) = self.waiting.as_ref().and_then(|a| a.bar.as_ref()) {
                return footer.child(bar.clone()).into_any_element();
            }
            if let Some(problem) = self.waiting.as_ref().and_then(|a| a.problem.as_ref()) {
                footer = footer.child(ui::field_problem(problem.clone(), cx)).child(
                    ui::button(
                        "ask-reload",
                        "Try again",
                        ButtonKind::Secondary,
                        ButtonHeight::Regular,
                        ButtonState::Ready,
                        cx,
                    )
                    .debug_selector(|| "ask-reload".into())
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.waiting = None;
                        s.sync(cx)
                    })),
                );
            } else {
                footer = footer.child(text(
                    13.,
                    400,
                    cx.theme().muted_foreground,
                    "Loading the request…",
                ));
            }
        } else {
            let can = self.can_message(cx);
            footer = footer.child(
                h_flex()
                    .w_full()
                    .gap(px(8.))
                    .debug_selector(|| "agent-message".into())
                    .child(
                        ui::text_field(
                            &self.message,
                            false,
                            FieldLook {
                                disabled: self.busy || !can,
                                ..Default::default()
                            },
                            None,
                            None,
                            w,
                            cx,
                        )
                        .flex_1(),
                    )
                    .child(
                        ui::button(
                            "agent-send",
                            "Send",
                            ButtonKind::Primary,
                            ButtonHeight::Regular,
                            state(self.busy, can),
                            cx,
                        )
                        .debug_selector(|| "agent-send".into())
                        .on_click(cx.listener(|s, _, w, cx| s.send(w, cx))),
                    ),
            );
        }
        footer.into_any_element()
    }

    pub(super) fn title(
        &self,
        head: &armageddon_proto::local_api::agents::SessionBrief,
        paused: bool,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let status = words::status(&head.state);
        v_flex()
            .flex_1()
            .min_w_0()
            .gap(px(4.))
            .child(text(22., 600, theme.foreground, words::role(head.role)))
            .child(
                h_flex()
                    .gap(px(6.))
                    .w_full()
                    .min_w_0()
                    .when_some(head.workstream.as_ref(), |l, ws| {
                        let body = crate::inbox::look::cut(
                            13.,
                            400,
                            theme.foreground,
                            words::visible(&ws.title),
                        )
                        .max_w_full();
                        let title = if !paused
                            && let Some(route) = Route::from_session(cx.entity_id(), head, None, cx)
                        {
                            link(
                                body,
                                "session-workstream".into(),
                                route.version(),
                                cx,
                                move |_, cx| cx.emit(route.clone()),
                            )
                            .into_any_element()
                        } else {
                            body.into_any_element()
                        };
                        l.child(title).child(text(13., 400, muted, "·"))
                    })
                    .child(
                        crate::inbox::look::cut(13., 400, muted, words::model(head.model.as_str()))
                            .max_w_full(),
                    )
                    .child(text(13., 400, muted, "·"))
                    .when(paused, |l| l.child(ui::icon("circle-pause", 14, muted)))
                    .when(!paused && status.tone == Tone::Needs, |l| {
                        l.child(ui::dot(States::current(cx).needs_you.solid.0))
                    })
                    .child(
                        text(
                            13.,
                            400,
                            if paused {
                                muted
                            } else {
                                super::list::color(status.tone, cx)
                            },
                            if paused { "Paused" } else { status.word },
                        )
                        .flex_none(),
                    ),
            )
    }

    fn can_open(&self, cx: &App) -> bool {
        !self.busy
            && ready(&self.id, Capability::Decide, cx)
            && get(&self.id, cx).is_some_and(|page| {
                !matches!(
                    page.head.state,
                    SessionState::Live { .. } | SessionState::Queued { .. }
                ) && !ask_id(page).is_some_and(|ask| {
                    Store::global(cx).is_some_and(|s| s.read(cx).answering.contains_key(ask))
                })
            })
            && live::owner(cx).is_some_and(|o| o.read(cx).can_open(&self.id, cx))
    }

    fn head(&self, page: &AgentSession, w: &Window, cx: &Context<Self>) -> AnyElement {
        let head = &page.head;
        let theme = cx.theme();
        let title = self.title(head, false, cx);
        let enabled = self.can_open(cx);
        let opening = live::owner(cx).is_some_and(|o| o.read(cx).opening(&self.id));
        let retry = super::retryable(head);
        let stop = stoppable(head, cx);
        let controls = h_flex()
            .gap(px(8.))
            .when(page.next.is_some(), |v| {
                v.child(
                    ui::button(
                        "older-entries",
                        "Earlier entries",
                        ButtonKind::Link,
                        ButtonHeight::Regular,
                        state(self.paging, ready(&self.id, Capability::Read, cx)),
                        cx,
                    )
                    .debug_selector(|| "older-entries".into())
                    .on_click(cx.listener(|s, _, _, cx| s.older(cx))),
                )
            })
            .children((!super::automatic(head)).then(|| {
                h_flex()
                    .id("open-live")
                    .debug_selector(|| "open-live".into())
                    .when(enabled, |b| {
                        b.track_focus(&self.open_live)
                            .tooltip(|w, cx| {
                                gpui_component::tooltip::Tooltip::new(super::live_view::FOCUS_TIP)
                                    .build(w, cx)
                            })
                            .focus_ring(cx)
                            .cursor_pointer()
                            .hover(|b| b.bg(theme.secondary_hover))
                            .on_click(cx.listener(|s, _, w, cx| {
                                if s.can_open(cx)
                                    && let Some(owner) = live::owner(cx)
                                {
                                    s.menu = false;
                                    s.error = None;
                                    let view = cx.weak_entity();
                                    owner.update(cx, |o, cx| o.open(s.id.clone(), view, w, cx));
                                }
                            }))
                    })
                    .when(
                        enabled && self.open_live.is_focused(w) && w.last_input_was_keyboard(),
                        |b| {
                            b.relative().child(
                                div()
                                    .absolute()
                                    .bottom(px(35.))
                                    .right_0()
                                    .rounded(px(6.))
                                    .debug_selector(|| "live-focus-tip".into())
                                    .px(px(10.))
                                    .py(px(5.))
                                    .bg(theme.popover)
                                    .border_1()
                                    .border_color(theme.border)
                                    .child(
                                        text(
                                            12.,
                                            400,
                                            theme.foreground,
                                            super::live_view::FOCUS_TIP,
                                        )
                                        .whitespace_nowrap(),
                                    ),
                            )
                        },
                    )
                    .when(!enabled, |b| b.opacity(0.5))
                    .h(px(28.))
                    .px(px(12.))
                    .gap(px(6.))
                    .rounded(px(8.))
                    .bg(theme.secondary)
                    .child(ui::icon("square-terminal", 16, theme.foreground))
                    .child(text(
                        13.,
                        500,
                        theme.foreground,
                        if opening { "Opening…" } else { "Open live" },
                    ))
            }))
            .children((!super::automatic(head) || stop).then(|| {
                ui::button(
                    "session-menu",
                    "…",
                    ButtonKind::Plain,
                    ButtonHeight::Regular,
                    state(false, !live::blocked(&self.id, cx) && (retry || stop)),
                    cx,
                )
                .debug_selector(|| "session-menu".into())
                .on_click(cx.listener(|s, _, _, cx| {
                    s.menu = !s.menu;
                    s.list.remeasure();
                    cx.notify();
                }))
            }));
        v_flex()
            .w_full()
            .flex_none()
            .pt(px(40.))
            .pb(px(32.))
            .child(
                h_flex()
                    .items_start()
                    .w_full()
                    .gap(px(8.))
                    .child(title)
                    .child(controls),
            )
            .when(self.menu, |v| {
                v.child(
                    h_flex()
                        .justify_end()
                        .w_full()
                        .when(stop, |h| {
                            h.child(
                                ui::button(
                                    "agent-stop",
                                    "Stop",
                                    ButtonKind::PlainDanger,
                                    ButtonHeight::Regular,
                                    state(self.busy, ready(&self.id, Capability::Operate, cx)),
                                    cx,
                                )
                                .debug_selector(|| "agent-stop".into())
                                .on_click(cx.listener(
                                    |s, _, _, cx| {
                                        s.action(
                                            StopAgent {
                                                session: s.id.clone(),
                                            },
                                            cx,
                                        )
                                    },
                                )),
                            )
                        })
                        .when(retry, |h| {
                            h.child(
                                ui::button(
                                    "agent-retry",
                                    "Retry",
                                    ButtonKind::Secondary,
                                    ButtonHeight::Regular,
                                    state(self.busy, ready(&self.id, Capability::Decide, cx)),
                                    cx,
                                )
                                .debug_selector(|| "agent-retry".into())
                                .on_click(cx.listener(
                                    |s, _, _, cx| {
                                        s.action(
                                            RetryAgent {
                                                session: s.id.clone(),
                                            },
                                            cx,
                                        )
                                    },
                                )),
                            )
                        }),
                )
            })
            .into_any_element()
    }

    fn item(&self, i: usize, w: &Window, cx: &Context<Self>) -> AnyElement {
        let Some(page) = get(&self.id, cx) else {
            return div().into_any_element();
        };
        if i >= page.entries.len() {
            return self.footer(w, cx);
        }
        let e = &page.entries[i];
        let prev = i.checked_sub(1).and_then(|n| page.entries.get(n));
        if matches!(&e.what, EntryWhat::Ask { ask } if ask.state.needs_you()) {
            return div().into_any_element();
        }
        let finding = if let Some(route) =
            Route::from_session(cx.entity_id(), &page.head, Some(e), cx)
            && let Destination::Finding { row, .. } = &route.destination
            && let Some(store) = Store::global(cx)
        {
            let title = crate::inbox::list::row_title(row, store.read(cx).bridges());
            let label = crate::inbox::look::cut(13., 400, cx.theme().link, words::visible(&title));
            Some(
                link(
                    h_flex()
                        .mx(px(ui::RING_OUTSET))
                        .min_w(px(28.))
                        .h(px(28.))
                        .px(px(2.))
                        .child(label),
                    format!("finding-{}", e.n),
                    route.version(),
                    cx,
                    move |_, cx| cx.emit(route.clone()),
                )
                .into_any_element(),
            )
        } else {
            None
        };
        let body = transcript::entry(e, prev, finding, cx);
        if i == 0 && page.next.is_none() && e.n > 1 {
            v_flex()
                .child(text(
                    12.,
                    400,
                    cx.theme().muted_foreground,
                    "Earlier entries are no longer kept",
                ))
                .child(body)
                .into_any_element()
        } else {
            body
        }
    }
}

impl Render for Session {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let automatic = super::restricted(&self.id, cx);
        // The Open live handle outlives the button, so removing that button
        // does not trigger GPUI's focus-lost listener.
        if automatic && self.open_live.is_focused(w) {
            w.focus(&self.focus, cx);
        }
        let owner = live::owner(cx).filter(|_| !automatic);
        if let Some(panel) = owner.as_ref().and_then(|o| o.read(cx).panel(&self.id, cx)) {
            return self.live_panel(panel, w, cx);
        }
        if std::mem::take(&mut self.in_terminal) {
            self.terminal_style = None;
            self.focus.focus(w, cx);
        }
        let weak = cx.weak_entity();
        let mut column = v_flex().size_full().max_w(px(680.));
        let problem = Store::global(cx).and_then(|s| {
            s.read(cx)
                .client()
                .refused(&Topic::Agent(self.id.clone()))
                .map(|e| crate::api::words::code(&e.code))
        });
        let live_issue = owner.as_ref().and_then(|o| o.read(cx).issue(&self.id));
        if let Some(issue) = problem.or(live_issue).or(self.error.as_deref()) {
            column = column.child(ui::field_problem(issue.to_owned(), cx));
        }
        if let Some(key) = owner.as_ref().and_then(|o| o.read(cx).retry(&self.id)) {
            column = column.child(
                ui::button(
                    "retry-hand-back",
                    "Hand back",
                    ButtonKind::Secondary,
                    ButtonHeight::Regular,
                    state(false, ready(&self.id, Capability::Decide, cx)),
                    cx,
                )
                .debug_selector(|| "retry-hand-back".into())
                .on_click(cx.listener(move |_, _, _, cx| {
                    if let Some(owner) = live::owner(cx) {
                        owner.update(cx, |s, cx| s.hand_back(&key, cx));
                    }
                })),
            );
        }
        if let Some(page) = get(&self.id, cx) {
            column = column.child(self.head(page, w, cx)).child(
                list(self.list.clone(), move |i, w, cx| {
                    weak.update(cx, |s, cx| s.item(i, w, cx))
                        .unwrap_or_else(|_| div().into_any_element())
                })
                .w_full()
                .min_h_0()
                .flex_1(),
            );
        } else if problem.is_none() && self.error.is_none() {
            column = column.child(text(
                13.,
                400,
                cx.theme().muted_foreground,
                if self.list.item_count() == 0 {
                    "Loading session…"
                } else {
                    "This session is no longer available"
                },
            ));
        }
        h_flex()
            .track_focus(&self.focus)
            .size_full()
            .justify_center()
            .px(px(32.))
            .child(column)
            .into_any_element()
    }
}
