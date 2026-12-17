//! Keep identifiers, not the notice's potentially sensitive contents.
//! Resolve only against the same live connection, immediately before opening.
use crate::{api::store::Store, inbox::list::RowId};
use armageddon_proto::{
    ActionKind, BridgeId, Timestamp,
    local_api::{
        Capability, Notice, NoticeKind, ProposalId,
        agents::asks::{AskWhat, Call},
        proposals::{
            Approval, ProposalBrief, ProposalPage, ProposalState as State, StateName, What,
        },
    },
};

pub(crate) enum Destination {
    Bridge(BridgeId),
    Inbox(RowId),
    Decided(ProposalId, ProposalPage),
}

#[derive(PartialEq)]
struct Proposal {
    id: ProposalId,
    created: Timestamp,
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
            action,
            approval,
            state: row.state.name(),
        }
    }
}

enum Item {
    Proposal(Box<Proposal>),
    Ask(RowId, Timestamp),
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
                    Item::Ask(
                        RowId::Ask(ask.session.clone(), ask.id.clone()),
                        ask.asked_at,
                    ),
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

    // The platform can take time opening a window. A bridge id alone
    // doesn't identify its registration, even on one connection.
    pub fn current(&self, store: &Store) -> bool {
        store.can(Capability::Read)
            && self
                .bridge
                .as_ref()
                .is_none_or(|(id, at)| registration(store, id) == Some(*at))
            && (matches!(self.item, Item::Health) || store.has_inbox_snapshot())
    }

    pub fn resolve(&self, store: &Store, page: Option<ProposalPage>) -> Option<Destination> {
        if !self.current(store) {
            return None;
        }
        if matches!(self.item, Item::Health) {
            return Some(Destination::Bridge(self.bridge.as_ref()?.0.clone()));
        }
        let inbox = store.inbox()?;
        let dest = match &self.item {
            Item::Proposal(want) if self.decided() => {
                let page = page?;
                if inbox.rows.iter().any(|r| r.id == want.id)
                    || !crate::inbox::list::InboxView::notice_decided(&page, &want.id)
                    || !page
                        .rows
                        .iter()
                        .any(|r| r.id == want.id && Proposal::from_row(r) == **want)
                {
                    return None;
                }
                Some(Destination::Decided(want.id.clone(), page))
            }
            Item::Proposal(want) => inbox
                .rows
                .iter()
                .any(|r| r.id == want.id && Proposal::from_row(r) == **want)
                .then(|| Destination::Inbox(RowId::Proposal(want.id.clone()))),
            Item::Ask(row @ RowId::Ask(session, id), asked) => inbox
                .asks
                .iter()
                .any(|a| {
                    a.id == *id
                        && a.session == *session
                        && a.asked_at == *asked
                        && a.needs_you
                        && a.state.needs_you()
                })
                .then(|| Destination::Inbox(row.clone())),
            _ => None,
        }?;
        if let Destination::Inbox(id) = &dest
            && crate::inbox::list::entries(inbox)
                .iter()
                .filter(|e| matches!(e, crate::inbox::list::Entry::Row(row) if row == id))
                .count()
                != 1
        {
            return None;
        }
        Some(dest)
    }
}
