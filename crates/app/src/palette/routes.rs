use super::*;
use crate::workstreams::Decision;

impl Shell {
    fn search_problem(&mut self, message: &'static str, cx: &mut Context<Self>) {
        if let Some(p) = &mut self.palette {
            p.message = Some(message);
            cx.notify();
        }
    }

    pub(super) fn valid_press(&self, stamp: Stamp, w: &mut Window, cx: &mut App) -> bool {
        self.palette.as_ref().is_some_and(|p| {
            p.stamp() == stamp
                && !crate::first_run::active(cx)
                && p.current(cx)
                && p.input.focus_handle(cx).is_focused(w)
                && p.source == Source::current(self, cx)
                && !focus::modal(w, cx)
        })
    }

    pub(super) fn activate(
        &mut self,
        i: usize,
        generation: Stamp,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = &self.palette else { return };
        if !self.valid_press(generation, w, cx) || p.detail.is_some() || p.task.is_some() {
            return;
        }
        let Some(item) = p.items.get(i) else { return };
        let target = item.target.clone();
        match target {
            Target::More => return self.refresh_search(true, cx),
            Target::Add => {
                if crate::app::add_bridge(cx) {
                    self.close_palette(w, cx)
                } else {
                    self.search_problem("Finish in Settings before adding a bridge.", cx)
                }
                return;
            }
            Target::Focus(state) => {
                self.close_palette(w, cx);
                self.start_two_hours(state, w, cx);
                return;
            }
            Target::Web(url) => {
                self.close_palette(w, cx);
                cx.open_url(&url);
                return;
            }
            Target::Detail => return self.show_detail(i, w, cx),
            _ => {}
        }

        // A Shell visit replaces the old page. Never drop a session or
        // composer, clear a modal, or silently save a proposal on this path.
        if self
            .agents
            .as_ref()
            .is_some_and(|a| a.read(cx).notice_has_session())
            || !self.inbox.read(cx).can_leave_for_stream(cx)
            || self.inbox.read(cx).palette_blocked(cx)
            || !self.may_leave_stream(cx)
        {
            self.search_problem("Finish the current edit or leave the session first.", cx);
            return;
        }
        match target {
            Target::NewWorkstream => {
                self.close_palette(w, cx);
                self.new_workstream(w, cx);
            }
            Target::Go(place) => {
                self.close_palette(w, cx);
                self.go(place, w, cx);
            }
            Target::Stream(id) => {
                self.close_palette(w, cx);
                self.visit(self.place_for(&id), Some(id), w, cx);
            }
            Target::Decision(proposal) => {
                let decision = Decision::Proposal(proposal);
                if !self.inbox.read(cx).can_open_decision(&decision, cx) {
                    return self.show_detail(i, w, cx);
                }
                self.close_palette(w, cx);
                self.go(Place::Inbox, w, cx);
                self.inbox
                    .update(cx, |v, cx| v.open_decision(decision.id(), cx));
            }
            Target::Watch(hit) => {
                let Some(ws) = &hit.workstream else { return };
                let source = Source::current(self, cx);
                self.close_palette(w, cx);
                self.visit(self.place_for(&ws.id), Some(ws.id.clone()), w, cx);
                let Some(view) = self.streams.clone() else {
                    return;
                };
                // Only the first read of the newly opened visit may prefill
                // the form. Never submit it or carry the intent to a retry.
                let mut intent = Some(hit);
                cx.observe_in(&view, w, move |s, view, w, cx| {
                    if !view.read(cx).finished_read() {
                        return;
                    }
                    let Some(hit) = intent.take() else { return };
                    if s.streams.as_ref() == Some(&view)
                        && !s.palette_open()
                        && !s.focus_menu_open()
                        && !s.overlay_open
                        && !focus::modal(w, cx)
                        && source.same_bridges(s, cx)
                    {
                        view.update(cx, |v, cx| v.offer_watch(&hit, w, cx));
                    }
                })
                .detach();
            }
            _ => {}
        }
    }

    fn show_detail(&mut self, i: usize, w: &mut Window, cx: &mut Context<Self>) {
        let event = self
            .palette
            .as_ref()
            .and_then(|p| p.items.get(i))
            .and_then(|item| item.event.clone());
        let inspector = event.map(|(bridge, event_id)| {
            let view = cx.new(|cx| EventTriageInspector::for_event(bridge, event_id, false, cx));
            let sub = cx.subscribe_in(&view, w, |shell, _, act: &AuditEvent, w, cx| match act {
                AuditEvent::OpenSession(session) => {
                    let session = session.clone();
                    shell.close_palette(w, cx);
                    shell.go(Place::Agents, w, cx);
                    if let Some(agents) = &shell.agents {
                        agents.update(cx, |a, cx| a.open(session, w, cx));
                    }
                }
                AuditEvent::OpenWorkstream(ws_id) => {
                    let ws_id = ws_id.clone();
                    shell.close_palette(w, cx);
                    shell.visit(shell.place_for(&ws_id), Some(ws_id), w, cx);
                }
                AuditEvent::CreateWorkstream => {
                    shell.close_palette(w, cx);
                    shell.new_workstream(w, cx);
                }
                AuditEvent::Close => {}
            });
            (view, sub)
        });
        if let Some(p) = &mut self.palette {
            p.generation += 1;
            p.detail = Some(i);
            if let Some((view, sub)) = inspector {
                p.triage_inspector = Some(view);
                p._triage_sub = Some(sub);
            } else {
                p.triage_inspector = None;
                p._triage_sub = None;
            }
            p.control = None;
            p.message = None;
            cx.notify();
        }
    }
}
