//! Start from the card actually seen. A start is never replayed, even if
//! the connection drops before the daemon says which session it created.
use super::*;
use armageddon_proto::local_api::agents::{Investigate, InvestigateOn};
use armageddon_proto::local_api::proposals::AgentRole;
use gpui::EntityId;

use crate::inbox::card::Investigation;

pub(crate) struct Walkthrough(pub Investigation);
impl gpui::EventEmitter<Walkthrough> for InboxView {}

#[derive(Clone)]
pub(crate) enum OpenSession {
    Provenance {
        stamp: Investigation,
        link: crate::agents::links::Target,
    },
    Ask {
        session: SessionId,
        bar: EntityId,
    },
    TriageRun {
        session: SessionId,
        bridge: BridgeId,
        event_id: EventId,
    },
    Investigation {
        session: SessionId,
        target: Investigation,
    },
}

const UNKNOWN: &str =
    "Couldn’t confirm the investigation started. Check Agents before trying again.";

impl InboxView {
    /// Check again where the shell changes place, including if a push or
    /// another selection came between emitting and handling the event.
    pub(crate) fn session_to_open(&self, request: &OpenSession, cx: &App) -> Option<SessionId> {
        if !self.shown {
            return None;
        }
        match request {
            OpenSession::Provenance { stamp, link } => {
                let c = self.shown_card()?;
                (c.read(cx).session_link(c.entity_id(), cx).as_ref()
                    == Some(&(*stamp, link.clone())))
                .then(|| link.id.clone())
            }
            OpenSession::Ask { session, bar } => {
                let a = self.ask.as_ref()?;
                (a.entity_id() == *bar && a.read(cx).row().session == *session)
                    .then(|| session.clone())
            }
            OpenSession::TriageRun {
                session,
                bridge,
                event_id,
            } => (self.selected.as_ref() == Some(&RowId::Event(bridge.clone(), event_id.clone())))
                .then(|| session.clone()),
            OpenSession::Investigation { session, target } => {
                (self.investigation_target(cx) == Some(*target)).then(|| session.clone())
            }
        }
    }

    pub(crate) fn investigation_target(&self, cx: &App) -> Option<Investigation> {
        let card = self.shown_card()?;
        let c = card.read(cx);
        if !self.shown || self.selected()? != &c.proposal().brief.id {
            return None;
        }
        c.investigation(card.entity_id(), cx)
    }

    pub(crate) fn walkthrough_target(&self, cx: &App) -> Option<Investigation> {
        let card = self.shown_card()?;
        let c = card.read(cx);
        if !self.shown || self.selected()? != &c.proposal().brief.id {
            return None;
        }
        c.walkthrough(card.entity_id(), cx)
    }

    // A plain binding would also fire for key repeat. Listen after the
    // shell's G I and G W bindings and only in the list or the unedited card.
    pub(super) fn investigate_key(
        &mut self,
        target: Investigation,
        key: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(key.keystroke.key.as_str(), "i" | "w")
            && key.keystroke.modifiers == gpui::Modifiers::none()
            && !key.is_held
            && !key.prefer_character_input
            && (self.focus.is_focused(window)
                || window
                    .focused(cx)
                    .is_some_and(|f| self.card_holds(&f, window, cx)))
        {
            if key.keystroke.key == "i" {
                self.investigate(target, cx);
            } else if self.can_interrupt(cx) && self.walkthrough_target(cx) == Some(target) {
                cx.emit(Walkthrough(target));
            }
        }
    }

    pub(crate) fn investigate(&mut self, target: Investigation, cx: &mut Context<Self>) {
        if self.investigation_target(cx) != Some(target) {
            return;
        }
        let (Some(store), Some(source), Some(id)) = (
            Store::global(cx),
            self.shown_card(),
            self.selected().cloned(),
        ) else {
            return;
        };
        let Some(connection) = store.read(cx).client().connection() else {
            return;
        };
        let target = source.update(cx, |c, cx| c.start_investigation(target, cx));
        let call = store.update(cx, |s, cx| {
            s.investigating = Some(target.card);
            cx.notify();
            s.call(&Investigate {
                on: InvestigateOn::Proposal { id },
            })
        });
        cx.spawn(async move |this, cx| {
            let result = call.await;
            store.update(cx, |s, cx| {
                s.investigating = None;
                cx.notify();
            });
            let _ = this.update(cx, |this, cx| {
                if !source.read(cx).same_visit(target)
                    || !this.shown
                    || this.shown_card().as_ref() != Some(&source)
                {
                    return;
                }
                let current = store.read(cx).client().connection() == Some(connection)
                    && this.investigation_target(cx) == Some(target);
                let message = match result {
                    Ok(head) if current && head.role == AgentRole::Investigator => {
                        cx.emit(OpenSession::Investigation {
                            session: head.id,
                            target,
                        });
                        return;
                    }
                    Err(CallError::Disconnected | CallError::Timeout) => UNKNOWN.to_owned(),
                    _ if !current => return,
                    Ok(_) => UNKNOWN.to_owned(),
                    Err(e) => words::refused(&e),
                };
                source.update(cx, |c, cx| c.set_refusal(Some(message), cx));
            });
        })
        .detach();
    }
}
