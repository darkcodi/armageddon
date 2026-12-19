//! A search permission can contain the literal query from Decide-only
//! settings. The same permission appears whole, abbreviated, and in history.
//! Only transform outgoing copies. The writer and approver need the original.
use armageddon_proto::{
    StandardRequestKind,
    local_api::{
        AgentSession, AgentsChange, Briefing, InboxChange, Notice, PushData, SessionBrief,
        SessionChange, SessionState, Snapshot,
        agents::{
            AgentPage,
            asks::{AskRow, AskWhat, Call},
            transcript::{Entry, EntryWhat, ToolCall, TranscriptPage},
        },
        briefings::NeedsYou,
        triage::EventTriageDetail,
    },
};

use super::peer::Verdict;

pub(super) trait PermissionView: Sized {
    fn withhold_search(&mut self);

    fn for_peer(mut self, peer: Verdict) -> Self {
        if peer != Verdict::App {
            self.withhold_search();
        }
        self
    }
}

fn withhold(what: &mut AskWhat) -> bool {
    if let AskWhat::Permission(p) = what
        && let Call::Bridge { kind, params, .. } = &mut p.call
        && kind.standard() == Some(StandardRequestKind::Search)
    {
        *params = r#"{"withheld":true}"#.into();
        return true;
    }
    false
}

fn head(session: &mut SessionBrief) -> bool {
    if let SessionState::NeedsYou { ask } = &mut session.state {
        return withhold(&mut ask.what);
    }
    false
}

fn entry(e: &mut Entry) -> bool {
    match &mut e.what {
        EntryWhat::Ask { ask } => withhold(&mut ask.what),
        EntryWhat::Tool {
            call:
                ToolCall::Bridge {
                    kind,
                    params,
                    params_cut,
                    ..
                },
            ..
        } if kind.standard() == Some(StandardRequestKind::Search) => {
            *params = serde_json::json!({"withheld":true});
            *params_cut = false;
            true
        }
        _ => false,
    }
}

impl PermissionView for AskRow {
    fn withhold_search(&mut self) {
        withhold(&mut self.what);
    }
}

impl PermissionView for SessionBrief {
    fn withhold_search(&mut self) {
        head(self);
    }
}

impl PermissionView for AgentPage {
    fn withhold_search(&mut self) {
        for s in &mut self.sessions {
            head(s);
        }
    }
}

impl PermissionView for AgentSession {
    fn withhold_search(&mut self) {
        head(&mut self.head);
        for e in &mut self.entries {
            entry(e);
        }
    }
}

impl PermissionView for TranscriptPage {
    fn withhold_search(&mut self) {
        for e in &mut self.entries {
            entry(e);
        }
    }
}

impl PermissionView for Briefing {
    fn withhold_search(&mut self) {
        for row in &mut self.needs_you.rows {
            if let NeedsYou::Ask { ask } = row {
                ask.withhold_search();
            }
        }
    }
}

impl PermissionView for EventTriageDetail {
    fn withhold_search(&mut self) {
        for run in &mut self.runs {
            head(run);
        }
    }
}

impl PermissionView for Snapshot {
    fn withhold_search(&mut self) {
        match self {
            Self::Inbox(i) => {
                for ask in &mut i.asks {
                    ask.withhold_search();
                }
            }
            Self::Agents(list) => {
                for s in list.current.iter_mut().chain(&mut list.earlier) {
                    head(s);
                }
            }
            Self::Agent(_, session) => session.withhold_search(),
            Self::Notifications(notices) => {
                for n in notices {
                    notice(n);
                }
            }
            Self::Bridges(_)
            | Self::Coverage(_)
            | Self::Activity(_)
            | Self::Workstreams(_)
            | Self::Briefings(_)
            | Self::Pins(_)
            | Self::BridgeLog(..) => {}
        }
    }
}

fn notice(n: &mut Notice) -> bool {
    if let Notice::Asked { ask, .. } = n {
        return withhold(&mut ask.what);
    }
    false
}

/// Only a push containing search arguments needs a second encoding.
pub(super) fn withhold_push(data: &mut PushData) -> bool {
    match data {
        PushData::Inbox(InboxChange::Ask { ask } | InboxChange::AskRemoved { ask }) => {
            withhold(&mut ask.what)
        }
        PushData::Notifications(n) => notice(n),
        PushData::Agents(AgentsChange::Changed { session })
        | PushData::Agent(_, SessionChange::Head { session }) => head(session),
        PushData::Agent(_, SessionChange::Entry { entry: e }) => entry(e),
        _ => false,
    }
}
