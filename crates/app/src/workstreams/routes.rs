//! Translate to a sidebar position only for its highlight. Navigation out
//! of either view requires the source entity and the selected data to agree.
use super::*;
use crate::inbox::list::OpenWorkstream;
use crate::workstreams::Open;
use armageddon_proto::local_api::WorkstreamId;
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
        let view = cx.new(|cx| Workstreams::new(id, cx));
        cx.subscribe_in(&view, w, |shell, source, req: &Open, w, cx| {
            if shell.streams.as_ref() != Some(source) {
                return;
            }
            match req {
                Open::New => shell.new_workstream(w, cx),
                Open::Stream(id) => shell.visit(
                    id.as_ref()
                        .map_or(Place::Workstreams, |id| shell.place_for(id)),
                    id.clone(),
                    w,
                    cx,
                ),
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
