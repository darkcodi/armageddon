//! The Inbox (DESIGN §Layout, Inbox list; frames `inbox`, `inbox-quiet`, `inbox-empty-degraded`,
//! `inbox-loading`): the list of what waits for you, grouped by workstream with suggestions
//! last, and the selected row's card beside it. Or, with nothing in it, what that means: all
//! quiet, sources behind, the Inbox unreadable, or not known yet.

use crate::api::inbox::Period;
use std::collections::HashMap;
use std::time::Duration;

use armageddon_proto::local_api::proposals::{
    AcceptSuggestion, AnswerUnknown, CancelCountdown as CancelCountdownCall, DeferProposal,
    DismissProposal, MAX_PROPOSAL_RECHECKS, Recheck, RejectProposal, RestoreProposal, SaveDraft,
};
use futures::FutureExt as _;
use futures::future::{LocalBoxFuture, Shared};

use armageddon_proto::local_api::bridges::HelloFacts;
use armageddon_proto::local_api::proposals::{
    Proposal, ProposalBrief, ProposalState, Suggestion, What,
};
use armageddon_proto::local_api::triage::NeedsYouEvent;
use armageddon_proto::local_api::{
    AskId, Bridge, Capability, ProposalId, SessionId, Topic, WorkstreamId, agents::asks::AskRow,
};
use armageddon_proto::{BridgeId, EventId};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div, px, relative,
};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};
use jiff::tz::TimeZone;

use crate::agents::{ask::AskBar, words as agent_words};
use crate::api::client::CallError;
use crate::api::inbox::InboxState;
use crate::api::store::{Pill, Store};
use crate::clock::Clock;
use crate::inbox::card::{Act, Approval, Card, Size as CardSize, revision_of};
use crate::inbox::look::{cut, preview_box};
use crate::inbox::state_line;
use crate::inbox::title::{broadcast, reply, title};
use crate::inbox::triage_audit::{AuditEvent, EventTriageInspector};
use crate::inbox::words;
use crate::keys::{
    self, CancelCountdown, Dismiss, EditCard, NextCard, OpenBridges, OpenCard, PreviousCard,
    ToggleDetails,
};
use crate::shell::BAR_HEIGHT;
use crate::theme::States;
use crate::ui::{self, ButtonHeight, ButtonKind, ButtonState, icon, text};

#[path = "asks.rs"]
mod asks;
#[path = "filters.rs"]
mod filters;
#[path = "group.rs"]
mod group;
pub(crate) use group::conflict_state as state_words;
#[path = "investigate.rs"]
mod investigate;
#[path = "triage.rs"]
mod triage;
pub(crate) use investigate::{OpenSession, Walkthrough};

/// The list's width beside the card; narrower in the narrow layout.
pub const LIST_WIDTH: f32 = 360.;
pub const NARROW_LIST_WIDTH: f32 = 320.;
/// How often a countdown row redraws while it shows.
pub const TICK: Duration = Duration::from_secs(1);
/// How often a quiet Inbox redraws, so its "checked …" ages between the daemon's pushes.
pub const AGE: Duration = Duration::from_secs(30);

/// What the Inbox's content shows.
#[derive(Debug, Clone, PartialEq)]
pub enum Shows {
    /// Before the first snapshot: the skeleton.
    Loading,
    /// Nothing known, and the daemon isn't answering.
    Offline,
    /// The app's explanation of a refused subscription.
    Unreadable(String),
    /// Nothing waits, and every source is fresh.
    Quiet,
    /// Nothing waits, but sources are behind: something may be missing.
    Behind,
    /// The rows.
    List,
}

/// What the Inbox shows, from what the store knows. A refusal is never read as an empty Inbox,
/// an empty Inbox with a source behind is never quiet, and while the daemon isn't answering an
/// empty one is Offline, never "nothing to do": the rows already shown stay.
pub fn shows(store: &Store) -> Shows {
    let offline = matches!(store.pill(), Some(Pill::Offline { .. }));
    if !offline && let Some(refused) = store.inbox_refused() {
        let message = match refused.code {
            armageddon_proto::local_api::ApiErrorCode::Forbidden => {
                "You don’t have permission to read the Inbox"
            }
            armageddon_proto::local_api::ApiErrorCode::Internal => "The Inbox couldn't be read",
            _ => crate::api::words::code(&refused.code),
        };
        return Shows::Unreadable(message.into());
    }
    match store.inbox() {
        Some(inbox)
            if !inbox.rows.is_empty()
                || !inbox.asks.is_empty()
                || !inbox.events.is_empty()
                || inbox.more > 0
                || inbox.asks_more > 0
                || inbox.events_more > 0
                || inbox.summary.focus.as_ref().is_some_and(|f| f.held > 0) =>
        {
            Shows::List
        }
        _ if offline => Shows::Offline,
        Some(inbox) if !inbox.summary.behind.is_empty() => Shows::Behind,
        Some(_) => Shows::Quiet,
        None if store.client().offline() || store.updated().is_some() => Shows::Offline,
        None => Shows::Loading,
    }
}

/// Stable across insertions and distinct even when a session asks twice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowId {
    Proposal(ProposalId),
    Ask(SessionId, AskId),
    Event(BridgeId, EventId),
}

impl RowId {
    fn ask<'a>(&self, inbox: &'a InboxState) -> Option<&'a AskRow> {
        let Self::Ask(session, id) = self else {
            return None;
        };
        inbox
            .asks
            .iter()
            .find(|a| &a.id == id && &a.session == session)
    }

    fn event<'a>(&self, inbox: &'a InboxState) -> Option<&'a NeedsYouEvent> {
        let Self::Event(bridge, id) = self else {
            return None;
        };
        inbox.find_event(bridge, id)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Entry {
    Group(String),
    Workstream(armageddon_proto::local_api::WorkstreamId, String, usize),
    Row(RowId),
    More(u32),
    Held(u32, jiff::Timestamp),
}

struct RowLine {
    title: gpui::Div,
    right: AnyElement,
    line: String,
    cancel: Option<AnyElement>,
}

pub(crate) fn through(row: &ProposalBrief) -> bool {
    row.breaks_through.is_some()
        || matches!(
            row.state,
            ProposalState::CountingDown { .. } | ProposalState::Sending { .. }
        )
}

pub fn entries(inbox: &InboxState) -> Vec<Entry> {
    let empty = HashMap::new();
    visible_entries(inbox, false, None, &empty)
}

#[cfg(test)]
pub fn entries_with_workstreams(
    inbox: &InboxState,
    workstreams: &HashMap<WorkstreamId, String>,
) -> Vec<Entry> {
    visible_entries(inbox, false, None, workstreams)
}

/// Stable newest first. Ties keep wire order, with proposals before asks before events.
/// The first visible member sets each workstream's place and title.
fn visible_entries(
    inbox: &InboxState,
    reveal: bool,
    keep: Option<&RowId>,
    workstreams: &HashMap<WorkstreamId, String>,
) -> Vec<Entry> {
    let focus = inbox.summary.focus.as_ref().filter(|_| !reveal);
    let mut loose = Vec::new();
    let mut groups: Vec<(&WorkstreamId, &str, Vec<Entry>)> = Vec::new();
    let mut suggestions = Vec::new();
    let mut rows = Vec::new();
    let mut known_ws: HashMap<&WorkstreamId, &str> = workstreams
        .iter()
        .map(|(id, title)| (id, title.as_str()))
        .collect();
    for row in &inbox.rows {
        if let Some(ws) = row.workstream.as_ref() {
            known_ws.entry(&ws.id).or_insert(ws.title.as_str());
        }
        if focus.is_some()
            && !through(row)
            && !matches!(keep, Some(RowId::Proposal(id)) if *id == row.id)
        {
            continue;
        }
        let entry = Entry::Row(RowId::Proposal(row.id.clone()));
        if matches!(row.what, What::Suggestion(_)) {
            suggestions.push(entry);
        } else {
            rows.push((
                row.created_at,
                row.workstream.as_ref().map(|w| (&w.id, w.title.as_str())),
                entry,
            ));
        }
    }
    for ask in &inbox.asks {
        if let Some(ws) = ask.workstream.as_ref() {
            known_ws.entry(&ws.id).or_insert(ws.title.as_str());
        }
        let key = RowId::Ask(ask.session.clone(), ask.id.clone());
        if focus.is_none() || keep == Some(&key) {
            rows.push((
                ask.asked_at,
                ask.workstream.as_ref().map(|w| (&w.id, w.title.as_str())),
                Entry::Row(key),
            ));
        }
    }
    for event in &inbox.events {
        let key = RowId::Event(event.bridge.clone(), event.event_id.clone());
        if focus.is_none() || keep == Some(&key) {
            let ws = event
                .workstream
                .as_ref()
                .and_then(|id| known_ws.get(id).map(|title| (id, *title)));
            rows.push((event.triaged_at, ws, Entry::Row(key)));
        }
    }
    // With just one exception there is nothing to group (frame focus).
    let lone = focus.is_some() && rows.len() + suggestions.len() == 1;
    rows.sort_by_key(|r| std::cmp::Reverse(r.0));
    for (_, ws, entry) in rows {
        if let Some((ws_id, ws_title)) = ws
            && !lone
        {
            match groups.iter_mut().find(|(id, _, _)| *id == ws_id) {
                Some((_, _, rows)) => rows.push(entry),
                None => groups.push((ws_id, ws_title, vec![entry])),
            }
        } else {
            loose.push(entry);
        }
    }
    let mut out = loose;
    for (id, title, rows) in groups {
        out.push(Entry::Workstream(
            id.clone(),
            agent_words::visible(title),
            rows.len(),
        ));
        out.extend(rows);
    }
    if !suggestions.is_empty() {
        out.push(Entry::Group("Suggestions".to_owned()));
        out.extend(suggestions);
    }
    if let Some(focus) = focus {
        let held = focus.held.saturating_sub(u32::from(keep.is_some()));
        if held > 0 {
            out.push(Entry::Held(held, focus.until.as_jiff()));
        }
    } else {
        let more = inbox
            .more
            .saturating_add(inbox.asks_more)
            .saturating_add(inbox.events_more);
        if more > 0 {
            out.push(Entry::More(more));
        }
    }
    out
}

/// The short title before we have the full card, from the current revision's gist.
pub(crate) fn row_title(brief: &ProposalBrief, bridges: &[Bridge]) -> String {
    let hello = match &brief.what {
        What::Action(a) => bridges
            .iter()
            .find(|b| b.id == a.bridge)
            .and_then(|b| b.hello.as_ref()),
        What::Suggestion(_) => None,
    };
    let proposal = Proposal {
        brief: brief.clone(),
        action: None,
    };
    short_title(&proposal, hello)
}

fn short_title(proposal: &Proposal, hello: Option<&HelloFacts>) -> String {
    if broadcast(proposal) {
        "Thread + channel".to_owned()
    } else {
        title(proposal, hello)
    }
}

/// An action’s answer contains the updated row.
type Answer = LocalBoxFuture<'static, Result<ProposalBrief, CallError>>;

fn brief<F>(call: F) -> Answer
where
    F: std::future::Future<Output = Result<ProposalBrief, CallError>> + 'static,
{
    call.boxed_local()
}

/// Whether a card's state still takes Defer, Reject and Dismiss: waiting for you, or stale.
pub(super) fn open_to_triage(state: &ProposalState) -> bool {
    matches!(state, ProposalState::Pending | ProposalState::Stale { .. })
}

/// Only a push for this proposal or a fresh snapshot changes the version.
/// The revision alone would miss a second push at the same revision.
#[derive(Clone, PartialEq)]
struct Detail {
    id: ProposalId,
    revision: u32,
    version: u64,
}

impl Detail {
    fn current(id: &ProposalId, cx: &App) -> Option<Self> {
        let store = Store::global(cx)?;
        let inbox = store.read(cx).inbox()?;
        Some(Self {
            id: id.clone(),
            revision: revision_of(inbox.find(id)?),
            version: inbox.version(id),
        })
    }
}

pub struct InboxView {
    groups: group::Groups,
    filters: filters::Filters,
    restoring: std::collections::HashSet<ProposalId>,
    triage: bool,
    arrows: [FocusHandle; 2],
    /// The list's: J, K and Enter go to it.
    focus: FocusHandle,
    selected: Option<RowId>,
    ask: Option<Entity<AskBar>>,
    ask_focus: FocusHandle,
    event_card: Option<(BridgeId, EventId, Entity<EventTriageInspector>)>,
    workstream_titles: HashMap<WorkstreamId, String>,
    focus_list: bool,
    revealed: Option<Period>,
    retained: Option<RowId>,
    retention: Option<Subscription>,
    /// Where the selection is among the rows: J and K go on from there once its row has gone.
    at: usize,
    card: Option<(ProposalId, Entity<Card>)>,
    _card_acts: Option<Subscription>,
    fetching: Option<(ProposalId, Task<()>)>,
    /// `proposals.get`'s answers by id and revision: a card's body. Its state is the row's.
    cache: HashMap<(ProposalId, u32), Proposal>,
    /// The read outstanding or already tried without a matching detail.
    /// Only the current selection needs a slot.
    attempt: Option<Detail>,
    recovery: super::card::Recovery,
    /// Each id's last `save_draft`, numbered, and whether the daemon kept it. A read of that id
    /// waits for it: the daemon answers a connection's calls in any order.
    saving: HashMap<ProposalId, (u64, Shared<Task<bool>>)>,
    saves: u64,
    /// The daemon's words when the selected card couldn't be read.
    failed: Option<(ProposalId, String)>,
    /// Whether the Inbox is the window's place: its countdowns tick only then.
    shown: bool,
    ticking: bool,
    ticker: Option<Task<()>>,
    /// The sidebar is out of the layout: the bar's title starts past the toggle.
    after_toggle: bool,
    /// The quiet Inbox's redraw, while it shows.
    aging: bool,
    ager: Option<Task<()>>,
    scroll: ScrollHandle,
    _store: Option<Subscription>,
}

pub(crate) struct OpenWorkstream(
    pub armageddon_proto::local_api::WorkstreamId,
    pub gpui::EntityId,
);
pub(crate) struct CreateWorkstreamRequest;
impl gpui::EventEmitter<OpenWorkstream> for InboxView {}
impl gpui::EventEmitter<CreateWorkstreamRequest> for InboxView {}
impl gpui::EventEmitter<OpenSession> for InboxView {}

impl InboxView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let observed = Store::global(cx).map(|store| {
            cx.observe(&store, |this, _, cx| {
                this.follow(cx);
                cx.notify();
            })
        });
        // Closing the window keeps an edit left unapproved, as moving away does.
        cx.on_release(|this: &mut Self, cx| {
            if let Some((_, card)) = &this.card {
                keep_draft_on_close(card, cx);
            }
        })
        .detach();
        let mut view = Self {
            groups: Default::default(),
            filters: filters::Filters::new(cx),
            restoring: Default::default(),
            triage: false,
            arrows: [cx.focus_handle(), cx.focus_handle()],
            focus: cx.focus_handle(),
            selected: None,
            ask: None,
            ask_focus: cx.focus_handle(),
            event_card: None,
            workstream_titles: HashMap::new(),
            focus_list: false,
            revealed: None,
            retained: None,
            retention: None,
            at: 0,
            card: None,
            _card_acts: None,
            fetching: None,
            cache: HashMap::new(),
            attempt: None,
            recovery: Default::default(),
            saving: HashMap::new(),
            saves: 0,
            failed: None,
            shown: true,
            ticking: false,
            ticker: None,
            after_toggle: false,
            aging: false,
            ager: None,
            scroll: ScrollHandle::new(),
            _store: observed,
        };
        view.follow(cx);
        view
    }

    /// The list's focus: the window's first.
    pub fn list_focus(&self) -> FocusHandle {
        self.focus.clone()
    }

    #[cfg(test)]
    pub(crate) fn notice_selection(&self) -> Option<&RowId> {
        self.selected.as_ref()
    }

    pub fn selected(&self) -> Option<&ProposalId> {
        match &self.selected {
            Some(RowId::Proposal(id)) => Some(id),
            _ => None,
        }
    }

    fn entries(&self, inbox: &InboxState) -> Vec<Entry> {
        if self.filters.active() {
            return self
                .filters
                .rows
                .iter()
                .map(|r| Entry::Row(RowId::Proposal(r.id.clone())))
                .collect();
        }
        visible_entries(
            inbox,
            self.revealed == inbox.period(),
            self.retained
                .as_ref()
                .filter(|r| Some(*r) == self.selected.as_ref()),
            &self.workstream_titles,
        )
    }

    fn order(&self, inbox: &InboxState) -> Vec<RowId> {
        self.entries(inbox)
            .into_iter()
            .filter_map(|e| match e {
                Entry::Row(id) => Some(id),
                _ => None,
            })
            .collect()
    }

    pub(super) fn allows_preference(&self, card: gpui::EntityId, inbox: &InboxState) -> bool {
        self.shown
            && !self.filters.active()
            && !self.filters.menu
            && self.shown_card().is_some_and(|c| c.entity_id() == card)
            && self
                .selected()
                .is_some_and(|id| !self.groups.pending(id) && !self.groups.deciding.contains(id))
            && self
                .order(inbox)
                .iter()
                .any(|r| Some(r) == self.selected.as_ref())
    }

    pub(crate) fn can_answer(
        &self,
        bar: gpui::EntityId,
        epoch: u64,
        row: &AskRow,
        cx: &App,
    ) -> bool {
        self.shown
            && !self.groups.open()
            && self.ask.as_ref().is_some_and(|a| a.entity_id() == bar)
            && Store::global(cx).is_some_and(|s| {
                let store = s.read(cx);
                store.can(Capability::Decide)
                    && store.client().has_snapshot(&Topic::Inbox)
                    && store.inbox().is_some_and(|i| {
                        i.epoch() == epoch
                            && (i.summary.focus.is_none()
                                || self.revealed == i.period()
                                || self.retained.as_ref().and_then(|r| r.ask(i)) == Some(row))
                            && i.asks.contains(row)
                    })
            })
    }

    /// Whether `focus` is the card's or inside it.
    pub fn card_holds(&self, focus: &FocusHandle, window: &Window, cx: &App) -> bool {
        if self.ask.is_some() {
            return self.ask_focus == *focus || self.ask_focus.contains(focus, window);
        }
        if let Some((_, _, inspector)) = &self.event_card {
            let own = inspector.focus_handle(cx);
            return own == *focus || own.contains(focus, window);
        }
        self.card.as_ref().is_some_and(|(_, card)| {
            let own = card.focus_handle(cx);
            own == *focus || own.contains(focus, window)
        })
    }

    pub fn card(&self) -> Option<&Entity<Card>> {
        self.card.as_ref().map(|(_, card)| card)
    }

    /// The Inbox is the window's place, or not: a countdown ticks only while it shows.
    pub fn set_shown(&mut self, shown: bool, cx: &mut Context<Self>) {
        if !shown {
            self.groups.leave();
        }
        self.shown = shown;
        self.filters.menu = false;
        if self.filters.active() {
            self.follow_filter(cx);
            cx.notify();
            return;
        }
        if !shown {
            self.aging = false;
            self.ager = None;
        }
        if !shown && let Some((_, card)) = self.card.clone() {
            self.keep_draft(&card, cx);
        }
        // A decided card stays until you leave: then the Inbox shows what is left.
        if !shown
            && let Some(id) = self.selected().cloned()
            && !Store::global(cx)
                .and_then(|s| {
                    s.read(cx)
                        .inbox()
                        .map(|i| i.rows.iter().any(|r| r.id == id))
                })
                .unwrap_or(false)
        {
            self.selected = None;
            self.card = None;
            self._card_acts = None;
        }
        cx.notify();
    }

    /// What the Inbox shows: [`shows`]. An Inbox with no rows says so at once, whatever card
    /// was shown.
    pub fn showing(&self, cx: &App) -> Shows {
        if self.filters.active() {
            return Shows::List;
        }
        Store::global(cx)
            .map(|s| shows(s.read(cx)))
            .unwrap_or(Shows::Loading)
    }

    pub(crate) fn matches_card(&self, open: &OpenWorkstream, cx: &App) -> bool {
        if !self.shown {
            return false;
        }
        if let Some((_, _, inspector)) = &self.event_card
            && inspector.entity_id() == open.1
            && inspector.read(cx).linked_workstream().as_ref() == Some(&open.0)
        {
            return true;
        }
        self.shown_card().is_some_and(|c| {
            c.entity_id() == open.1
                && c.read(cx)
                    .proposal()
                    .brief
                    .workstream
                    .as_ref()
                    .is_some_and(|w| w.id == open.0)
        })
    }

    pub(crate) fn can_interrupt(&self, cx: &App) -> bool {
        self.can_leave_for_stream(cx)
            && !self.groups.open()
            && !self.groups.sending()
            && self.groups.deciding.is_empty()
            && !self.filters.menu
            && !self
                .shown_card()
                .is_some_and(|c| c.read(cx).busy() || c.read(cx).menu_open())
            && !self.ask.as_ref().is_some_and(|a| a.read(cx).menu_open())
    }

    pub(crate) fn palette_blocked(&self, cx: &App) -> bool {
        self.groups.open()
            || self.filters.menu
            || self.shown_card().is_some_and(|c| c.read(cx).menu_open())
    }

    pub(crate) fn can_leave_for_stream(&self, cx: &App) -> bool {
        !self.writing_answer(cx) && !self.shown_card().is_some_and(|c| c.read(cx).editing())
    }

    pub(crate) fn can_open_decision(
        &self,
        decision: &crate::workstreams::Decision,
        cx: &App,
    ) -> bool {
        use crate::workstreams::Decision;
        let Some(store) = Store::global(cx) else {
            return false;
        };
        let s = store.read(cx);
        let Some(inbox) = s.inbox() else { return false };
        let id = decision.id();
        self.can_leave_for_stream(cx)
            && s.client().has_snapshot(&Topic::Inbox)
            && entries(inbox)
                .iter()
                .any(|e| matches!(e, Entry::Row(row) if row == &id))
            && match decision {
                Decision::Proposal(p) => {
                    inbox.rows.contains(p)
                        && !self
                            .saving
                            .get(&p.id)
                            .is_some_and(|(_, task)| task.clone().now_or_never().is_none())
                }
                Decision::Ask(a) => inbox.asks.contains(a),
            }
    }

    pub(crate) fn open_decision(&mut self, id: RowId, cx: &mut Context<Self>) {
        if self.filters.active() {
            self.filters = filters::Filters::new(cx);
            self.clear_card();
            self.scroll = ScrollHandle::new();
        }
        self.pick(id, cx);
        self.follow(cx);
    }

    /// The read that verified the packet also supplied this card and
    /// any saved draft. Retire an older read even for the same revision.
    pub(crate) fn open_finding(&mut self, p: Proposal, cx: &mut Context<Self>) {
        let id = p.brief.id.clone();
        self.filters = filters::Filters::new(cx);
        self.clear_card();
        self.scroll = ScrollHandle::new();
        self.cache
            .insert((id.clone(), revision_of(&p.brief)), p.clone());
        let card = self.new_card(p, cx);
        self.show(id, card, cx);
        if let Some(store) = Store::global(cx)
            && let Some(inbox) = store.read(cx).inbox()
        {
            self.scroll.scroll_to_item(self.item_of(inbox, self.at));
        }
    }

    /// Shows `card` as `id`'s, selected (`--card N`).
    pub fn show(&mut self, id: ProposalId, card: Entity<Card>, cx: &mut Context<Self>) {
        self.fetching = None;
        self.attempt = None;
        self.failed = None;
        self.put_card(id.clone(), card, cx);
        self.ask = None;
        self.event_card = None;
        self.selected = Some(RowId::Proposal(id));
        self.follow(cx);
        cx.notify();
    }

    /// `card` is the one shown, `id`'s: its acts come here.
    fn put_card(&mut self, id: ProposalId, card: Entity<Card>, cx: &mut Context<Self>) {
        if self.triage {
            card.update(cx, |c, cx| c.set_triage(true, cx));
        }
        if let Some((_, previous)) = &self.card
            && previous != &card
        {
            previous.update(cx, |c, _| c.end_visit());
        }
        let owner = cx.weak_entity();
        card.update(cx, |c, _| {
            c.owner = Some(owner);
            c.recovery = self.recovery.clone();
        });
        self._card_acts = Some(cx.subscribe(&card, |this, source, act: &Act, cx| {
            if this.shown_card().as_ref() != Some(&source) {
                return;
            }
            if let Act::ResumeRefresh = act {
                this.sync_card(cx);
            } else if let Act::ViewSession(stamp) = act {
                if let Some((current, link)) = source.read(cx).session_link(source.entity_id(), cx)
                    && current == *stamp
                {
                    cx.emit(OpenSession::Provenance {
                        stamp: current,
                        link,
                    });
                }
            } else if let Act::OpenWorkstream(id) = act {
                cx.emit(OpenWorkstream(id.clone(), source.entity_id()));
            } else if let Act::Walkthrough(target) = act {
                if this.walkthrough_target(cx) == Some(*target) {
                    cx.emit(Walkthrough(*target));
                }
            } else if let Act::Investigate(target) = act {
                if source.entity_id() == target.card {
                    this.investigate(*target, cx);
                }
            } else {
                this.act(act.clone(), cx);
            }
        }));
        self.card = Some((id, card));
    }

    /// A card of `proposal`, its state the row's now.
    fn new_card(&mut self, proposal: Proposal, cx: &mut Context<Self>) -> Entity<Card> {
        let bridges = Store::global(cx)
            .map(|s| s.read(cx).bridges().to_vec())
            .unwrap_or_default();
        let row = self.row_of(&proposal.brief.id, cx);
        let focus = self
            .card
            .as_ref()
            .filter(|(id, _)| *id == proposal.brief.id)
            .map(|(_, card)| card.focus_handle(cx));
        cx.new(|cx| {
            let mut card = Card::new(proposal, &bridges, CardSize::Full, cx);
            if let Some(row) = &row {
                card.set_state(row, cx);
            }
            if let Some(focus) = focus {
                card.adopt_focus(focus);
            }
            card
        })
    }

    /// `id`'s row as the Inbox last said it: in the list, or the final brief of one gone.
    fn row_of(&self, id: &ProposalId, cx: &App) -> Option<ProposalBrief> {
        if self.filters.active() {
            return self.filters.rows.iter().find(|r| &r.id == id).cloned();
        }
        Store::global(cx)?.read(cx).inbox()?.find(id).cloned()
    }

    /// Keeps the selection on what the store now holds: the first row until one is chosen; a
    /// row gone with its final brief stays selected, its card kept; one gone with nothing to
    /// keep gives the selection to the row now in its place.
    fn follow(&mut self, cx: &mut Context<Self>) {
        self.follow_group(cx);
        let Some(store) = Store::global(cx) else {
            return;
        };
        self.workstream_titles = store
            .read(cx)
            .client()
            .data()
            .workstreams
            .as_ref()
            .map(|list| {
                list.workstreams
                    .iter()
                    .map(|w| (w.id.clone(), w.title.clone()))
                    .collect()
            })
            .unwrap_or_default();
        let Some(inbox) = store.read(cx).inbox() else {
            return;
        };
        if store.read(cx).has_inbox_snapshot() {
            self.recovery.reconcile(inbox);
        }
        let focus = inbox.period();
        if self.revealed != focus {
            self.revealed = None;
        }
        if self.filters.active() {
            self.follow_filter(cx);
            return;
        }
        // Keep just the field already in use. When it closes, apply the
        // usual visibility rules even if no further push arrives.
        self.retention = None;
        if focus.is_some() && self.revealed.is_none() {
            if let Some(bar) = &self.ask
                && bar.read(cx).writing()
                && bar.read(cx).epoch() == Some(inbox.epoch())
                && inbox.asks.contains(bar.read(cx).row())
            {
                self.retention = Some(cx.observe(bar, |v, bar, cx| {
                    if !bar.read(cx).writing() {
                        v.follow(cx);
                        cx.notify();
                    }
                }));
            } else if let Some(card) = self.shown_card()
                && card.read(cx).editing()
                && inbox
                    .rows
                    .iter()
                    .any(|r| Some(&r.id) == self.selected() && !through(r))
            {
                self.retention = Some(cx.observe(&card, |v, card, cx| {
                    if !card.read(cx).editing() {
                        v.follow(cx);
                        cx.notify();
                    }
                }));
            }
        }
        self.retained = self.selected.clone().filter(|_| self.retention.is_some());
        let Some(inbox) = store.read(cx).inbox() else {
            return;
        };
        let order = self.order(inbox);
        if self.groups.open() && order.is_empty() {
            self.groups.leave();
            self.focus_list = true;
        }
        let at = self
            .selected
            .as_ref()
            .and_then(|s| order.iter().position(|r| r == s));
        let final_card = self
            .selected()
            .is_some_and(|id| inbox.gone.iter().any(|row| &row.id == id));
        if let Some(i) = at {
            self.at = i;
            if let Some(row) = order[i].ask(inbox) {
                self.show_ask(row.clone(), inbox.epoch(), cx);
                return;
            }
            if let Some(event) = order[i].event(inbox) {
                self.show_event(event.clone(), cx);
                return;
            }
        } else if order.is_empty() || !final_card {
            // Apply a withdrawal before leaving the edit. A pending edit that
            // merely fell outside the snapshot is still the person's to keep.
            if let Some((id, card)) = self.card.take() {
                if let Some(row) = self.row_of(&id, cx) {
                    card.update(cx, |card, cx| card.set_state(&row, cx));
                }
                self.keep_draft(&card, cx);
            }
            let index = if self.selected.is_none() { 0 } else { self.at };
            self.clear_card();
            if !self.groups.open()
                && let Some(next) = order.get(index.min(order.len().saturating_sub(1)))
            {
                self.pick(next.clone(), cx);
            }
        }
        self.sync_card(cx);
    }

    fn clear_card(&mut self) {
        self.retention = None;
        self.retained = None;
        self.selected = None;
        self.card = None;
        self.ask = None;
        self.event_card = None;
        self._card_acts = None;
        self.fetching = None;
        self.attempt = None;
        self.failed = None;
    }

    pub(super) fn show_event(&mut self, event: NeedsYouEvent, cx: &mut Context<Self>) {
        let bridge = event.bridge.clone();
        let event_id = event.event_id.clone();
        if let Some((b, id, inspector)) = &self.event_card
            && *b == bridge
            && *id == event_id
        {
            inspector.update(cx, |i, cx| i.update_fallback(event, cx));
            return;
        }
        self.clear_card();
        self.selected = Some(RowId::Event(bridge.clone(), event_id.clone()));
        let inspector = cx.new(|cx| EventTriageInspector::for_inbox(event, cx));
        let sub_bridge = bridge.clone();
        let sub_event_id = event_id.clone();
        self._card_acts = Some(cx.subscribe(
            &inspector,
            move |this, source, act: &AuditEvent, cx| {
                if !this
                    .event_card
                    .as_ref()
                    .is_some_and(|(_, _, e)| e == &source)
                {
                    return;
                }
                match act {
                    AuditEvent::OpenSession(session) => {
                        cx.emit(OpenSession::TriageRun {
                            session: session.clone(),
                            bridge: sub_bridge.clone(),
                            event_id: sub_event_id.clone(),
                        });
                    }
                    AuditEvent::OpenWorkstream(ws_id) => {
                        cx.emit(OpenWorkstream(ws_id.clone(), source.entity_id()));
                    }
                    AuditEvent::CreateWorkstream => {
                        cx.emit(CreateWorkstreamRequest);
                    }
                    AuditEvent::Close => {}
                }
            },
        ));
        self.event_card = Some((bridge, event_id, inspector));
    }

    /// Take the row's state immediately, including during an edit. A read
    /// for a different revision cannot complete this one. Wait for evidence
    /// from this row or an explicit reselect, never retry from its callback.
    fn sync_card(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.selected().cloned() else {
            return;
        };
        let Some(row) = self.row_of(&id, cx) else {
            return;
        };
        let card = self.shown_card();
        if let Some(c) = &card {
            c.update(cx, |c, cx| c.set_state(&row, cx));
        }
        if self.attempt.is_some() {
            self.request_detail(id, cx);
            return;
        }
        let Some(card) = card.filter(|c| c.read(cx).outdated()) else {
            return;
        };
        let key = (id.clone(), revision_of(&row));
        if let Some(p) = self.cache.get(&key).cloned() {
            if !card.read(cx).editing() && !card.read(cx).busy() {
                self.install_detail(id, p, cx);
            }
        } else {
            self.request_detail(id, cx);
        }
    }

    fn install_detail(&mut self, id: ProposalId, p: Proposal, cx: &mut Context<Self>) {
        let details = self.shown_card().is_some_and(|c| c.read(cx).details_open());
        let card = self.new_card(p, cx);
        if details {
            card.update(cx, |c, cx| c.show_details(true, cx));
        }
        self.put_card(id, card, cx);
        cx.notify();
    }

    /// The card of the selected row, once it shows.
    fn shown_card(&self) -> Option<Entity<Card>> {
        if self.groups.open() {
            return None;
        }
        self.card
            .as_ref()
            .filter(|(id, _)| self.selected() == Some(id))
            .map(|(_, card)| card.clone())
    }

    /// Selects `id`'s row, and shows its card: from the cache when its revision is there, else
    /// fetched. Leaving a card you were editing keeps the edit as its draft.
    pub fn select(&mut self, id: ProposalId, cx: &mut Context<Self>) {
        self.groups.leave();
        if self.filters.active() {
            self.select_filtered(id, cx);
            return;
        }
        if self.selected() != Some(&id) {
            if let Some((_, card)) = self.card.take() {
                self.keep_draft(&card, cx);
            }
            self._card_acts = None;
            self.fetching = None;
            self.attempt = None;
            self.failed = None;
            self.retained = None;
            self.retention = None;
        }
        self.ask = None;
        self.event_card = None;
        self.selected = Some(RowId::Proposal(id.clone()));
        if let Some(store) = Store::global(cx)
            && let Some(inbox) = store.read(cx).inbox()
            && let Some(ix) = self
                .order(inbox)
                .iter()
                .position(|r| Some(r) == self.selected.as_ref())
        {
            self.at = ix;
            self.scroll.scroll_to_item(self.item_of(inbox, ix));
        }
        cx.notify();
        if self.fetching.as_ref().is_some_and(|(f, _)| f == &id) {
            return;
        }
        if let Some(card) = self.shown_card() {
            if card.read(cx).outdated() || card.read(cx).needs_review() {
                self.attempt = None;
                self.request_detail(id, cx);
            }
            return;
        }
        self.attempt = None;
        if let Some(cached) = self
            .row_of(&id, cx)
            .and_then(|row| self.cache.get(&(id.clone(), revision_of(&row))).cloned())
        {
            self.install_detail(id.clone(), cached, cx);
        }
        // Saved drafts can change without a new revision, so also check a
        // card opened from the cache.
        self.request_detail(id, cx);
    }

    fn request_detail(&mut self, id: ProposalId, cx: &mut Context<Self>) {
        let Some(wanted) = Detail::current(&id, cx) else {
            return;
        };
        if self.attempt.as_ref() == Some(&wanted) {
            return;
        }
        self.attempt = Some(wanted.clone());
        self.failed = None;
        let task = self.read(id.clone(), cx, move |v, got, cx| {
            if v.filters.active()
                || v.selected() != Some(&wanted.id)
                || v.attempt.as_ref() != Some(&wanted)
            {
                return;
            }
            v.fetching = None;
            cx.notify();
            if Detail::current(&wanted.id, cx).as_ref() != Some(&wanted) {
                return;
            }
            let card = v.shown_card();
            let key = (wanted.id.clone(), wanted.revision);
            let proposal = match got {
                Ok(p) if p.brief.id == wanted.id && revision_of(&p.brief) == wanted.revision => p,
                Ok(_) => {
                    v.cache.remove(&key);
                    if let Some(c) = card {
                        c.update(cx, |c, cx| c.detail_changed(cx));
                    } else {
                        v.failed = Some((wanted.id, super::card::CHANGED.to_owned()));
                    }
                    return;
                }
                Err(e) => {
                    if card.is_none() {
                        v.failed = Some((wanted.id, words::refused(&e)));
                    }
                    return;
                }
            };
            v.attempt = None;
            let same = v.cache.get(&key) == Some(&proposal);
            v.cache.insert(key, proposal.clone());
            if card.is_some_and(|c| {
                let c = c.read(cx);
                c.editing() || c.busy() || (same && !c.outdated() && !c.needs_review())
            }) {
                return;
            }
            v.install_detail(wanted.id, proposal, cx);
        });
        self.fetching = task.map(|task| (id, task));
    }

    /// Wait for the last save before requesting its draft. A newer save
    /// cancels this read, even if its response has already been queued.
    fn read(
        &mut self,
        id: ProposalId,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, Result<Proposal, CallError>, &mut Context<Self>) + 'static,
    ) -> Option<Task<()>> {
        let store = Store::global(cx)?;
        let (asked, saving) = match self.saving.get(&id) {
            Some((n, saving)) => (*n, Some(saving.clone())),
            None => (0, None),
        };
        Some(cx.spawn(async move |this, cx| {
            if let Some(saving) = saving {
                saving.await;
            }
            let got = store.update(cx, |store, _| store.get_proposal(&id));
            let got = got.await;
            this.update(cx, |this, cx| {
                if this.saving.get(&id).map_or(0, |(n, _)| *n) == asked {
                    then(this, got, cx);
                }
            })
            .ok();
        }))
    }

    /// Leaving an edit unapproved keeps it as the draft. Until the daemon answers, a read of
    /// that id waits; once it has kept the draft, the copies cached without it go.
    fn keep_draft(&mut self, card: &Entity<Card>, cx: &mut Context<Self>) {
        let Some(save): Option<SaveDraft> = card.update(cx, |card, cx| card.keep_draft(cx)) else {
            return;
        };
        let Some(store) = Store::global(cx) else {
            return;
        };
        if self.fetching.as_ref().is_some_and(|(id, _)| id == &save.id) {
            self.fetching = None;
            self.attempt = None;
        }
        // A save for a row already past the snapshot's bound mustn't put it back.
        let mark = store
            .read(cx)
            .inbox()
            .filter(|i| i.find(&save.id).is_some())
            .map(InboxState::mark);
        let call = store.update(cx, |store, _| store.call(&save));
        let id = save.id.clone();
        let kept = id.clone();
        let original = card.clone();
        let task = cx.spawn(async move |this, cx| {
            let saved = call
                .await
                .ok()
                .filter(|r| r.id == kept && revision_of(r) == save.base_revision);
            let ok = saved.is_some();
            original.update(cx, |c, cx| c.saved(save, ok, cx));
            this.update(cx, |this, cx| {
                // A successful save also frees a recovery slot for other rows.
                if ok {
                    this.cache.retain(|(i, _), _| i != &kept);
                }
                if let Some((_, card)) = &this.card
                    && card != &original
                {
                    card.update(cx, |_, cx| cx.notify());
                }
                cx.notify();
            })
            .ok();
            if let (Some(brief), Some(mark)) = (saved, mark) {
                store.update(cx, |store, cx| store.answer_row(brief, mark, cx));
            }
            ok
        });
        self.saves += 1;
        self.saving.insert(id, (self.saves, task.shared()));
    }

    // Use the physical key like Approve. A binding would repeat on the next card.
    fn preference_key(
        &mut self,
        target: super::card::PreferenceTarget,
        key: &gpui::KeyDownEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let k = &key.keystroke;
        if key.is_held
            || key.prefer_character_input
            || !matches!(k.key.as_str(), "d" | "r" | "x")
            || !(self.focus.is_focused(w)
                || w.focused(cx).is_some_and(|f| self.card_holds(&f, w, cx)))
        {
            return;
        }
        let Some(card) = self.shown_card() else {
            return;
        };
        if card.read(cx).preference_target(card.entity_id(), cx) != Some(target)
            || !Store::global(cx).is_some_and(|s| {
                s.read(cx)
                    .inbox()
                    .is_some_and(|i| self.allows_preference(card.entity_id(), i))
            })
        {
            return;
        }
        if k.key != "x" && !open_to_triage(&card.read(cx).proposal().brief.state) {
            return;
        }
        if k.key == "d" && k.modifiers == gpui::Modifiers::shift() {
            card.update(cx, |c, cx| c.open_defer(w, cx));
        } else if k.modifiers == gpui::Modifiers::none() {
            match k.key.as_str() {
                "d" => card.update(cx, |c, cx| c.defer_tomorrow(cx)),
                "r" => self.act(Act::Reject, cx),
                "x" => self.act(Act::Dismiss, cx),
                _ => {}
            }
        }
    }

    /// Sends what the card asks. Approve sends what it shows (see [`Card::approval`]); Defer,
    /// Reject and Dismiss only while it waits for you. The answer replaces the row at
    /// once, unless the Inbox heard newer of it since; a refusal shows on the card and changes
    /// nothing in the list.
    fn act(&mut self, act: Act, cx: &mut Context<Self>) {
        let Some(card) = self.shown_card() else {
            return;
        };
        let (id, state, recheck_count, busy, approval, suggestion, setup) = {
            let c = card.read(cx);
            if matches!(act, Act::Approve | Act::Accept)
                && (c.outdated()
                    || Store::global(cx).is_none_or(|s| !s.read(cx).has_inbox_snapshot())
                    || self.row_of(&c.proposal().brief.id, cx).is_none_or(|row| {
                        revision_of(&row) != c.revision()
                            || row.state != c.proposal().brief.state
                            || !c.matches_inline(&row)
                    }))
            {
                return;
            }
            if matches!(act, Act::Restore) && c.detached() {
                return;
            }
            let what = &c.proposal().brief.what;
            let recheck_count = c
                .proposal()
                .brief
                .recheck_count
                .max(c.proposal().action.as_ref().map_or(0, |d| d.recheck_count));
            (
                c.proposal().brief.id.clone(),
                c.proposal().brief.state.clone(),
                recheck_count,
                c.busy(),
                c.approval(cx),
                matches!(what, What::Suggestion(_)),
                match what {
                    What::Suggestion(Suggestion::BridgeSetup { bridge }) => Some(bridge.clone()),
                    _ => None,
                },
            )
        };
        if self.filters.active()
            && (!matches!(act, Act::Restore) || !self.filters.fresh(cx) || !self.shown)
        {
            return;
        }
        if busy || self.groups.pending(&id) && !matches!(act, Act::CancelCountdown) {
            return;
        }
        // A suggestion is approved by accepting it, and declined by dismissing it: A and R do
        // what its two buttons do.
        let act = match act {
            Act::Approve if suggestion => Act::Accept,
            Act::Reject if suggestion => Act::Dismiss,
            act => act,
        };
        let Some(store) = Store::global(cx) else {
            return;
        };
        let triage = open_to_triage(&state);
        // Dismiss takes whatever waits for you but an outcome not yet known: Did it post? first.
        let dismissable = state.needs_you() && !matches!(state, ProposalState::Unknown { .. });
        let restorable = matches!(
            state,
            ProposalState::Deferred { .. }
                | ProposalState::Hidden { .. }
                | ProposalState::Rejected { .. }
                | ProposalState::Dismissed { .. }
        );
        if self.filters.active() && restorable && matches!(act, Act::Restore) {
            self.restore_filtered(id, card, cx);
            return;
        }
        let approving = matches!(act, Act::Approve);
        let accepting = matches!(act, Act::Accept);
        let mark = store.read(cx).inbox().map_or(0, |i| i.mark());
        let sent = store.update(cx, |s, _| -> Option<Answer> {
            Some(match act {
                Act::Approve => match approval? {
                    Approval::Approve(p) => brief(s.call(&p)),
                    Approval::EditAndApprove(p) => brief(s.call(&p)),
                },
                Act::Defer(until) if triage => brief(s.call(&DeferProposal { id, until })),
                Act::Reject if triage => brief(s.call(&RejectProposal { id, reason: None })),
                Act::Dismiss if dismissable => brief(s.call(&DismissProposal { id })),
                Act::Restore if restorable => brief(s.call(&RestoreProposal { id })),
                Act::CancelCountdown if matches!(state, ProposalState::CountingDown { .. }) => {
                    brief(s.call(&CancelCountdownCall { id }))
                }
                Act::AnswerUnknown(posted) if matches!(state, ProposalState::Unknown { .. }) => {
                    brief(s.call(&AnswerUnknown { id, posted }))
                }
                Act::Accept if suggestion && matches!(state, ProposalState::Pending) => {
                    brief(s.call(&AcceptSuggestion { id }))
                }
                Act::Recheck
                    if matches!(state, ProposalState::Stale { .. })
                        && recheck_count < MAX_PROPOSAL_RECHECKS =>
                {
                    brief(s.call(&Recheck { id }))
                }
                _ => return None,
            })
        });
        // Nothing was sent: no answer to wait for.
        let Some(answer) = sent else {
            return;
        };
        // Only an eligible setup opens Settings. Don't wait for the daemon to mark it seen.
        if accepting && let Some(bridge) = setup {
            crate::app::open_bridge_settings(bridge, cx);
        }
        self.await_answer(Some(card), answer, approving, mark, cx);
    }

    /// The row's Cancel: the countdown stops, whichever card shows.
    fn cancel_countdown(&mut self, id: ProposalId, cx: &mut Context<Self>) {
        let Some(store) = Store::global(cx) else {
            return;
        };
        if !store.read(cx).inbox().is_some_and(|i| {
            i.rows
                .iter()
                .any(|r| r.id == id && matches!(r.state, ProposalState::CountingDown { .. }))
        }) {
            return;
        }
        let mark = store.read(cx).inbox().map_or(0, |i| i.mark());
        let answer =
            brief(store.update(cx, |s, _| s.call(&CancelCountdownCall { id: id.clone() })));
        let card = self
            .card
            .as_ref()
            .filter(|(c, _)| c == &id)
            .map(|(_, c)| c.clone());
        self.await_answer(card, answer, false, mark, cx);
    }

    fn await_answer(
        &mut self,
        card: Option<Entity<Card>>,
        answer: Answer,
        approving: bool,
        mark: u64,
        cx: &mut Context<Self>,
    ) {
        if let Some(card) = &card {
            card.update(cx, |card, cx| card.set_busy(true, cx));
        }
        let deciding = card
            .as_ref()
            .map(|c| c.read(cx).proposal().brief.id.clone());
        if let Some(id) = &deciding {
            self.groups.deciding.insert(id.clone());
        }
        cx.spawn(async move |this, cx| {
            let got = answer.await;
            if let Some(id) = deciding {
                this.update(cx, |v, cx| {
                    v.groups.deciding.remove(&id);
                    cx.notify();
                })
                .ok();
            }
            cx.update(|cx| {
                if let Some(card) = &card {
                    card.update(cx, |card, cx| {
                        card.set_busy(false, cx);
                        match &got {
                            Ok(_) if approving => card.cancel(cx),
                            Err(e) => card.refused(e, cx),
                            Ok(_) => {}
                        }
                    });
                }
                if let (Ok(brief), Some(store)) = (got, Store::global(cx)) {
                    store.update(cx, |store, cx| store.answer_row(brief, mark, cx));
                }
            });
        })
        .detach();
    }

    /// The list's child index of the `ix`th row: rows, group heads and all.
    fn item_of(&self, inbox: &InboxState, ix: usize) -> usize {
        let mut rows = 0;
        for (i, e) in self.entries(inbox).iter().enumerate() {
            if let Entry::Row(_) = e {
                if rows == ix {
                    return i;
                }
                rows += 1;
            }
        }
        0
    }

    /// J or K: the row `by` from the selection's place, stopping at the ends. From a row that
    /// has gone, J takes the row now in its place.
    fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        let Some(store) = Store::global(cx) else {
            return;
        };
        let order = match store.read(cx).inbox() {
            Some(inbox) => self.order(inbox),
            None => return,
        };
        if order.is_empty() {
            return;
        }
        let present = self.selected.as_ref().is_some_and(|id| order.contains(id));
        if by > 0 && self.at + 1 == order.len() && self.filters.more() {
            self.page(true, cx);
            return;
        }
        let from = self.at.min(order.len() - 1);
        let to = match (present, by) {
            (false, 1..) => from,
            _ => from.saturating_add_signed(by).min(order.len() - 1),
        };
        self.pick(order[to].clone(), cx);
    }

    /// Enter: the card takes the keys. (A click inside the card gives them too.)
    fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.groups.open() {
            return;
        }
        if self.ask.is_some() {
            window.focus(&self.ask_focus, cx);
        } else if let Some((_, _, inspector)) = &self.event_card {
            window.focus(&inspector.focus_handle(cx), cx);
        } else if let Some(card) = self.shown_card() {
            let c = card.read(cx);
            if c.needs_review() && !c.editing() && !c.busy() {
                self.select(c.proposal().brief.id.clone(), cx);
            }
            window.focus(&card.focus_handle(cx), cx);
        }
    }

    /// Esc from the card gives the keys back to the list.
    /// Esc: an edit stops, kept as the draft, the card keeping the keys; from the card, the keys
    /// go back to the list; from the list, to the shell.
    fn dismiss(&mut self, _: &Dismiss, window: &mut Window, cx: &mut Context<Self>) {
        if self.filters.menu {
            self.filters.menu = false;
            self.focus.focus(window, cx);
            cx.notify();
        } else if self.groups.open() {
            self.groups.leave();
            self.focus.focus(window, cx);
            self.follow(cx);
            cx.notify();
        } else if let Some(card) = self.shown_card()
            && card.read(cx).menu_open()
        {
            card.update(cx, |c, cx| c.dismiss_menu(window, cx));
        } else if let Some(bar) = &self.ask
            && bar.update(cx, |b, cx| b.dismiss(cx))
        {
            self.ask_focus.focus(window, cx);
        } else if let Some(card) = self.shown_card()
            && card.read(cx).editing()
        {
            self.keep_draft(&card, cx);
            window.focus(&card.focus_handle(cx), cx);
            self.sync_card(cx);
        } else if self.focus.is_focused(window) {
            cx.propagate();
        } else {
            self.focus.focus(window, cx);
        }
    }

    /// While a countdown row shows, the list redraws once a second; not while the Inbox is
    /// away or no row counts down.
    fn tick(&mut self, counting: bool, cx: &mut Context<Self>) {
        if !self.shown || !counting || self.ticking {
            return;
        }
        self.ticking = true;
        self.ticker = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                let go = this
                    .update(cx, |this, cx| {
                        let go = this.shown && counting_down(cx);
                        if go {
                            cx.notify();
                        } else {
                            this.ticking = false;
                        }
                        go
                    })
                    .unwrap_or(false);
                if !go {
                    break;
                }
            }
        }));
    }

    #[cfg(test)]
    pub fn ticking(&self) -> bool {
        self.ticking
    }

    /// Ages on waiting asks and the quiet Inbox’s "checked …" change between the
    /// daemon's pushes. Stop while away.
    fn age(&mut self, cx: &mut Context<Self>) {
        if self.aging || !self.shown || (self.ask.is_none() && self.showing(cx) != Shows::Quiet) {
            return;
        }
        self.aging = true;
        self.ager = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(AGE).await;
                let go = this
                    .update(cx, |this, cx| {
                        let go =
                            this.shown && (this.showing(cx) == Shows::Quiet || this.ask.is_some());
                        if go {
                            cx.notify();
                        } else {
                            this.aging = false;
                        }
                        go
                    })
                    .unwrap_or(false);
                if !go {
                    break;
                }
            }
        }));
    }

    #[cfg(test)]
    pub fn aging(&self) -> bool {
        self.aging
    }

    // ---- Drawing ------------------------------------------------------------------------------

    /// The shell says whether the sidebar is out of the layout, its toggle then on this bar.
    pub fn set_after_toggle(&mut self, after: bool, cx: &mut Context<Self>) {
        if self.after_toggle != after {
            self.after_toggle = after;
            cx.notify();
        }
    }

    fn bar(&self, cx: &App) -> gpui::Div {
        let left = if self.after_toggle {
            crate::shell::PAST_TOGGLE
        } else {
            20.
        };
        h_flex()
            .flex_none()
            .h(px(BAR_HEIGHT))
            .pl(px(left))
            .pr(px(12.))
            .items_center()
            .child(
                text(15., 600, cx.theme().foreground, self.filter_title())
                    .debug_selector(|| "inbox-title".into()),
            )
    }

    fn row(
        &self,
        brief: &ProposalBrief,
        bridges: &[Bridge],
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let states = States::current(cx);
        let subtle = states.foreground_subtle.0;
        let now = Clock::current(cx);
        let tz = TimeZone::system();
        let selected = self.selected() == Some(&brief.id);
        // The row has no draft or target history. Prefer its open card for a pending
        // reply. A countdown takes its audience from the committed revision.
        let shown = if selected { self.shown_card() } else { None };
        let current = shown.as_ref().map(|card| card.read(cx)).filter(|card| {
            card.revision() == revision_of(brief) && reply(card.proposal()).is_some()
        });
        let title = current
            .filter(|_| matches!(brief.state, ProposalState::Pending))
            .map_or_else(
                || row_title(brief, bridges),
                |c| short_title(c.proposal(), None),
            );
        let in_focus = !self.filters.active()
            && Store::global(cx)
                .and_then(|s| s.read(cx).inbox()?.period())
                .is_some();
        let line = current.and_then(Card::reply_target).map_or_else(
            || words::row_line(brief, &title, bridges, now, &tz, in_focus),
            str::to_owned,
        );
        #[cfg(test)]
        let label = title.clone();
        let title = cut(13., 500, theme.foreground, title).flex_1();
        #[cfg(test)]
        let title = title.debug_selector(move || label);
        let id = brief.id.clone();
        let (right, cancel) = self.countdown_controls(brief, cx).map_or_else(
            || {
                (
                    text(12., 400, subtle, words::age(brief, now))
                        .flex_none()
                        .into_any_element(),
                    None,
                )
            },
            |(timer, button)| (timer, Some(button)),
        );
        self.row_box(
            RowId::Proposal(id),
            RowLine {
                title,
                right,
                line,
                cancel,
            },
            window,
            cx,
        )
    }

    fn countdown_controls(
        &self,
        brief: &ProposalBrief,
        cx: &Context<Self>,
    ) -> Option<(AnyElement, AnyElement)> {
        let states = States::current(cx);
        let (left, gone) = match &brief.state {
            ProposalState::CountingDown { approval, sends_at } => state_line::countdown(
                approval.at.as_jiff(),
                sends_at.as_jiff(),
                Clock::current(cx),
            ),
            _ => return None,
        };
        let timer = h_flex()
            .flex_none()
            .gap(px(6.))
            .items_center()
            .child(state_line::ring(
                gone,
                states.working.solid.0,
                states.border_strong.0,
            ))
            .child(text(
                12.,
                400,
                states.working.foreground.0,
                format!("{}:{:02}", left / 60, left % 60),
            ))
            .into_any_element();
        let can = Store::global(cx).is_some_and(|s| {
            s.read(cx)
                .can(armageddon_proto::local_api::Method::ProposalsCancelCountdown.capability())
        });
        let cancel = {
            let row = brief.id.clone();
            let button = ui::button(
                SharedString::from(format!("{}-row-cancel", brief.id.as_str())),
                "Cancel",
                ButtonKind::Secondary,
                ButtonHeight::Small,
                if can {
                    ButtonState::Ready
                } else {
                    ButtonState::Disabled
                },
                cx,
            )
            .debug_selector(|| "row-cancel".into());
            if can {
                button.on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.cancel_countdown(row.clone(), cx);
                }))
            } else {
                button
            }
        };
        Some((timer, cancel.into_any_element()))
    }

    fn row_box(
        &self,
        id: RowId,
        RowLine {
            title,
            right,
            line,
            cancel,
        }: RowLine,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let selected = if self.groups.open() {
            self.groups.selected(&id)
        } else {
            self.selected.as_ref() == Some(&id)
        };
        #[cfg(test)]
        let detail = line.clone();
        let label = match &id {
            RowId::Proposal(id) => format!("row-{id}"),
            RowId::Ask(session, ask) => format!("row-{session}-{ask}"),
            RowId::Event(bridge, event_id) => format!("row-event-{bridge}-{event_id}"),
        };
        let hover = theme.list_hover;
        // The theme's list_active is capped at 0.2 alpha as gpui-component loads it: the
        // selected row takes the opaque value as written, as the sidebar does.
        let selected_bg = States::current(cx).selected_row.0;
        let focused = selected && ui::ring_shown(&self.focus, window);
        div()
            .id(SharedString::from(label.clone()))
            .debug_selector(move || label)
            .flex_none()
            .flex()
            .flex_col()
            .justify_center()
            .min_h(px(52.))
            .px(px(12.))
            .py(px(8.))
            .rounded(px(8.))
            .relative()
            .when(selected, |s| {
                s.bg(selected_bg)
                    .debug_selector(|| "inbox-selected-row".to_owned())
            })
            .when(!selected, |s| s.hover(move |s| s.bg(hover)))
            .when(focused, |s| {
                s.child(ui::focus_ring_over(8., selected_bg, cx))
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                // As in Mail: the list keeps the keys, and the card's act from there.
                this.pick(id.clone(), cx);
                this.focus.focus(window, cx);
            }))
            .child(
                h_flex()
                    .gap(px(12.))
                    .items_center()
                    .child(title)
                    .child(right),
            )
            .child(
                h_flex()
                    .mt(px(2.))
                    .gap(px(12.))
                    .items_center()
                    .child(
                        {
                            let line = cut(12., 400, theme.muted_foreground, line);
                            #[cfg(test)]
                            let line = line.debug_selector(move || detail);
                            line
                        }
                        .flex_1()
                        .line_height(px(16.)),
                    )
                    .children(cancel),
            )
            .into_any_element()
    }

    fn list(&mut self, narrow: bool, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(store) = Store::global(cx) else {
            return div().into_any_element();
        };
        let (rows, entries, bridges) = {
            let store = store.read(cx);
            let Some(inbox) = store.inbox() else {
                return div().into_any_element();
            };
            (
                if self.filters.active() {
                    self.filters.rows.clone()
                } else {
                    inbox.rows.clone()
                },
                self.entries(inbox),
                store.bridges().to_vec(),
            )
        };
        let subtle = States::current(cx).foreground_subtle.0;
        let items: Vec<AnyElement> = entries
            .iter()
            .map(|entry| match entry {
                Entry::Group(title) => self.heading(title, None, cx),
                Entry::Workstream(id, title, n) => self.heading(title, Some((id, *n)), cx),
                Entry::Row(id @ RowId::Ask(..)) => self.ask_row(id, window, cx),
                Entry::Row(id @ RowId::Event(..)) => self.event_row(id, window, cx),
                Entry::Held(n, until) => self.held(*n, *until, cx),
                Entry::Row(RowId::Proposal(id)) => match rows.iter().find(|r| &r.id == id) {
                    Some(brief) => self.row(brief, &bridges, window, cx),
                    None => div().into_any_element(),
                },
                Entry::More(n) => text(12., 400, subtle, words::more(*n))
                    .flex_none()
                    .px(px(12.))
                    .py(px(8.))
                    .into_any_element(),
            })
            .collect();
        v_flex()
            .w(px(if narrow {
                NARROW_LIST_WIDTH
            } else {
                LIST_WIDTH
            }))
            .flex_none()
            .h_full()
            .child(self.filter_bar(window, cx))
            .when(self.filters.active(), |v| {
                v.children(self.cancellations(cx))
            })
            .child(
                v_flex()
                    .id("inbox-rows")
                    .debug_selector(|| "inbox-rows".into())
                    .track_focus(&self.focus)
                    .key_context(keys::INBOX_LIST)
                    .track_scroll(&self.scroll)
                    .overflow_y_scroll()
                    .flex_1()
                    .min_h_0()
                    .px(px(8.))
                    .pb(px(16.))
                    .children(items)
                    .children(self.filter_end(cx)),
            )
            .into_any_element()
    }

    /// The loading list (`inbox-loading`): skeleton rows the shape of the real ones.
    fn skeleton_list(&self, narrow: bool, cx: &App) -> AnyElement {
        let bone = cx.theme().skeleton;
        let skel = move |w: gpui::DefiniteLength, h: f32| {
            div().w(w).h(px(h)).rounded(px(h / 2.)).bg(bone).flex_none()
        };
        let row = move |a: f32, b: f32| {
            v_flex()
                .min_h(px(52.))
                .justify_center()
                .gap(px(8.))
                .px(px(12.))
                .py(px(8.))
                .child(skel(relative(a), 12.))
                .child(skel(relative(b), 10.))
        };
        let group = move |w: f32| {
            div()
                .px(px(12.))
                .pt(px(20.))
                .pb(px(8.))
                .child(skel(px(w).into(), 8.))
        };
        v_flex()
            .w(px(if narrow {
                NARROW_LIST_WIDTH
            } else {
                LIST_WIDTH
            }))
            .flex_none()
            .h_full()
            .child(self.bar(cx))
            .child(
                v_flex()
                    .debug_selector(|| "inbox-loading".into())
                    .px(px(8.))
                    .child(row(0.72, 0.40))
                    .child(group(150.))
                    .child(row(0.55, 0.62))
                    .child(row(0.64, 0.38))
                    .child(group(120.))
                    .child(row(0.42, 0.58))
                    .child(row(0.68, 0.44))
                    .child(group(170.))
                    .child(row(0.60, 0.50)),
            )
            .into_any_element()
    }

    /// The loading card: its title, its meta and two messages' shapes.
    fn skeleton_card(&self, cx: &App) -> AnyElement {
        let bone = cx.theme().skeleton;
        let skel = move |w: gpui::DefiniteLength, h: f32, r: f32| {
            div().w(w).h(px(h)).rounded(px(r)).bg(bone).flex_none()
        };
        let message = move |lines: &[f32], first: f32| {
            h_flex()
                .items_start()
                .gap(px(12.))
                .child(skel(px(32.).into(), 32., 8.))
                .child(
                    v_flex()
                        .flex_1()
                        .pt(px(4.))
                        .gap(px(8.))
                        .child(skel(px(first).into(), 10., 5.))
                        .children(lines.iter().map(|w| skel(relative(*w), 10., 5.))),
                )
        };
        h_flex()
            .w_full()
            .justify_center()
            .px(px(40.))
            .pt(px(28.))
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(680.))
                    .child(skel(px(220.).into(), 22., 6.).mb(px(12.)))
                    .child(skel(px(260.).into(), 10., 5.))
                    .child(
                        preview_box(false, cx)
                            .mt(px(24.))
                            .gap(px(12.))
                            .child(message(&[0.70], 120.))
                            .child(message(&[0.84, 0.52], 96.)),
                    ),
            )
            .into_any_element()
    }

    fn card_pane(&self, loading: bool, cx: &Context<Self>) -> AnyElement {
        let border = States::current(cx).border_subtle.0;
        if let Some(pane) = self.group_pane(cx) {
            return div()
                .relative()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .h_full()
                .border_l_1()
                .border_color(border)
                .child(pane)
                .into_any_element();
        }
        let body = if loading {
            Some(self.skeleton_card(cx))
        } else if let Some(bar) = &self.ask {
            Some(self.ask_card(bar, cx))
        } else if let Some((_, _, inspector)) = &self.event_card {
            Some(inspector.clone().into_any_element())
        } else if let Some((_, words)) = self
            .failed
            .as_ref()
            .filter(|(id, _)| self.selected() == Some(id))
        {
            Some(
                h_flex()
                    .w_full()
                    .justify_center()
                    .pt(px(28.))
                    .child(text(13., 400, cx.theme().muted_foreground, words.clone()))
                    .into_any_element(),
            )
        } else if let Some(card) = self.shown_card() {
            Some(card.into_any_element())
        } else {
            self.fetching.is_some().then(|| self.skeleton_card(cx))
        };
        div()
            .relative()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .when(!self.triage, |v| {
                v.h_full().border_l_1().border_color(border)
            })
            .when_some(body, |s, body| {
                s.child(
                    div()
                        .id(if let Some(a) = &self.ask {
                            SharedString::from(format!("ask-scroll-{}", a.read(cx).row().id))
                        } else if let Some((b, id, _)) = &self.event_card {
                            SharedString::from(format!("event-scroll-{b}-{id}"))
                        } else {
                            SharedString::from("card-scroll")
                        })
                        .absolute()
                        .top(px(if self.triage { 0. } else { BAR_HEIGHT }))
                        .left_0()
                        .right_0()
                        .bottom_0()
                        .overflow_y_scroll()
                        .when_some(self.shown_card(), |s, c| s.track_scroll(&c.read(cx).scroll))
                        .child(body),
                )
            })
            .into_any_element()
    }

    /// An empty Inbox: the bar, and in the content's optical centre what it means.
    fn empty(
        &self,
        shows: &Shows,
        narrow: bool,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let states = States::current(cx);
        let now = Clock::current(cx);
        let tz = TimeZone::system();
        let store = Store::global(cx);
        let (summary, bridges) = store
            .as_ref()
            .map(|s| {
                let s = s.read(cx);
                (
                    s.inbox().map(|i| i.summary.clone()).unwrap_or_default(),
                    s.bridges().to_vec(),
                )
            })
            .unwrap_or_default();
        let paragraph = |words: String| {
            text(13., 400, theme.muted_foreground, words)
                .max_w(px(360.))
                .text_center()
        };
        let block = v_flex().items_center().gap(px(4.)).mt(px(-96.));
        let block = match shows {
            Shows::Quiet => block
                .child(icon("circle-check", 28, states.good.foreground.0).mb(px(12.)))
                .child(text(15., 600, theme.foreground, "Nothing needs you"))
                .child(paragraph(words::watching(&summary, now, &tz))),
            Shows::Behind => block
                .child(icon("circle-dashed", 28, states.degraded.foreground.0).mb(px(12.)))
                .child(text(
                    15.,
                    600,
                    theme.foreground,
                    words::behind_title(&summary.behind, &bridges),
                ))
                .child(paragraph(words::behind_line(
                    &summary.behind,
                    &bridges,
                    now,
                )))
                .child(
                    div().mt(px(16.)).child(
                        ui::button(
                            "view-bridges",
                            "View bridges",
                            ButtonKind::Secondary,
                            ButtonHeight::Main,
                            ButtonState::Ready,
                            cx,
                        )
                        .on_click(|_, window, cx| {
                            window.dispatch_action(Box::new(OpenBridges), cx);
                        }),
                    ),
                ),
            Shows::Unreadable(words) => block
                .child(icon("circle-x", 28, states.failed.foreground.0).mb(px(12.)))
                .child(text(15., 600, theme.foreground, words.clone())),
            Shows::Offline => block.child(paragraph(
                "The Inbox shows once Armageddon is running".to_owned(),
            )),
            Shows::Loading | Shows::List => block,
        };
        v_flex()
            .size_full()
            .debug_selector(|| "inbox-empty".into())
            .child(self.filter_bar(window, cx).w(px(if narrow {
                NARROW_LIST_WIDTH
            } else {
                LIST_WIDTH
            })))
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .items_center()
                    .justify_center()
                    .px(px(40.))
                    .child(block),
            )
            .into_any_element()
    }
}

/// Keeps an edit left unapproved on `card` as its draft, and saves it: `proposals.save_draft`,
/// its answer put in the row.
/// The window closing keeps an edit left unapproved, as moving away does: nothing is left to
/// read it again.
fn keep_draft_on_close(card: &Entity<Card>, cx: &mut App) {
    let Some(save): Option<SaveDraft> = card.update(cx, |card, cx| card.keep_draft(cx)) else {
        return;
    };
    let Some(store) = Store::global(cx) else {
        return;
    };
    let mark = store.read(cx).inbox().map_or(0, |i| i.mark());
    let call = store.update(cx, |store, _| store.call(&save));
    cx.spawn(async move |cx| {
        if let Ok(brief) = call.await {
            store.update(cx, |store, cx| store.answer_row(brief, mark, cx));
        }
    })
    .detach();
}

/// Whether a row of the Inbox counts down now.
fn counting_down(cx: &App) -> bool {
    Store::global(cx)
        .and_then(|s| {
            s.read(cx).inbox().map(|i| {
                i.rows
                    .iter()
                    .any(|r| matches!(r.state, ProposalState::CountingDown { .. }))
            })
        })
        .unwrap_or(false)
}

impl Focusable for InboxView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for InboxView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.focus_list) {
            self.focus.focus(window, cx);
        }
        let shows = self.showing(cx);
        let edit = self
            .shown_card()
            .and_then(|c| Some((c.entity_id(), c.read(cx).edit_target(cx)?)));
        self.age(cx);
        let narrow = crate::shell::Shell::is_narrow(window);
        self.tick(counting_down(cx), cx);
        let content = match &shows {
            Shows::List if self.triage => self.one_card(window, cx),
            Shows::List => h_flex()
                .size_full()
                .child(self.list(narrow, window, cx))
                .child(self.card_pane(false, cx))
                .into_any_element(),
            Shows::Loading => h_flex()
                .size_full()
                .child(self.skeleton_list(narrow, cx))
                .child(self.card_pane(true, cx))
                .into_any_element(),
            other => self.empty(other, narrow, window, cx),
        };
        let target = self.investigation_target(cx);
        let preference = self
            .shown_card()
            .and_then(|card| card.read(cx).preference_target(card.entity_id(), cx));
        // With no rows, the content itself takes the list's focus, so the window's keys still
        // reach the shell.
        div()
            .id("inbox")
            .relative()
            .size_full()
            .when(shows != Shows::List, |s| s.track_focus(&self.focus))
            .on_key_down(
                cx.listener(move |this, key: &gpui::KeyDownEvent, window, cx| {
                    if this.filters.menu {
                        if !this.writing_answer(cx) {
                            ui::menu_key(key, &this.filters.options, window, cx);
                        }
                        return;
                    }
                    if let Some(target) = preference {
                        this.preference_key(target, key, window, cx);
                    }
                    if !this.shown_card().is_some_and(|c| c.read(cx).menu_open()) {
                        this.approval_key(key, window, cx);
                    }
                    if let Some(target) = target {
                        this.investigate_key(target, key, window, cx);
                    }
                }),
            )
            .when(self.filters.menu, |v| {
                v.on_action(cx.listener(|v, _: &keys::FocusNext, w, cx| v.move_option(true, w, cx)))
                    .on_action(
                        cx.listener(|v, _: &keys::FocusPrevious, w, cx| {
                            v.move_option(false, w, cx)
                        }),
                    )
            })
            .on_action(cx.listener(Self::dismiss))
            .on_action(cx.listener(|this, _: &NextCard, w, cx| this.navigate(1, w, cx)))
            .on_action(cx.listener(|this, _: &PreviousCard, w, cx| this.navigate(-1, w, cx)))
            .on_action(cx.listener(|this, _: &OpenCard, w, cx| this.open(w, cx)))
            .on_action(cx.listener(move |this, _: &EditCard, window, cx| {
                if let Some((id, target)) = edit
                    && let Some(card) = this.shown_card()
                    && card.entity_id() == id
                {
                    card.update(cx, |card, cx| card.begin_edit(target, window, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleDetails, _, cx| {
                if let Some(card) = this.shown_card() {
                    card.update(cx, |card, cx| card.toggle_details(cx));
                }
            }))
            .on_action(cx.listener(|this, _: &CancelCountdown, _, cx| {
                this.act(Act::CancelCountdown, cx);
            }))
            .child(content)
            .when(self.filters.menu, |v| v.child(self.filter_menu(narrow, cx)))
    }
}

#[cfg(test)]
#[path = "list_acts_tests.rs"]
mod acts_tests;

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::path::Path;
    use std::rc::Rc;

    use gpui::{TestAppContext, VisualTestContext, size};

    use super::*;
    use crate::api::store::StoreHandle;
    use crate::keys::{GoAgents, GoInbox};
    use crate::shell::{Place, Row, Shell};

    fn fixture(name: &str) -> crate::fixture::Fixture {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/app");
        crate::fixture::load(&dir.join(name)).unwrap()
    }

    /// The main window on fixture `name`'s store, as the app opens it.
    fn opened<'a>(
        name: &str,
        change: impl FnOnce(&mut crate::fixture::Api),
        cx: &'a mut TestAppContext,
    ) -> (Entity<Shell>, &'a mut VisualTestContext) {
        let mut f = fixture(name);
        change(&mut f.api);
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::init(cx).unwrap();
            keys::bind(cx);
            cx.set_global(Clock::Fixed(f.now));
            let store = cx.new(|_| Store::fixture(f.api, f.now));
            cx.set_global(StoreHandle(store));
        });
        let snapshot = f.snapshot;
        let mut shell = None;
        let (_, cx) = cx.add_window_view(|window, cx| {
            let s = crate::app::main_shell(snapshot, window, cx);
            shell = Some(s.clone());
            gpui_component::Root::new(s, window, cx)
        });
        cx.simulate_resize(size(px(1440.), px(900.)));
        cx.run_until_parked();
        (shell.unwrap(), cx)
    }

    fn inbox(shell: &Entity<Shell>, cx: &mut VisualTestContext) -> Entity<InboxView> {
        cx.update(|_, cx| shell.read(cx).inbox().clone())
    }

    fn selected(shell: &Entity<Shell>, cx: &mut VisualTestContext) -> Option<String> {
        let inbox = inbox(shell, cx);
        cx.update(|_, cx| inbox.read(cx).selected().map(|id| id.to_string()))
    }

    fn id(n: u8) -> String {
        format!("prop_01JFP00000000000000000000{n}")
    }

    /// Frame `inbox`'s order from the local API's rows: the countdown in no workstream first,
    /// with no head. The 11:21 ask puts Checkout before PAY-42. Suggestions come last.
    #[test]
    fn loose_first_then_groups_by_newest_then_suggestions() {
        let f = fixture("cards.json");
        let inbox = InboxState::snapshot(f.api.inbox.unwrap(), None);
        let row = |n| Entry::Row(RowId::Proposal(id(n).parse().unwrap()));
        let ask = &inbox.asks[0];
        let group = |s: &str, n| {
            Entry::Workstream(
                inbox
                    .rows
                    .iter()
                    .filter_map(|r| r.workstream.as_ref())
                    .find(|w| w.title == s)
                    .unwrap()
                    .id
                    .clone(),
                s.to_owned(),
                n,
            )
        };
        assert_eq!(
            entries(&inbox),
            [
                row(5),
                group("Checkout latency after v2.31.0", 2),
                Entry::Row(RowId::Ask(ask.session.clone(), ask.id.clone())),
                row(4),
                group("PAY-42 Refund rounding", 2),
                row(1),
                row(2),
                group("Review: pay/api!118 retry budget", 1),
                row(3),
                Entry::Group("Suggestions".into()),
                row(6),
                row(7),
                row(8),
            ]
        );
        let mut more = inbox.clone();
        more.more = 34;
        assert_eq!(entries(&more).last(), Some(&Entry::More(34)));
        assert_eq!(words::more(34), "34 older");
        more.asks_more = 2;
        assert_eq!(entries(&more).last(), Some(&Entry::More(36)));
        more.asks[0].asked_at = more
            .rows
            .iter()
            .find(|r| r.id.as_str() == id(4))
            .unwrap()
            .created_at;
        let tied = entries(&more);
        let i = tied.iter().position(|r| r == &row(4)).unwrap();
        assert_eq!(
            tied[i + 1],
            Entry::Row(RowId::Ask(ask.session.clone(), ask.id.clone()))
        );
    }

    /// The list has the window's first focus: J and Down go to the next card at once, K and Up
    /// back, with no click or Tab first.
    #[gpui::test]
    fn the_list_has_the_first_focus_and_j_and_k_move(cx: &mut TestAppContext) {
        let (shell, cx) = opened("cards.json", |_| {}, cx);
        assert_eq!(selected(&shell, cx), Some(id(5)), "the first row, at once");
        cx.simulate_keystrokes("j");
        assert!(cx.debug_bounds("allow-once").is_some());
        cx.simulate_keystrokes("down j");
        assert_eq!(selected(&shell, cx), Some(id(1)));
        cx.simulate_keystrokes("k up");
        assert!(cx.debug_bounds("allow-once").is_some());
        cx.simulate_keystrokes("k k");
        assert_eq!(selected(&shell, cx), Some(id(5)), "stops at the top");
        cx.run_until_parked();
        let inbox = inbox(&shell, cx);
        let card = cx.update(|_, cx| {
            inbox
                .read(cx)
                .card()
                .map(|c| c.read(cx).proposal().brief.id.to_string())
        });
        assert_eq!(card, Some(id(5)), "the card follows the selection");
    }

    /// The selected row is painted with the selected colour as written, opaque, not the theme's
    /// list_active (capped at 0.2 alpha): the frames' (233,233,237) light and (44,44,47) dark.
    /// Its focus ring's gap is that colour too.
    #[gpui::test]
    fn the_selected_row_is_painted_opaque_as_the_frame(cx: &mut TestAppContext) {
        let (_, cx) = opened("cards.json", |_| {}, cx);
        cx.simulate_keystrokes("j");
        cx.run_until_parked();
        let selected = cx.update(|_, cx| States::current(cx).selected_row.0);
        assert!((selected.a - 1.).abs() < 1e-6);
        assert_eq!(
            crate::ui::tests::fill(cx, "inbox-selected-row"),
            Some(selected)
        );
        let (gap, _, _) = crate::ui::tests::outline(cx, "inbox-selected-row", 2.).expect("the gap");
        assert_eq!(gap, selected);
    }

    /// A click on the sidebar's Inbox row gives the list the keys: J moves on at once.
    #[gpui::test]
    fn a_click_on_the_sidebars_inbox_gives_the_list_the_keys(cx: &mut TestAppContext) {
        let (shell, cx) = opened("cards.json", |_| {}, cx);
        assert_eq!(selected(&shell, cx), Some(id(5)));
        let at = cx.debug_bounds("sidebar-row-0").unwrap().center();
        cx.simulate_click(at, gpui::Modifiers::none());
        cx.run_until_parked();
        cx.simulate_keystrokes("j");
        assert!(cx.debug_bounds("allow-once").is_some());
    }

    /// The keys on a workstream's row in the wide sidebar stay there when the window goes to the
    /// back and comes forward again, as a window keeps its focus.
    #[gpui::test]
    fn a_sidebar_row_keeps_its_keys_across_activation(cx: &mut TestAppContext) {
        let (shell, cx) = opened("cards.json", |_| {}, cx);
        let workstream = cx.update(|_, cx| {
            let shell = shell.read(cx);
            let ix = shell
                .rows()
                .iter()
                .position(|r| matches!(r, Row::Place(Place::Workstream(_))))
                .unwrap();
            shell.row_focus(ix)
        });
        cx.update(|window, cx| workstream.focus(window, cx));
        cx.deactivate_window();
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        assert!(cx.update(|window, _| workstream.is_focused(window)));
        cx.simulate_keystrokes("j");
        assert_eq!(selected(&shell, cx), Some(id(5)));
    }

    /// The narrow overlay holds the keys, and still holds them when the window comes back.
    #[gpui::test]
    fn the_overlay_keeps_its_keys_across_activation(cx: &mut TestAppContext) {
        let (shell, cx) = opened("cards.json", |_| {}, cx);
        cx.simulate_resize(gpui::size(gpui::px(1024.), gpui::px(680.)));
        cx.run_until_parked();
        cx.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-alt-s"
        } else {
            "ctrl-alt-s"
        });
        cx.run_until_parked();
        let before = selected(&shell, cx);
        cx.simulate_keystrokes("j");
        assert_eq!(selected(&shell, cx), before, "the overlay holds the keys");
        cx.deactivate_window();
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        cx.simulate_keystrokes("j");
        cx.run_until_parked();
        assert_eq!(selected(&shell, cx), before);
    }

    /// The gear, and the health row (Settings → Bridges), leave the keys with the Inbox's list
    /// as they open Settings: when Settings closes and this window comes back, J moves.
    #[gpui::test]
    fn settings_opened_from_the_sidebar_leaves_the_keys_with_the_list(cx: &mut TestAppContext) {
        let (shell, cx) = opened("cards.json", |_| {}, cx);
        for (row, want) in [(Row::Settings, None), (Row::Health, Some(id(4)))] {
            let ix = cx.update(|_, cx| shell.read(cx).rows().iter().position(|r| *r == row));
            let ix = ix.expect("the row");
            let at = cx
                .debug_bounds(format!("sidebar-row-{ix}").leak())
                .unwrap()
                .center();
            cx.simulate_click(at, gpui::Modifiers::none());
            cx.run_until_parked();
            cx.deactivate_window();
            cx.update(|window, _| window.activate_window());
            cx.run_until_parked();
            cx.simulate_keystrokes("j");
            assert_eq!(selected(&shell, cx), want, "{row:?}");
            assert_eq!(cx.debug_bounds("allow-once").is_some(), want.is_none());
        }
    }

    /// Enter gives the card the keys; Esc gives them back to the list.
    #[gpui::test]
    fn enter_opens_the_card_and_esc_comes_back(cx: &mut TestAppContext) {
        let (shell, cx) = opened("cards.json", |_| {}, cx);
        let inbox = inbox(&shell, cx);
        cx.simulate_keystrokes("j j j");
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        let in_card = cx.update(|window, cx| {
            let card = inbox.read(cx).card().unwrap().clone();
            card.focus_handle(cx).is_focused(window)
        });
        assert!(in_card);
        cx.simulate_keystrokes("j");
        assert_eq!(selected(&shell, cx), Some(id(1)), "J is the list's");
        cx.simulate_keystrokes("escape");
        let in_list = cx.update(|window, cx| inbox.read(cx).list_focus().is_focused(window));
        assert!(in_list);
        cx.simulate_keystrokes("j");
        assert_eq!(selected(&shell, cx), Some(id(2)));
    }

    /// The countdown row redraws once a second while the Inbox shows, and not while you are
    /// elsewhere.
    #[gpui::test]
    fn a_countdown_ticks_only_while_the_inbox_shows(cx: &mut TestAppContext) {
        let (shell, cx) = opened("cards.json", |_| {}, cx);
        let inbox = inbox(&shell, cx);
        let ticks = Rc::new(Cell::new(0));
        let counted = ticks.clone();
        let _counting =
            cx.update(|_, cx| cx.observe(&inbox, move |_, _| counted.set(counted.get() + 1)));
        let three = |cx: &mut VisualTestContext| {
            ticks.set(0);
            for _ in 0..3 {
                cx.executor().advance_clock(TICK);
                cx.run_until_parked();
            }
            ticks.get()
        };
        assert_eq!(three(cx), 3);
        cx.dispatch_action(GoAgents);
        cx.run_until_parked();
        assert_eq!(three(cx), 0, "away");
        cx.dispatch_action(GoInbox);
        cx.run_until_parked();
        assert_eq!(three(cx), 3, "back");
    }

    /// With no row counting down, nothing ticks.
    #[gpui::test]
    fn no_countdown_no_ticks(cx: &mut TestAppContext) {
        let (shell, cx) = opened(
            "cards.json",
            |api| {
                if let Some(inbox) = &mut api.inbox {
                    inbox
                        .rows
                        .retain(|r| !matches!(r.state, ProposalState::CountingDown { .. }));
                }
            },
            cx,
        );
        let inbox = inbox(&shell, cx);
        cx.executor().advance_clock(TICK * 3);
        cx.run_until_parked();
        assert!(!cx.update(|_, cx| inbox.read(cx).ticking()));
    }

    fn shows_in(name: &str, cx: &mut TestAppContext) -> Shows {
        let (_, cx) = opened(name, |_| {}, cx);
        cx.update(|_, cx| shows(Store::global(cx).unwrap().read(cx)))
    }

    #[gpui::test]
    fn nothing_waiting_and_every_source_fresh_is_quiet(cx: &mut TestAppContext) {
        assert_eq!(shows_in("inbox-quiet.json", cx), Shows::Quiet);
    }

    #[gpui::test]
    fn nothing_waiting_with_a_source_behind_is_never_quiet(cx: &mut TestAppContext) {
        assert_eq!(shows_in("inbox-behind.json", cx), Shows::Behind);
    }

    #[gpui::test]
    fn an_agents_ask_alone_is_never_quiet(cx: &mut TestAppContext) {
        let golden = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/local_api/topics/inbox.json");
        let golden: serde_json::Value =
            serde_json::from_slice(&std::fs::read(golden).unwrap()).unwrap();
        let asks = golden["response"]["result"]["snapshot"]["asks"].clone();
        let (_, cx) = opened(
            "inbox-quiet.json",
            |api| {
                let inbox = api.inbox.as_mut().unwrap();
                inbox.asks = serde_json::from_value(asks).unwrap();
                inbox.summary.needs_you = 1;
            },
            cx,
        );
        assert_eq!(
            cx.update(|_, cx| shows(Store::global(cx).unwrap().read(cx))),
            Shows::List
        );
    }

    #[gpui::test]
    fn no_snapshot_yet_is_loading(cx: &mut TestAppContext) {
        assert_eq!(shows_in("inbox-loading.json", cx), Shows::Loading);
    }

    #[gpui::test]
    fn rows_are_the_list(cx: &mut TestAppContext) {
        assert_eq!(shows_in("cards.json", cx), Shows::List);
    }

    fn sample_needs_you_event(
        bridge: &str,
        id: &str,
        triaged_at: &str,
        workstream: Option<WorkstreamId>,
    ) -> NeedsYouEvent {
        NeedsYouEvent {
            bridge: bridge.parse().unwrap(),
            event_id: id.parse().unwrap(),
            event_revision: 1,
            occurred_at: "2026-12-15T10:00:00Z".parse().unwrap(),
            triaged_at: triaged_at.parse().unwrap(),
            subject: id.parse().unwrap(),
            title: format!("Event {id}"),
            summary: format!("Summary for {id}"),
            workstream,
            reason: "Needs direct attention".into(),
            playbook: None,
            runs: Vec::new(),
        }
    }

    #[gpui::test]
    fn a_needs_you_event_or_events_more_is_never_quiet(cx: &mut TestAppContext) {
        let event =
            sample_needs_you_event("source-a", "source-a:msg:1", "2026-12-15T11:20:00Z", None);
        let (_, cx) = opened(
            "inbox-quiet.json",
            |api| {
                let inbox = api.inbox.as_mut().unwrap();
                inbox.events = vec![event.clone()];
                inbox.summary.needs_you = 1;
            },
            cx,
        );
        assert_eq!(
            cx.update(|_, cx| shows(Store::global(cx).unwrap().read(cx))),
            Shows::List
        );
        assert!(cx.debug_bounds("event-triage-card").is_some());
    }

    #[gpui::test]
    fn events_more_alone_is_never_quiet(cx: &mut TestAppContext) {
        let (_, cx) = opened(
            "inbox-quiet.json",
            |api| {
                let inbox = api.inbox.as_mut().unwrap();
                inbox.events_more = 2;
                inbox.summary.needs_you = 2;
            },
            cx,
        );
        assert_eq!(
            cx.update(|_, cx| shows(Store::global(cx).unwrap().read(cx))),
            Shows::List
        );
    }

    #[test]
    fn visible_entries_groups_known_workstream_events_and_counts_events_more() {
        let ws_known: WorkstreamId = "ws_01JFW0000000000000000KNOWN".parse().unwrap();
        let ws_unknown: WorkstreamId = "ws_01JFW00000000000000UNKNOWN".parse().unwrap();
        let ev_loose = sample_needs_you_event(
            "source-a",
            "source-a:msg:loose",
            "2026-12-15T11:25:00Z",
            Some(ws_unknown),
        );
        let ev_grouped_old = sample_needs_you_event(
            "source-a",
            "source-a:msg:old",
            "2026-12-15T11:10:00Z",
            Some(ws_known.clone()),
        );
        let ev_grouped_new = sample_needs_you_event(
            "source-a",
            "source-a:msg:new",
            "2026-12-15T11:20:00Z",
            Some(ws_known.clone()),
        );

        let mut raw = armageddon_proto::local_api::inbox::Inbox::new(
            Vec::new(),
            1,
            armageddon_proto::local_api::inbox::Summary::default(),
        );
        raw.asks_more = 2;
        raw.events = vec![
            ev_grouped_old.clone(),
            ev_loose.clone(),
            ev_grouped_new.clone(),
        ];
        raw.events_more = 3;
        let state = InboxState::snapshot(raw, None);

        let mut titles = HashMap::new();
        titles.insert(ws_known.clone(), "Release coordination".to_owned());

        let got = entries_with_workstreams(&state, &titles);
        assert_eq!(
            got,
            vec![
                Entry::Row(RowId::Event(ev_loose.bridge, ev_loose.event_id)),
                Entry::Workstream(ws_known, "Release coordination".to_owned(), 2),
                Entry::Row(RowId::Event(ev_grouped_new.bridge, ev_grouped_new.event_id)),
                Entry::Row(RowId::Event(ev_grouped_old.bridge, ev_grouped_old.event_id)),
                Entry::More(6),
            ]
        );
    }
}
