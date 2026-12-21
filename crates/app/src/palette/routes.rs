use super::*;

impl Shell {
    /// Use only a URL that passed the same checks as the detail view's source link.
    pub(super) fn open_in_source(&mut self, stamp: Stamp, w: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = &self.palette else { return };
        if !self.valid_press(stamp, w, cx) || p.task.is_some() || p.control.is_some() {
            return;
        }
        if let Some(url) = p
            .detail
            .or(p.selected)
            .and_then(|i| p.items.get(i))
            .and_then(|row| row.link.clone())
        {
            self.close_palette(w, cx);
            cx.open_url(&url);
        }
    }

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
            Target::More => self.refresh_search(true, cx),
            Target::Add => {
                if crate::app::add_bridge(cx) {
                    self.close_palette(w, cx)
                } else {
                    self.search_problem("Finish in Settings before adding a bridge.", cx)
                }
            }
            Target::Focus(state) => {
                self.close_palette(w, cx);
                self.start_two_hours(state, w, cx);
            }
            Target::Web(url) => {
                self.close_palette(w, cx);
                cx.open_url(&url);
            }
            Target::Detail => self.show_detail(i, w, cx),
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
                self.go(Place::Workstream(id), w, cx);
            }
            Target::Decision(proposal) => {
                self.close_palette(w, cx);
                if let Some(ws) = proposal.workstream {
                    self.go(Place::Workstream(ws.id), w, cx);
                } else {
                    self.go(Place::Home, w, cx);
                }
            }
            Target::Watch(hit) => {
                let Some(ws) = &hit.workstream else { return };
                self.close_palette(w, cx);
                self.go(Place::Workstream(ws.id.clone()), w, cx);
            }
        }
    }

    fn show_detail(&mut self, i: usize, _w: &mut Window, cx: &mut Context<Self>) {
        if let Some(p) = &mut self.palette {
            p.generation += 1;
            p.detail = Some(i);
            p.control = None;
            p.message = None;
            cx.notify();
        }
    }
}
