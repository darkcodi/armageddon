//! Typed, read-only links between a session, the workstream and the
//! findings it produced. Neither a title nor a list index is an address.
use super::{Agents, Session, live, session};
use crate::{api::store::Store, inbox::list, ui::StyledExt as _};
use armageddon_proto::local_api::{
    Capability, SessionId, Topic, WorkstreamId,
    agents::{
        SessionBrief, SessionState,
        transcript::{Entry, EntryWhat, OutcomeStatus, ToolCall},
    },
    proposals::{AgentRole, Proposal, ProposalBrief, ProposalState, Provenance, What},
};
use gpui::{App, Context, EntityId, EventEmitter, SharedString, prelude::*};
use gpui_component::ActiveTheme as _;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Target {
    pub id: SessionId,
    role: AgentRole,
    stream: Option<WorkstreamId>,
    connection: u64,
    list_epoch: u64,
}

impl Target {
    fn new(
        id: &SessionId,
        role: AgentRole,
        stream: Option<WorkstreamId>,
        cx: &App,
    ) -> Option<Self> {
        let store = Store::global(cx)?;
        let s = store.read(cx);
        let client = s.client();
        if !s.can(Capability::Read) || !client.has_snapshot(&Topic::Agents) || live::blocked(id, cx)
        {
            return None;
        }
        let link = Self {
            id: id.clone(),
            role,
            stream,
            connection: client.connection()?,
            list_epoch: client.sessions.list_epoch,
        };
        // The list is bounded. An omitted session can still be read by
        // packet ID. A contradictory loaded head vetoes the link.
        let list = client.sessions.list.as_ref()?;
        list.current
            .iter()
            .chain(&list.earlier)
            .filter(|h| h.id == *id)
            .all(|h| link.matches(h))
            .then_some(link)
    }

    pub fn head(head: &SessionBrief, cx: &App) -> Option<Self> {
        let target = Self::new(
            &head.id,
            head.role,
            head.workstream.as_ref().map(|w| w.id.clone()),
            cx,
        )?;
        target.matches(head).then_some(target)
    }

    pub fn packet(p: &Proposal, cx: &App) -> Option<Self> {
        let Provenance::Agent { role, session } = &p.action.as_ref()?.packet.provenance else {
            return None;
        };
        Self::new(
            session,
            *role,
            p.brief.workstream.as_ref().map(|w| w.id.clone()),
            cx,
        )
    }

    pub fn matches(&self, h: &SessionBrief) -> bool {
        self.id == h.id
            && self.role == h.role
            && !matches!(h.state, SessionState::Live { .. })
            && self
                .stream
                .as_ref()
                .is_none_or(|id| h.workstream.as_ref().is_some_and(|w| &w.id == id))
    }
}

#[derive(Clone, PartialEq)]
pub(crate) struct Route {
    source: EntityId,
    target: Target,
    epoch: u64,
    seq: u64,
    pub destination: Destination,
}

#[derive(Clone, PartialEq)]
pub(crate) enum Destination {
    Stream(WorkstreamId),
    Finding {
        n: u64,
        row: Box<ProposalBrief>,
        version: u64,
    },
}

impl EventEmitter<Route> for Session {}
impl EventEmitter<Route> for Agents {}

impl Route {
    pub(super) fn from_session(
        source: EntityId,
        head: &SessionBrief,
        entry: Option<&Entry>,
        cx: &App,
    ) -> Option<Self> {
        let store = Store::global(cx)?;
        let s = store.read(cx);
        let client = s.client();
        let topic = Topic::Agent(head.id.clone());
        if !client.has_snapshot(&topic) {
            return None;
        }
        let stream = head.workstream.as_ref().map(|w| &w.id);
        let destination = if let Some(e) = entry {
            let EntryWhat::Tool {
                call: ToolCall::ProposeAction { proposal: Some(id) },
                outcome: Some(outcome),
                ..
            } = &e.what
            else {
                return None;
            };
            if !head.automatic_review
                || head.role != AgentRole::Reviewer
                || outcome.status != OutcomeStatus::Ok
                || !s.has_inbox_snapshot()
            {
                return None;
            }
            let inbox = s.inbox()?;
            let row = inbox.rows.iter().find(|r| &r.id == id)?;
            if !row.needs_you
                || !matches!(row.state, ProposalState::Pending)
                || !matches!(&row.what, What::Action(a) if a.kind.as_str() == "change.comment")
                || row.workstream.as_ref().map(|w| &w.id) != stream
                || (inbox.summary.focus.is_some() && !list::through(row))
            {
                return None;
            }
            Destination::Finding {
                n: e.n,
                row: Box::new(row.clone()),
                version: inbox.version(id),
            }
        } else {
            Destination::Stream(stream?.clone())
        };
        Some(Self {
            source,
            target: Target::head(head, cx)?,
            epoch: client.sessions.session_epoch,
            seq: client.seq(&topic)?,
            destination,
        })
    }

    pub(super) fn version(&self) -> String {
        let row = match &self.destination {
            Destination::Finding { version, .. } => *version,
            _ => 0,
        };
        format!(
            "{}-{}-{}-{row}",
            self.target.connection, self.epoch, self.seq
        )
    }

    pub fn verifies(&self, p: &Proposal, cx: &App) -> bool {
        matches!(&self.destination, Destination::Finding { row, .. } if **row == p.brief)
            && Target::packet(p, cx).as_ref() == Some(&self.target)
    }
}

impl Agents {
    pub fn current_route(&self, route: &Route, cx: &App) -> bool {
        let Some(view) = &self.session else {
            return false;
        };
        let session = view.read(cx);
        if view.entity_id() != route.source || !session.can_follow(cx) {
            return false;
        }
        let Some(page) = session::get(&session.id, cx) else {
            return false;
        };
        let entry = match &route.destination {
            Destination::Stream(_) => None,
            Destination::Finding { n, .. } => page.entries.iter().find(|e| e.n == *n),
        };
        Route::from_session(view.entity_id(), &page.head, entry, cx).as_ref() == Some(route)
    }
}

/// Keep the native click and focus ring. Give every version its own
/// control, so a key or mouse release cannot activate a replacement.
pub(crate) fn link<T: 'static>(
    body: gpui::Div,
    label: String,
    version: impl std::fmt::Display,
    cx: &Context<T>,
    activate: impl Fn(&mut T, &mut Context<T>) + 'static,
) -> gpui::Stateful<gpui::Div> {
    let hover = cx.theme().accent;
    body.id(SharedString::from(format!("{label}-{version}")))
        .debug_selector(move || label.clone())
        .rounded(gpui::px(4.))
        .focusable()
        .tab_stop(true)
        .focus_ring(cx)
        .hover(move |s| s.bg(hover))
        .capture_key_down(|e, w, cx| {
            if (e.is_held || e.prefer_character_input)
                && matches!(e.keystroke.key.as_str(), "enter" | "space")
            {
                w.prevent_default();
                cx.stop_propagation();
            }
        })
        .on_click(cx.listener(move |v, _, _, cx| activate(v, cx)))
}
