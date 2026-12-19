//! Translate to a sidebar position only for its highlight. Navigation out
//! of either view requires the source entity and the selected data to agree.
use super::*;
use crate::agents::{
    Agents,
    links::{Destination, Route, Target},
};
use crate::inbox::list::{CreateWorkstreamRequest, OpenWorkstream};
use crate::workstreams::Open;
use armageddon_proto::local_api::WorkstreamId;
use armageddon_proto::local_api::agents::GetAgent;
use gpui_component::WindowExt as _;

impl Shell {
    fn can_create(&self, w: &Window, cx: &App) -> bool {
        w.is_window_active() && !self.palette_open() && self.can_offer_workstream(cx)
    }

    pub(super) fn can_offer_workstream(&self, cx: &App) -> bool {
        !self.triage
            && !crate::first_run::active(cx)
            && !self.overlay_open
            && !self.focus_menu_open()
            && self.agents.is_none()
            && !self
                .activity
                .as_ref()
                .is_some_and(|a| a.read(cx).menu_open())
            && !self.streams.as_ref().is_some_and(|v| v.read(cx).editing())
            && self.inbox.read(cx).can_interrupt(cx)
            && Store::global(cx).is_some_and(|s| s.read(cx).answering.is_empty())
    }

    /// The index, N and the palette (after it closes) use the same entry.
    pub(crate) fn new_workstream(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.can_create(w, cx) && !w.has_active_dialog(cx) {
            crate::workstreams::create::open(cx.weak_entity(), w, cx);
        }
    }

    pub(crate) fn created(&mut self, id: WorkstreamId, w: &mut Window, cx: &mut Context<Self>) {
        if self.can_create(w, cx) && !w.has_active_dialog(cx) {
            self.visit(self.place_for(&id), Some(id), w, cx);
        }
    }

    pub(super) fn place_for(&self, id: &WorkstreamId) -> Place {
        self.snapshot
            .workstreams
            .iter()
            .position(|w| w.id == id.as_str())
            .map_or(Place::Workstreams, Place::Workstream)
    }

    pub(super) fn watch_streams(&self, window: &mut Window, cx: &mut Context<Self>) {
        cx.subscribe_in(
            &self.inbox,
            window,
            |shell, inbox, req: &OpenWorkstream, w, cx| {
                if shell.place == Place::Inbox && inbox.read(cx).matches_card(req, cx) {
                    shell.visit(shell.place_for(&req.0), Some(req.0.clone()), w, cx);
                }
            },
        )
        .detach();
        cx.subscribe_in(
            &self.inbox,
            window,
            |shell, _, _: &CreateWorkstreamRequest, w, cx| {
                if shell.place == Place::Inbox {
                    shell.new_workstream(w, cx);
                }
            },
        )
        .detach();
    }

    // Check this before changing the destination view's selection, too.
    pub(super) fn may_leave_stream(&self, cx: &mut Context<Self>) -> bool {
        self.streams
            .as_ref()
            .is_none_or(|v| v.update(cx, |v, cx| v.may_leave(cx)))
    }

    pub(super) fn route_stream(
        &mut self,
        place: Place,
        id: Option<WorkstreamId>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.may_leave_stream(cx) {
            return false;
        }
        if !matches!(place, Place::Workstreams | Place::Workstream(_)) {
            self.streams = None;
            return true;
        }
        if !self.inbox.read(cx).can_leave_for_stream(cx) {
            return false;
        }
        let board = self
            .streams
            .as_ref()
            .map(|previous| previous.update(cx, |v, _| v.leave_board_or_page(id.as_ref())))
            .unwrap_or_default();
        let view = cx.new(|cx| Workstreams::new(id, board, cx));
        cx.subscribe_in(&view, w, |shell, source, req: &Open, w, cx| {
            if shell.streams.as_ref() != Some(source) {
                return;
            }
            match req {
                Open::Agent(generation, link) => {
                    let generation = *generation;
                    let target = link.clone();
                    shell.follow_agent(link, w, cx, move |shell, cx| {
                        shell
                            .streams
                            .as_ref()
                            .is_some_and(|v| v.read(cx).shows_agent(generation, &target, cx))
                    });
                }
                Open::New => shell.new_workstream(w, cx),
                Open::Index => shell.visit(Place::Workstreams, None, w, cx),
                Open::Workstream(id) => {
                    shell.visit(shell.place_for(id), Some(id.clone()), w, cx);
                }
                Open::Session(session) => {
                    shell.go(Place::Agents, w, cx);
                    if let Some(agents) = &shell.agents {
                        agents.update(cx, |a, cx| a.open(session.clone(), w, cx));
                    }
                }
                Open::Card(id, generation) => {
                    if !shell.overlay_open
                        && !shell.focus_menu_open()
                        && !w.has_active_dialog(cx)
                        && source.read(cx).shows_card(id, *generation, cx)
                    {
                        shell.visit(shell.place_for(id), Some(id.clone()), w, cx);
                    }
                }
                Open::Inbox(d) => {
                    if !source.read(cx).fresh(cx) || !shell.inbox.read(cx).can_open_decision(d, cx)
                    {
                        source.update(cx, |v, cx| v.missing(cx));
                        return;
                    }
                    shell.go(Place::Inbox, w, cx);
                    if shell.place == Place::Inbox {
                        shell.inbox.update(cx, |v, cx| v.open_decision(d.id(), cx));
                    }
                }
            }
        })
        .detach();
        self.streams = Some(view);
        true
    }
}

impl Shell {
    #[cfg(test)]
    pub(crate) fn reading_link(&self) -> bool {
        self.link_read.is_some()
    }

    fn links_clear(&self, w: &mut Window, cx: &mut App) -> bool {
        w.is_window_active()
            && !self.overlay_open
            && !self.ask_open()
            && !self.palette_open()
            && !self.focus_menu_open()
            && !crate::first_run::active(cx)
            && !focus::modal(w, cx)
            && self.inbox.read(cx).can_interrupt(cx)
            && Store::global(cx).is_some_and(|s| {
                s.read(cx).answering.is_empty() && s.read(cx).investigating.is_none()
            })
    }

    // Resolve the exact session before leaving the source. In particular
    // it may have fallen outside the bounded Agents list.
    pub(super) fn follow_agent(
        &mut self,
        link: &Target,
        w: &mut Window,
        cx: &mut Context<Self>,
        current: impl Fn(&Self, &App) -> bool + 'static,
    ) {
        if !self.links_clear(w, cx) || !current(self, cx) {
            return;
        }
        let Some(store) = Store::global(cx) else {
            return;
        };
        let link = link.clone();
        let read = store.update(cx, |s, _| {
            s.call(&GetAgent {
                session: link.id.clone(),
            })
        });
        self.link_read = Some(cx.spawn_in(w, async move |this, cx| {
            let got = read.await;
            let _ = this.update_in(cx, |shell, w, cx| {
                shell.link_read = None;
                if let Ok(page) = got
                    && link.matches(&page.head)
                    && shell.links_clear(w, cx)
                    && current(shell, cx)
                {
                    shell.go(Place::Agents, w, cx);
                    if let Some(a) = &shell.agents {
                        a.update(cx, |v, cx| v.show_session(link.id, Some(page), w, cx));
                    }
                }
            });
        }));
    }

    pub(super) fn agent_view(&self, w: &mut Window, cx: &mut Context<Self>) -> Entity<Agents> {
        let view = cx.new(Agents::new);
        cx.subscribe_in(&view, w, |shell, source, route: &Route, w, cx| {
            if shell.agents.as_ref() != Some(source)
                || !shell.links_clear(w, cx)
                || !source.read(cx).current_route(route, cx)
            {
                return;
            }
            match &route.destination {
                Destination::Stream(id) => {
                    shell.visit(shell.place_for(id), Some(id.clone()), w, cx)
                }
                Destination::Finding { row, .. } => {
                    let decision = crate::workstreams::Decision::Proposal(row.clone());
                    if !shell.inbox.read(cx).can_open_decision(&decision, cx) {
                        return;
                    }
                    let Some(store) = Store::global(cx) else {
                        return;
                    };
                    let read = store.update(cx, |s, _| s.get_proposal(&row.id));
                    let route = route.clone();
                    shell.link_read = Some(cx.spawn_in(w, async move |this, cx| {
                        let got = read.await;
                        let _ = this.update_in(cx, |shell, w, cx| {
                            shell.link_read = None;
                            if let Ok(card) = got
                                && shell.links_clear(w, cx)
                                && shell
                                    .agents
                                    .as_ref()
                                    .is_some_and(|a| a.read(cx).current_route(&route, cx))
                                && route.verifies(&card, cx)
                                && shell.inbox.read(cx).can_open_decision(&decision, cx)
                            {
                                shell.go(Place::Inbox, w, cx);
                                if shell.place == Place::Inbox {
                                    shell.inbox.update(cx, |v, cx| v.open_finding(card, cx));
                                }
                            }
                        });
                    }));
                }
            }
        })
        .detach();
        view
    }
}
