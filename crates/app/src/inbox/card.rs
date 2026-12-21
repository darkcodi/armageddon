//! A proposal as the Inbox shows it (DESIGN §Layout, Card; §Behaviour): its title, one line
//! naming the source, the place and whom it acts as, the exact preview, then ⋯, Edit and Approve
//! (or the line saying where it is), and Details.

use std::rc::Rc;

use armageddon_proto::local_api::Bridge;
use armageddon_proto::local_api::Method;
use armageddon_proto::local_api::bridges::HelloFacts;
use armageddon_proto::local_api::playbooks::PlaybookAutonomy;
use armageddon_proto::local_api::proposals::{
    Approve, Author, Defer, Draft, EditAndApprove, PreconditionDisplay, Proposal, ProposalBrief,
    ProposalOrigin, ProposalState, SaveDraft, SubagentCapability, Suggestion, WatchFor, What,
};
use armageddon_proto::{BridgeId, EventKind, PayloadHash};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Window, div, px,
};
use gpui_component::input::{Textarea, TextareaState};
use gpui_component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use jiff::tz::TimeZone;
use jiff::{Timestamp, ToSpan as _};
use serde_json::Value;

use crate::api::store::Store;

use crate::clock::Clock;
use crate::identity;
use crate::inbox::details;
use crate::inbox::inline;
use crate::inbox::look::preview_box;
use crate::inbox::preview::{self, Facts, Hooks, View};
use crate::inbox::state_line;
use crate::inbox::title::{broadcast, channel, channel_label, first_name, reply, title};
use crate::theme::States;
use crate::ui::{
    self, ButtonHeight, ButtonKind, ButtonState, IconSize, StyledExt as _, icon, text,
};

/// A control belongs to one full card, one visit and one version of its row.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Investigation {
    pub(super) card: gpui::EntityId,
    visit: u64,
    version: u64,
}

/// What the card asks the Inbox to send for it.
#[derive(Clone, Debug, PartialEq)]
pub enum Act {
    /// An edit or call ended while a newer detail was waiting.
    ResumeRefresh,
    /// Approve what the card shows: see [`Card::approval`].
    Approve,
    ViewSession(Investigation),
    Walkthrough(Investigation),
    Investigate(Investigation),
    OpenWorkstream(armageddon_proto::local_api::WorkstreamId),
    Defer(Defer),
    Reject,
    Dismiss,
    CancelCountdown,
    /// *Did it post?*: Yes or No.
    AnswerUnknown(bool),
    /// A suggestion's main button.
    Accept,
    /// *Restore* or *Show anyway*: back to pending.
    Restore,
    /// Re-check a stale proposal with an agent.
    Recheck,
}

/// Approving what the card shows (I1): the revision shown as it is, or your text, an edit in
/// the field or a draft kept, on the revision it was made from.
#[derive(Clone, Debug, PartialEq)]
pub enum Approval {
    Approve(Approve),
    EditAndApprove(EditAndApprove),
}

/// Tomorrow at 9:00 in `tz` (`D`).
pub fn tomorrow_nine(now: Timestamp, tz: &TimeZone) -> Timestamp {
    let today = now.to_zoned_datetime(tz.clone()).date();
    nine_on(today.tomorrow().unwrap_or(today), now, tz)
}

/// Next Monday at 9:00 in `tz`, a week on if today is Monday.
pub fn monday_nine(now: Timestamp, tz: &TimeZone) -> Timestamp {
    let today = now.to_zoned_datetime(tz.clone()).date();
    let ahead = 7 - i64::from(today.weekday().to_monday_zero_offset());
    nine_on(today.checked_add(ahead.days()).unwrap_or(today), now, tz)
}

fn nine_on(day: jiff::civil::Date, now: Timestamp, tz: &TimeZone) -> Timestamp {
    tz.to_ambiguous_timestamp(day.at(9, 0, 0, 0))
        .unambiguous()
        .unwrap_or(now)
}

/// A proposal's revision: an action's; a suggestion has one, 0.
pub fn revision_of(brief: &ProposalBrief) -> u32 {
    match &brief.what {
        What::Action(a) => a.revision,
        What::Suggestion(_) => 0,
    }
}

// A withdrawal can arrive by push before the detail (or from a daemon
// that predates the detail field). Never look up its sender by bridge id.
fn detached(proposal: &Proposal) -> bool {
    matches!(proposal.brief.state, ProposalState::Withdrawn { .. })
        || proposal
            .action
            .as_ref()
            .is_some_and(|d| d.bridge_change.is_some())
}

/// The card's size: in the Inbox's content, or small, as the states sheet draws each.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Size {
    /// A review inside the workstream queue, with the destination repeated at approval.
    Workstream,
    Full,
    Compact,
}

#[path = "draft.rs"]
mod draft;
pub(super) use draft::Recovery;

#[path = "menu.rs"]
mod menu;
#[path = "preferences.rs"]
mod preferences;
pub(super) use preferences::PreferenceTarget;

pub(super) const CHANGED: &str = "This proposal changed. Select it again to refresh.";

pub struct Card {
    pub(super) owner: Option<gpui::EntityId>,
    menu_focus: menu::Controls,
    feedback_saved: bool,
    sender: Option<draft::Sender>,
    edit_connection: Option<u64>,
    reservation: Option<draft::Base>,
    saving_words: Option<SharedString>,
    pub(super) recovery: Recovery,
    proposal: Proposal,
    /// Checked once when we install the detail. Editing only changes text.
    inline: inline::Review,
    hello: Option<HelloFacts>,
    /// The bridge's name, for "Slack" and "View in Slack".
    source: String,
    /// Snapshot of known bridge display names for cross-bridge preconditions when no live store is mounted.
    bridge_names: Vec<(BridgeId, String)>,
    size: Size,
    triage: bool,
    view: View,
    details: bool,
    risk: bool,
    menu: bool,
    visit: u64,
    /// Your text as a field, while you edit it.
    edit: Option<Entity<TextareaState>>,
    details_focus: FocusHandle,
    risk_focus: FocusHandle,
    session_focus: FocusHandle,
    session_focused: bool,
    pub(super) scroll: gpui::ScrollHandle,
    more_focus: FocusHandle,
    /// The card's own: Enter on its row gives it the keys.
    focus: FocusHandle,
    /// ⋯ › Defer's choices, open.
    defer_open: bool,
    /// An edit you left without approving, shown in place of the payload.
    draft: Option<Draft>,
    /// A countdown commits the revision, even if this card was showing a draft of it.
    draft_base: Option<Value>,
    /// The row has a newer revision than the one shown: nothing approves until it shows.
    outdated: bool,
    /// A call for this card is on its way.
    busy: bool,
    /// The app's words when the last action was refused, while the card's state is the one
    /// it was sent on.
    refusal: Option<String>,
    /// The state the last action was sent on: a refusal of it is words for that state alone.
    asked: Option<ProposalState>,
}

impl gpui::EventEmitter<Act> for Card {}

/// A draft or a revision edited by you can change the message without changing the
/// proposal's place or person. Those came from the last revision prepared for you.
/// When that history was cut, prefer the actual ref over an unverified label.
fn check_reply_destination(proposal: &mut Proposal, base: Option<&Value>) {
    let Some(payload) = reply(proposal) else {
        return;
    };
    let original = proposal.action.as_ref().and_then(|detail| {
        detail
            .revisions
            .iter()
            .find(|r| r.by != Author::You)
            .map(|r| &r.payload)
    });
    let changed = base.is_some_and(|b| b["in"] != payload["in"])
        || (revision_of(&proposal.brief) > 1 && original.is_none_or(|p| p["in"] != payload["in"]));
    if changed
        || proposal
            .brief
            .place
            .as_ref()
            .is_some_and(|p| p.label.trim().is_empty())
    {
        proposal.brief.place = None;
    }
    if changed {
        proposal.brief.about = None;
    }
}

impl Card {
    pub fn new(proposal: Proposal, bridges: &[Bridge], size: Size, cx: &mut Context<Self>) -> Self {
        let bridge = match &proposal.brief.what {
            What::Action(a) if !detached(&proposal) => bridges.iter().find(|b| b.id == a.bridge),
            _ => None,
        };
        let source = match &proposal.brief.what {
            What::Action(a) => bridge
                .map(identity::bridge_display_name)
                .unwrap_or_else(|| identity::display_name_for(&a.bridge, bridges)),
            What::Suggestion(_) => String::new(),
        };
        let bridge_names = bridges
            .iter()
            .map(|b| (b.id.clone(), identity::bridge_display_name(b)))
            .collect();
        // A draft made on the revision shown is what the card shows, and what Approve sends.
        let mut proposal = proposal;
        let revision = revision_of(&proposal.brief);
        let is_inline = inline::positioned(&proposal);
        let keep_base = reply(&proposal).is_some() || is_inline;
        let mut draft_base = None;
        let draft = proposal.action.as_mut().and_then(|detail| {
            let draft = detail.draft.take()?;
            if (keep_base && matches!(proposal.brief.state, ProposalState::CountingDown { .. }))
                || (is_inline && matches!(proposal.brief.state, ProposalState::Unknown { .. }))
            {
                return None;
            }
            (draft.base_revision == revision).then(|| {
                let base = std::mem::replace(&mut detail.payload, draft.payload.clone());
                if keep_base {
                    draft_base = Some(base);
                }
                draft
            })
        });
        check_reply_destination(&mut proposal, draft_base.as_ref());
        Self {
            inline: inline::check(&proposal, draft_base.as_ref()),
            owner: None,
            menu_focus: menu::Controls::new(cx),
            feedback_saved: false,
            sender: bridge.map(draft::Sender::from),
            edit_connection: None,
            reservation: None,
            saving_words: None,
            recovery: Recovery::default(),
            hello: bridge.and_then(|b| b.hello.clone()),
            source,
            bridge_names,
            proposal,
            draft,
            draft_base,
            defer_open: false,
            outdated: false,
            busy: false,
            refusal: None,
            asked: None,
            size,
            triage: false,
            view: View {
                compact: size == Size::Compact,
                ..View::default()
            },
            details: false,
            risk: false,
            menu: false,
            visit: 0,
            edit: None,
            details_focus: cx.focus_handle(),
            risk_focus: cx.focus_handle(),
            session_focus: cx.focus_handle().tab_stop(true),
            session_focused: false,
            scroll: gpui::ScrollHandle::new(),
            more_focus: cx.focus_handle().tab_stop(true),
            focus: cx.focus_handle().tab_stop(size == Size::Workstream),
        }
    }

    pub fn proposal(&self) -> &Proposal {
        &self.proposal
    }

    #[allow(dead_code)]
    pub(super) fn set_triage(&mut self, on: bool, cx: &mut Context<Self>) {
        self.triage = on;
        cx.notify();
    }

    /// The card it replaces was the same row's: its focus is this card's, so the keys it had
    /// stay with the card.
    pub fn adopt_focus(&mut self, focus: FocusHandle) {
        self.focus = focus;
    }

    /// The revision the card shows.
    pub fn revision(&self) -> u32 {
        revision_of(&self.proposal.brief)
    }

    /// The row's state, from the Inbox's pushes: the card's body stays the revision shown. A
    /// newer revision marks it outdated until the Inbox shows that one. A countdown
    /// already commits the new audience, so hide the old reply while loading it.
    /// A refusal goes once the state moves on. A withdrawn card offers nothing to do: an edit
    /// open on it ends with no draft kept, since it can never be sent, and so does ⋯'s menu.
    pub fn set_state(&mut self, brief: &ProposalBrief, cx: &mut Context<Self>) {
        // The first bridge snapshot can arrive after the selected proposal.
        // Never rebind a card once it has a sender.
        if self.sender.is_none()
            && !self.detached()
            && let What::Action(a) = &self.proposal.brief.what
            && let Some(store) = Store::global(cx)
            && store.read(cx).has_bridges_snapshot()
            && let Some(b) = store.read(cx).bridges().iter().find(|b| b.id == a.bridge)
        {
            self.sender = Some(draft::Sender::from(b));
            self.hello = b.hello.clone();
        }
        if brief.state != self.proposal.brief.state {
            self.feedback_saved = false;
            self.menu = false;
            self.defer_open = false;
            self.refusal = None;
        }
        if matches!(brief.state, ProposalState::Withdrawn { .. }) {
            self.hello = None;
            self.discard();
            self.menu = false;
            self.defer_open = false;
        }
        if (matches!(brief.state, ProposalState::CountingDown { .. })
            && reply(&self.proposal).is_some())
            || (matches!(
                brief.state,
                ProposalState::CountingDown { .. } | ProposalState::Unknown { .. }
            ) && self.has_inline())
        {
            self.discard();
            self.draft = None;
            if revision_of(brief) > self.revision() {
                // The push can beat the read. Show the countdown and its audience now,
                // without pairing them with the previous revision's text.
                self.outdated = true;
                self.draft_base = None;
                self.proposal.action = None;
                self.proposal.brief = brief.clone();
                check_reply_destination(&mut self.proposal, None);
            } else if let Some(base) = self.draft_base.take()
                && let Some(detail) = &mut self.proposal.action
            {
                detail.payload = base;
                self.proposal.brief = brief.clone();
                check_reply_destination(&mut self.proposal, None);
            }
            self.inline = inline::check(&self.proposal, None);
        }
        if !self.matches_inline(brief) {
            self.inline = Err(inline::TARGET);
        }
        self.proposal.brief.state = brief.state.clone();
        self.proposal.brief.needs_you = brief.needs_you;
        if revision_of(brief) != self.revision() {
            self.outdated = true;
        }
        cx.notify();
    }

    #[allow(dead_code)]
    pub(super) fn detail_changed(&mut self, cx: &mut Context<Self>) {
        self.outdated = true;
        self.end_visit();
        cx.notify();
    }

    pub fn outdated(&self) -> bool {
        self.outdated
    }

    fn has_inline(&self) -> bool {
        !matches!(self.inline, Ok(None))
    }

    /// Check the live row too, even when the revision number didn't move.
    pub(super) fn matches_inline(&self, row: &ProposalBrief) -> bool {
        if !self.has_inline()
            && !matches!(&row.what, What::Action(a)
            if a.kind.as_str() == "change.comment" && !a.gist["position"].is_null())
        {
            return true;
        }
        self.proposal.brief.what == row.what
            && row
                .place
                .as_ref()
                .and_then(|p| p.r#ref.as_ref())
                .is_none_or(|target| {
                    self.proposal
                        .action
                        .as_ref()
                        .is_some_and(|d| d.payload["change"] == target.as_str())
                })
    }

    pub(super) fn needs_review(&self) -> bool {
        self.inline.is_err()
    }

    pub fn busy(&self) -> bool {
        self.busy
    }

    /// A call for this card went out (true), or came back.
    pub fn set_busy(&mut self, busy: bool, cx: &mut Context<Self>) {
        self.busy = busy;
        if busy {
            self.feedback_saved = false;
            self.asked = Some(self.proposal.brief.state.clone());
            self.refusal = None;
            self.end_visit();
        } else if self.outdated && !self.editing() {
            cx.emit(Act::ResumeRefresh);
        }
        cx.notify();
    }

    /// The app explains a refusal above the buttons until the next action, or until
    /// the state moves on. A refusal that comes back after the state has moved on isn't shown.
    pub fn set_refusal(&mut self, words: Option<String>, cx: &mut Context<Self>) {
        let moved_on = self
            .asked
            .as_ref()
            .is_some_and(|asked| *asked != self.proposal.brief.state);
        self.refusal = words.filter(|_| !moved_on);
        cx.notify();
    }

    pub fn refusal(&self) -> Option<&str> {
        self.refusal.as_deref()
    }

    /// A Restore can be the first read to observe a permanent change. Keep its
    /// cause on this card, just as a new proposals.get would. A removal still
    /// in progress can fail, so it does not retire these controls.
    pub fn refused(&mut self, error: &crate::api::client::CallError, cx: &mut Context<Self>) {
        use crate::api::client::CallError;
        use armageddon_proto::local_api::wire::BridgeChange;

        if let CallError::Api(e) = error
            && let Some(
                reason @ (BridgeChange::Removed
                | BridgeChange::SenderChanged
                | BridgeChange::UpgradeReview),
            ) = e.bridge_change()
            && self
                .asked
                .as_ref()
                .is_none_or(|state| state == &self.proposal.brief.state)
            && let Some(detail) = self.proposal.action.as_mut()
        {
            self.hello = None;
            detail.bridge_change = Some(reason.clone());
            self.set_refusal(None, cx);
        } else {
            self.set_refusal(Some(super::words::refused(error)), cx);
        }
    }

    pub(super) fn detached(&self) -> bool {
        detached(&self.proposal)
    }

    #[allow(dead_code)]
    pub(super) fn recheck_count(&self) -> u32 {
        0
    }

    pub fn draft(&self) -> Option<&Draft> {
        self.draft.as_ref()
    }

    /// What Approve would send now, or `None` when nothing may be approved: the card isn't
    /// pending, a newer revision is coming, or a call is on its way. It is what the card shows
    /// (I1): the revision shown with its hash; or your text (the field's, else the draft's) as
    /// `edit_and_approve` on the revision it was made from.
    pub fn approval(&self, cx: &App) -> Option<Approval> {
        if self.outdated || self.busy || self.detached() || self.paused(cx) || self.needs_review() {
            return None;
        }
        let stale_manual_edit = matches!(self.proposal.brief.state, ProposalState::Stale { .. })
            && (self.edit.is_some() || self.draft.is_some());
        if !matches!(self.proposal.brief.state, ProposalState::Pending) && !stale_manual_edit {
            return None;
        }
        // A push is approved only as the card shows it whole.
        if super::push::is_push(&self.proposal) && !super::push::whole(&self.proposal) {
            return None;
        }
        let What::Action(brief) = &self.proposal.brief.what else {
            return None;
        };
        let detail = self.proposal.action.as_ref()?;
        let id = self.proposal.brief.id.clone();
        let payload = self.edited_payload(cx)?;
        if self.draft.is_none() && payload == detail.payload {
            let payload_hash = self.proposal.payload_hash()?.ok()?;
            return Some(Approval::Approve(Approve {
                id,
                revision: brief.revision,
                payload_hash,
            }));
        }
        let base_revision = self
            .draft
            .as_ref()
            .map_or(brief.revision, |d| d.base_revision);
        let payload_hash =
            PayloadHash::of(brief.kind.as_str(), &payload, detail.preconditions.as_map()).ok()?;
        Some(Approval::EditAndApprove(EditAndApprove {
            id,
            base_revision,
            payload,
            payload_hash,
        }))
    }

    /// The watch "Until Dana replies" sets: the next reply in the thread of Dana's message.
    fn reply_watch(&self) -> Option<(String, WatchFor)> {
        let What::Action(action) = &self.proposal.brief.what else {
            return None;
        };
        if !action.kind.as_str().starts_with("message.") {
            return None;
        }
        let about = self.proposal.brief.about.as_ref()?;
        let theirs = self
            .proposal
            .action
            .as_ref()?
            .context
            .events
            .iter()
            .rev()
            .find(|e| e.event.actor.as_ref().is_some_and(|a| a.id == about.id))?;
        let kind = EventKind::try_from("message.thread_reply").ok()?;
        Some((
            crate::inbox::title::first_name(about),
            WatchFor {
                subject: theirs.event.subject.clone(),
                kinds: vec![kind],
                by: Some(about.clone()),
            },
        ))
    }

    pub fn toggle_details(&mut self, cx: &mut Context<Self>) {
        self.details = !self.details;
        cx.notify();
    }

    pub fn details_open(&self) -> bool {
        self.details
    }

    pub fn show_details(&mut self, open: bool, cx: &mut Context<Self>) {
        self.details = open;
        cx.notify();
    }

    /// Shows the raw text (⋯ › Show raw), the long message whole, or the sheet's diff excerpt.
    pub fn set_view(&mut self, raw: bool, unfolded: bool, excerpt: bool, cx: &mut Context<Self>) {
        self.view = View {
            raw,
            unfolded,
            excerpt,
            ..self.view
        };
        cx.notify();
    }

    /// ⋯'s menu is open.
    #[allow(dead_code)]
    pub(crate) fn menu_open(&self) -> bool {
        self.menu
    }

    /// What the card's state line says, in `tz`: `None` while its buttons show.
    #[cfg(test)]
    pub fn state_words(&self, tz: &TimeZone, cx: &App) -> Option<String> {
        state_line::line_named(&self.facts(tz, cx), Some(&self.source))
            .map(|l| format!("{}{}", l.bold, l.rest))
    }

    pub(super) fn facts<'a>(&'a self, tz: &'a TimeZone, cx: &App) -> Facts<'a> {
        Facts {
            proposal: &self.proposal,
            hello: self.hello.as_ref(),
            now: Clock::current(cx),
            tz,
        }
    }

    /// Whether Edit is offered: the payload has a text of yours, and it waits for you.
    pub fn editable(&self) -> bool {
        let tz = TimeZone::UTC;
        let f = Facts {
            proposal: &self.proposal,
            hello: self.hello.as_ref(),
            now: jiff::Timestamp::UNIX_EPOCH,
            tz: &tz,
        };
        let stale_manual = matches!(self.proposal.brief.state, ProposalState::Stale { .. });
        (matches!(self.proposal.brief.state, ProposalState::Pending) || stale_manual)
            && !self.detached()
            && f.payload().as_ref().and_then(preview::text_field).is_some()
            && preview::raw_text(&f).is_some()
    }

    #[cfg(test)]
    fn editor_state(&self) -> Option<Entity<TextareaState>> {
        self.edit.clone()
    }

    pub fn editing(&self) -> bool {
        self.edit.is_some()
    }

    /// Cancel: the text as it was, the buttons back.
    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        self.discard();
        if self.outdated && !self.busy {
            cx.emit(Act::ResumeRefresh);
        }
        cx.notify();
    }

    /// What approving now would approve: the payload with your text as the field holds it, and
    /// nothing else changed (I1).
    pub fn edited_payload(&self, cx: &App) -> Option<Value> {
        let detail = self.proposal.action.as_ref()?;
        let What::Action(brief) = &self.proposal.brief.what else {
            return None;
        };
        match &self.edit {
            None => Some(detail.payload.clone()),
            Some(edit) => preview::edited(&brief.kind, &detail.payload, &edit.read(cx).value()),
        }
    }

    /// The edit field (`.edit-field`): at the text's size and place, the ring around it.
    fn editor(&self, state: &Entity<TextareaState>, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let states = States::current(cx);
        let size = if self.size == Size::Compact { 13. } else { 15. };
        v_flex()
            .debug_selector(|| "reply-editor".to_owned())
            .mt(px(2.))
            .mx(px(-10.))
            // `.edit-field`'s 8/10 padding, less the border's 1 px, the textarea's 4 across and
            // the pixel it keeps above and below its lines.
            .px(px(5.))
            .py(px(6.))
            .rounded(px(8.))
            .bg(states.input_background.0)
            .border_1()
            .border_color(theme.ring)
            .shadow(vec![gpui::BoxShadow {
                color: theme.selection,
                offset: gpui::point(px(0.), px(0.)),
                blur_radius: px(0.),
                spread_radius: px(3.),
                inset: false,
            }])
            .typed()
            .text_size(px(size))
            .line_height(px(ui::line_height(size)))
            .child(
                // Its text wraps 10 px short of its right edge (gpui-base's RIGHT_MARGIN), so
                // it reaches that far past the field's padding to wrap where the text did.
                div().mr(px(-10.)).child(
                    Textarea::new(state)
                        .appearance(false)
                        .xsmall()
                        .text_size(px(size))
                        .line_height(px(ui::line_height(size))),
                ),
            )
            .into_any_element()
    }

    pub(super) fn meta(&self, f: &Facts, cx: &App) -> Vec<String> {
        match &self.proposal.brief.what {
            What::Suggestion(_) => {
                vec!["Suggestion".to_owned(), "stays on this machine".to_owned()]
            }
            What::Action(_) if super::push::is_push(&self.proposal) => {
                // The push never goes as the bridge's account: no "as @handle".
                let project = f.detail().and_then(|d| d.payload["project"].as_str());
                let project = project.and_then(|p| armageddon_proto::Ref::try_from(p).ok());
                let mut parts = vec![identity::source_display_name(&self.source)];
                parts.extend(project.map(|r| crate::agents::words::visible(r.key())));
                parts
            }
            What::Action(_) => {
                let _ = cx;
                let mut parts = vec![identity::source_display_name(&self.source)];
                if self.has_inline() {
                    if let Some(target) = f.detail().and_then(|d| d.payload["change"].as_str()) {
                        let label = self
                            .proposal
                            .brief
                            .place
                            .as_ref()
                            .filter(|l| {
                                l.r#ref
                                    .as_ref()
                                    .is_some_and(|r| r.as_str() == target && r.key() == l.label)
                            })
                            .map_or(target, |l| l.label.as_str());
                        parts.push(crate::agents::words::visible(label));
                    }
                } else if let Some(to) = channel(&self.proposal.brief, f.detail()) {
                    // A chart-backed post shows the exact destination alongside
                    // the sender unless it already had to go in the title.
                    if let Some(label) = channel_label(&self.proposal.brief, to) {
                        let chart = f.detail().is_some_and(|d| !d.context.charts.is_empty());
                        parts.push(if chart { to } else { label }.to_owned());
                    }
                } else if let Some(place) = &self.proposal.brief.place {
                    parts.push(place.label.clone());
                } else if let Some(target) = self.reply_target() {
                    parts.push(target.to_owned());
                }
                if broadcast(&self.proposal)
                    && let Some(actor) = &self.proposal.brief.about
                {
                    parts.push(format!("to {}", first_name(actor)));
                }
                if let Some(handle) = f.handle() {
                    parts.push(format!("as @{handle}"));
                }
                parts
            }
        }
    }

    /// A message ref is opaque. Without a reliable place, name the exact target.
    pub(super) fn reply_target(&self) -> Option<&str> {
        if self.proposal.brief.place.is_some() {
            return None;
        }
        reply(&self.proposal)?["in"].as_str()
    }

    /// Whether a button that sends `method` can act now: the daemon live and granting it, and
    /// nothing of this card's on its way. A card with no store (the sheets) draws them ready.
    fn ready(&self, method: Method, cx: &App) -> bool {
        !self.busy && Store::global(cx).is_none_or(|store| store.read(cx).can(method.capability()))
    }

    fn state_of(ready: bool) -> ButtonState {
        if ready {
            ButtonState::Ready
        } else {
            ButtonState::Disabled
        }
    }

    fn acts(&self, cx: &mut Context<Self>, window: &Window) -> AnyElement {
        let main = ButtonHeight::Main;
        let id = self.proposal.brief.id.as_str().to_owned();
        let approve_ready = self.ready(Method::ProposalsApprove, cx) && self.approval(cx).is_some();
        let row = h_flex()
            .w_full()
            .when(self.size != Size::Workstream, |r| r.justify_end())
            .when(self.size == Size::Workstream, |r| {
                r.flex_wrap().flex_row_reverse().justify_start()
            })
            .gap(px(8.))
            .mt(px(if self.size == Size::Compact { 12. } else { 16. }));
        let target = self.edit_target(cx);
        let edit_button = |label: &'static str, cx: &mut Context<Self>| {
            ui::button(
                SharedString::from(format!(
                    "{id}-edit-{}-{}-{}-{}",
                    cx.entity_id(),
                    self.visit,
                    target.map_or(0, |t| t.revision),
                    target.map_or(0, |t| t.version)
                )),
                label,
                ButtonKind::Secondary,
                main,
                Self::state_of(target.is_some()),
                cx,
            )
            .debug_selector({
                let id = id.clone();
                move || format!("{id}-edit")
            })
            .when_some(target, |b, t| {
                b.on_click(cx.listener(move |this, _, w, cx| this.begin_edit(t, w, cx)))
            })
        };
        if self.edit.is_some() {
            let row = row.child(
                ui::button(
                    SharedString::from(format!("{id}-cancel")),
                    "Cancel",
                    ButtonKind::Secondary,
                    main,
                    ButtonState::Ready,
                    cx,
                )
                .debug_selector(|| "cancel-edit".into())
                .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
            );
            if self.paused(cx) {
                return row.child(edit_button("Resume edit", cx)).into_any_element();
            }
            return row
                .child(
                    ui::button(
                        SharedString::from(format!("{id}-approve")),
                        "Approve",
                        ButtonKind::Primary,
                        main,
                        Self::state_of(approve_ready),
                        cx,
                    )
                    .when(approve_ready, |b| {
                        b.on_click(cx.listener(|_, _, _, cx| cx.emit(Act::Approve)))
                    }),
                )
                .into_any_element();
        }
        if let What::Suggestion(s) = &self.proposal.brief.what {
            let take = !self.outdated && self.ready(Method::SuggestionsAccept, cx);
            let accept = match s {
                Suggestion::SubagentLaunch { .. } => "Launch",
                Suggestion::WorkstreamAddFolder { .. } => "Add folder",
                Suggestion::WorkstreamArchive { .. } => "Archive workstream",
                Suggestion::WorkstreamUnlinkEvents { events, .. } => {
                    if events.len() == 1 {
                        "Unlink event"
                    } else {
                        "Unlink events"
                    }
                }
                Suggestion::PlaybookCreate { .. } => "Create playbook",
                Suggestion::PlaybookUpdate { .. } => "Update playbook",
                Suggestion::PromiseAdd { .. } => "Add promise",
                Suggestion::RuleAdd { .. } => "Add rule",
                Suggestion::BridgeSetup { .. } => "Open settings",
            };
            return row
                .child(self.not_now(cx))
                .child(
                    ui::button(
                        SharedString::from(format!("{id}-accept")),
                        accept,
                        ButtonKind::Primary,
                        main,
                        Self::state_of(take),
                        cx,
                    )
                    .debug_selector({
                        let id = id.clone();
                        move || format!("{id}-accept")
                    })
                    .when(take, |b| {
                        b.on_click(cx.listener(|_, _, _, cx| cx.emit(Act::Accept)))
                    }),
                )
                .into_any_element();
        }
        let postpone = (self.size == Size::Workstream)
            .then(|| self.preference_target(cx.entity_id(), cx))
            .flatten();
        row.child(self.more(window, cx))
            .when_some(postpone, |row, target| {
                row.child(
                    ui::button(
                        SharedString::from(format!("{id}-postpone")),
                        "Not now",
                        ButtonKind::PlainForeground,
                        main,
                        ButtonState::Ready,
                        cx,
                    )
                    .debug_selector(|| "ws-not-now".into())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if this.current_preference(target, cx) {
                            this.open_defer(window, cx);
                        }
                    })),
                )
            })
            .when(self.editable(), |s| {
                s.child(edit_button(
                    if self.recovered().is_some() {
                        "Resume edit"
                    } else {
                        "Edit"
                    },
                    cx,
                ))
            })
            .child(
                ui::button(
                    SharedString::from(format!("{id}-approve")),
                    "Approve",
                    ButtonKind::Primary,
                    main,
                    Self::state_of(approve_ready),
                    cx,
                )
                .debug_selector({
                    let id = id.clone();
                    move || format!("{id}-approve")
                })
                .when(approve_ready, |b| {
                    b.on_click(cx.listener(|_, _, _, cx| cx.emit(Act::Approve)))
                }),
            )
            .into_any_element()
    }

    /// Even if we come back to this same cached card, an old press or
    /// reply must no longer be able to open a session.
    pub(super) fn end_visit(&mut self) {
        self.visit += 1;
        self.feedback_saved = false;
        self.menu = false;
        self.defer_open = false;
    }

    #[allow(dead_code)]
    pub(super) fn start_investigation(
        &mut self,
        mut target: Investigation,
        cx: &mut Context<Self>,
    ) -> Investigation {
        self.end_visit();
        target.visit = self.visit;
        self.asked = Some(self.proposal.brief.state.clone());
        self.refusal = None;
        cx.notify();
        target
    }

    #[allow(dead_code)]
    pub(super) fn same_visit(&self, target: Investigation) -> bool {
        self.visit == target.visit
    }

    /// Version of the waiting row behind this full card. A cached card alone
    /// cannot start an agent, even when its revision still looks current.
    pub(crate) fn investigation(&self, card: gpui::EntityId, cx: &App) -> Option<Investigation> {
        if self.size != Size::Workstream {
            return None;
        }
        self.agent_target(card, Method::AgentsMessage, cx)
    }

    pub(super) fn walkthrough(&self, card: gpui::EntityId, cx: &App) -> Option<Investigation> {
        self.investigation(card, cx)
    }

    #[allow(dead_code)]
    pub(super) fn session_link(
        &self,
        _card: gpui::EntityId,
        _cx: &App,
    ) -> Option<(Investigation, ())> {
        None
    }

    fn agent_target(
        &self,
        card: gpui::EntityId,
        method: Method,
        cx: &App,
    ) -> Option<Investigation> {
        let brief = &self.proposal.brief;
        if self.size == Size::Compact
            || self.editing()
            || self.outdated
            || self.busy
            || self.detached()
            || self.proposal.action.is_none()
            || !matches!(brief.what, What::Action(_))
            || !matches!(
                brief.state,
                ProposalState::Pending | ProposalState::Stale { .. }
            )
        {
            return None;
        }
        let store = Store::global(cx)?;
        let store = store.read(cx);
        if store.investigating.is_some()
            || !store.can(method.capability())
            || !store.has_inbox_snapshot()
        {
            return None;
        }
        let inbox = store.inbox()?;
        let row = inbox.rows.iter().find(|r| r.id == brief.id)?;
        (row.needs_you && row.state == brief.state && revision_of(row) == self.revision()).then(
            || Investigation {
                card,
                visit: self.visit,
                version: inbox.version(&brief.id),
            },
        )
    }

    fn details(&self, f: &Facts, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let packet = &self.proposal.action.as_ref()?.packet;
        let theme = cx.theme();
        let states = States::current(cx);
        let (muted, fg, subtle) = (
            theme.muted_foreground,
            theme.foreground,
            states.foreground_subtle.0,
        );
        let hint = if self.details {
            None
        } else {
            details::hint(packet)
        };
        let toggle = cx.listener(|this, _, _, cx| {
            this.details = !this.details;
            cx.notify();
        });
        let row = ui::disclosure_hinted(
            "details",
            "Details",
            hint,
            self.details,
            &self.details_focus,
            window,
            cx,
        )
        .on_click(toggle);
        let mut column = v_flex().w_full().mt(px(32.)).child(div().child(row));
        #[cfg(test)]
        {
            column = column.debug_selector(|| "details".to_owned());
        }
        if !self.details {
            return Some(column.into_any_element());
        }
        let section = |head: &str, body: AnyElement| {
            v_flex()
                .w_full()
                .child(text(12., 500, muted, head.to_owned()).mb(px(8.)))
                .child(body)
        };
        let para = |s: &str| text(13., 400, fg, s.to_owned()).into_any_element();
        let mut det = v_flex().w_full().mt(px(16.)).gap(px(24.));
        det = det.child(section("Why now", para(&packet.why_now)));
        let sent = preview::raw_text(f);
        if let Some(summary) = details::summary(packet, sent.as_deref()) {
            det = det.child(section("Summary", para(summary)));
        }
        if !packet.sources.is_empty() {
            let rows = packet.sources.iter().enumerate().map(|(i, s)| {
                let end = s.note.clone().or_else(|| {
                    s.at.as_ref().map(|t| {
                        t.as_jiff()
                            .to_zoned_datetime(f.tz.clone())
                            .strftime("%H:%M")
                            .to_string()
                    })
                });
                let sha_like = end
                    .as_deref()
                    .is_some_and(|e| e.len() >= 7 && e.chars().all(|c| c.is_ascii_hexdigit()));
                h_flex()
                    .id(SharedString::from(format!("source-{i}")))
                    .w_full()
                    .min_h(px(36.))
                    .px(px(12.))
                    .py(px(8.))
                    .gap(px(12.))
                    .rounded(px(8.))
                    .hover(|st| st.bg(theme.list_hover))
                    .children(
                        s.bridge
                            .as_ref()
                            .map(|b| ui::source_badge(b.as_str(), 20., cx)),
                    )
                    .child(div().flex_1().min_w_0().child(crate::inbox::look::cut(
                        13.,
                        400,
                        fg,
                        s.label.clone(),
                    )))
                    .children(end.map(|e| {
                        div()
                            .flex_none()
                            .text_size(px(12.))
                            .text_color(muted)
                            .tabular()
                            .when(sha_like, |d| d.mono())
                            .child(e)
                    }))
                    .when(s.url.is_some(), |r| {
                        r.child(icon("arrow-up-right", 14, subtle))
                    })
            });
            det = det.child(section(
                "Sources",
                v_flex().mx(px(-12.)).children(rows).into_any_element(),
            ));
        }
        if !packet.checked.is_empty() {
            let claims = packet.checked.iter().enumerate().map(|(i, c)| {
                let (glyph, color, tip) = if c.verified {
                    ("check", states.good.foreground.0, "Checked")
                } else {
                    ("circle-dashed", states.degraded.foreground.0, "Not checked")
                };
                h_flex()
                    .w_full()
                    .items_start()
                    .gap(px(10.))
                    .when(i > 0, |s| s.mt(px(8.)))
                    .child(
                        div()
                            .id(SharedString::from(format!("claim-{i}")))
                            .mt(px(2.))
                            .child(icon(glyph, 16, color))
                            .tooltip(move |window, cx| {
                                gpui_component::tooltip::Tooltip::new(tip).build(window, cx)
                            }),
                    )
                    .child(text(13., 400, fg, c.text.clone()).flex_1().min_w_0())
            });
            det = det.child(section(
                "Checked",
                v_flex().w_full().children(claims).into_any_element(),
            ));
        }
        if packet.risk.is_some() || !packet.alternatives.is_empty() {
            let mut risk = v_flex().w_full().child(
                ui::disclosure_hinted(
                    "risk",
                    "Risk and alternatives",
                    None,
                    self.risk,
                    &self.risk_focus,
                    window,
                    cx,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.risk = !this.risk;
                    cx.notify();
                })),
            );
            if self.risk {
                if let Some(r) = &packet.risk {
                    risk = risk.child(div().mt(px(8.)).child(para(r)));
                }
                for alt in &packet.alternatives {
                    risk = risk.child(div().mt(px(8.)).child(para(alt)));
                }
            }
            det = det.child(risk);
        }
        let who = details::origin(packet, f.now, f.tz);
        det = det.child(
            h_flex()
                .gap(px(6.))
                .text_size(px(12.))
                .line_height(px(16.))
                .text_color(muted)
                .child(who),
        );
        column = column.child(det);
        Some(column.into_any_element())
    }

    fn preconditions_block(&self, tz: &TimeZone, cx: &App) -> Option<AnyElement> {
        let What::Action(action) = &self.proposal.brief.what else {
            return None;
        };
        let detail = self.proposal.action.as_ref()?;
        if detail.precondition_displays.is_empty() {
            return None;
        }
        let bridges: &[Bridge] = Store::global(cx).map_or(&[], |s| s.read(cx).bridges());
        let muted = cx.theme().muted_foreground;
        let rows = detail
            .precondition_displays
            .iter()
            .enumerate()
            .map(|(i, display)| {
                let words = format_precondition_display_with_fallback(
                    display,
                    &action.bridge,
                    bridges,
                    &self.bridge_names,
                    tz,
                );
                #[cfg(test)]
                let label = words.clone();
                let row = div()
                    .debug_selector(move || format!("card-precondition-{i}"))
                    .child(text(12., 400, muted, words));
                #[cfg(test)]
                let row = div().debug_selector(move || label).child(row);
                row
            });
        Some(
            v_flex()
                .debug_selector(|| "card-preconditions".into())
                .w_full()
                .mt(px(10.))
                .gap(px(2.))
                .children(rows)
                .into_any_element(),
        )
    }
}

fn format_scalar_value(raw: &str, tz: &TimeZone) -> Option<String> {
    let cleaned = crate::agents::words::visible(raw.trim());
    if cleaned.is_empty() {
        return None;
    }
    if cleaned.len() == 40 && cleaned.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Some(crate::inbox::push::short(&cleaned));
    }
    if let Ok(ts) = cleaned.parse::<Timestamp>() {
        return Some(
            ts.to_zoned_datetime(tz.clone())
                .strftime("%H:%M")
                .to_string(),
        );
    }
    if cleaned.chars().count() > 60 {
        let short: String = cleaned.chars().take(59).collect();
        return Some(format!("{short}…"));
    }
    Some(cleaned)
}

fn format_precondition_value(value: &Value, tz: &TimeZone) -> Option<String> {
    match value {
        Value::String(s) => format_scalar_value(s, tz),
        Value::Number(n) => Some(n.to_string()),
        Value::Object(map) => {
            let mut parts = Vec::new();
            for v in map.values() {
                if parts.len() == 2 {
                    break;
                }
                match v {
                    Value::String(s) => {
                        if let Some(formatted) = format_scalar_value(s, tz) {
                            parts.push(formatted);
                        }
                    }
                    Value::Number(n) => parts.push(n.to_string()),
                    _ => {}
                }
            }
            (!parts.is_empty()).then(|| parts.join(" · "))
        }
        Value::Null | Value::Bool(_) | Value::Array(_) => None,
    }
}

/// Format a [`PreconditionDisplay`] for display above a card's action buttons.
/// Prefixes the evaluating bridge's display name when it differs from the action's bridge.
#[cfg(test)]
pub(crate) fn format_precondition_display(
    display: &PreconditionDisplay,
    action_bridge: &BridgeId,
    bridges: &[Bridge],
    tz: &TimeZone,
) -> String {
    format_precondition_display_with_fallback(display, action_bridge, bridges, &[], tz)
}

fn format_precondition_display_with_fallback(
    display: &PreconditionDisplay,
    action_bridge: &BridgeId,
    bridges: &[Bridge],
    fallback_names: &[(BridgeId, String)],
    tz: &TimeZone,
) -> String {
    let about = crate::agents::words::visible(display.about.trim());
    let about = about.trim_end_matches('.');
    let about = if about.is_empty() {
        let raw = display.name.as_str();
        raw.split_once('.')
            .map_or(raw, |(_, rest)| rest)
            .replace(['_', '.'], " ")
    } else {
        about.to_owned()
    };
    let prefix = if display.bridge != *action_bridge {
        let bridge_name = if bridges.iter().any(|b| b.id == display.bridge) {
            identity::display_name_for(&display.bridge, bridges)
        } else {
            fallback_names
                .iter()
                .find(|(id, _)| *id == display.bridge)
                .map(|(_, name)| name.clone())
                .unwrap_or_else(|| identity::display_name_for(&display.bridge, bridges))
        };
        format!("{bridge_name}: ")
    } else {
        String::new()
    };
    match format_precondition_value(&display.value, tz) {
        Some(val) if !about.contains(&val) => format!("Posts only if: {prefix}{about} ({val})"),
        _ => format!("Posts only if: {prefix}{about}"),
    }
}

impl gpui::Focusable for Card {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Card {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The provenance is the last line in Details, often below the fold.
        let focused = self.details && self.session_focus.is_focused(window);
        if focused && !self.session_focused {
            self.scroll.scroll_to_bottom();
        }
        self.session_focused = focused;
        let tz = TimeZone::system();
        let theme = cx.theme().clone();
        let states = States::current(cx);
        let subtle = states.foreground_subtle.0;
        let compact = self.size == Size::Compact;
        let card_title = title(&self.proposal, self.hello.as_ref());
        let show_audience =
            !compact && (broadcast(&self.proposal) || self.reply_target().is_some());
        let pin_header = self.size != Size::Workstream && show_audience;
        let hooks = Hooks {
            editor: self.edit.as_ref().map(|e| self.editor(e, cx)),
            unfold: Some(Rc::new({
                let card = cx.entity().downgrade();
                move |_: &mut Window, cx: &mut App| {
                    card.update(cx, |this, cx| {
                        this.view.unfolded = true;
                        cx.notify();
                    })
                    .ok();
                }
            })),
        };
        let f = self.facts(&tz, cx);
        let meta = self.meta(&f, cx);
        let shown = if let What::Suggestion(s) = &self.proposal.brief.what {
            suggestion(&self.proposal, s, compact, f.now, &tz, cx)
        } else if self.proposal.action.is_none() {
            div().into_any_element()
        } else {
            let evidence = if compact {
                Vec::new()
            } else {
                preview::evidence(&f, cx)
            };
            // Coverage qualifications at the end of a checked report are part of
            // the outgoing text. Keep them in the keyboard review before approval.
            let mut view = self.view;
            if !evidence.is_empty() && channel(&self.proposal.brief, f.detail()).is_some() {
                view.unfolded = true;
            }
            v_flex()
                .w_full()
                .child(preview::with_review(&f, view, hooks, &self.inline, cx))
                .children(evidence)
                .into_any_element()
        };
        let line = state_line::line_named(&f, Some(&self.source));
        let id = self.proposal.brief.id.as_str().to_owned();
        let transient = matches!(
            self.proposal.brief.state,
            ProposalState::CountingDown { .. } | ProposalState::Sending { .. }
        );
        // Editing replaces the card's acts, Details with them (`inbox-edit`).
        let details = if compact || transient || self.edit.is_some() {
            None
        } else {
            self.details(&f, window, cx)
        };
        // The small card's meta is one line of text (`.mini-m`); the full card's, a row of its
        // parts 6 apart with quieter dots between.
        let joined_meta = meta.join(" · ");
        let pill = attribution_pill(&self.proposal.brief);
        let meta_line = h_flex()
            .gap(px(6.))
            .flex_wrap()
            .items_center()
            .children(meta.into_iter().enumerate().flat_map(|(i, m)| {
                let sep = (i > 0).then(|| div().text_color(subtle).child("·").into_any_element());
                sep.into_iter()
                    .chain(std::iter::once(div().child(m).into_any_element()))
            }))
            .when_some(pill.clone(), |row, label| {
                row.child(neutral_pill(label, cx))
            });
        let preconditions = if compact {
            None
        } else {
            self.preconditions_block(&tz, cx)
        };
        let acts = match &line {
            Some(_) if self.edit.is_some() => self.acts(cx, window),
            Some(l) => {
                // A stale card offers only ⋯'s Defer, Reject and Dismiss.
                let more = matches!(self.proposal.brief.state, ProposalState::Stale { .. })
                    .then(|| self.more(window, cx));
                let card = cx.entity().downgrade();
                let state = &self.proposal.brief.state;
                let receipt = match state {
                    ProposalState::Sent {
                        receipt: Some(receipt),
                        ..
                    } => receipt
                        .url
                        .as_ref()
                        .and_then(|u| u.web())
                        .map(str::to_owned),
                    _ => None,
                };
                let on: state_line::OnButton =
                    Rc::new(move |label: &str, window: &mut Window, cx: &mut App| {
                        if label == "Edit" {
                            card.update(cx, |this, cx| this.edit(window, cx)).ok();
                            return;
                        }
                        let act = match label {
                            "Cancel" => Act::CancelCountdown,
                            "No" => Act::AnswerUnknown(false),
                            "Yes" => Act::AnswerUnknown(true),
                            "Dismiss" => Act::Dismiss,
                            "Restore" | "Show anyway" => Act::Restore,
                            l if l.starts_with("Re-check") => Act::Recheck,
                            _ => {
                                // View in source: the bridge's own link to what was sent.
                                if let Some(url) = &receipt {
                                    cx.open_url(url);
                                }
                                return;
                            }
                        };
                        card.update(cx, |_, cx| cx.emit(act)).ok();
                    });
                let method = match state {
                    ProposalState::CountingDown { .. } => Some(Method::ProposalsCancelCountdown),
                    ProposalState::Unknown { .. } => Some(Method::ProposalsAnswerUnknown),
                    ProposalState::NotSent { .. } => Some(Method::ProposalsDismiss),
                    ProposalState::Stale { .. } => Some(Method::ProposalsDismiss),
                    ProposalState::Deferred { .. }
                    | ProposalState::Hidden { .. }
                    | ProposalState::Rejected { .. }
                    | ProposalState::Dismissed { .. } => Some(Method::ProposalsRestore),
                    _ => None,
                };
                // View in source needs no method.
                let ready = match method {
                    Some(method) => self.ready(method, cx),
                    None => matches!(state, ProposalState::Sent { .. }),
                };
                let buttons = state_line::Buttons { ready, on };
                state_line::draw(l, &id, compact, more, Some(buttons), cx)
            }
            None => self.acts(cx, window),
        };
        let failed = States::current(cx).failed.foreground.0;
        let starting =
            Store::global(cx).is_some_and(|s| s.read(cx).investigating == Some(cx.entity_id()));
        let unsaved =
            self.paused(cx) || !self.editing() && !self.busy && self.recovered().is_some();
        let full = self.editable() && self.full();
        let refusal = if self.outdated {
            let message = if unsaved {
                "This proposal changed. Your unsaved edit can’t be applied."
            } else {
                CHANGED
            };
            Some((message.to_owned(), failed))
        } else if full {
            Some((
                "8 edits are waiting. Save or cancel one to edit another.".to_owned(),
                failed,
            ))
        } else if unsaved {
            Some((
                "Unsaved edit. Kept only until this window closes.".to_owned(),
                failed,
            ))
        } else if self.feedback_saved {
            Some(("Feedback saved".to_owned(), theme.muted_foreground))
        } else if starting {
            Some(("Investigating…".to_owned(), theme.muted_foreground))
        } else {
            self.refusal.clone().map(|words| (words, failed))
        };
        let refusal = refusal.map(|(words, color)| {
            h_flex()
                .when(self.outdated, |r| {
                    r.debug_selector(|| "detail-changed".into())
                })
                .when(self.feedback_saved, |r| {
                    r.debug_selector(|| "feedback-saved".into())
                })
                .when(full, |r| r.debug_selector(|| "recovery-full".into()))
                .when(unsaved, |r| r.debug_selector(|| "unsaved-edit".into()))
                .w_full()
                .justify_end()
                .mt(px(12.))
                .child(text(13., 400, color, words))
        });
        let column = if compact {
            v_flex()
                .w_full()
                .child(text(15., 600, theme.foreground, card_title))
                .child(
                    h_flex()
                        .gap(px(6.))
                        .flex_wrap()
                        .items_center()
                        .mb(px(12.))
                        .child(text(12., 400, theme.muted_foreground, joined_meta))
                        .when_some(pill.clone(), |row, label| {
                            row.child(neutral_pill(label, cx))
                        }),
                )
                .child(shown)
                .child(acts)
                .children(refusal)
        } else if self.size == Size::Workstream {
            let at = crate::clock::when(self.proposal.brief.created_at.into(), f.now, &tz);
            let mut by = pill.unwrap_or_default();
            if !by.is_empty() {
                by.push_str(" · ");
            }
            by.push_str(&at);
            v_flex()
                .w_full()
                .min_w_0()
                .gap(px(12.))
                .child(
                    h_flex()
                        .w_full()
                        .gap(px(10.))
                        .items_start()
                        .child(
                            text(16., 600, theme.foreground, card_title)
                                .flex_1()
                                .min_w_0(),
                        )
                        .child(
                            text(12., 400, theme.muted_foreground, by).max_w(gpui::relative(0.4)),
                        ),
                )
                .child(
                    h_flex()
                        .w_full()
                        .gap(px(8.))
                        .items_start()
                        .when_some(
                            match &self.proposal.brief.what {
                                What::Action(a) => Some(a),
                                _ => None,
                            },
                            |d, a| d.child(ui::source_badge(a.bridge.as_str(), 22., cx)),
                        )
                        .child(
                            text(13., 400, theme.muted_foreground, joined_meta.clone())
                                .flex_1()
                                .min_w_0()
                                .line_height(px(22.)),
                        ),
                )
                .child(shown)
                .children(preconditions)
                .children(details)
                .when(show_audience, |v| {
                    v.child(
                        text(13., 500, theme.foreground, joined_meta)
                            .debug_selector(|| "reply-destination".into()),
                    )
                })
                .child(acts)
                .children(refusal)
        } else {
            #[cfg(test)]
            let label = card_title.clone();
            // Classification is live and can change without a revision.
            // The detail (or a cached draft) can predate that change.
            let exception = Store::global(cx).is_some_and(|s| {
                s.read(cx).inbox().is_some_and(|i| {
                    i.summary.focus.is_some()
                        && i.rows
                            .iter()
                            .any(|r| r.id == self.proposal.brief.id && r.breaks_through.is_some())
                })
            });
            let heading = text(22., 600, theme.foreground, card_title)
                .mb(px(4.))
                .flex_none();
            #[cfg(test)]
            let heading = heading.debug_selector(move || label);
            let column = v_flex()
                .w_full()
                .max_w(px(680.))
                .when_some(
                    self.proposal
                        .brief
                        .workstream
                        .as_ref()
                        .filter(|_| self.triage),
                    |v, ws| {
                        v.child(
                            super::look::cut(
                                12.,
                                500,
                                theme.muted_foreground,
                                crate::agents::words::visible(&ws.title),
                            )
                            .mb(px(4.)),
                        )
                    },
                )
                .when(exception, |v| {
                    v.child(
                        h_flex()
                            .debug_selector(|| "focus-exception".into())
                            .gap(px(6.))
                            .mb(px(8.))
                            .child(crate::ui::icon(
                                "bell-ring",
                                14,
                                States::current(cx).needs_you.foreground.0,
                            ))
                            .child(text(
                                12.,
                                400,
                                theme.muted_foreground,
                                "Broke through focus",
                            )),
                    )
                })
                .child(heading);
            let content = |column: gpui::Div| {
                column
                    .child(
                        div()
                            .mt(px(if pin_header { 16. } else { 24. }))
                            .w_full()
                            .child(shown),
                    )
                    .children(preconditions)
                    .child(acts)
                    .children(refusal)
                    .children(details)
            };
            // The audience must still be visible at the end of a long thread, where
            // Approve sits. Let long identifiers wrap together with their separators.
            if pin_header {
                column
                    .h_full()
                    .child(
                        h_flex()
                            .w_full()
                            .gap(px(8.))
                            .flex_wrap()
                            .items_center()
                            .flex_none()
                            .mb(px(8.))
                            .child(
                                text(13., 400, theme.muted_foreground, joined_meta)
                                    .debug_selector(|| "reply-destination".to_owned())
                                    .min_w_0(),
                            )
                            .when_some(pill, |row, label| row.child(neutral_pill(label, cx))),
                    )
                    .child(
                        div()
                            .id("reply-scroll")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .child(content(v_flex().w_full().pb(px(48.)))),
                    )
            } else {
                content(
                    column.child(
                        meta_line
                            .text_size(px(13.))
                            .line_height(px(20.))
                            .text_color(theme.muted_foreground),
                    ),
                )
            }
        };
        let mut context = gpui::KeyContext::default();
        context.add(crate::keys::INBOX_CARD);
        if self.triage {
            context.add("triage");
        }
        if self.edit.is_some() {
            context.add("editing");
        }
        if compact {
            column.track_focus(&self.focus).into_any_element()
        } else if self.size == Size::Workstream {
            column
                .key_context(context)
                .track_focus(&self.focus)
                .on_action(cx.listener(|this, _: &crate::keys::ToggleDetails, _, cx| {
                    this.toggle_details(cx);
                }))
                .on_action(cx.listener(|this, _: &crate::keys::EditCard, w, cx| {
                    this.edit(w, cx);
                }))
                .on_action(
                    cx.listener(|this, _: &crate::keys::CancelCountdown, _, cx| {
                        if matches!(
                            this.proposal.brief.state,
                            ProposalState::CountingDown { .. }
                        ) && this.ready(Method::ProposalsCancelCountdown, cx)
                        {
                            cx.emit(Act::CancelCountdown);
                        }
                    }),
                )
                .on_action(cx.listener(|this, _: &crate::keys::Dismiss, w, cx| {
                    if this.menu {
                        this.dismiss_menu(w, cx);
                    } else if this.editing() {
                        this.cancel(cx);
                        this.focus.focus(w, cx);
                    } else {
                        cx.propagate();
                    }
                }))
                .into_any_element()
        } else {
            h_flex()
                .key_context(context)
                .track_focus(&self.focus)
                .w_full()
                .justify_center()
                .px(px(40.))
                .pt(px(28.))
                .when(pin_header, |s| s.h_full())
                .when(!pin_header, |s| s.pb(px(48.)))
                .child(column)
                .into_any_element()
        }
    }
}

/// Playbook / origin attribution pill for a proposal brief.
///
/// Neutral graphite tone only (amber is reserved for items needing you).
pub(crate) fn attribution_pill(brief: &ProposalBrief) -> Option<String> {
    if let Some(pb) = &brief.playbook {
        Some(format!(
            "via \"{}\"",
            crate::agents::words::visible(&pb.name)
        ))
    } else {
        match brief.origin {
            ProposalOrigin::Proactive => Some("Proactive".to_owned()),
            ProposalOrigin::UserChat => Some("From chat".to_owned()),
            ProposalOrigin::Playbook | ProposalOrigin::System => None,
        }
    }
}

pub(crate) fn capability_label(capability: SubagentCapability) -> &'static str {
    match capability {
        SubagentCapability::ReadOnly => "Read-only",
        SubagentCapability::WriteFolders => "Write folders",
    }
}

pub(crate) fn autonomy_label(autonomy: PlaybookAutonomy) -> &'static str {
    match autonomy {
        PlaybookAutonomy::ProposeOnly => "Propose only",
        PlaybookAutonomy::AutonomousReadSubagents => "Auto read",
        PlaybookAutonomy::AutonomousWriteSubagents => "Auto write",
    }
}

fn neutral_pill(label: String, cx: &App) -> AnyElement {
    let theme = cx.theme();
    div()
        .px(px(7.))
        .py(px(1.))
        .rounded(px(999.))
        .bg(theme.secondary)
        .border_1()
        .border_color(theme.border)
        .child(text(11., 500, theme.muted_foreground, label))
        .into_any_element()
}

/// A suggestion: what accepting it starts, on this machine.
fn suggestion(
    proposal: &Proposal,
    s: &Suggestion,
    compact: bool,
    now: jiff::Timestamp,
    tz: &TimeZone,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let states = States::current(cx);
    let muted = theme.muted_foreground;
    let vis = crate::agents::words::visible;
    let kv = |k: &str, v: AnyElement| {
        h_flex()
            .w_full()
            .items_start()
            .gap(px(24.))
            .child(
                text(13., 400, muted, k.to_owned())
                    .w(px(crate::inbox::look::width_of("Folder", 13., cx)
                        .max(crate::inbox::look::width_of("Reason", 13., cx))
                        .max(crate::inbox::look::width_of("Links", 13., cx))
                        .max(crate::inbox::look::width_of("State", 13., cx))
                        .ceil()))
                    .flex_none(),
            )
            .child(div().flex_1().min_w_0().child(v))
    };
    let excerpt_box = |content: String| {
        div()
            .w_full()
            .px(px(12.))
            .py(px(10.))
            .rounded(px(8.))
            .bg(states.code_background.0)
            .border_1()
            .border_color(states.border_subtle.0)
            .child(text(13., 400, theme.foreground, vis(&content)).whitespace_normal())
    };
    let body = match s {
        Suggestion::SubagentLaunch {
            title: name,
            task,
            capability,
            model,
            why,
        } => v_flex()
            .w_full()
            .gap(px(10.))
            .child(
                h_flex()
                    .gap(px(8.))
                    .flex_wrap()
                    .items_center()
                    .child(text(15., 500, theme.foreground, vis(name)))
                    .child(neutral_pill(capability_label(*capability).to_owned(), cx))
                    .when_some(model.as_ref(), |row, m| {
                        row.child(neutral_pill(crate::agents::words::model(m.as_str()), cx))
                    }),
            )
            .child(excerpt_box(task.clone()))
            .child(kv(
                "Why",
                text(13., 400, muted, vis(why))
                    .whitespace_normal()
                    .into_any_element(),
            ))
            .into_any_element(),
        Suggestion::WorkstreamAddFolder { path, reason } => v_flex()
            .w_full()
            .gap(px(8.))
            .child(kv(
                "Folder",
                div()
                    .px(px(8.))
                    .py(px(3.))
                    .rounded(px(6.))
                    .bg(states.code_background.0)
                    .child(text(12., 400, theme.foreground, vis(path)).mono())
                    .into_any_element(),
            ))
            .child(kv(
                "Reason",
                text(13., 400, theme.foreground, vis(reason))
                    .whitespace_normal()
                    .into_any_element(),
            ))
            .into_any_element(),
        Suggestion::WorkstreamArchive { reason } => v_flex()
            .w_full()
            .gap(px(8.))
            .when_some(proposal.brief.workstream.as_ref(), |v, ws| {
                v.child(kv(
                    "Workstream",
                    text(13., 500, theme.foreground, vis(&ws.title))
                        .whitespace_normal()
                        .into_any_element(),
                ))
            })
            .child(kv(
                "Reason",
                text(13., 400, theme.foreground, vis(reason))
                    .whitespace_normal()
                    .into_any_element(),
            ))
            .into_any_element(),
        Suggestion::WorkstreamUnlinkEvents { events, reason } => {
            let mut list = v_flex()
                .w_full()
                .rounded(px(8.))
                .border_1()
                .border_color(states.border_subtle.0)
                .bg(states.code_background.0)
                .overflow_hidden();
            for (idx, ev) in events.iter().enumerate() {
                let summary = ev
                    .label
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(ev.event_id.as_str());
                let ts = ev
                    .occurred_at
                    .map(|at| crate::clock::when(at.into(), now, tz));
                list = list.child(
                    h_flex()
                        .w_full()
                        .px(px(10.))
                        .py(px(7.))
                        .gap(px(8.))
                        .items_start()
                        .when(idx > 0, |r| {
                            r.border_t_1().border_color(states.border_subtle.0)
                        })
                        .child(ui::source_badge(ev.bridge.as_str(), 18., cx))
                        .child(
                            text(13., 400, theme.foreground, vis(summary))
                                .flex_1()
                                .min_w_0()
                                .whitespace_normal(),
                        )
                        .when_some(ts, |r, ts| {
                            r.child(text(12., 400, muted, ts).tabular().flex_none())
                        }),
                );
            }
            v_flex()
                .w_full()
                .gap(px(8.))
                .when_some(proposal.brief.workstream.as_ref(), |v, ws| {
                    v.child(kv(
                        "Workstream",
                        text(13., 500, theme.foreground, vis(&ws.title))
                            .whitespace_normal()
                            .into_any_element(),
                    ))
                })
                .child(kv(
                    if events.len() == 1 { "Event" } else { "Events" },
                    list.into_any_element(),
                ))
                .child(kv(
                    "Reason",
                    text(13., 400, theme.foreground, vis(reason))
                        .whitespace_normal()
                        .into_any_element(),
                ))
                .into_any_element()
        }
        Suggestion::PlaybookCreate {
            name,
            prompt,
            autonomy,
            model,
            reason,
            ..
        }
        | Suggestion::PlaybookUpdate {
            name,
            prompt,
            autonomy,
            model,
            reason,
            ..
        } => v_flex()
            .w_full()
            .gap(px(10.))
            .child(
                h_flex()
                    .gap(px(8.))
                    .flex_wrap()
                    .items_center()
                    .child(text(15., 500, theme.foreground, vis(name)))
                    .child(neutral_pill(autonomy_label(*autonomy).to_owned(), cx))
                    .when_some(model.as_ref(), |row, m| {
                        row.child(neutral_pill(crate::agents::words::model(m.as_str()), cx))
                    }),
            )
            .child(excerpt_box(prompt.clone()))
            .child(kv(
                "Reason",
                text(13., 400, muted, vis(reason))
                    .whitespace_normal()
                    .into_any_element(),
            ))
            .into_any_element(),
        Suggestion::PromiseAdd {
            to,
            text: promise,
            due,
        } => v_flex()
            .w_full()
            .gap(px(8.))
            .child(text(14., 500, theme.foreground, vis(promise)).whitespace_normal())
            .when_some(to.as_ref(), |v, actor| {
                let who = actor.display_name.as_deref().unwrap_or(&actor.name);
                v.child(kv(
                    "To",
                    text(13., 400, theme.foreground, vis(who)).into_any_element(),
                ))
            })
            .when_some(*due, |v, date| {
                v.child(kv(
                    "Due",
                    text(13., 400, theme.foreground, date.to_string()).into_any_element(),
                ))
            })
            .into_any_element(),
        Suggestion::RuleAdd {
            name, dismissed, ..
        } => v_flex()
            .w_full()
            .gap(px(8.))
            .child(kv(
                "Rule",
                text(13., 400, theme.foreground, vis(name)).into_any_element(),
            ))
            .child(kv(
                "Dismissed",
                text(13., 400, theme.foreground, dismissed.to_string()).into_any_element(),
            ))
            .into_any_element(),
        Suggestion::BridgeSetup { bridge } => text(
            13.,
            400,
            theme.foreground,
            format!(
                "{} needs its settings",
                identity::source_display_name(bridge.as_str())
            ),
        )
        .into_any_element(),
    };
    preview_box(compact, cx).child(body).into_any_element()
}

#[cfg(test)]
pub(super) mod tests {
    use std::path::Path;

    use gpui::{TestAppContext, VisualTestContext, point};

    use crate::inbox::flow::{self, probe};
    use gpui_component::Root;

    use super::*;

    /// The Nth proposal of `cards.json` as the Inbox's card, in a window, at the fixture's now.
    fn opened(cx: &mut TestAppContext, n: usize) -> (Entity<Card>, &mut VisualTestContext) {
        opened_with(cx, n, |_| {})
    }

    /// The same, the proposal changed as JSON first.
    pub(in crate::inbox) fn opened_with(
        cx: &mut TestAppContext,
        n: usize,
        change: impl FnOnce(&mut Value),
    ) -> (Entity<Card>, &mut VisualTestContext) {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/app");
        let fixture = crate::fixture::load(&dir.join("cards.json")).unwrap();
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::init(cx).unwrap();
            cx.set_global(Clock::Fixed(fixture.now));
        });
        let mut v = serde_json::to_value(&fixture.api.proposals[n]).unwrap();
        change(&mut v);
        let proposal: Proposal = serde_json::from_value(v).unwrap();
        let bridges = fixture.api.bridges.clone();
        let mut card = None;
        let (_, cx) = cx.add_window_view(|window, cx| {
            let c = cx.new(|cx| Card::new(proposal, &bridges, Size::Full, cx));
            card = Some(c.clone());
            Root::new(c, window, cx)
        });
        cx.run_until_parked();
        (card.unwrap(), cx)
    }

    #[gpui::test]
    fn a_withdrawn_card_never_names_the_current_sender(cx: &mut TestAppContext) {
        let (card, cx) = opened(cx, 0);
        card.update(cx, |c, cx| {
            let mut row = c.proposal().brief.clone();
            assert!(c.facts(&TimeZone::UTC, cx).me().is_some());
            row.state = ProposalState::Withdrawn {
                at: row.created_at,
                bridge_change: Some(armageddon_proto::local_api::wire::BridgeChange::SenderChanged),
            };
            c.set_state(&row, cx);
            assert!(c.facts(&TimeZone::UTC, cx).me().is_none());
        });
    }

    #[gpui::test]
    fn a_historical_card_cannot_borrow_an_account_or_be_approved(cx: &mut TestAppContext) {
        let (card, cx) = opened_with(cx, 0, |v| {
            v["action"]["bridge_change"] = Value::String("upgrade_review".into());
        });
        card.read_with(cx, |c, cx| {
            assert!(c.facts(&TimeZone::UTC, cx).me().is_none());
            assert!(c.approval(cx).is_none());
            assert!(!c.editable());
        });
    }

    #[gpui::test]
    fn workstream_review_keys_operate_on_the_focused_card(cx: &mut TestAppContext) {
        let (card, cx) = opened(cx, 0);
        card.update_in(cx, |card, w, cx| {
            crate::keys::bind(cx);
            card.size = Size::Workstream;
            card.focus.focus(w, cx);
            cx.notify();
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("space");
        assert!(card.read_with(cx, |card, _| card.details_open()));
        cx.simulate_keystrokes("space e");
        assert!(card.read_with(cx, |card, _| !card.details_open() && card.editing()));
    }

    #[gpui::test]
    fn details_open_shut_and_say_what_wasnt_checked(cx: &mut TestAppContext) {
        let (card, cx) = opened(cx, 0);
        card.read_with(cx, |card, _| {
            assert!(!card.details_open());
            let packet = &card.proposal().action.as_ref().unwrap().packet;
            assert_eq!(
                details::hint(packet).as_deref(),
                Some("1 claim not checked")
            );
        });
    }

    #[gpui::test]
    fn approving_while_editing_approves_the_text_alone(cx: &mut TestAppContext) {
        let (card, cx) = opened(cx, 0);
        let before = card
            .read_with(cx, |card, cx| card.edited_payload(cx))
            .unwrap();
        card.update_in(cx, |card, window, cx| card.edit(window, cx));
        assert!(card.read_with(cx, |card, _| card.editing()));
        let field = card.read_with(cx, |card, _| card.editor_state()).unwrap();
        field.update_in(cx, |field, window, cx| {
            field.set_value("Merged by Wednesday.", window, cx)
        });
        let after = card
            .read_with(cx, |card, cx| card.edited_payload(cx))
            .unwrap();
        let mut want = before.clone();
        want["text"] = Value::String("Merged by Wednesday.".into());
        assert_eq!(after, want);
        // Cancel: what it approves is as prepared again.
        card.update(cx, |card, cx| card.cancel(cx));
        assert_eq!(
            card.read_with(cx, |card, cx| card.edited_payload(cx))
                .unwrap(),
            before
        );
    }

    #[gpui::test]
    fn an_mr_approval_has_no_edit(cx: &mut TestAppContext) {
        let (card, cx) = opened(cx, 8);
        card.update_in(cx, |card, window, cx| card.edit(window, cx));
        assert!(card.read_with(cx, |card, _| !card.editable() && !card.editing()));
    }

    /// Draws the window again, and gives what its text drew.
    fn redrawn(cx: &mut VisualTestContext) -> Vec<probe::Drawn> {
        probe::take();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        probe::take()
    }

    /// The title names the wider audience even when the row says otherwise and the preview
    /// is replaced by the raw message or the editor.
    #[gpui::test]
    fn broadcast_is_visible_in_the_preview_raw_and_editor(cx: &mut TestAppContext) {
        let (card, cx) = opened_with(cx, 0, |v| {
            v["action"]["payload"]["broadcast"] = Value::Bool(true);
        });
        let check = |card: &Card, cx: &App| {
            assert_eq!(card.edited_payload(cx).unwrap()["broadcast"], true);
            assert!(card.approval(cx).is_some());
            assert_eq!(title(&card.proposal, None), "Reply in thread and channel");
            let meta = card.meta(&card.facts(&TimeZone::UTC, cx), cx);
            assert_eq!(meta, ["Slack", "#team-payments", "to Dana", "as @zzz"]);
        };
        card.read_with(cx, check);
        card.update(cx, |c, cx| c.set_view(true, false, false, cx));
        redrawn(cx);
        assert!(cx.debug_bounds("raw").is_some());
        card.read_with(cx, check);
        card.update_in(cx, |c, w, cx| c.edit(w, cx));
        card.read_with(cx, check);
    }

    #[gpui::test]
    fn editing_from_raw_shows_the_editor_until_cancel(cx: &mut TestAppContext) {
        let (card, cx) = opened(cx, 0);
        card.update(cx, |c, cx| c.set_view(true, false, false, cx));
        card.update_in(cx, |c, w, cx| c.edit(w, cx));
        redrawn(cx);
        assert!(cx.debug_bounds("raw").is_none());
        assert!(cx.debug_bounds("reply-editor").is_some());
        card.update(cx, |c, cx| c.cancel(cx));
        redrawn(cx);
        assert!(cx.debug_bounds("raw").is_some());
    }

    #[gpui::test]
    fn incident_names_the_exact_channel_beside_the_sender(cx: &mut TestAppContext) {
        let (card, cx) = opened(cx, 1);
        card.read_with(cx, |c, cx| {
            assert_eq!(title(c.proposal(), None), "Post in #checkout-oncall");
            assert_eq!(
                c.meta(&c.facts(&TimeZone::UTC, cx), cx),
                ["Slack", "slack:channel:C0456", "as @zzz"]
            );
        });
    }

    #[gpui::test]
    fn a_plain_reply_names_the_person_and_thread_place(cx: &mut TestAppContext) {
        let (card, cx) = opened(cx, 0);
        card.read_with(cx, |c, cx| {
            assert_eq!(title(c.proposal(), None), "Reply to Dana");
            assert_eq!(
                c.meta(&c.facts(&TimeZone::UTC, cx), cx),
                ["Slack", "#team-payments", "as @zzz"]
            );
        });
    }

    #[gpui::test]
    fn a_plain_dm_keeps_its_own_place(cx: &mut TestAppContext) {
        let (card, cx) = opened_with(cx, 1, |v| {
            v["brief"]["place"] = serde_json::json!({"label":"@dana","ref":"slack:channel:D0DANA"});
            v["action"]["context"] = serde_json::json!({});
            v["action"]["payload"] =
                serde_json::json!({"to":"slack:channel:D0DANA","text":"Hello"});
        });
        card.read_with(cx, |c, cx| {
            assert_eq!(title(c.proposal(), None), "Post in @dana");
            assert_eq!(
                c.meta(&c.facts(&TimeZone::UTC, cx), cx),
                ["Slack", "@dana", "as @zzz"]
            );
        });
    }

    #[gpui::test]
    fn incident_draft_never_borrows_another_channels_label(cx: &mut TestAppContext) {
        let (card, cx) = opened_with(cx, 1, |v| {
            v["action"]["draft"] = serde_json::json!({
                "base_revision":1,"saved_at":"2026-12-15T11:22:00Z",
                "payload":{"to":"slack:channel:G755","text":"different channel"}
            });
        });
        card.read_with(cx, |c, cx| {
            assert_eq!(title(c.proposal(), None), "Post in slack:channel:G755");
            assert!(
                !c.meta(&c.facts(&TimeZone::UTC, cx), cx)
                    .join(" ")
                    .contains("checkout-oncall")
            );
        });
    }

    #[gpui::test]
    fn a_retargeted_broadcast_draft_names_only_its_own_target(cx: &mut TestAppContext) {
        let target = format!("slack:msg:{}", "W".repeat(502));
        let (card, cx) = opened_with(cx, 0, |v| {
            v["action"]["draft"] = serde_json::json!({
                "base_revision": 1, "saved_at": "2026-12-15T11:20:00Z",
                "payload": {"in":target, "broadcast":true, "text":"new text"}
            });
        });
        card.read_with(cx, |c, cx| {
            let zone = TimeZone::UTC;
            let f = c.facts(&zone, cx);
            assert_eq!(c.meta(&f, cx), ["Slack", &target, "as @zzz"]);
            assert!(c.reply_watch().is_none());
            assert_eq!(c.edited_payload(cx).unwrap()["in"], target);
            let Some(Approval::EditAndApprove(sent)) = c.approval(cx) else {
                panic!("draft")
            };
            assert_eq!(
                sent.payload,
                serde_json::json!({"in":target,"broadcast":true,"text":"new text"})
            );
            assert_eq!(
                sent.payload_hash,
                PayloadHash::of(
                    "message.reply",
                    &sent.payload,
                    f.detail().unwrap().preconditions.as_map()
                )
                .unwrap()
            );
        });
        let drawn = redrawn(cx);
        assert!(!drawn.iter().any(|d| d.text.starts_with("Releaseis")));
        let bounds = cx.debug_bounds("reply-destination").unwrap();
        let preview = cx.debug_bounds("preview").unwrap();
        assert!(bounds.size.height > px(20.) && bounds.right() <= preview.right());
    }

    #[gpui::test]
    fn a_retargeted_broadcast_keeps_its_target_after_approval(cx: &mut TestAppContext) {
        let (card, cx) = opened_with(cx, 0, |v| {
            v["brief"]["what"]["revision"] = Value::from(2);
            v["action"]["payload"] = serde_json::json!({"in":"slack:msg:another", "text":"Sent there", "broadcast":true});
            let mut revision = v["action"]["revisions"][0].clone();
            revision["payload"] = v["action"]["payload"].clone();
            revision["revision"] = Value::from(2);
            revision["by"] = serde_json::json!({"by":"you"});
            v["action"]["revisions"]
                .as_array_mut()
                .unwrap()
                .insert(0, revision);
        });
        card.read_with(cx, |c, cx| {
            assert_eq!(
                c.meta(&c.facts(&TimeZone::UTC, cx), cx),
                ["Slack", "slack:msg:another", "as @zzz"]
            );
        });
    }

    #[gpui::test]
    fn a_stale_broadcast_draft_cannot_change_the_current_audience(cx: &mut TestAppContext) {
        let (card, cx) = opened_with(cx, 0, |v| {
            v["brief"]["what"]["revision"] = Value::from(2);
            v["action"]["draft"] = serde_json::json!({
                "base_revision":1,"saved_at":"2026-12-15T11:20:00Z",
                "payload":{"in":"slack:msg:another","text":"Old","broadcast":true}
            });
        });
        card.read_with(cx, |c, cx| {
            assert_eq!(title(c.proposal(), None), "Reply to Dana");
            assert!(matches!(c.approval(cx), Some(Approval::Approve(_))));
        });
    }

    #[gpui::test]
    fn a_broadcast_without_a_place_uses_the_exact_message_ref(cx: &mut TestAppContext) {
        let (card, cx) = opened_with(cx, 0, |v| {
            v["brief"]["place"] = Value::Null;
            v["action"]["payload"]["broadcast"] = Value::Bool(true);
        });
        card.read_with(cx, |c, cx| {
            assert!(
                c.meta(&c.facts(&TimeZone::UTC, cx), cx)
                    .contains(&"slack:msg:C0123:1734259200.000100".to_owned())
            );
        });
    }

    /// A word wider than the line breaks inside itself, within the preview: every character
    /// you approve is drawn (I1), in your text, in the thread's messages and in Show raw.
    #[gpui::test]
    fn a_word_wider_than_the_line_stays_inside_the_preview(cx: &mut TestAppContext) {
        let word = format!(
            "https://grafana.acme.dev/d/5xx?var-host={}",
            "x".repeat(260)
        );
        assert_eq!(word.len(), 300);
        let text = format!("Yes, the 5xx by host are here: {word} and the fix is in pay/api!123.");
        let (card, cx) = opened_with(cx, 0, |v| {
            v["action"]["payload"]["text"] = Value::String(text.clone());
            v["action"]["context"]["events"][0]["event"]["text"] =
                Value::String(format!("See {word}"));
        });
        let drawn = redrawn(cx);
        let preview = cx.debug_bounds("preview").expect("a preview");
        assert!(preview.size.width < px(700.), "{preview:?}");
        let yours = drawn.iter().find(|d| d.text.starts_with("Yes,")).unwrap();
        assert_eq!(yours.text, text.replace(' ', ""), "every character drawn");
        assert!(yours.rows >= 4, "{yours:?}");
        let theirs = drawn.iter().find(|d| d.text.starts_with("See")).unwrap();
        assert_eq!(theirs.text, format!("See{word}"));
        for d in &drawn {
            assert!(d.right <= preview.right(), "{d:?} past {preview:?}");
            assert!(
                d.bounds.right() <= preview.right(),
                "{d:?} past {preview:?}"
            );
        }
        card.update(cx, |card, cx| card.set_view(true, false, false, cx));
        redrawn(cx);
        let preview = cx.debug_bounds("preview").expect("a preview");
        let raw = cx.debug_bounds("raw").expect("the raw text");
        assert!(raw.right() <= preview.right(), "{raw:?} past {preview:?}");
        assert!(raw.size.height >= px(80.), "wrapped: {raw:?}");
    }

    /// A long message folds at the lines it draws at the card's width, and says how many.
    #[gpui::test]
    fn a_message_folds_at_the_lines_it_draws(cx: &mut TestAppContext) {
        // One paragraph of 511 characters: no line break, many lines drawn.
        let para = format!("{}x", "word ".repeat(102));
        assert_eq!(para.len(), 511);
        let (card, cx) = opened_with(cx, 10, |v| {
            v["action"]["payload"]["text"] = Value::String(para.clone());
        });
        let drawn = redrawn(cx);
        let yours = drawn.iter().find(|d| d.text.starts_with("word")).unwrap();
        assert!(yours.rows > flow::FOLD_LINES, "{yours:?}");
        assert_eq!(yours.link, Some(flow::fold_words(yours.rows)));
        // Show all: the whole message, no fold.
        let at = point(yours.bounds.left() + px(8.), yours.bounds.bottom() - px(8.));
        cx.simulate_click(at, gpui::Modifiers::none());
        assert!(card.read_with(cx, |card, _| card.view.unfolded));
        let drawn = redrawn(cx);
        let whole = drawn.iter().find(|d| d.text.starts_with("word")).unwrap();
        assert_eq!((whole.link.as_deref(), whole.rows), (None, yours.rows));
    }

    #[gpui::test]
    fn three_lines_that_wrap_fold_at_what_they_draw(cx: &mut TestAppContext) {
        let line = "word ".repeat(60);
        let three = [line.trim_end(); 3].join("\n");
        let (_, cx) = opened_with(cx, 10, |v| {
            v["action"]["payload"]["text"] = Value::String(three);
        });
        let drawn = redrawn(cx);
        let yours = drawn.iter().find(|d| d.text.starts_with("word")).unwrap();
        assert!(yours.rows > flow::FOLD_LINES, "{yours:?}");
        assert_eq!(yours.link, Some(flow::fold_words(yours.rows)));
    }

    #[gpui::test]
    fn a_short_message_doesnt_fold(cx: &mut TestAppContext) {
        let (_, cx) = opened_with(cx, 10, |v| {
            v["action"]["payload"]["text"] = Value::String("Short.\nTwo.\nThree.".into());
        });
        let drawn = redrawn(cx);
        let yours = drawn.iter().find(|d| d.text.starts_with("Short")).unwrap();
        assert_eq!((yours.rows, yours.link.as_deref()), (3, None));
    }

    /// Editing replaces the card's acts, Details with them (`inbox-edit`); Cancel brings it back.
    #[gpui::test]
    fn details_go_while_editing(cx: &mut TestAppContext) {
        let (card, cx) = opened(cx, 0);
        redrawn(cx);
        assert!(cx.debug_bounds("details").is_some());
        card.update_in(cx, |card, window, cx| card.edit(window, cx));
        redrawn(cx);
        assert!(cx.debug_bounds("details").is_none());
        card.update(cx, |card, cx| card.cancel(cx));
        redrawn(cx);
        assert!(cx.debug_bounds("details").is_some());
    }

    /// ⋯ › Show raw on a card with no text shows its payload.
    #[gpui::test]
    fn show_raw_on_an_approval_shows_its_payload(cx: &mut TestAppContext) {
        let (card, cx) = opened(cx, 8);
        redrawn(cx);
        assert!(cx.debug_bounds("raw").is_none());
        card.update(cx, |card, cx| card.set_view(true, false, false, cx));
        redrawn(cx);
        assert!(cx.debug_bounds("raw").is_some());
    }

    fn sample_linear_bridge() -> Bridge {
        serde_json::from_value(serde_json::json!({
            "id": "linear-work",
            "name": "linear-work",
            "mode": { "mode": "url", "base_url": "http://127.0.0.1:9999" },
            "enabled": true,
            "registered_at": "2026-12-15T09:00:00Z",
            "status": { "state": "ok", "since": "2026-12-15T09:00:00Z" },
            "coverage": { "fresh": 0, "stale": 0, "broken": 0, "archived": 0 },
            "hello": {
                "at": "2026-12-15T09:00:00Z",
                "protocol": "1.0",
                "name": "linear-bridge",
                "version": "1.0.0",
                "display_name": "Linear",
                "icon": "layers",
                "system": "linear",
                "scopes": [],
                "event_kinds": [],
                "action_kinds": [],
                "request_kinds": [],
                "has_settings": false
            }
        }))
        .unwrap()
    }

    #[test]
    fn format_precondition_display_same_and_cross_bridge() {
        let action_bridge: BridgeId = serde_json::from_value(serde_json::json!("chat")).unwrap();
        let linear_bridge = sample_linear_bridge();

        let same_sha: PreconditionDisplay = serde_json::from_value(serde_json::json!({
            "bridge": "chat",
            "name": "head_sha",
            "about": "Branch head unchanged",
            "value": "a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2"
        }))
        .unwrap();
        assert_eq!(
            format_precondition_display(
                &same_sha,
                &action_bridge,
                std::slice::from_ref(&linear_bridge),
                &TimeZone::UTC
            ),
            "Posts only if: Branch head unchanged (a1b2c3d)"
        );

        let same_time: PreconditionDisplay = serde_json::from_value(serde_json::json!({
            "bridge": "chat",
            "name": "not_replied_since",
            "about": "No new reply in thread",
            "value": "2026-12-15T10:04:00Z"
        }))
        .unwrap();
        assert_eq!(
            format_precondition_display(
                &same_time,
                &action_bridge,
                std::slice::from_ref(&linear_bridge),
                &TimeZone::UTC
            ),
            "Posts only if: No new reply in thread (10:04)"
        );

        let cross: PreconditionDisplay = serde_json::from_value(serde_json::json!({
            "bridge": "linear-work",
            "name": "issue_status",
            "about": "Issue is still open",
            "value": "In Progress"
        }))
        .unwrap();
        assert_eq!(
            format_precondition_display(&cross, &action_bridge, &[linear_bridge], &TimeZone::UTC),
            "Posts only if: Linear: Issue is still open (In Progress)"
        );
    }

    #[gpui::test]
    fn card_renders_precondition_displays(cx: &mut TestAppContext) {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/app");
        let fixture = crate::fixture::load(&dir.join("cards.json")).unwrap();
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::init(cx).unwrap();
            cx.set_global(Clock::Fixed(fixture.now));
        });
        let mut v = serde_json::to_value(&fixture.api.proposals[0]).unwrap();
        v["action"]["precondition_displays"] = serde_json::json!([
            {
                "bridge": "slack",
                "name": "no_reply",
                "about": "No new reply in thread",
                "value": "2026-12-15T10:04:00Z",
                "is_default": true
            },
            {
                "bridge": "linear-work",
                "name": "issue_status",
                "about": "Issue is still open",
                "value": "In Progress"
            }
        ]);
        let proposal: Proposal = serde_json::from_value(v).unwrap();
        let mut bridges = fixture.api.bridges.clone();
        bridges.push(sample_linear_bridge());
        let mut card = None;
        let (_, cx) = cx.add_window_view(|window, cx| {
            let c = cx.new(|cx| Card::new(proposal, &bridges, Size::Full, cx));
            card = Some(c.clone());
            Root::new(c, window, cx)
        });
        redrawn(cx);
        assert!(cx.debug_bounds("card-preconditions").is_some());
        assert!(cx.debug_bounds("card-precondition-0").is_some());
        assert!(cx.debug_bounds("card-precondition-1").is_some());
        assert!(
            cx.debug_bounds("Posts only if: Linear: Issue is still open (In Progress)")
                .is_some(),
            "cross-bridge precondition should show evaluating bridge display name"
        );

        // Switching away from Pending keeps card valid without panicking.
        let card = card.unwrap();
        card.update(cx, |c, cx| {
            let mut row = c.proposal().brief.clone();
            row.state = ProposalState::Dismissed { at: row.created_at };
            c.set_state(&row, cx);
        });
        redrawn(cx);
    }
}
