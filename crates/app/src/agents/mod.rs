//! The Agents place. The app also watches the list for live handovers.
pub(crate) mod ask;
pub(crate) mod data;
#[cfg(test)]
mod fixtures;
pub(crate) mod links;
mod list;
pub(crate) mod live;
mod live_view;
mod session;
#[cfg(test)]
mod tests;
mod transcript;
pub(crate) mod words;

use crate::api::{client::CallError, store::Store};
use crate::ui::ButtonState;
use armageddon_proto::local_api::{
    Capability, SessionId, Topic,
    agents::{SessionBrief, SessionState},
};
use gpui::{
    App, AppContext as _, Context, Entity, IntoElement, ListAlignment, ListState, Render, Window,
    div, prelude::*, px,
};
use session::Session;

pub(crate) struct Agents {
    session: Option<Entity<Session>>,
    rows: ListState,
    paging: bool,
    retrying: Option<SessionId>,
    error: Option<String>,
    _timer: gpui::Task<()>,
}

fn state(busy: bool, allowed: bool) -> ButtonState {
    if busy {
        ButtonState::Busy
    } else if allowed {
        ButtonState::Ready
    } else {
        ButtonState::Disabled
    }
}

fn error(e: &CallError) -> String {
    match e {
        CallError::Api(e) if e.code == armageddon_proto::local_api::ApiErrorCode::Unavailable => {
            "The session isn't available. Try again".into()
        }
        _ => crate::api::words::call_error(e).into(),
    }
}

fn automatic(head: &SessionBrief) -> bool {
    head.automatic_review || head.automatic_incident
}

fn restricted(id: &SessionId, cx: &App) -> bool {
    Store::global(cx).is_some_and(|s| s.read(cx).client().sessions.heads(id).any(automatic))
}

fn retryable(head: &SessionBrief) -> bool {
    !automatic(head) && matches!(head.state, SessionState::Failed { retry: true, .. })
}

fn ready(id: &SessionId, cap: Capability, cx: &App) -> bool {
    Store::global(cx).is_some_and(|store| {
        let s = store.read(cx);
        s.can(cap) && s.client().has_snapshot(&Topic::Agent(id.clone()))
    })
}

impl Agents {
    pub fn new(cx: &mut Context<Self>) -> Self {
        if let Some(store) = Store::global(cx) {
            store.update(cx, |s, cx| s.watch(Topic::Agents, cx));
            cx.observe(&store, |_, _, cx| cx.notify()).detach();
            cx.on_release(|_, cx| {
                if let Some(store) = Store::global(cx) {
                    store.update(cx, |s, cx| s.unwatch(&Topic::Agents, cx));
                }
            })
            .detach();
        }
        if let Some(owner) = live::owner(cx) {
            cx.observe(&owner, |_, _, cx| cx.notify()).detach();
        }
        let rows = ListState::new(0, ListAlignment::Top, px(200.));
        let weak = cx.weak_entity();
        rows.set_scroll_handler(move |_, _, cx| {
            let weak = weak.clone();
            cx.defer(move |cx| {
                let _ = weak.update(cx, |a, cx| {
                    let last = a.rows.item_count().saturating_sub(1);
                    if a.rows
                        .bounds_for_item(last)
                        .is_some_and(|b| b.top() <= a.rows.viewport_bounds().bottom())
                    {
                        a.next_page(cx);
                    }
                });
            });
        });
        let timer = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(30))
                    .await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        });
        Self {
            session: None,
            rows,
            paging: false,
            retrying: None,
            error: None,
            _timer: timer,
        }
    }

    pub(crate) fn notice_has_session(&self) -> bool {
        self.session.is_some()
    }

    pub fn back(&mut self, cx: &mut Context<Self>) -> bool {
        if let Some(session) = self.session.take() {
            if session.update(cx, |s, cx| s.dismiss(cx)) {
                self.session = Some(session);
            }
            cx.notify();
            true
        } else {
            false
        }
    }

    pub fn workstream<'a>(&self, cx: &'a App) -> Option<&'a str> {
        self.session.as_ref()?.read(cx).workstream(cx)
    }

    pub(crate) fn open(&mut self, id: SessionId, window: &mut Window, cx: &mut Context<Self>) {
        self.show_session(id, None, window, cx);
    }

    pub(crate) fn show_session(
        &mut self,
        id: SessionId,
        page: Option<armageddon_proto::local_api::agents::AgentSession>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let session = cx.new(|cx| Session::new(id, page, window, cx));
        cx.subscribe(&session, |this, source, route: &links::Route, cx| {
            if this.session.as_ref() == Some(&source) && this.current_route(route, cx) {
                cx.emit(route.clone());
            }
        })
        .detach();
        cx.subscribe(&session, |this, _, _: &session::Later, cx| {
            this.session = None;
            cx.notify();
        })
        .detach();
        self.session = Some(session);
        cx.notify();
    }
}

impl Render for Agents {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = if let Some(session) = &self.session {
            session.clone().into_any_element()
        } else {
            self.list(cx)
        };
        div()
            .size_full()
            .pt(px(crate::shell::BAR_HEIGHT))
            .child(content)
    }
}
