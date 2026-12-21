//! The app watches the agents list for live handovers. Multiple sessions (such as a workstream's
//! Lead Chat and one or more subagent transcripts) can remain open simultaneously. None go into
//! the disk cache.

use std::collections::HashMap;

use armageddon_proto::local_api::agents::{
    AgentList, AgentSession, AgentsChange, SessionBrief, SessionChange, SessionState,
    transcript::{EntryWhat, TranscriptPage},
};
use armageddon_proto::local_api::{AskId, SessionId};

#[derive(Default)]
pub(crate) struct Sessions {
    pub list: Option<AgentList>,
    /// Open sessions keyed by id, each with entries in reading order (oldest first).
    pub open: HashMap<SessionId, AgentSession>,
    /// Invalidate an outstanding page when the snapshot changes under it.
    pub list_epoch: u64,
    pub session_epochs: HashMap<SessionId, u64>,
    /// An Inbox removal or transcript answer can beat the new session head.
    closed: HashMap<SessionId, AskId>,
}

fn rank(s: &SessionBrief) -> u8 {
    match s.state {
        SessionState::NeedsYou { .. } => 0,
        SessionState::Working { .. } => 1,
        _ => 2,
    }
}

impl Sessions {
    pub(crate) fn heads<'a>(&'a self, id: &'a SessionId) -> impl Iterator<Item = &'a SessionBrief> {
        self.open
            .get(id)
            .map(|p| &p.head)
            .into_iter()
            .chain(
                self.list
                    .iter()
                    .flat_map(|l| l.current.iter().chain(&l.earlier)),
            )
            .filter(move |h| h.id == *id)
    }

    pub(crate) fn open_session(&self, id: &SessionId) -> Option<&AgentSession> {
        self.open.get(id)
    }

    pub(crate) fn session_epoch(&self, id: &SessionId) -> u64 {
        self.session_epochs.get(id).copied().unwrap_or(0)
    }

    pub fn list_snapshot(&mut self, list: Option<AgentList>) {
        self.list_epoch += 1;
        self.list = list;
    }

    pub fn session_snapshot(&mut self, id: &SessionId, mut session: Option<AgentSession>) {
        *self.session_epochs.entry(id.clone()).or_default() += 1;
        self.closed.remove(id);
        match session.take() {
            Some(mut s) => {
                s.entries.reverse();
                self.open.insert(id.clone(), s);
            }
            None => {
                self.open.remove(id);
            }
        }
    }

    pub fn end_ask(&mut self, id: &SessionId, ask: &AskId) {
        if self.open.contains_key(id) {
            self.closed.insert(id.clone(), ask.clone());
        }
    }

    pub fn waiting(&self, id: &SessionId, ask: &AskId) -> bool {
        let Some(page) = self.open.get(id) else {
            return false;
        };
        let SessionState::NeedsYou { ask: brief } = &page.head.state else {
            return false;
        };
        if &brief.id != ask || self.closed.get(id) == Some(ask) {
            return false;
        }
        !page.entries.iter().rev().any(|entry| {
            matches!(&entry.what, EntryWhat::Ask { ask: row } if &row.id == ask && !row.state.needs_you())
        })
    }

    /// Leave the daemon's ordering intact. A push has no index, so only place the
    /// changed row. Ask for a snapshot if its private tie-breaker is needed.
    pub fn change(&mut self, change: AgentsChange) -> bool {
        let Some(list) = &mut self.list else {
            return false;
        };
        let s = match change {
            AgentsChange::Removed { id } => {
                list.current.retain(|row| row.id != id);
                list.earlier.retain(|row| row.id != id);
                self.list_epoch += 1;
                if self.open.contains_key(&id) {
                    self.session_snapshot(&id, None);
                }
                return false;
            }
            AgentsChange::Changed { session } => *session,
        };
        let key = |row: &SessionBrief| {
            (
                rank(row),
                std::cmp::Reverse(row.ended_at.unwrap_or(row.started_at)),
            )
        };
        let rows = if s.state.ended() {
            &mut list.earlier
        } else {
            &mut list.current
        };
        if let Some(row) = rows
            .iter_mut()
            .find(|row| row.id == s.id && key(row) == key(&s))
        {
            *row = s;
            return false;
        }
        list.current.retain(|row| row.id != s.id);
        list.earlier.retain(|row| row.id != s.id);
        let rows = if s.state.ended() {
            &mut list.earlier
        } else {
            &mut list.current
        };
        let i = rows.partition_point(|row| key(row) < key(&s));
        let tied = rows.get(i).is_some_and(|row| key(row) == key(&s));
        rows.insert(i, s);
        tied
    }

    pub fn push(&mut self, id: &SessionId, change: SessionChange) {
        let Some(s) = self.open.get_mut(id) else {
            return;
        };
        match change {
            SessionChange::Head { session } if session.id == *id => {
                s.head = *session;
            }
            SessionChange::Head { .. } => {}
            SessionChange::Entry { entry } => {
                match s.entries.binary_search_by_key(&entry.n, |e| e.n) {
                    Ok(i) => s.entries[i] = *entry,
                    Err(i) => s.entries.insert(i, *entry),
                }
            }
        }
    }

    pub fn older(&mut self, id: &SessionId, page: TranscriptPage) {
        let Some(s) = self.open.get_mut(id) else {
            return;
        };
        // A live replacement is newer than an overlapping read.
        let mut older = page
            .entries
            .into_iter()
            .rev()
            .filter(|entry| s.entries.binary_search_by_key(&entry.n, |e| e.n).is_err())
            .collect::<Vec<_>>();
        // A replacement for an entry before the loaded range may already
        // have arrived. Merge around it instead of duplicating it.
        if let Some(first) = s.entries.first() {
            let prefix = older.partition_point(|e| e.n < first.n);
            for entry in older.drain(prefix..) {
                let i = s.entries.partition_point(|e| e.n < entry.n);
                s.entries.insert(i, entry);
            }
        }
        s.entries.splice(0..0, older);
        s.next = page.next;
    }
}
