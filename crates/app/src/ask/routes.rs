//! Only details verified against the numbered Words entry can supply a
//! target. Never parse a URL, an ID or an instruction out of the text.
use super::*;
use crate::workstreams::Decision;
use armageddon_proto::local_api::{
    events::GetEvent, proposals::GetProposal, workstreams::GetWorkstream,
};

enum Destination {
    Inbox(Decision),
    Workstream(armageddon_proto::local_api::WorkstreamId),
    Event(String),
}

impl Panel {
    pub(super) fn citations(&self, n: u64) -> &[AskCitation] {
        match self.read.details.get(&n) {
            Some((_, AskDetail::Answer { citations, .. })) => citations,
            _ => &[],
        }
    }
}
impl Shell {
    pub(super) fn ask_route(
        &mut self,
        stamp: session::Stamp,
        n: u64,
        target: AskCitation,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_ask(w, cx) {
            return;
        }
        let Some(store) = Store::global(cx) else {
            return;
        };
        let place = self.place;
        let context = self.ask_context(cx);
        let Some(p) = self
            .ask
            .as_mut()
            .filter(|p| p.matches(stamp, cx) && p.citations(n).contains(&target))
        else {
            return;
        };
        p.route += 1;
        let route = p.route;
        p.error = None;
        let read = store.update(cx, |s, _| match target {
            AskCitation::Event {
                bridge,
                id,
                revision,
            } => {
                let r = s.call(&GetEvent {
                    bridge: bridge.clone(),
                    id: id.clone(),
                    revision,
                });
                futures::FutureExt::boxed_local(async move {
                    let found = r.await.ok()?;
                    let e = found.event;
                    if revision == 0
                        || found.revision != revision
                        || found.bridge != bridge
                        || e.id != id
                        || e.deleted
                    {
                        return None;
                    }
                    let mut lines = vec![
                        visible(bridge.as_str()),
                        visible(id.as_str()),
                        format!("Revision {revision}"),
                    ];
                    if let Some(actor) = e.actor {
                        lines.push(visible(&actor.name))
                    }
                    if let Some(label) = e.title.or(e.subject_title) {
                        lines.push(visible(&label))
                    }
                    if let Some(body) = e.text {
                        lines.push(visible(body.as_str()))
                    }
                    Some(Destination::Event(lines.join("\n")))
                })
            }
            AskCitation::Proposal { id, revision } => {
                let r = s.call(&GetProposal { id: id.clone() });
                futures::FutureExt::boxed_local(async move {
                    let b = r.await.ok()?.brief;
                    (b.id == id
                        && matches!(&b.what,What::Action(a) if a.revision==revision && revision>0))
                    .then(|| Destination::Inbox(Decision::Proposal(Box::new(b))))
                })
            }
            AskCitation::Workstream { id } => {
                let r = s.call(&GetWorkstream { id: id.clone() });
                futures::FutureExt::boxed_local(async move {
                    (r.await.ok()?.head.id == id).then_some(Destination::Workstream(id))
                })
            }
        });
        cx.spawn_in(w, async move |shell, cx| {
            let dest = read.await;
            let _ = shell.update_in(cx, |s, w, cx| {
                let Some(p) = s
                    .ask
                    .as_ref()
                    .filter(|p| p.open && p.visit == stamp.visit && p.route == route)
                else {
                    return;
                };
                if p.matches(stamp, cx)
                    && s.place == place
                    && s.ask_context(cx) == context
                    && s.can_ask(w, cx)
                {
                    match dest {
                        Some(Destination::Event(body)) => {
                            if let Some(p) = &mut s.ask {
                                p.evidence = Some(body)
                            }
                            cx.notify();
                            return;
                        }
                        Some(Destination::Inbox(d))
                            if s.inbox.read(cx).can_open_decision(&d, cx)
                                && s.may_leave_stream(cx) =>
                        {
                            s.go(Place::Inbox, w, cx);
                            if s.place == Place::Inbox {
                                s.inbox.update(cx, |i, cx| i.open_decision(d.id(), cx))
                            }
                            return;
                        }
                        Some(Destination::Workstream(id))
                            if s.inbox.read(cx).can_leave_for_stream(cx)
                                && s.may_leave_stream(cx) =>
                        {
                            s.visit(s.place_for(&id), Some(id), w, cx);
                            return;
                        }
                        _ => {}
                    }
                }
                if let Some(p) = &mut s.ask {
                    p.error = Some("That reference is unavailable.");
                    cx.notify()
                }
            });
        })
        .detach();
    }
}
