//! Keep identifiers, not the notice's potentially sensitive contents.
//! Resolve only against the same live connection, immediately before opening.
use crate::api::store::Store;
use armageddon_proto::{
    ActionKind, BridgeId, Timestamp,
    local_api::{
        AskId, Capability, Notice, NoticeKind, ProposalId, SessionId, WorkstreamId,
        agents::asks::{AskWhat, Call},
        proposals::{
            Approval, ProposalBrief, ProposalPage, ProposalState as State, StateName, What,
        },
    },
};

pub(crate) enum Destination {
    Bridge(BridgeId),
    Home,
    Workstream(WorkstreamId),
}

#[derive(PartialEq)]
struct Proposal {
    id: ProposalId,
    created: Timestamp,
    workstream: Option<WorkstreamId>,
    action: Option<(BridgeId, ActionKind, u32)>,
    approval: Option<Approval>,
    state: StateName,
}

impl Proposal {
    fn from_row(row: &ProposalBrief) -> Self {
        let action = match &row.what {
            What::Action(a) => Some((a.bridge.clone(), a.kind.clone(), a.revision)),
            What::Suggestion(_) => None,
        };
        let approval = match &row.state {
            State::Sent { approval, .. }
            | State::CountingDown { approval, .. }
            | State::Failed { approval, .. }
            | State::NotSent { approval, .. }
            | State::Expired { approval, .. }
            | State::Unknown { approval, .. } => Some(approval.clone()),
            _ => None,
        };
        Self {
            id: row.id.clone(),
            created: row.created_at,
            workstream: row.workstream.as_ref().map(|w| w.id.clone()),
            action,
            approval,
            state: row.state.name(),
        }
    }
}

enum Item {
    Proposal(Box<Proposal>),
    Ask {
        session: SessionId,
        id: AskId,
        asked_at: Timestamp,
        workstream: Option<WorkstreamId>,
    },
    Health,
}

pub(super) struct Target {
    item: Item,
    bridge: Option<(BridgeId, Timestamp)>,
}

fn registration(store: &Store, id: &BridgeId) -> Option<Timestamp> {
    if !store.has_bridges_snapshot() {
        return None;
    }
    let mut rows = store.bridges().iter().filter(|b| b.id == *id);
    let at = rows.next()?.registered_at;
    rows.next().is_none().then_some(at)
}

impl Target {
    pub fn capture(notice: &Notice, store: &Store) -> Option<Self> {
        let (item, bridge, since) = match notice {
            Notice::About {
                what, proposal: p, ..
            } => {
                if !matches!(
                    (what, &p.state),
                    (NoticeKind::Sent, State::Sent { .. })
                        | (NoticeKind::Arrived, State::Pending)
                        | (NoticeKind::CountdownStarted, State::CountingDown { .. })
                        | (NoticeKind::Unknown, State::Unknown { .. })
                        | (
                            NoticeKind::Failed,
                            State::Failed { .. } | State::NotSent { .. } | State::Expired { .. }
                        )
                ) {
                    return None;
                }
                let proposal = Proposal::from_row(p);
                if let Some(a) = &proposal.approval
                    && proposal.action.as_ref()?.2 != a.revision
                {
                    return None;
                }
                let bridge = match &p.what {
                    What::Action(a) => Some(&a.bridge),
                    _ => None,
                };
                (Item::Proposal(Box::new(proposal)), bridge, p.created_at)
            }
            Notice::Asked { ask, .. } => {
                if !ask.needs_you || !ask.state.needs_you() {
                    return None;
                }
                let bridge = match &ask.what {
                    AskWhat::Permission(p) => match &p.call {
                        Call::Bridge { bridge, .. } => Some(bridge),
                        _ => None,
                    },
                    _ => None,
                };
                (
                    Item::Ask {
                        session: ask.session.clone(),
                        id: ask.id.clone(),
                        asked_at: ask.asked_at,
                        workstream: ask.workstream.as_ref().map(|w| w.id.clone()),
                    },
                    bridge,
                    ask.asked_at,
                )
            }
            Notice::Health { bridge, at, .. } => (Item::Health, Some(bridge), *at),
        };
        let bridge = if let Some(id) = bridge {
            let at = registration(store, id)?;
            if at > since {
                return None;
            }
            Some((id.clone(), at))
        } else {
            None
        };
        Some(Self { item, bridge })
    }

    pub fn decided(&self) -> bool {
        matches!(&self.item, Item::Proposal(p) if p.state == StateName::Sent)
    }

    pub fn current(&self, store: &Store) -> bool {
        store.can(Capability::Read)
            && self
                .bridge
                .as_ref()
                .is_none_or(|(id, at)| registration(store, id) == Some(*at))
            && (matches!(self.item, Item::Health) || store.has_inbox_snapshot())
    }

    pub fn resolve(&self, store: &Store, _page: Option<ProposalPage>) -> Option<Destination> {
        if !self.current(store) {
            return None;
        }
        if matches!(self.item, Item::Health) {
            return Some(Destination::Bridge(self.bridge.as_ref()?.0.clone()));
        }
        match &self.item {
            Item::Proposal(want) => {
                let ws = want.workstream.clone();
                Some(ws.map_or(Destination::Home, Destination::Workstream))
            }
            Item::Ask {
                session,
                id,
                asked_at,
                workstream,
            } => {
                let inbox = store.inbox()?;
                inbox
                    .asks
                    .iter()
                    .any(|a| {
                        a.id == *id
                            && a.session == *session
                            && a.asked_at == *asked_at
                            && a.needs_you
                            && a.state.needs_you()
                    })
                    .then(|| {
                        workstream
                            .clone()
                            .map_or(Destination::Home, Destination::Workstream)
                    })
            }
            Item::Health => None,
        }
    }
}
