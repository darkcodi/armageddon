//! Window-local recovery. These words never become a proposal or a saved
//! draft. Only an explicit Edit can put them back into an input.
use super::*;
use armageddon_proto::{
    BridgeId, OpaqueId,
    local_api::{ProposalId, proposals::MAX_PAYLOAD_BYTES},
};
use std::cell::RefCell;

#[derive(Clone, PartialEq)]
pub(super) struct Sender {
    bridge: BridgeId,
    registered: armageddon_proto::time::Timestamp,
    system: Option<armageddon_proto::System>,
    account: Option<OpaqueId>,
}

impl From<&Bridge> for Sender {
    fn from(b: &Bridge) -> Self {
        Self {
            bridge: b.id.clone(),
            registered: b.registered_at,
            system: b.hello.as_ref().map(|h| h.system.clone()),
            account: b
                .hello
                .as_ref()
                .and_then(|h| h.account.as_ref())
                .map(|a| a.id.clone()),
        }
    }
}

#[derive(Clone, PartialEq)]
pub(super) struct Base {
    id: ProposalId,
    revision: u32,
    sender: Sender,
    // Includes the destination, any saved draft and the preconditions.
    hash: PayloadHash,
}

const LIMIT: usize = 8;

// A reservation starts with Edit and lasts through the reply. Even eight
// concurrent refusals must leave all eight texts available for recovery.
struct Slot {
    base: Base,
    words: Option<SharedString>,
    // If this edit or save is still in progress, release its reservation
    // only when it finishes. A late refusal cannot revive an old base.
    obsolete: bool,
}

#[derive(Clone, Default)]
pub(in crate::inbox) struct Recovery(Rc<RefCell<Vec<Slot>>>);

impl Recovery {
    /// Only positive evidence from the live Inbox can retire a base.
    /// Missing rows can be outside the snapshot. Even a rejected or
    /// dismissed action can come back on the same revision via Restore.
    pub(in crate::inbox) fn reconcile(&self, inbox: &crate::api::inbox::InboxState) {
        self.0.borrow_mut().retain_mut(|slot| {
            if let Some(row) = inbox.find(&slot.base.id) {
                let revision = revision_of(row);
                slot.obsolete |= revision > slot.base.revision
                    || revision == slot.base.revision
                        && matches!(
                            row.state,
                            ProposalState::Sent { .. } | ProposalState::Withdrawn { .. }
                        );
            }
            !slot.obsolete || slot.words.is_none()
        });
    }

    fn reserve(&self, base: Base) -> bool {
        let mut held = self.0.borrow_mut();
        if let Some(slot) = held.iter_mut().find(|s| s.base == base) {
            return slot.words.take().is_some();
        }
        if held.len() >= LIMIT {
            return false;
        }
        held.push(Slot {
            base,
            words: None,
            obsolete: false,
        });
        true
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(in crate::inbox) struct EditTarget {
    visit: u64,
    connection: Option<u64>,
    pub(super) version: u64,
    pub(super) revision: u32,
}

impl Card {
    fn base(&self) -> Option<Base> {
        let What::Action(a) = &self.proposal.brief.what else {
            return None;
        };
        let detail = self.proposal.action.as_ref()?;
        Some(Base {
            id: self.proposal.brief.id.clone(),
            revision: self.revision(),
            sender: self.sender.clone()?,
            hash: PayloadHash::of(
                a.kind.as_str(),
                &detail.payload,
                detail.preconditions.as_map(),
            )
            .ok()?,
        })
    }

    pub(super) fn recovered(&self) -> Option<SharedString> {
        if self.recovery.0.borrow().is_empty() {
            return None;
        }
        let base = self.base()?;
        self.recovery
            .0
            .borrow()
            .iter()
            .find(|s| s.base == base)?
            .words
            .clone()
    }

    pub(super) fn full(&self) -> bool {
        let slots = self.recovery.0.borrow();
        slots.len() >= LIMIT
            && self
                .base()
                .is_some_and(|base| !slots.iter().any(|s| s.base == base))
    }

    /// A countdown can replace the displayed payload before a save
    /// returns. Always finish the reservation made at editor entry.
    fn finish_edit(&mut self, words: Option<SharedString>) {
        let Some(base) = self.reservation.take() else {
            return;
        };
        let mut slots = self.recovery.0.borrow_mut();
        if let Some(i) = slots.iter().position(|s| s.base == base) {
            if slots[i].obsolete || words.is_none() {
                slots.remove(i);
            } else {
                slots[i].words = words;
            }
        }
    }

    pub(super) fn discard(&mut self) {
        if self.edit.take().is_some() {
            self.finish_edit(None);
        }
    }

    /// Entry needs a visible, current row. Leaving a still pending edit
    /// outside the snapshot's bound is also allowed to save.
    pub(in crate::inbox) fn edit_target(&self, cx: &App) -> Option<EditTarget> {
        if !self.editable() || self.outdated || !self.ready(Method::ProposalsSaveDraft, cx) {
            return None;
        }
        let mut target = EditTarget {
            visit: self.visit,
            connection: None,
            version: 0,
            revision: self.revision(),
        };
        // Card sheets have no store. The static fixture has no connection.
        let Some(store) = Store::global(cx) else {
            return Some(target);
        };
        let s = store.read(cx);
        let Some(connection) = s.client().connection() else {
            return Some(target);
        };
        let inbox = s.inbox()?;
        let brief = &self.proposal.brief;
        let row = inbox.rows.iter().find(|r| r.id == brief.id)?;
        let (What::Action(a), What::Action(b)) = (&brief.what, &row.what) else {
            return None;
        };
        if !s.has_inbox_snapshot()
            || !s.has_bridges_snapshot()
            || !row.needs_you
            || row.state != brief.state
            || a.bridge != b.bridge
            || a.kind != b.kind
            || a.revision != b.revision
            || !self.same_sender(s)
        {
            return None;
        }
        if !self.editing() && !self.recovery.0.borrow().is_empty() {
            let base = self.base()?;
            let slots = self.recovery.0.borrow();
            match slots.iter().find(|s| s.base == base) {
                Some(s) if s.words.is_none() => return None,
                None if slots.len() >= LIMIT => return None,
                _ => {}
            }
        }
        target.connection = Some(connection);
        target.version = inbox.version(&brief.id);
        Some(target)
    }

    fn same_sender(&self, store: &Store) -> bool {
        self.sender.as_ref().is_some_and(|sender| {
            store
                .bridges()
                .iter()
                .any(|b| b.id == sender.bridge && Sender::from(b) == *sender)
        })
    }

    pub(super) fn paused(&self, cx: &App) -> bool {
        self.edit.is_some()
            && Store::global(cx).is_some_and(|store| {
                let s = store.read(cx);
                !s.can(Method::ProposalsSaveDraft.capability())
                    || self.outdated
                    || self.detached()
                    || !s.has_inbox_snapshot()
                    || !s.has_bridges_snapshot()
                    || self.sender_changed(cx)
            })
    }

    pub(in crate::inbox) fn begin_edit(
        &mut self,
        target: EditTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.edit_target(cx) != Some(target) {
            return;
        }
        if let Some(state) = &self.edit {
            if !self.paused(cx) {
                return;
            }
            window.focus(&gpui::Focusable::focus_handle(state.read(cx), cx), cx);
        } else {
            let text = self.recovered().map(|s| s.to_string()).unwrap_or_else(|| {
                preview::raw_text(&self.facts(&TimeZone::UTC, cx)).unwrap_or_default()
            });
            if target.connection.is_some() {
                let Some(base) = self.base() else { return };
                if !self.recovery.reserve(base.clone()) {
                    return;
                }
                self.reservation = Some(base);
            }
            let state = cx.new(|cx| {
                TextareaState::new(window, cx)
                    .auto_grow(1, 20)
                    .default_value(text)
            });
            window.focus(&gpui::Focusable::focus_handle(state.read(cx), cx), cx);
            // Don't let a paste exceed the recovery bound or keep a prefix
            // that could later be mistaken for the intended message.
            let mut last = state.read(cx).text().clone();
            cx.subscribe_in(
                &state,
                window,
                move |this, input, event: &gpui_component::input::InputEvent, w, cx| {
                    if matches!(event, gpui_component::input::InputEvent::Change) {
                        let words = input.read(cx).text().clone();
                        if words.len() <= MAX_PAYLOAD_BYTES {
                            last = words;
                        } else {
                            input.update(cx, |i, cx| i.set_value(last.to_string(), w, cx));
                            this.set_refusal(
                                Some("That change was too long to keep.".to_owned()),
                                cx,
                            );
                        }
                    }
                },
            )
            .detach();
            self.edit = Some(state);
        }
        self.edit_connection = target.connection;
        self.end_visit();
        cx.notify();
    }

    pub fn edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(target) = self.edit_target(cx) {
            self.begin_edit(target, window, cx);
        }
    }

    pub fn keep_draft(&mut self, cx: &mut Context<Self>) -> Option<SaveDraft> {
        self.end_visit();
        let words = self.edit.as_ref()?.read(cx).value();
        let payload = self.edited_payload(cx)?;
        let paused = self.paused(cx);
        cx.notify();
        if self.proposal.action.as_ref()?.payload == payload {
            self.discard();
            return None;
        }
        self.edit = None;
        if paused {
            self.finish_edit(Some(words));
            return None;
        }
        self.saving_words = Some(words);
        self.busy = true;
        Some(SaveDraft {
            id: self.proposal.brief.id.clone(),
            base_revision: self.revision(),
            payload: Some(payload),
        })
    }

    pub(in crate::inbox) fn saved(
        &mut self,
        save: SaveDraft,
        confirmed: bool,
        cx: &mut Context<Self>,
    ) {
        let words = self.saving_words.take();
        self.busy = false;
        cx.notify();
        if !confirmed || self.sender_changed(cx) {
            self.finish_edit(words);
            return;
        }
        self.finish_edit(None);
        if self.detached()
            || self.outdated
            || !(matches!(self.proposal.brief.state, ProposalState::Pending)
                || (matches!(self.proposal.brief.state, ProposalState::Stale { .. })
                    && self.recheck_count() >= MAX_PROPOSAL_RECHECKS))
        {
            return;
        }
        let Some(payload) = save.payload else { return };
        let keep_base =
            self.draft_base.is_none() && (reply(&self.proposal).is_some() || self.has_inline());
        if let Some(detail) = self.proposal.action.as_mut() {
            let base = std::mem::replace(&mut detail.payload, payload.clone());
            if keep_base {
                self.draft_base = Some(base);
            }
        }
        self.draft = Some(Draft {
            base_revision: save.base_revision,
            payload,
            saved_at: Clock::current(cx).into(),
        });
    }

    fn sender_changed(&self, cx: &App) -> bool {
        Store::global(cx).is_some_and(|store| {
            let s = store.read(cx);
            self.edit_connection != s.client().connection()
                || self.edit_connection.is_some() && !self.same_sender(s)
        })
    }
}

#[cfg(test)]
impl Card {
    pub(in crate::inbox) fn fill_seven_other_slots(&self) {
        let mut base = self.base().unwrap();
        for n in 2..=8 {
            base.revision = n;
            assert!(self.recovery.reserve(base.clone()));
        }
    }
}
