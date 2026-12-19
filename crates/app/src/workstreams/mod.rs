//! One visit owns one workstream (or the list). The sidebar's positions
//! never identify a read, a decision or a write.
mod board;
pub(crate) mod create;
mod forms;
mod lines;
mod page;
#[cfg(test)]
mod tests;
mod timeline;
mod words;
pub(crate) use words::state as state_label;

use crate::agents::words::{self as agent, visible};
use crate::api::{client::CallError, store::Store, words::call_error};
use crate::clock::Clock;
use crate::inbox::replay::{ReplayEvent, ReplayPanel};
use crate::inbox::triage_audit::{AuditEvent, EventTriageInspector};
use crate::inbox::{list::RowId, look, markdown};
use crate::theme::States;
use crate::ui::{self, ButtonHeight, ButtonKind, ButtonState, StyledExt as _, button, icon, text};
use armageddon_proto::local_api::{
    Capability, Cursor, SessionId, Topic, WorkstreamId, agents::asks::AskRow,
    proposals::ProposalBrief, workstreams::*,
};
use armageddon_proto::{BridgeId, EventId, OpaqueId, Timestamp};
use forms::Form;
use gpui::{
    App, Context, Entity, FocusHandle, ScrollHandle, SharedString, Window, div, prelude::*, px,
};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};

#[derive(Clone, Copy, PartialEq, Eq)]
struct Version {
    connection: u64,
    sequence: u64,
}

// Ignore heartbeats and unrelated bridges. A changed registration or account
// for an unread row invalidates the page that supplied the mark button.
type Accounts = std::collections::HashMap<BridgeId, (Timestamp, Option<OpaqueId>)>;

fn account(b: &armageddon_proto::local_api::Bridge) -> (Timestamp, Option<&OpaqueId>) {
    let id = b
        .hello
        .as_ref()
        .and_then(|h| h.account.as_ref())
        .map(|a| &a.id);
    (b.registered_at, id)
}

fn accounts(cx: &App) -> Option<Accounts> {
    let store = Store::global(cx)?;
    let s = store.read(cx);
    s.has_bridges_snapshot().then(|| {
        s.bridges()
            .iter()
            .map(|b| {
                let (at, id) = account(b);
                (b.id.clone(), (at, id.cloned()))
            })
            .collect()
    })
}

fn same_accounts(page: &Workstream, before: Option<&Accounts>, cx: &App) -> bool {
    let Some(store) = Store::global(cx) else {
        return false;
    };
    let s = store.read(cx);
    if !s.has_bridges_snapshot() {
        return before.is_none();
    }
    let Some(old) = before else { return false };
    page.since_looked.iter().all(|row| {
        let current = s.bridges().iter().find(|b| b.id == row.bridge).map(account);
        current == old.get(&row.bridge).map(|(at, id)| (*at, id.as_ref()))
    })
}

fn version(cx: &App) -> Option<Version> {
    let store = Store::global(cx)?;
    let c = store.read(cx).client();
    if !c.has_snapshot(&Topic::Workstreams) {
        return None;
    }
    Some(Version {
        connection: c.connection()?,
        sequence: c.seq(&Topic::Workstreams)?,
    })
}

#[derive(Clone, PartialEq)]
pub(crate) enum Decision {
    Proposal(Box<ProposalBrief>),
    Ask(Box<AskRow>),
}
impl Decision {
    pub(crate) fn id(&self) -> RowId {
        match self {
            Self::Proposal(p) => RowId::Proposal(p.id.clone()),
            Self::Ask(a) => RowId::Ask(a.session.clone(), a.id.clone()),
        }
    }
}

pub(crate) enum Open {
    New,
    Index,
    Card(WorkstreamId, u64),
    Workstream(WorkstreamId),
    Inbox(Decision),
    Agent(u64, crate::agents::links::Target),
    Session(SessionId),
}

pub(crate) struct Workstreams {
    pub focus: FocusHandle,
    pub id: Option<WorkstreamId>,
    scroll: ScrollHandle,
    board: board::Board,
    new_button: FocusHandle,
    done_button: FocusHandle,
    /// The Move to menu's items: the two lanes a card isn't in.
    menu_items: Vec<FocusHandle>,
    menu_area: FocusHandle,
    page: Option<Workstream>,
    accounts: Option<Accounts>,
    observed: Option<Version>,
    loaded: Option<Version>,
    reading: bool,
    refresh: bool,
    read_error: Option<String>,
    generation: u64,
    history: timeline::History,
    triage_inspector: Option<(
        &'static str,
        BridgeId,
        EventId,
        Entity<EventTriageInspector>,
    )>,
    _triage_sub: Option<gpui::Subscription>,
    replay_panel: Option<Entity<ReplayPanel>>,
    _replay_sub: Option<gpui::Subscription>,
    menu: bool,
    form: Option<Form>,
    busy: bool,
    held: bool,
    issue: Option<String>,
}

impl gpui::EventEmitter<Open> for Workstreams {}

impl Workstreams {
    pub(crate) fn editing(&self) -> bool {
        self.form.is_some() || self.busy || self.menu
    }
    pub(crate) fn new(
        id: Option<WorkstreamId>,
        mut board: board::Board,
        cx: &mut Context<Self>,
    ) -> Self {
        let page = board.resume(id.as_ref(), cx);
        let mut v = Self {
            focus: cx.focus_handle(),
            id,
            scroll: ScrollHandle::new(),
            board,
            new_button: cx.focus_handle().tab_stop(true),
            done_button: cx.focus_handle().tab_stop(true),
            menu_items: crate::ui::menu_items(2, cx),
            menu_area: cx.focus_handle(),
            page,
            accounts: None,
            observed: None,
            loaded: None,
            reading: false,
            refresh: false,
            read_error: None,
            generation: 0,
            history: Default::default(),
            triage_inspector: None,
            _triage_sub: None,
            replay_panel: None,
            _replay_sub: None,
            menu: false,
            form: None,
            held: false,
            busy: false,
            issue: None,
        };
        if let Some(s) = Store::global(cx) {
            cx.observe(&s, |v, _, cx| v.follow(cx)).detach();
            v.observed = version(cx);
            v.reload(cx);
        }
        v
    }
    pub(super) fn inspect_event(
        &mut self,
        section: &'static str,
        bridge: BridgeId,
        event_id: EventId,
        cx: &mut Context<Self>,
    ) {
        if let Some((s, b, id, _)) = &self.triage_inspector
            && *s == section
            && *b == bridge
            && *id == event_id
        {
            self.triage_inspector = None;
            self._triage_sub = None;
            cx.notify();
            return;
        }
        let inspector = cx
            .new(|cx| EventTriageInspector::for_event(bridge.clone(), event_id.clone(), true, cx));
        self._triage_sub = Some(
            cx.subscribe(&inspector, |this, source, act: &AuditEvent, cx| {
                if !this
                    .triage_inspector
                    .as_ref()
                    .is_some_and(|(_, _, _, e)| e == &source)
                {
                    return;
                }
                match act {
                    AuditEvent::OpenSession(session) => {
                        cx.emit(Open::Session(session.clone()));
                    }
                    AuditEvent::OpenWorkstream(ws_id) => {
                        if this.id.as_ref() != Some(ws_id) {
                            cx.emit(Open::Workstream(ws_id.clone()));
                        }
                    }
                    AuditEvent::CreateWorkstream => {
                        cx.emit(Open::New);
                    }
                    AuditEvent::Close => {
                        this.triage_inspector = None;
                        this._triage_sub = None;
                        cx.notify();
                    }
                }
            }),
        );
        self.triage_inspector = Some((section, bridge, event_id, inspector));
        cx.notify();
    }

    pub(super) fn toggle_timeline_replay(&mut self, cx: &mut Context<Self>) {
        if self.replay_panel.is_some() {
            self.replay_panel = None;
            self._replay_sub = None;
            cx.notify();
            return;
        }
        let mut events = Vec::new();
        let items: &[TimelineItem] = if self.history.filter.is_some() {
            &self.history.items[..]
        } else if let Some(page) = &self.page {
            &page.timeline[..page.timeline.len().min(3)]
        } else {
            &[]
        };
        for item in items {
            if let TimelineItem::Event { event } = item {
                events.push(armageddon_proto::local_api::triage::EventRef {
                    bridge: event.bridge.clone(),
                    id: event.event.id.clone(),
                });
            }
        }
        let panel = cx.new(|cx| ReplayPanel::for_workstream(events, cx));
        self._replay_sub = Some(cx.subscribe(
            &panel,
            |this, _, event: &ReplayEvent, cx| match event {
                ReplayEvent::OpenSession(session) => {
                    cx.emit(Open::Session(session.clone()));
                }
                ReplayEvent::Close => {
                    this.replay_panel = None;
                    this._replay_sub = None;
                    cx.notify();
                }
            },
        ));
        self.replay_panel = Some(panel);
        cx.notify();
    }

    pub fn may_leave(&mut self, cx: &mut Context<Self>) -> bool {
        if self.form.is_some() || self.busy {
            self.issue = Some(
                if self.busy {
                    "Wait for this change to finish."
                } else {
                    "Save or cancel this change first."
                }
                .into(),
            );
            cx.notify();
            return false;
        }
        true
    }
    pub fn missing(&mut self, cx: &mut Context<Self>) {
        self.issue = Some("That decision isn't available. Check the Inbox and Focus.".into());
        self.reload(cx);
    }
    pub(crate) fn current_head(&self, cx: &App) -> Option<&WorkstreamHead> {
        let head = &self.page.as_ref()?.head;
        (self.fresh(cx) && self.id.as_ref() == Some(&head.id)).then_some(head)
    }
    pub fn fresh(&self, cx: &App) -> bool {
        self.loaded.is_some() && self.loaded == version(cx) && !self.reading
    }
    fn can_change(&self, cx: &App) -> bool {
        self.fresh(cx)
            && !self.busy
            && self
                .page
                .as_ref()
                .is_some_and(|p| p.head.state != WorkstreamState::Archived)
            && Store::global(cx).is_some_and(|s| s.read(cx).can(Capability::Operate))
    }

    fn follow(&mut self, cx: &mut Context<Self>) {
        let next = version(cx);
        if next != self.observed
            || self.loaded.is_some()
                && self
                    .page
                    .as_ref()
                    .is_some_and(|p| !same_accounts(p, self.accounts.as_ref(), cx))
        {
            self.observed = next;
            self.reload(cx);
        }
        cx.notify();
    }
    // More than one push can arrive during a read. Keep a single trailing
    // refresh and discard the answer at the older version, even after reconnect.
    fn reload(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        self.loaded = None;
        self.menu = false;
        self.read_error = None;
        self.generation += 1;
        if self.id.is_none() {
            self.issue = None;
            self.board.sync(cx);
        }
        if self.reading {
            self.refresh = true;
            return;
        }
        let Some(stamp) = version(cx) else { return };
        let Some(s) = Store::global(cx) else { return };
        if self.id.is_none() && !self.board.expanded {
            self.loaded = Some(stamp);
            return;
        }
        self.reading = true;
        let id = self.id.clone();
        let sources = accounts(cx);
        let call = s.update(cx, |s, _| match &id {
            Some(id) => futures::future::Either::Left(s.call(&GetWorkstream { id: id.clone() })),
            None => futures::future::Either::Right(s.call(&ListWorkstreams { include_done: true })),
        });
        cx.spawn(async move |this, cx| {
            use futures::future::Either;
            let result = match call {
                Either::Left(get) => get.await.map(Either::Left),
                Either::Right(list) => list.await.map(Either::Right),
            };
            this.update(cx, |v, cx| {
                v.reading = false;
                if std::mem::take(&mut v.refresh) || version(cx) != Some(stamp) {
                    v.reload(cx);
                    return;
                }
                match result {
                    Ok(Either::Left(page)) if Some(&page.head.id) == id.as_ref() => {
                        if !same_accounts(&page, sources.as_ref(), cx) {
                            v.reload(cx);
                            return;
                        }
                        v.accounts = sources;
                        v.page = Some(page);
                        v.loaded = Some(stamp);
                        if let Some(filter) = v.history.filter {
                            v.timeline(filter, false, cx);
                        }
                    }
                    Ok(Either::Left(_)) => {
                        v.read_error = Some("Couldn't verify this workstream.".into())
                    }
                    Ok(Either::Right(list)) => {
                        v.board.include(stamp, list, cx);
                        v.generation += 1;
                        v.loaded = Some(stamp);
                    }
                    Err(e) => v.read_error = Some(call_error(&e).into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}
